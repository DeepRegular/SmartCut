//! Assemble the planned segments into an output file.
//!
//! This is the part the CLI prototype could not do. Driving ffmpeg meant
//! handing it elementary streams that carry no timestamps at all, so it had
//! to synthesise them from a frame rate plus picture-order counts -- and the
//! first few packets came out with no PTS, because the parser cannot reorder
//! until its window fills. Here every timestamp is assigned directly, in
//! integer ticks, from the display index each picture is known to occupy.
//!
//! Segments are processed one at a time, each seeking into its own input
//! context. A re-encode has to start decoding well before the frames it
//! actually wants, so a single forward pass over the file cannot serve both
//! kinds of segment.

use anyhow::{anyhow, bail, Context, Result};
use ffmpeg_next as ff;
use crate::input::ReadPackets;

use crate::adts::AacVersion;
use crate::bitstream::{
    annexb_to_length, is_annexb, length_to_annexb, parameter_sets, prepend_parameter_sets,
    prepend_parameter_sets_annexb, NalFraming,
};
use crate::{RangePlan, Segment, SegmentKind, Source};

/// How long a disc's stream waits before it shows its first picture, in
/// seconds. See where it is set, below.
const LEAD_IN: f64 = 0.4;

/// How H.264/HEVC payloads have to be shaped on the way out.
///
/// MP4 stores NAL units length-prefixed and keeps one set of parameter sets
/// in `avcC`. A smart cut breaks both assumptions: the encoder emits Annex-B,
/// and its SPS necessarily differs from the source's. The fix is the `avc3`
/// sample entry, which allows parameter sets in-band -- so the encoder's own
/// sets travel with its pictures, and the source's are restated in front of
/// every copied keyframe to re-activate them after a splice.
struct Reframe {
    nal_length: usize,
    sets: Vec<Vec<u8>>,
    /// How the pictures being copied arrive. The master's own come framed
    /// the way the output is; a recording joined on can come from a
    /// transport stream, or from an MP4 that counts its lengths in fewer
    /// bytes, and is rewritten to `nal_length` on the way through.
    from: NalFraming,
}

/// The other direction: a recording out of an MP4 on its way into a
/// transport stream.
///
/// **Both containers hold the same pictures and disagree about how a NAL
/// begins.** An MP4 puts a length in front of each and keeps the parameter
/// sets in the `hvcC`; a transport stream separates them with start codes and
/// expects the sets to arrive in the stream. Copied pictures went across
/// untouched, so a cut of an MP4 written as `.ts` came out with four bytes of
/// length where the decoder wanted `00 00 00 01`: everything but the
/// re-encoded fringes was unreadable, which on a ten second cut was 599
/// pictures out of 635. The re-encoded ones are already start-coded -- that
/// is what the encoder writes -- so only the copies pass through here.
struct Unframe {
    nal_length: usize,
    sets: Vec<Vec<u8>>,
}

/// How the audio track is produced.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum AudioMode {
    /// Keep the source's own frames, whatever is in them. Lossless to the
    /// byte, and each range's boundary lands on a whole audio frame -- so the
    /// frame the cut falls inside arrives whole, carrying up to 21 ms of the
    /// material that was cut away.
    Copy,
    /// As [`AudioMode::Copy`], except for the frames a boundary falls inside:
    /// those are re-encoded from the recording's own samples with the far
    /// side of the cut faded out. Smart rendering, applied to audio -- the
    /// boundary still lands on a whole frame, but what fills the rest of that
    /// frame is silence instead of the material that was cut away.
    ///
    /// The default, and in the ordinary case identical to [`AudioMode::Copy`]
    /// byte for byte: a commercial break is cut in the silence around it,
    /// where there is nothing on the far side to remove and nothing is
    /// re-encoded. What it costs is two frames per boundary that lands in the
    /// middle of sound; what it buys is that no cut is heard twice.
    #[default]
    Smart,
    /// Decode, trim to the exact sample, re-encode. Sample-exact at every
    /// boundary, at the cost of re-encoding the whole track.
    Reencode,
}

impl AudioMode {
    pub fn as_str(self) -> &'static str {
        match self {
            AudioMode::Copy => "copy",
            AudioMode::Smart => "smart",
            AudioMode::Reencode => "reencode",
        }
    }
}

/// What the sound is written as.
///
/// The default is the recording's own codec, which is what every mode but
/// [`AudioMode::Reencode`] can offer: a copied frame is a frame of whatever
/// it already was. Naming one of the others asks for the track to be built
/// again from its samples, and that is a whole-track re-encode however the
/// mode was set -- the same way a downmix is.
///
/// Which four these are is a question of what a cut of a recording is
/// afterwards *for*. AAC is what the broadcast carried and what every player
/// on a phone takes. AC-3 is what a disc player expects and what a receiver
/// decodes without being asked twice. DTS is the other one a receiver knows.
/// LPCM is no codec at all -- the samples, written down -- which is what an
/// editor further down the line would rather be handed than a second
/// generation of something lossy.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum AudioCodec {
    /// The recording's own, wherever the container has a box for it.
    #[default]
    Source,
    Aac,
    /// Linear PCM. Blu-ray's flavour of it into a transport stream, because
    /// that is the only one a transport stream can declare; big-endian PCM
    /// anywhere else. See [`carriage`].
    Lpcm,
    Ac3,
    Dts,
}

impl AudioCodec {
    pub fn as_str(self) -> &'static str {
        match self {
            AudioCodec::Source => "source",
            AudioCodec::Aac => "aac",
            AudioCodec::Lpcm => "lpcm",
            AudioCodec::Ac3 => "ac3",
            AudioCodec::Dts => "dts",
        }
    }

    /// The name as it is written on a command line or sent down from the
    /// window. `None` for anything else, so the caller can say what it
    /// wanted rather than silently taking the recording's own.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "" | "source" | "same" => Some(AudioCodec::Source),
            "aac" => Some(AudioCodec::Aac),
            "lpcm" | "pcm" => Some(AudioCodec::Lpcm),
            "ac3" | "ac-3" => Some(AudioCodec::Ac3),
            "dts" => Some(AudioCodec::Dts),
            _ => None,
        }
    }
}

/// What becomes of the subtitles a disc draws.
///
/// Two answers, and neither is wrong. **Pgs** puts them inside the cut, as
/// the kind of subtitle a transport stream carries: a Blu-ray's own travel
/// untouched and a DVD's are converted -- the same pixels and the same
/// colours, spelled the way a Blu-ray spells them -- so that the cut is one
/// file with its subtitles in it and every reader that opens it finds them.
/// **Beside** writes them out as the `.idx` and `.sub` pair players already
/// read: two files next to the cut, which is where a DVD's can stay
/// untouched and where a Blu-ray's can be read by a tool that has never
/// heard of a display set.
///
/// Which way round the conversion runs is decided by what the recording is,
/// and both are here: [`crate::pgs::write`] writes a DVD's subtitles as a
/// Blu-ray's, [`crate::vobsub::unit`] writes a Blu-ray's as a DVD's, and
/// [`crate::vobsub`] holds the pair either of them may end up in.
///
/// **Sup** is the third answer and the one that converts nothing at all: the
/// display sets themselves, written into the file a PGS stream lives in
/// outside a container -- a `.sup`, which is what every tool that works on a
/// disc's subtitles reads. A Blu-ray's come out of it byte for byte, and a
/// DVD's are converted on the way as they are for the cut itself.
///
/// Inside the cut is the default because one file is one file. A cut that is
/// not a transport stream cannot hold either kind, and falls back to the pair
/// beside it rather than losing them; the two files beside it are written
/// whatever the container is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Subtitles {
    Beside,
    #[default]
    Pgs,
    Sup,
}

#[derive(Debug, Clone, Default)]
pub struct CutOptions {
    /// How the caller plans a range.
    ///
    /// Carried because a transition is planned *here*: the stretch it
    /// covers has to come off the end of a range and be written afresh, and
    /// what is left of that range has to be planned again against the new
    /// bound. Nothing else reads it, and a run with no transition in it
    /// never looks. See [`crate::transition`].
    pub plan: crate::plan::PlanOptions,
    /// Reorder depth used when deriving DTS from decode order.
    /// `None` takes the source stream's own depth.
    pub reorder_depth: Option<i64>,
    /// Bits per second for re-encoded pictures. `None` derives it from the
    /// source, with a little headroom so the splice does not visibly soften.
    pub bit_rate: Option<usize>,
    /// The quantizer step VC-1 pictures are written at, 3 (fine) to 31
    /// (coarse). `None` takes [`VC1_DEFAULT_QUANT`]. Nothing else uses it:
    /// every other codec is given a bit rate and left to spend it.
    pub vc1_quant: Option<u8>,
    pub audio_mode: AudioMode,
    /// What the sound is written as. The default is the recording's own
    /// codec; anything else is a whole-track re-encode, whatever
    /// `audio_mode` says. See [`AudioCodec`].
    pub audio_codec: AudioCodec,
    /// Bits per second for re-encoded audio. `None` follows the source --
    /// or, where the codec is not the source's, what that codec is worth at
    /// the channel count being written. See [`derived_bit_rate`].
    pub audio_bit_rate: Option<usize>,
    /// Channels the audio is written with. `None` follows the source.
    ///
    /// A count that is not the source's is a downmix -- 5.1 into stereo, for
    /// the recording whose surround track is a nuisance everywhere it is
    /// played back. Nothing about it is a splice: a stereo frame cannot sit
    /// among the recording's 5.1 ones, so asking for one asks for the whole
    /// track, and [`AudioMode::Reencode`] is what actually runs.
    pub audio_channels: Option<u16>,
    /// Channels one sound track is written with, by the recording's stream
    /// index, where that track has an answer of its own. A track not named
    /// here takes `audio_channels`. See [`CutOptions::channels_for`].
    ///
    /// One count for the whole recording is the wrong shape for a pressed
    /// disc: its 5.1 main track wants folding to stereo and the stereo
    /// commentary beside it wants leaving alone, and a count asked of both
    /// either leaves the first wide or spreads nothing into the second. Each
    /// track settles its own mode off its own answer in [`plan_audio`], so a
    /// fold here re-encodes that track and no other.
    pub track_channels: Vec<(usize, u16)>,
    /// Samples per second the audio is written at. `None` follows the source.
    ///
    /// A rate that is not the source's is a resample, and like a downmix it
    /// leaves no frame of the recording's that can be copied through: the
    /// samples land on a different grid, so the whole track is built again
    /// and [`AudioMode::Reencode`] is what actually runs.
    ///
    /// Not every codec speaks every rate -- AC-3 has three -- so what is
    /// asked for here is taken to the nearest the codec being written can
    /// name. See [`crate::audio::writable_rate`].
    pub audio_sample_rate: Option<u32>,
    /// Bits per sample the audio is written with. `None` follows the source.
    ///
    /// Only means anything where what is being written carries samples
    /// rather than a description of them -- linear PCM, in other words. A
    /// lossy encoder takes a float and spends a bitrate; how many bits the
    /// sound had before it is not a number it has anywhere to put, and one
    /// asked for is declined out loud.
    ///
    /// 16 or 24. Like a rate, a width that is not the source's leaves no
    /// frame to copy and runs [`AudioMode::Reencode`].
    pub audio_bits: Option<u8>,
    /// Which AAC the frames this tool encodes announce themselves as.
    /// The default follows the recording, which for a Japanese broadcast
    /// means MPEG-2 AAC.
    pub aac: AacVersion,
    /// Source stream indices to leave out of the output.
    ///
    /// Everything the recording carries that a cut can carry is written
    /// unless it is named here. A bilingual broadcast has two sound tracks
    /// and both are kept, because which of them is wanted is not something
    /// this can know -- the caller says, or neither is dropped.
    pub drop_streams: Vec<usize>,
    /// Where a DVD's subtitles go. See [`Subtitles`].
    pub subtitles: Subtitles,
    /// Subpicture streams to leave out, by the substream id the disc names
    /// them with.
    ///
    /// Not an index, because a DVD's subtitles may have none: see
    /// [`crate::SubpictureInfo`].
    pub drop_subpictures: Vec<i32>,
    /// Which account of itself the output carries. `None` takes whichever
    /// suits where the cut is going; see [`tables_for`].
    ///
    /// The muxer writes a description of the streams and stops there. What
    /// the other two settings restore is everything else a broadcast says
    /// about itself -- the service and its name, the programme, the times,
    /// and the descriptors that say what each stream is -- either as the one
    /// table a recording is written down in or in the shape the broadcast
    /// sent them. See [`crate::si::Tables`]. Only means anything writing a
    /// transport stream.
    pub tables: Option<crate::si::Tables>,
    /// Whether to carry the recording's data broadcast into the cut.
    ///
    /// `None` takes the answer that suits where the cut is going, which is
    /// to carry it wherever it can be carried: **a cut of a recording is
    /// meant to be the recording, shorter**, and what is behind the blue
    /// button was in the recording. `Some(false)` leaves it out, which is
    /// what to ask for when the file matters more than the pages -- a
    /// carousel is between a hundredth and a fifth of what a broadcast
    /// multiplex spends.
    ///
    /// Only means anything writing a plain `.ts` that keeps the broadcast's
    /// own tables. A carousel cannot be muxed at all -- see
    /// [`crate::carousel`] -- so it is carried by the same pass that puts the
    /// tables back, and a disc's own framing has no place to put it. Asked
    /// for outright where it cannot go, the cut says so; left to the default
    /// it goes quietly, because a default cannot be disappointed.
    pub data_broadcast: Option<bool>,
    /// What share of their own size the pictures are to be written back as,
    /// where the cut has to fit somewhere it otherwise would not.
    ///
    /// `None`, and every copied picture is the recording's own bytes. A share
    /// less than one puts each of them through
    /// [`smartcut_mpeg2::Transrater`], which writes the same picture with
    /// less in it: the same GOP, the same motion, the same timestamps, the
    /// same coded structure, and the coefficients written less finely and
    /// thinned of what is not worth its bits. It is not a re-encode and it is
    /// far faster than one -- nothing here decodes a picture.
    ///
    /// **MPEG-2 only.** It is the format a broadcast and a recorder's own
    /// disc are in, and it is the one whose macroblock layer can be rewritten
    /// without decoding. A recording in anything else is copied as it is and
    /// the cut says so.
    pub video_share: Option<f64>,
    /// How long the sound takes to leave and to come back at a seam, in
    /// seconds. `0.0` for none, which is the default.
    ///
    /// A cut joins two instants that were never next to each other, and what
    /// the sound does at that instant is a step: a click at best, half a
    /// word at worst. A fade takes the level down into the join and brings it
    /// back out, so that what is heard is a pause rather than a jump.
    ///
    /// **It is not free, and not only in re-encoded frames.** What it fades
    /// is the programme: a second either side of every seam is a second of
    /// the recording quieter than it was recorded. That is why the default is
    /// none -- a cut of a recording is meant to be the recording, shorter --
    /// and why the number is the caller's to choose rather than something
    /// picked here.
    ///
    /// Only where the sound is being written by this program: smart
    /// rendering, where the frames the fade runs over are rewritten, and a
    /// whole-track re-encode, where every frame is anyway. A track copied
    /// through is copied through, and one carried whole because re-encoding
    /// it would lose what makes it lossless stays carried whole. The cut says
    /// so rather than fading nothing quietly.
    pub audio_fade: f64,
    /// A picture to carry as the file's cover: what a file manager or a
    /// player shows for it in place of a frame it picks for itself. Only
    /// where the container has somewhere to put one -- MP4 as its `covr`,
    /// Matroska as an attachment named `cover.jpg` -- and left out everywhere
    /// else, QuickTime included: its muxer writes `covr` only in an MP4's
    /// metadata and drops the picture without a word. See [`Poster`].
    pub poster: Option<Poster>,
    /// Chapter points, in seconds from the start of the output.
    ///
    /// Written only where the container has a chapter list of its own --
    /// MP4 and QuickTime, Matroska and WebM; see [`carries_chapters`]. A
    /// transport stream has nowhere to put one, and a disc's chapters go in
    /// its playlist ([`crate::bdav`]), not in the stream.
    ///
    /// The caller decides where they are, because the caller knows what the
    /// points mean: the window and the command line both put one where each
    /// kept range begins and one on every mark that survives the cut. A list
    /// that comes to no more than the start of the file says nothing a
    /// player does not already know, and is left out.
    pub chapters: Vec<f64>,
    /// Where the caller wants to hear that the cut was written by other
    /// plans than the ones it was given, and by which.
    ///
    /// An AV1 cut into MP4 whose copies would need a second sample
    /// description is written again with all its pictures re-encoded (see
    /// [`join_with_progress`]); the plans that run used are put here, one
    /// list per reel. A check that reads the file back holds it to those:
    /// held to the plans it was handed, it called every copied picture of a
    /// faithful cut a copy that came back different. Left empty by every cut
    /// that wrote what it was given. A caller that does not ask leaves it
    /// `None`.
    pub replanned: Option<std::sync::Arc<std::sync::OnceLock<Vec<Vec<RangePlan>>>>>,
    /// Where the caller wants the notes a run can only say once the file is
    /// written, to show beside the run's own result: a standalone `.m2ts`
    /// whose arrival times were left as libavformat wrote them (see
    /// [`crate::m2ts::restamp`]). Each line is said as well, as every note
    /// is; this is for a window, which has no terminal to read it on. A
    /// caller that does not ask leaves it `None`.
    pub notes: Option<std::sync::Arc<std::sync::Mutex<Vec<String>>>>,
    /// Whether this run is writing a clip into a disc's folder -- the
    /// command line's `--bdav`, or a disc the window is making -- which
    /// [`crate::bdav::stamp`] stamps once it is written. Every other `.m2ts`
    /// has its arrival times written again here ([`crate::m2ts`]), whatever
    /// folder it was named into: a disc's clip is a thing the run makes, not
    /// a thing a path looks like.
    pub disc_clip: bool,
}

/// A cover picture: a JPEG, and its size.
#[derive(Debug, Clone)]
pub struct Poster {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Whether `format` (a muxer's name) has a place for a [`Poster`].
pub fn carries_poster(format: &str) -> bool {
    matches!(format, "mp4" | "matroska")
}

/// Whether `format` (a muxer's name) has a place for chapter points.
pub fn carries_chapters(format: &str) -> bool {
    matches!(format, "mp4" | "mov" | "matroska" | "webm")
}

/// The chapter points worth writing: in order, one to an instant, none past
/// `length`, and none at all where what is left is the start of the file
/// alone.
///
/// Within half a second of one another is one chapter, the same rule the
/// disc's playlist is written by. Which of two such points stays is the
/// callers' to settle (a range boundary over a mark a moment ahead of it);
/// what reaches here is already that list, and this only holds it to the
/// rule. Nor is one kept within half a second of the end: a chapter of
/// nothing is a skip that lands on the last frame.
fn chapter_points(asked: &[f64], length: f64) -> Vec<f64> {
    let mut points: Vec<f64> = asked
        .iter()
        .copied()
        .filter(|t| t.is_finite() && *t >= -0.5 && (length <= 0.0 || *t < length - 0.5))
        .map(|t| t.max(0.0))
        .collect();
    points.sort_by(f64::total_cmp);
    points.dedup_by(|b, a| *b - *a <= 0.5);
    // The first chapter opens the file: a player shows nothing as the
    // current chapter until it reaches one. A point within half a second of
    // the start is moved onto it, and one further in gets one put before it.
    match points.first_mut() {
        Some(first) if *first <= 0.5 => *first = 0.0,
        Some(_) => points.insert(0, 0.0),
        None => return points,
    }
    if points.len() < 2 {
        points.clear();
    }
    points
}

impl CutOptions {
    /// How many channels one sound track was asked for: its own answer where
    /// it has one, and the run's where it has not. `None` follows the
    /// recording.
    pub fn channels_for(&self, stream_index: usize) -> Option<u16> {
        self.track_channels
            .iter()
            .find(|&&(i, _)| i == stream_index)
            .map(|&(_, n)| n)
            .or(self.audio_channels)
    }
}

/// How far past a segment's end the reader will go for a stream that has
/// nothing more to say.
///
/// A segment stops when every stream it is gathering has run past the end,
/// which works for streams that are actually there. A caption PID a
/// recording declares in its map and never sends a packet on is never going
/// to run past anything, and without a bound it holds the read open to the
/// end of the file -- once per segment, on a recording of several gigabytes.
///
/// The pictures say where the read has got to. Streams are interleaved
/// within a fraction of a second of each other, so a packet that has not
/// arrived three seconds later is not going to.
const TRAIL: f64 = 3.0;

/// How much further than [`TRAIL`] a read goes for a sound track that the file
/// stores far behind its pictures. See [`SoundRead`].
const LAGGING: f64 = 600.0;

/// How recently, in the pictures' decode time, a sound track has to have been
/// read for [`SoundRead`] to count it as still arriving: a Matroska cluster of
/// a slow recording holds many seconds of pictures between two runs of its
/// sound.
const STILL_ARRIVING: f64 = 30.0;

/// Where a segment's read of each sound track has got to, and where the
/// pictures had got to when it last moved.
///
/// **Streams are interleaved within a second or two -- nearly always.** An
/// encoder that holds its pictures back for long stores them ahead of their
/// sound by as long: a 1 fps recording coded with sixteen B pictures in a
/// strict pyramid has its pictures 47 to 75 s ahead of the sound in the
/// file, and a range of it stopped reading [`TRAIL`] past its end in the
/// pictures with the sound still 40 s short of the end (`--keep 3-50` came
/// out with 4 s of sound, `--keep 3-20` with 3 of 17). So a read past its
/// end goes on while a track that is not done is more than [`TRAIL`]
/// behind the pictures **and still arriving** -- read within
/// [`STILL_ARRIVING`] of the pictures' decode time now -- up to [`LAGGING`]
/// past the end. A track
/// that stopped for good does not hold the read, nor one not met at all
/// since the seek, and ordinary interleaving never lags by [`TRAIL`]: there
/// the read stops at the same packet as it always did.
struct SoundRead {
    /// Per track: the time of its last packet read, and the pictures'
    /// decode time when it was read.
    at: Vec<Option<(f64, f64)>>,
    /// The pictures' decode time as far as the read has got.
    pictures: Option<f64>,
}

impl SoundRead {
    fn new(tracks: usize) -> Self {
        SoundRead { at: vec![None; tracks], pictures: None }
    }

    fn heard(&mut self, k: usize, t: f64) {
        if let Some(p) = self.pictures {
            self.at[k] = Some((t, p));
        }
    }

    fn seen(&mut self, picture: f64) {
        self.pictures = Some(picture);
    }

    /// Whether a read past its end by more than [`TRAIL`] at the picture
    /// decoded at `picture` goes on for a sound track.
    fn lags(&mut self, done: &[bool], picture: f64, seg_end: f64) -> bool {
        self.seen(picture);
        picture <= seg_end + TRAIL + LAGGING
            && self.at.iter().zip(done).any(|(a, &d)| {
                !d && a.is_some_and(|(t, when)| picture - t > TRAIL && picture - when <= STILL_ARRIVING)
            })
    }
}

/// How far past a re-encoded segment's end the read goes while the decoder
/// has handed back no picture at all, before the segment is given up.
///
/// **A decoder that has shown nothing by then is not going to show this
/// segment anything.** Reaching the end is what a picture at or past it
/// says, and a decoder that never outputs never says it: an AVCHD disc's map
/// enters on I pictures that are not IDR and carry no recovery point, which
/// libavcodec's H.264 decoder never takes for a place to start showing from,
/// and a five-second keep of a three-hour title read the rest of the title
/// (391 s warm, a quarter of an hour cold) before saying "no pictures
/// decoded". Ten seconds of the recording's own clock is several GOPs of
/// anything, and far longer than any decoder's delay.
const NOTHING_SHOWN: f64 = 10.0;

/// The furthest past its anchor a copied picture is placed, in seconds:
/// about three years. A tick is at most 1/2^31 of a second (see
/// [`Grid::of_rate`]), so a position this far out is still ten times short
/// of what an `i64` of ticks holds, with room for the ranges before it.
const FAR: f64 = 1e8;

/// One packet on its way out, before timestamps are assigned.
struct Emitted {
    packet: ff::Packet,
    /// Position on the output display timeline, in fields.
    display: i64,
    /// How long this picture is shown, in fields.
    fields: i64,
}

/// Where the source's audio is and how to place it on the output timeline.
///
/// Audio has no GOP structure, so it is not cut per video segment -- it is
/// mapped continuously across a whole keep-range. Each range is anchored to
/// the output time its video starts at, which is what keeps A/V sync from
/// drifting when several ranges are joined: an error at one seam cannot
/// accumulate into the next.
struct AudioCtx<'a> {
    /// Which of the output's sound tracks this is.
    track: usize,
    /// The reel's own track that is being written into it, which is not the
    /// track the output was declared from once more than one recording is
    /// being written. See [`Threads`].
    info: &'a crate::AudioInfo,
    in_index: usize,
    in_tb: f64,
    /// Seconds to add to a source time to reach the output timeline.
    offset: f64,
    /// Source time whose content should land at this range's output start.
    ///
    /// Not simply `range_in`. An MP4 audio track honours where the track
    /// begins but stores everything after that as consecutive durations, so
    /// samples are laid end to end and a frame dropped at one range boundary
    /// shifts all later ranges for good. Carrying the accumulated error into
    /// the next range's choice of opening frame keeps the error bounded to
    /// half a frame instead of compounding.
    pick_from: f64,
    /// Earliest frame the range may open with. The first range must not start
    /// before its own beginning -- there is no negative output time to put it
    /// at -- but later ranges may, since they are placed by concatenation.
    min_start: f64,
    /// Sample range of this keep-range on the source timeline, used when the
    /// audio is re-encoded and boundaries can be exact.
    window: (i64, i64),
    /// How far the fade reaches into this range at each end, in samples.
    /// Zero at both ends unless one was asked for; see [`CutOptions::audio_fade`].
    fades: crate::audio::Fades,
    /// Where the range's sound starts, in seconds: where its first picture
    /// does. See [`sound_span`].
    range_in: f64,
    /// Where the range's sound ends: where its last picture stops being
    /// shown, which is the planned end (`planned_out`) unless the range ends
    /// part-way into a picture. See [`sound_span`].
    range_out: f64,
    /// The range's planned end, which is where its last segment ends.
    planned_out: f64,
    mode: AudioMode,
}

/// How far a bound may be from a picture and still be that picture's, for
/// [`sound_span`]: a millisecond, and on a coarse clock the ticks a picture
/// is stored away from where it is and a bound on it is moved ahead of it.
///
/// Not the cutter's thousandth of a frame. The editor's frames are its head
/// and a count of frames, and an hour into a DVD the pictures' own stamps
/// have come a tenth of a millisecond away from that count: taken for a
/// bound between two pictures, the sound of every such cut moved by that
/// tenth, which nobody hears, and the file was no longer the one the cut
/// has always written.
pub(crate) fn on_a_picture_slack(video: &crate::VideoInfo) -> f64 {
    let fd = video.frame_duration();
    let tol = (fd * 1e-3).max(1e-3);
    let tick = video.time_base.min(fd / 12.0);
    if tick.is_finite() && tick > fd * 0.01 { (3.5 * tick).max(tol) } else { tol }
}

/// The closest two pictures of a recording of stills come, at the least: half
/// a second. See [`comes_as_stills`].
const STILLS: f64 = 0.5;

/// Whether a recording's pictures are stills -- never closer than half a
/// second ([`crate::VideoInfo::least_gap`]) -- so that a range opening
/// part-way into one keeps it, and one ending part-way into one ends there.
///
/// **Everywhere else a range opens on the next picture and ends on the one
/// after its last**, which costs less than a frame: a range asked for in
/// seconds is seldom on a picture, and a picture written for the sliver of
/// it the range keeps is a flash. A slide show's frame is seconds. A range of
/// one whose pictures change every 5 to 45 s, opening 2 s before its next
/// picture, opened on that picture and lost the two seconds with their sound
/// (`--keep 3-50` came out 45 s long); a range of one changing every 10 s
/// opening 5 s into a picture lost those 5 s and ran on 5 s past its end
/// instead; a keyed one had its start moved onto the entry point 5 s on.
/// There the picture on screen where a range opens goes in at its start
/// ([`reencode_segment`]), the last one stops where the range does, the
/// sound starts and stops with them ([`sound_span`]), and the planner's
/// bounds are rounded by a slack rather than half the closest gap
/// ([`crate::plan::plan_range`]).
///
/// Untouched wherever two pictures come within half a second of each other
/// at all: every recording of two pictures a second or more, film in any
/// pulldown, phones, and screen recordings, whose holds are already kept by
/// the closest-gap rule because their pictures do come close somewhere.
pub(crate) fn comes_as_stills(video: &crate::VideoInfo) -> bool {
    video.least_gap() > STILLS
}

/// Where the picture on screen at `start` goes in, on a recording of stills
/// ([`comes_as_stills`]) whose range opens at `start` and whose own first
/// picture begins at `next`: from `start` itself, or on whole fields of a
/// constant rate, where the timeline has nothing finer, a whole number of
/// them before `next` -- 4.5 s of a picture of a tenth a second was laid as
/// 5 s, and the range ran on half a second past its sound. `None` where the
/// range opens on `next`: not stills, `next` within a bound's slack of
/// `start`, or within half a field of it.
///
/// What the cutter does ([`reencode_segment`]), what the sound follows
/// ([`sound_span`]), and what a reader of the cut's pictures counts on.
pub(crate) fn still_up_from(src: &Source, start: f64, next: f64) -> Option<f64> {
    let video = &src.video;
    if !comes_as_stills(video) || next - start <= on_a_picture_slack(video) {
        return None;
    }
    if video.variable_rate {
        return Some(start);
    }
    let unit = Grid::of(src).unit();
    let k = ((next - start) / unit).round();
    (k >= 1.0).then(|| next - k * unit)
}

/// Where a range's sound starts and ends: where its pictures do.
///
/// **A range asked for in seconds need not start on a picture.** `--keep
/// 3.05-9` of a 5 fps recording re-encodes from 3.05, and the first picture
/// there is the one at 3.2: the pictures of the range are laid from where
/// that one goes, and the sound, laid from 3.05, ran 150 ms behind them --
/// the whole range, copied stretch and all, and every range of the cut that
/// opened between two pictures (a frame at most: 40 ms at 25p, 21-128 ms on
/// an `ffmpeg`-made .ts whose sound leads its pictures by the encoder's
/// priming). So the sound starts on that picture. The end is the same at the
/// other side: the last picture is shown until the next one would have
/// been, and the sound runs to there rather than stopping part-way into it.
///
/// Only a re-encoded end can sit between pictures -- a copy starts on its
/// entry point and ends on the next one's leading picture -- and only one
/// written from the recording's own pictures: a reel written afresh on the
/// master's frames (`afresh`) shows at each frame the picture on screen
/// there, which at the range's start is the one already up, so its sound
/// starts where the range does. A transition's stretch is left as it is,
/// and so is an end within a picture of a recorder's seam, where the next
/// picture is the next stretch's.
///
/// A bound on a picture -- what the editor sends -- comes back as it went
/// in, to the bit: within a thousandth of a frame of it, or on a coarse
/// clock within the ticks [`crate::plan::plan_on`] moves such a bound ahead
/// of its picture by. And a picture further than the closest two come
/// ([`crate::VideoInfo::least_gap`]) is not the range's first: the cutter
/// puts the picture already up at the range's own start there (a hold, on a
/// recording whose pictures do not come at a rate), and the sound starts
/// with it. See `still_on_screen` in [`reencode_segment`], whose rule this
/// follows, and [`comes_as_stills`] for a recording whose pictures are all
/// held.
///
/// The same answer for [`crate::sound`], which opens every range on the
/// cut's frame.
pub(crate) fn sound_span(src: &Source, plan: &RangePlan, afresh: bool) -> (f64, f64) {
    let (mut from, mut to) = (plan.t_in, plan.t_out);
    if afresh {
        return (from, to);
    }
    let video = &src.video;
    let fd = video.frame_duration();
    let least = video.least_gap();
    if !(fd.is_finite() && fd > 0.0 && least.is_finite() && least > 0.0) {
        return (from, to);
    }
    // The cutter's own slack for a bound on a picture.
    let tol = fd * 1e-3;
    let slack = on_a_picture_slack(video);
    let near_a_seam = |t: f64| src.joins.iter().any(|s| s.time > t - 2.0 * fd && s.time < t + 2.25 * fd);
    let own = |s: &Segment| s.kind == SegmentKind::Reencode && s.retouch.is_none();
    // The picture's own stored time: [`crate::plan::picture_after`] answers
    // with a bound, two ticks ahead of the picture on a coarse clock. The
    // sound starts on the picture, as it does where a range is copied from
    // an entry point; a bound so close to a picture that it is one stays as
    // it is (`slack`).
    let tick = video.time_base.min(fd / 12.0);
    let ahead = if tick.is_finite() && tick > fd * 0.01 { 2.0 * tick } else { 0.0 };
    let after = |t: f64| crate::plan::picture_after(src, t - tol, 0.0).map(|p| p + ahead);
    // The first picture to begin at `t` or after it, as the re-encode takes
    // it (`t >= start - tol`), where that is between pictures.
    let next = |t: f64| -> Option<f64> {
        let p = after(t)?;
        (p - t > slack && p - t < least).then_some(p)
    };
    // A recording of stills keeps the picture on screen where the range
    // opens, from where [`still_up_from`] puts it, wherever there is one:
    // after the first picture. And its end is where the last picture stops:
    // the range's own, on whole fields of a constant rate. See
    // [`comes_as_stills`].
    //
    // **As the cutter has it next to a seam, too**, which reads the stretch
    // the range opens in from the seam's byte on and has a picture on screen
    // at the range's start wherever that stretch has an entry point before it
    // (`still_on_screen` in [`reencode_segment`]). Left to the asked start
    // within two frames after a seam, a 1 fps camera's `.ts` segments put
    // together with `cat` had a range opening 0.75 s after a join laid from
    // the picture on screen there and its sound from the asked start: the
    // pictures 0.23 s behind their sound for the whole range. Not where a
    // seam is just ahead, whose next picture is the next stretch's.
    let stills = comes_as_stills(video);
    let stretch_from = src.joins.iter().filter(|s| s.time <= from + tol).map(|s| s.time).next_back();
    let up_at_from = stills
        && src
            .points
            .iter()
            .any(|k| k.time < from - slack && stretch_from.is_none_or(|s| k.time >= s - tol));
    let unit = (stills && !video.variable_rate).then(|| Grid::of(src).unit());
    let first_own = plan.segments.first().is_some_and(own) && !near_a_seam(from);
    let seam_ahead = |t: f64| src.joins.iter().any(|s| s.time > t + tol && s.time < t + 2.25 * fd);
    let stills_own = plan.segments.first().is_some_and(own) && !seam_ahead(from);
    if stills_own && up_at_from {
        if let Some(p) = after(from).filter(|p| p - from > slack) {
            from = still_up_from(src, from, p).unwrap_or(p);
        }
    } else if stills && up_at_from && plan.segments.first().is_some_and(own) {
        // **With a join just ahead, from that join's first picture**, which
        // is the next one the cutter meets: it lays the picture on screen
        // from [`still_up_from`] up to there, as anywhere. Left to the asked
        // start, a 1 fps camera's split files put together with `cat` cut
        // `--keep 39.7-50` had the picture before the join laid from 39.5
        // and its sound from 39.7, and the next recording's sound 0.2 s ahead
        // of its pictures. Not where the two overlap (`ends` in front of
        // `time`), whose next picture is not at the join.
        let seam = src
            .joins
            .iter()
            .find(|s| s.time > from + tol && s.time < from + 2.25 * fd && s.ends >= s.time - tol);
        if let Some(seam) = seam {
            let p = after(from).map_or(seam.time, |p| p.min(seam.time));
            if p - from > slack {
                // Where the join's picture is less than half a field on, the
                // cutter lays the picture on screen from the asked start
                // (`unplaced` in [`reencode_segment`] holds only for a picture
                // of the range's own stretch), and the sound stays there too.
                match still_up_from(src, from, p) {
                    Some(up) => from = up,
                    None if p < seam.time - tol => from = p,
                    None => {}
                }
            }
        }
    }
    if first_own && !up_at_from {
        let held = |p: f64| {
            // What the cutter does where nothing arrives within the closest
            // two pictures come of the range's start: a picture held past
            // its own length goes in at the start.
            let repeats = video.pulldown
                || matches!(video.codec.as_str(), "mpeg1video" | "mpeg2video" | "vc1");
            let reach = if repeats { 1.75 } else { 1.25 } * least;
            crate::plan::picture_on_screen(src, from).is_none_or(|s| p - (s + ahead) > reach)
        };
        if let Some(p) = after(from) {
            if p - from > slack && (p - from < least || !held(p)) {
                from = p;
            }
        }
    }
    // A recording of stills ends its last picture on whole fields next to a
    // seam as anywhere ([`reencode_segment`] has no seam's exception there),
    // so its sound does.
    if plan.segments.last().is_some_and(own) && (stills || !near_a_seam(to)) && to < src.duration {
        if !stills {
            if let Some(q) = next(to) {
                to = q;
            }
        } else if let Some(unit) = unit {
            // Where the last picture stops: a whole number of fields from a
            // picture, as the cutter ends it -- and never before the last
            // picture's own first field, which the cutter writes however
            // little of it the range keeps. Ended on the rounded end, a
            // tenth-a-second recording cut `--keep 15-41 --keep 60-80` had
            // its picture from 40 s up for 5 s beside 1 s of its sound, and
            // the second range's pictures 4 s behind their sound.
            // The picture is the one the cutter takes in, which begins
            // before `to - tol`: asked for there less the reach
            // [`crate::plan::picture_on_screen`] looks ahead with.
            let n = ((to - from) / unit).round().max(1.0);
            let reach = (3.0 * video.time_base).min(fd / 3.0).max(fd * 1e-3);
            let last = crate::plan::picture_on_screen(src, to - tol - reach - 1e-9).filter(|&p| p > from + tol);
            to = last.map_or(from + n * unit, |p| (from + n * unit).max(p + unit));
        }
    }
    (from, to)
}

/// Where a caption stream sits on the output timeline.
///
/// Simpler than sound, and for a reason worth stating: a caption statement
/// is whole inside one packet with one presentation time, so there is
/// nothing to splice and nothing that can straddle a boundary. Each packet
/// either falls inside a kept range or it does not, and the ones that do are
/// moved by the same offset the pictures were.
#[derive(Clone, Copy)]
struct CaptionCtx {
    track: usize,
    in_index: usize,
    in_tb: f64,
    offset: f64,
    /// See [`CaptionTrack::ttml`].
    ttml: bool,
    base: f64,
    /// The whole kept range, which is what a TTML document's times are
    /// clipped to -- a caption may straddle either end of one, and what it
    /// says is shown for as much of it as the cut keeps.
    range: (f64, f64),
    /// From where on the recording's clock the statements of an ARIB caption
    /// stream belong to the reel after this one rather than to this one:
    /// where a dissolve or a wipe into it begins, on this reel's last range.
    /// Infinite everywhere else. See [`take_caption`].
    yields_from: f64,
}

/// Where a graphics stream sits on the output timeline.
///
/// The same three numbers a caption needs, and one difference that runs
/// through everything below: the packets these time come in groups, and a
/// group means nothing in halves. So what is carried is decided a display
/// set at a time, and both ends of a kept range need a set that was never
/// sent there. See [`crate::pgs`].
struct GraphicsCtx {
    track: usize,
    in_index: usize,
    in_tb: f64,
    offset: f64,
    /// Where the range ends, on the recording's clock. See `take_graphics`.
    ends: f64,
}

/// Which of a reel's own streams stands in for each of the output's tracks.
///
/// The output's tracks are the master's, declared once and for good. A reel
/// written after it carries streams of its own, on its own indices, in its
/// own time base -- so every range needs telling which of them is the track
/// it is writing into. **Positional, and deliberately.** There is nothing
/// else to go on: a PID means one thing in one broadcast and another in the
/// next, a stream index is something libavformat makes up per file, and a
/// language is missing more often than not. Two recordings of the same
/// broadcast carry their tracks in the same order, which is the case this is
/// for.
///
/// The master's own threads are the streams it was declared from, so a cut
/// of one recording goes through this unchanged.
#[derive(Clone)]
struct Threads {
    /// One per output sound track. `None` where this reel has no track to
    /// put there, which leaves that track a gap for the reel's length.
    audio: Vec<Option<crate::AudioInfo>>,
    /// One per output caption track, on the same terms.
    captions: Vec<Option<crate::CaptionInfo>>,
    /// **Only the master's disc subtitles travel.**
    ///
    /// Not a limit that saves work, a limit that keeps an answer honest.
    /// What a graphics track carries is not packets but the state of a
    /// plane: a display set puts something on screen and a later one takes
    /// it off, the cut has to replay whatever was standing when a range
    /// opens and take it down when the range ends, and a DVD's are converted
    /// against a palette read off the disc they came from. None of that
    /// composes across files -- two reels would be two planes and two
    /// palettes written onto one track. So the master's are carried and the
    /// rest are said out loud.
    graphics: bool,
}

/// What a segment contributed, so the next one can be placed after it.
///
/// Spans are measured from the pictures that were actually emitted rather
/// than from the planner's arithmetic. The planner works on an idealised
/// grid of whole frames at multiples of the frame duration; real streams put
/// their pictures at an arbitrary phase, and pulldown material shows some of
/// them for three fields. Anchoring each segment on its own first picture
/// keeps the joins exact under both.
///
/// **What the pictures cannot say is how long the last one stays up.** A
/// picture is on screen until the next picture replaces it, and the next
/// picture belongs to the segment after this one -- or, at the end of a
/// range, to the material the cut leaves out. A stream that codes a constant
/// rate never has to say so, because there the two answers are the same
/// number; a variable-rate one holds a picture for as long as nothing
/// changed, and there the coded length is a floor and nothing more. So the
/// span is also asked where the segment's display coverage ends, and takes
/// whichever answer is longer. See [`held_to_the_end`].
#[derive(Debug, Default, Clone, Copy)]
struct Span {
    /// Fields this segment occupies on the output timeline.
    fields: i64,
    /// Pictures emitted.
    pictures: i64,
}

/// Hold the segment's last picture until its coverage ends.
///
/// **Measured on a variable-rate recording**: a thirty-second range of a
/// WebM whose pictures sit between 33 ms and 2.4 s apart came out 28.1 s
/// long, and 46 of its 505 pictures were a whole frame early -- every one of
/// them after the seam where the held picture was cut short. On a
/// recording whose gaps run from 16 ms to 117 ms it was 598 of 628. Each
/// seam loses the difference between what the last picture says it is worth
/// and how long it was really up, and everything after that seam moves by
/// the sum of them.
///
/// `seg.end` is a real instant rather than a figure off the planner's grid:
/// it is the entry point the next segment starts on, or the end of the
/// range. The file's own end bounds it, because a range may be asked for
/// past where the recording stops and a last picture held to an hour is not
/// a hold, it is an hour of nothing.
///
/// Never shortens a span. A copy that stopped early has its own reasons and
/// they are not this function's to overrule.
///
/// **Except where the coded length is no floor at all.** On a grid built on
/// the average (see [`Grid::from_rates`]) a frame is coded as two fields of
/// the average, and a screen recording that declares 60 and averages 18
/// holds nothing for 55 ms while it moves: its pictures are 16.7 ms apart.
/// The last picture of every segment was taken to be up for 55 ms, and the
/// segment after it began 39 ms late -- a copy after a re-encoded head, the
/// range after a cut, the tail -- each seam adding its own, 117 ms by the
/// third, and the sound written beside it by the range's own clock. There
/// `seg.end` is the answer, held to the last picture's place and no
/// further. A recording of fields of a declared rate (2:3 pulldown in an
/// MP4) is on that grid too, and is answered the same way.
fn held_to_the_end(span: Span, anchor: Option<f64>, seg: &Segment, src: &Source,
                   ctx: &SegmentCtx) -> Span {
    let field = ctx.grid.unit();
    let Some(a) = anchor else { return span };
    let until = if src.duration > 0.0 {
        seg.end.min(src.duration)
    } else {
        seg.end
    };
    let own = Grid::of(src);
    // Held to [`FAR`] for the reason the copy's own placing is.
    let held = ((until - a).min(FAR) / field).round() as i64;
    // Refining the clock must not remove a normal picture's coded floor:
    // a varying 23.976 MP4 can end a range only 4 ms into its last picture.
    // Only the original unbounded-length case may replace that floor by
    // measured coverage at a range end. Genuine VFR holds keep
    // their existing semantics, including cuts entirely inside one hold.
    // Inside a kept range the next segment resumes at a measured picture,
    // so preserving a nominal floor there would shift every later picture.
    let continuing = own.divisor.is_some() && !ctx.last;
    if (coded_length_unbounded(&src.video) || continuing) && own.unit() == field {
        // The last picture starts at most a frame of this grid before the
        // end its coded length gives (a field before, for the second field
        // of a pair), and it is up for at least a unit.
        let last = span.fields - own.fields(2);
        return Span {
            fields: held.max(last + 1),
            ..span
        };
    }
    Span {
        fields: span.fields.max(held),
        ..span
    }
}

/// Whether a picture's coded length on this recording's grid says nothing
/// about how long it is up: a variable recording whose grid is built on its
/// average. See [`held_to_the_end`] and [`Writer::ends`].
///
/// **Three ways to get there, and [`crate::VideoInfo::off_the_average`] is
/// only the first**: a declared rate above the average (a screen recording
/// in an MP4, 2:3 pulldown stated as fields), or pictures measured to come
/// well inside a frame of it; no declared rate at all (0, a Matroska clock
/// that turned over with no average either), where the grid is the
/// average's for want of anything else; and a declared rate that is the
/// average restated, where the pictures were measured to come closer than
/// it at all ([`crate::VideoInfo::least_gap`] under a frame). That last is
/// what ffmpeg makes of a variable MP4 remuxed into Matroska (OBS's own
/// container): the track's default duration is written from the average
/// and read back as both rates. A screen recording averaging 8.6 a second
/// declares 8.6 while its pictures come 33 ms apart, and one that moves
/// more, averaging 24.5 with its pictures 33 ms apart, is not under two
/// thirds of a frame and so not off the average: there every segment
/// ending in motion was taken to run a frame of the average long, and a
/// range after a cut opened 47 ms late, the next 55.
///
/// **Not every recording whose declared rate is its average.** A transport
/// stream with pictures missing -- walked as varying, its gaps a frame or
/// two of the rate it keeps -- states the rate it keeps and measures a
/// whole frame of it between its closest two. There the coded length is
/// the picture's frame, and holding the last picture of a range to the
/// range's end instead cut it short of that and moved every range after it
/// off the grid the source is on.
fn coded_length_unbounded(v: &crate::VideoInfo) -> bool {
    v.variable_rate
        && (v.off_the_average()
            || !(v.base_rate.is_finite() && v.base_rate > 0.0)
            || (restates_the_average(v) && v.least_gap() < v.frame_duration()))
}

/// Whether the declared rate is the average restated. See
/// [`coded_length_unbounded`].
fn restates_the_average(v: &crate::VideoInfo) -> bool {
    let (f, b) = (v.frame_rate, v.base_rate);
    f.is_finite() && f > 0.0 && (b / f - 1.0).abs() <= 1e-9
}

/// Whether the output's last picture is held to where the cut's last range
/// ends, which only the timeline can say ([`Writer::ends`]).
///
/// Wherever [`coded_length_unbounded`] holds, and also on a variable
/// recording whose declared rate is its average and whose pictures come a
/// frame of it apart: there the coded length is a floor, so no picture is
/// cut short and nothing is moved, but a still it ends on is held for as
/// long as nothing changed and the coded length says one frame of it. A
/// screen capture into WebM states the rate it captures at as both rates:
/// one with no sound cut to end on a slide came out with the slide up for a
/// frame.
fn last_held_to_the_end(v: &crate::VideoInfo) -> bool {
    coded_length_unbounded(v) || (v.variable_rate && restates_the_average(v))
}

/// Where a segment sits in the output and how its packets must be shaped.
struct SegmentCtx<'a> {
    /// First display index this segment contributes.
    display_base: i64,
    /// What the output timeline is counted in. See [`Grid`].
    grid: Grid,
    reframe: Option<&'a Reframe>,
    /// Set where the recording's NALs carry lengths and the container being
    /// written wants start codes. See [`Unframe`].
    unframe: Option<&'a Unframe>,
    audio: &'a [AudioCtx<'a>],
    captions: &'a [CaptionCtx],
    graphics: &'a [GraphicsCtx],
    /// How far this range moved, which is what a subtitle written beside the
    /// cut is timed by. The stream ctxs above carry the same number; a
    /// subpicture has no ctx of its own because it has no output stream --
    /// see [`Subpictures`].
    offset: f64,
    /// Whether a DVD's subtitles are taken from this reel at all. Only the
    /// master's are, for the reason [`Threads::graphics`] gives: a reel
    /// joined after it had its own read into the master's track, with the
    /// master's palette and nothing to take them down at the range's end,
    /// while the run said they were not in the file.
    subpictures: bool,
    /// Whether this is the opening segment of its keep-range, which is where
    /// the range's audio boundary decision is made.
    first: bool,
    /// The end of a keep-range, rather than a seam inside it. A normal
    /// picture retains its coded floor here even on a finer source clock.
    last: bool,
    /// What the recording says about its own colour, read once for the
    /// whole cut. See [`signalling_of`].
    signalling: &'a Signalling,
}

/// Everything the writer needs that is shared across segments.
struct Writer {
    octx: ff::format::context::Output,
    av1_mp4: Option<crate::av1_mp4::Guard>,
    /// Whether a track's `pid` is really a PID, for the messages that name
    /// one. See [`crate::Source::on_a_ts`].
    on_a_ts: bool,
    /// Whether the cut is being written as a transport stream, which is the
    /// one output that will not take two frames of sound at the same
    /// instant. See [`Writer::push_audio`].
    into_ts: bool,
    /// Ticks per *unit*. The output timeline is measured in fields, not
    /// frames, because 2:3 pulldown shows some pictures for three fields and
    /// others for two -- a frame grid cannot express that, a field grid can,
    /// and for constant-rate material every picture is simply two fields.
    field_ticks: i64,
    /// Units per field, which is one unless the recording needs the
    /// timeline divided more finely than that. See [`Grid`].
    sub: i64,
    our_tb: ff::Rational,
    out_tb: ff::Rational,
    depth: i64,
    /// Pictures held back so DTS can be derived from display order.
    pending: std::collections::VecDeque<Emitted>,
    /// Display positions seen so far, smallest first.
    seen: std::collections::BinaryHeap<std::cmp::Reverse<i64>>,
    /// The last `depth` positions taken off `seen`, oldest first, and the
    /// very first one taken: where a picture `depth` places back in display
    /// order was shown. See [`Writer::emit_one`].
    shown: std::collections::VecDeque<i64>,
    first_shown: Option<i64>,
    /// The decode time given to the last picture written. A muxer refuses a
    /// packet whose decode time does not come after the one before it, so
    /// each has to be told about its predecessor.
    last_dts: Option<i64>,
    written: i64,
    /// Pictures left out for having nowhere to go on the timeline. See
    /// [`Writer::emit_one`].
    skipped: i64,
    /// Pictures of no bytes taken into the picture before them, which is
    /// kept up over their time instead. See [`Writer::queue`].
    repeats: i64,
    /// Theora into Ogg, where a picture's time is how many came before it.
    /// See [`OggTheora`].
    ogg_theora: Option<OggTheora>,
    /// How many of the written pictures were half a frame.
    ///
    /// The plan counts frames and `written` counts pictures, which are the
    /// same thing until a recording codes field pairs. Then it is two
    /// pictures to the frame, and a bar built on the count alone reaches the
    /// end halfway through the cut. Halves are counted apart rather than the
    /// whole being scaled, because a picture shown for *three* fields is
    /// still one frame of the plan and pulldown must not move the bar
    /// either.
    halves: i64,
    /// The output's sound tracks, in the order they were added. A broadcast
    /// in two languages has two, and each is cut on its own -- one track's
    /// boundary frame is no business of another's.
    audio: Vec<AudioTrack>,
    /// How long a sound frame really is, per recording and stream, where the
    /// container's clock is too coarse to say. See [`Writer::frame_length`].
    lengths: std::collections::HashMap<(String, usize), crate::sound::Lengths>,
    /// Where the last sound frame written on each track was laid, in output
    /// seconds before it was rounded onto the track's clock: what tells a
    /// frame that rounded onto the last one's tick from a frame stamped
    /// where the last one was. See [`Writer::push_audio`].
    laid: std::collections::HashMap<usize, f64>,
    /// The output's caption tracks, likewise.
    captions: Vec<CaptionTrack>,
    /// And the graphics tracks: a disc's own subtitles, which carry the
    /// state of the plane along with them. See [`GraphicsTrack`].
    graphics: Vec<GraphicsTrack>,
    /// A DVD's subtitles, which go beside the cut rather than into it.
    subpictures: Option<Subpictures>,
    /// Or into it, converted. Never both: see [`Subtitles`].
    converted: Vec<Converted>,
    /// Called as pictures land, with a 0..1 fraction. A long cut is mostly
    /// I/O, so the caller needs something to show.
    progress: Option<Box<dyn Fn(f64) + Send + Sync>>,
    expected: i64,
    /// Where the pictures are being written back smaller. See [`Shrink`].
    shrink: Option<Shrink>,
    /// A re-encoded head waiting for the copy after it. See [`poc_seam`].
    held: Option<Held>,
    /// A recording joined after another has begun, a range whose copy
    /// follows a copy it does not carry on from, or the last picture written
    /// was re-encoded -- and nothing copied has been written since. See [`copy_segment`] for what an HEVC copy does
    /// with that.
    opening: bool,
    /// Keep a picture more than the reorder depth asks back, so that the
    /// output's last picture is still waiting when [`Writer::ends`] is set.
    /// Only over the cut's last range, and only where that is of use; see
    /// there.
    keep_last: bool,
    /// On a refined clock the last displayed picture must remain writable
    /// until its exact hold is known, even if several B pictures follow it
    /// in decode order. Decoder reorder depth alone does not bound that run.
    hold_latest: bool,
    /// Where the output's pictures end, in units, for the last of them to
    /// be up until.
    ///
    /// **A picture's length is what the timeline says of the last one, and
    /// nothing else does.** Every other picture is up until the next, and a
    /// container works that out for itself; the last is up for whatever its
    /// packet says. On a recording whose coded length is no measure of it
    /// (see [`last_held_to_the_end`]) that was the average's frame: a
    /// screen recording with no sound cut to end on a slide -- held from
    /// 2.0 s to 8.0 s, `--keep 0.5-7` -- came out 1.53 s long, and the slide
    /// that was the point of keeping the last five seconds was up for a
    /// tenth of one. With sound beside it a player holds the picture, but
    /// the track says it stops. Set by the run before the last [`flush`].
    ///
    /// [`flush`]: Writer::flush
    ends: Option<i64>,
    /// The latest display position written, so the last picture is known.
    top_written: Option<i64>,
    /// The H.264 parameter sets in force in a recording, and those the
    /// output last stated. See [`H264Sets`].
    h264_sets: Option<H264Sets>,
    /// Whether an MPEG-4 Part 2 output's decoder has been told it is
    /// delayed; `None` until the first picture, `Some(None)` for any other
    /// output. See [`Mpeg4Delay`].
    mpeg4_delay: Option<Option<Mpeg4Delay>>,
}

/// What [`Writer::h264_sets`] keeps.
#[derive(Default)]
struct H264Sets {
    /// The sets last known to be in force in a recording: its `url`, the
    /// bytes from and to which nothing restated them, and the sets. See
    /// [`sets_at_key`].
    known: Option<(String, u64, u64, Vec<Vec<u8>>)>,
    /// The recordings' own sets an output that keeps a record of its own
    /// (MP4, Matroska) last stated: its header's, then what its copied
    /// pictures carried. `None` until a copy into such an output. See
    /// [`copy_segment`].
    stated: Option<Vec<Vec<u8>>>,
}

/// Writing the pictures back smaller, so that a run fits where it has to.
///
/// One of these lives for the whole of a cut rather than for a segment: what
/// the requantiser carries from picture to picture is the scale the material
/// has settled at and what the pictures so far have spent, and both of those
/// are about the recording rather than about a stretch of it. See
/// [`smartcut_mpeg2::Transrater`].
struct Shrink {
    rater: smartcut_mpeg2::Transrater,
    /// What share of its size the video is to come to.
    share: f64,
    /// The first picture that could not be rewritten, and how many followed
    /// it. Such a picture is written through as it arrived, so the answer is
    /// a cut that is a little larger than it was aiming for rather than a cut
    /// that failed -- but it is worth saying once.
    declined: Option<(String, u64)>,
}

impl Shrink {
    /// One picture's bytes, smaller.
    fn picture(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        match self.rater.picture(data, self.share) {
            Ok(out) => Some(out),
            Err(e) => {
                match &mut self.declined {
                    Some((_, n)) => *n += 1,
                    None => self.declined = Some((e.to_string(), 1)),
                }
                None
            }
        }
    }

    /// What the run came to, once it is over.
    fn say(&self) {
        let tally = self.rater.written;
        if tally.pictures == 0 {
            return;
        }
        crate::note_once(format!(
            "note: the pictures were written back at {:.1}% of their own size, which is {} of \
             {} MB, to fit where this is going",
            tally.share() * 100.0,
            tally.written_bytes / 1_000_000,
            tally.source_bytes / 1_000_000,
        ));
        // Short ranges of pictures that are mostly macroblock headers and
        // motion vectors have a floor of their own, well above the share a
        // run can ask for: asked 48.8%, a broadcast's 30 s went no smaller
        // than 60.1%, and the disc came out 15% over the size `--fit` named
        // with only the line above to say anything about it. What is
        // written stays as it is; the run says how far it fell short. Of the
        // pictures it made smaller, and only those: the figure is their bytes
        // against what was asked of them, not the cut's size against the one
        // it was to fit -- a cut that still fitted was told it was "larger
        // than it was planned to be", and one 3.5 MB over was told 5.3.
        let reached = tally.share();
        if reached > self.share + 0.02 {
            let planned = tally.source_bytes as f64 * self.share;
            crate::note_once(format!(
                "note: the pictures could not be made as small as asked: {:.1}% of their own \
                 size was asked for and {:.1}% is as small as they went, about {:.1} MB more \
                 than was planned for them (the cut as a whole may still fit)",
                self.share * 100.0,
                reached * 100.0,
                (tally.written_bytes as f64 - planned).max(0.0) / 1e6,
            ));
        }
        if let Some((why, n)) = &self.declined {
            crate::note_once(format!(
                "note: {n} picture(s) were written through as they arrived rather than made \
                 smaller, because of {why}. The cut is that much larger than it was asked to be."
            ));
        }
    }
}

/// One sound track being written, and everything that is true of it alone.
///
/// Every field here used to be a field of the writer, back when there could
/// only be one. What made them a group is that a bilingual recording has two
/// tracks whose frames land at different instants, are re-encoded at
/// different boundaries and drift by different amounts -- so a single
/// running position, a single encoder and a single patch table describe one
/// of them and corrupt the other.
struct AudioTrack {
    /// Index of the stream in the output, and the time base the muxer gave
    /// it -- which is not the one it was asked for: MPEG-TS keeps time in
    /// 90 kHz whatever it is handed.
    out_index: usize,
    out_tb: f64,
    /// The master's own track, which is what the output's stream was
    /// declared from and what its messages name it by. **Not where a given
    /// packet came from**: a reel written after the master carries its own
    /// track on its own index, and which one stands in for this is settled
    /// per reel. See [`Threads`].
    info: crate::AudioInfo,
    /// The rate the track is written at -- the recording's own unless one
    /// was asked for. What a re-encoded packet's sample count is turned into
    /// a time with, which is not the recording's rate once the two differ.
    out_rate: u32,
    /// How this track is produced, which is not always how the caller asked:
    /// a downmix is a whole-track re-encode however it was requested.
    mode: AudioMode,
    written: i64,
    /// Source `pts` of the last frame written, which is what a guard frame's
    /// condition is checked against.
    prev: Option<i64>,
    /// Output time at which what has been written ends. The container
    /// concatenates samples, so this -- not the packet's nominal timestamp --
    /// is where the next frame will actually be heard.
    end: Option<f64>,
    /// How far after `end` the range being written opened: its first frame
    /// goes down on the frame nearest where the sound is owed, up to half a
    /// frame either side of it (more on a clock coarser than the frames,
    /// or where frames differ in length), and every frame after it is that
    /// far from `end` as well. `None` until the range's first frame is
    /// written. What a hole the cut keeps is measured past. See
    /// [`Writer::push_audio`].
    head: Option<f64>,
    /// Set when this track is being re-encoded; packets then carry the
    /// encoder's own timestamps instead of the source's.
    reencoder: Option<crate::audio::Reencoder>,
    /// Frames re-encoded because a boundary falls inside them, by the source
    /// packet's `pts`.
    patches: std::collections::HashMap<i64, crate::audio::Patch>,
    /// Set while the track is still waiting for a frame it may open on. See
    /// [`opens_a_truehd_track`]; cleared as soon as one is written.
    need_sync: bool,
    /// Whether this is a track that has to be joined at a sync at all. Kept
    /// beside `need_sync` because the wait comes round again at every kept
    /// range, and by then the flag that started it has been cleared.
    joins_at_sync: bool,
    /// The instant the last frame written to this track was placed at, and
    /// how many frames were left out for not coming after it. See
    /// [`Writer::push_audio`].
    last_out: Option<i64>,
    dropped: usize,
    /// What one frame of this track is worth in time, where the recording's
    /// own packets do not say and it had to be measured. Nought where they
    /// do say, which is the ordinary case. See [`assumed_frame`].
    frame_secs: f64,
    /// Frames left out for having no length at all -- neither their own nor
    /// a measured one. See [`Writer::push_audio`].
    no_length: usize,
    /// Frames the muxer turned away as damaged. See [`Writer::push_audio`].
    refused: usize,
    /// Set by a frame past the range's end that did not carry on from the
    /// sound written: the range is not taken to end on it until the frame
    /// after it says so too. See `past_end` in [`take_audio`].
    end_doubted: bool,
    /// Where the last frame handed to the re-encoder reaches, on the
    /// recording's clock: what `end_doubted` measures a re-encoded track's
    /// frame against, `end` being the copy's. See `past_end` in
    /// [`take_audio`].
    fed_to: Option<f64>,
    /// For an AAC track copied through: whether the master's frames carry an
    /// ADTS header, and which. `Some(None)` is raw AAC, `None` is a track
    /// this does not apply to. A recording joined on can be the other kind
    /// -- an MP4's raw frames after a broadcast's ADTS ones, or the reverse
    /// -- and its frames are put into the master's framing as they are
    /// copied. Without that the MP4 muxer, running the whole track through
    /// `aac_adtstoasc`, stopped the run at the first raw frame.
    adts: Option<Option<crate::adts::AdtsFormat>>,
    /// For an ADTS track copied into a file that describes its track once
    /// (anything but a transport stream): what writes frames of another
    /// channel count again in the track's shape. See
    /// [`crate::audio::Mender`].
    mender: Option<crate::audio::Mender<Mended>>,
    /// The program config element the track's first frame is to carry,
    /// where its frames name their channels in one and the first written
    /// may not: put on frames until one that opens on it is written. See
    /// [`crate::adts::pce_of`], [`AudioTrack::opening`] and
    /// [`AudioTrack::opens_on_pce`].
    pce: Option<Vec<u8>>,
}

/// The program config element a track's first written frame is to carry
/// ([`AudioTrack::pce`]): where the frames written are ADTS that say
/// `channel_config` 0, the recording's own element off its head, or where a
/// re-encoder frames them, the one its encoder describes them by. `None`
/// for every track that names a configuration, which is every broadcast's.
pub(crate) fn opening_pce(setup: &AudioSetup, reencoder: Option<&crate::audio::Reencoder>, url: &str) -> Option<Vec<u8>> {
    let Some(crate::aac::Framing::Adts(f)) = setup.frame_as.or(setup.source_framing) else {
        return None;
    };
    if f.channel_config != 0 {
        return None;
    }
    match reencoder {
        Some(re) => {
            let params = re.parameters();
            // SAFETY: the parameters are the re-encoder's copy, read here.
            let asc = unsafe {
                let p = params.as_ptr();
                if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
                    return None;
                }
                std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize).to_vec()
            };
            crate::adts::pce_in_asc(&asc)
        }
        None => crate::aac::head_pce(url, setup.info.stream_index),
    }
}

/// Where a frame handed to the [`crate::audio::Mender`] goes, for when what
/// stands in for it comes back.
struct Mended {
    at: f64,
    dur: f64,
    cut_away: bool,
    duration: i64,
}

impl AudioTrack {
    /// The track's first frame, given the program config element it names
    /// its channels in where it has none of its own ([`Self::pce`]): the
    /// MP4 and Matroska muxers turned every frame of a cut away without one
    /// in the first, and a decoder opening a transport stream at its first
    /// frame read nothing. Every later frame, and every frame of a track
    /// that names a configuration, goes as it came.
    fn opening(&mut self, packet: ff::Packet) -> ff::Packet {
        // Kept, not taken: a first frame the muxer turns away (a damaged
        // header) is not written, and the frame after it, now the first,
        // needs the element as much -- taken here, every later frame of the
        // track was turned away for the want of it. Given up only once a
        // frame that opens on it is written; see [`Self::opened`].
        let Some(pce) = self.pce.as_ref() else { return packet };
        let Some(body) = packet.data().and_then(|d| crate::adts::with_pce(d, pce)) else {
            return packet;
        };
        let mut out = ff::Packet::copy(&body);
        out.set_flags(packet.flags());
        out.set_stream(packet.stream());
        out.set_duration(packet.duration());
        out.set_pts(packet.pts());
        out.set_dts(packet.dts());
        out.set_position(packet.position());
        out
    }

    /// Whether a frame handed to the muxer settles [`Self::pce`]: one that
    /// opens on the element, or one with no ADTS header (the re-encoder's,
    /// whose element is in what the encoder states). **Not every written
    /// frame**: one [`Self::opening`] could not put the element in (several
    /// raw blocks, which a damaged header can claim) went out as it came, and
    /// with the element given up there no frame of the cut could be decoded.
    /// As `opened` in [`crate::sound`].
    fn opens_on_pce(&self, packet: &ff::Packet) -> bool {
        self.pce.is_some()
            && packet.data().is_some_and(|w| {
                crate::adts::pce_of(w).is_some() || crate::adts::AdtsFormat::parse(w).is_none()
            })
    }

    /// A copied frame in the framing the track is written in. See
    /// [`Self::adts`].
    fn framed(&self, packet: ff::Packet) -> ff::Packet {
        let Some(want) = self.adts else { return packet };
        let data = packet.data().unwrap_or(&[]);
        let has = crate::adts::AdtsFormat::parse(data);
        let body = match (want, has) {
            (Some(f), None) => f.wrap(data),
            (None, Some(_)) => match adts_payload(data) {
                Some(raw) => raw.to_vec(),
                None => return packet,
            },
            _ => return packet,
        };
        let mut out = ff::Packet::copy(&body);
        out.set_flags(packet.flags());
        out.set_duration(packet.duration());
        out.set_pts(packet.pts());
        out.set_dts(packet.dts());
        out
    }
}

/// The raw frame inside one ADTS frame, where it holds exactly one: a
/// header of seven bytes, or nine with its checksum, and a length that
/// covers the whole packet.
fn adts_payload(data: &[u8]) -> Option<&[u8]> {
    if data.len() < 7 {
        return None;
    }
    let header = if data[1] & 0x01 == 1 { 7 } else { 9 };
    let length = ((usize::from(data[3]) & 0x03) << 11)
        | (usize::from(data[4]) << 3)
        | (usize::from(data[5]) >> 5);
    let blocks = data[6] & 0x03;
    (blocks == 0 && length == data.len() && data.len() > header).then(|| &data[header..])
}

/// One caption track being written.
struct CaptionTrack {
    out_index: usize,
    out_tb: f64,
    /// Whether the times are inside the documents rather than on the
    /// packets. Where they are counted *from* is the reel's, not this
    /// track's, and rides on the per-range context. See [`crate::ttml`].
    ttml: bool,
    written: i64,
    /// The moment given to the last statement written. A muxer refuses a
    /// packet that does not come after the one before it, and says only
    /// "Invalid argument" about it -- which stops the whole cut. Two
    /// statements sent a few microseconds apart land on the same tick of a
    /// 90 kHz clock honestly, and a damaged recording can send them out of
    /// order outright. See [`Writer::push_caption`]; the sound
    /// ([`Writer::push_audio`]) and a disc's graphics
    /// ([`Writer::push_graphics`]) each answer this in their own way.
    last_out: Option<i64>,
    /// What the outgoing reel sent inside a dissolve or a wipe, at the output
    /// times it would go out at, held until the incoming reel's first range
    /// shows when that reel's own first statement comes: what comes before
    /// it is carried, the rest is not. See [`take_caption`].
    yielded: Vec<(f64, ff::Packet)>,
}

/// The subtitles going beside the cut, gathered as it is written.
///
/// Not a track: nothing of this goes into the output file. The units are put
/// aside as they go past and written beside the cut at the end, in the pair
/// [`crate::vobsub`] describes.
///
/// A DVD's arrive as units already and are put aside untouched. A Blu-ray's
/// arrive as display sets and are drawn into units here -- see [`draw`] --
/// which is where `ink` comes from: a DVD hands over its sixteen colours with
/// the disc's index, and a Blu-ray has no sixteen anywhere to hand over.
///
/// [`draw`]: Subpictures::draw
///
/// The two ends of a kept range are mended the way a Blu-ray's graphics are
/// ([`crate::pgs`]), and more simply, because a unit carries its own
/// timing: what was on screen when the range opens is written again at its
/// first frame, and what is still on screen when it ends is taken down by a
/// unit that says so and nothing else.
struct Subpictures {
    side: crate::vobsub::Sidecar,
    /// The palette being invented, where the subtitles came with none that
    /// fits the pair. `None` for a DVD's, whose own palette is the disc's.
    ink: Option<crate::vobsub::Ink>,
    /// What each stream last put up: when, on the output's own clock, and
    /// how long after that the unit takes itself down -- `None` for a unit
    /// that never says, which stands until something replaces it -- and
    /// when it acts on the screen: where its start puts its picture up, or,
    /// for a unit that only stops, where it stops. See [`Subpictures::take`].
    standing: Vec<(i32, f64, Option<f64>, f64)>,
    /// Subtitles that could not be drawn into a unit, for the note that says
    /// so. A unit states its own length in two bytes and a picture can be
    /// bigger than that; see [`crate::vobsub::unit`].
    refused: usize,
    /// A DVD's streams the caller left out. Their packets still arrive --
    /// the read matches subpictures on what the stream is, not on which --
    /// and the pair declares any stream it is handed a unit for.
    dropped: Vec<i32>,
}

impl Subpictures {
    /// Draw one subtitle a disc put up as a display set into the unit that
    /// says the same thing, with its colours written into the palette being
    /// built. `None` where it will not go into one; see
    /// [`crate::vobsub::unit`].
    fn drew(&mut self, drawn: &crate::vobsub::Drawn) -> Option<Vec<u8>> {
        let unit = crate::vobsub::unit(drawn, self.ink.as_mut()?);
        if unit.is_none() {
            self.refused += 1;
        }
        unit
    }

    /// Take one unit, shown at `at` on the output's clock.
    fn take(&mut self, id: i32, at: f64, unit: &[u8]) {
        if self.dropped.contains(&id) {
            return;
        }
        self.side.add(id as u8, at, unit);
        let stops = crate::vobsub::stops_after(unit);
        // **What is on screen is the unit that acted last, not the one
        // handed over last.** A unit whose start runs at a delay can go up
        // after a later one: handed at 5.606 and up at 9.110, with the next
        // handed at 8.842, up at once and down 0.205 s later. Kept as the
        // stream's last, the later one had taken itself down by the range's
        // end at 10.0, nothing was taken down there, and the line up since
        // 9.110 stood into the next range until 13.605 -- where the
        // converted subtitle (`pgs`'s Composer) and the preview end it at
        // 10.0. So a unit replaces the one kept only where it acts no
        // earlier; with no delays that is every unit, in the order handed.
        let acts = at + crate::vobsub::acts_after(unit);
        if self
            .standing
            .iter()
            .any(|&(other, _, _, kept)| other == id && kept > acts)
        {
            return;
        }
        self.standing.retain(|(other, _, _, _)| *other != id);
        self.standing.push((id, at, stops, acts));
    }

    /// End every display still standing at `at`.
    ///
    /// A unit that has already taken itself down by then is left alone: the
    /// disc said when it ends, and it ended.
    fn end_range(&mut self, at: f64) {
        // Within one tick of the clock a unit counts its delay in, which is
        // eleven milliseconds: a stop written to land exactly here -- which
        // is what the set that clears a plane at a range's end writes -- can
        // come back a fraction the other side of it, and ending it again
        // would be a unit saying what the one before it just said.
        let over = |&(_, shown, stops, _): &(i32, f64, Option<f64>, f64)| {
            stops.is_some_and(|after| shown + after <= at + crate::vobsub::TICK)
        };
        let standing: Vec<i32> = self
            .standing
            .iter()
            .filter(|s| !over(s))
            .map(|&(id, _, _, _)| id)
            .collect();
        // **One whose picture would go up only after the end is taken back
        // out.** A unit handed over inside the range whose start delay runs
        // past its end shows nothing of the cut: a DVD whose units start
        // 1.0 s after they are handed over, `--keep 85.5-95 --keep 100-110.3
        // --subtitles beside`, had the line handed over at 19.219 go up at
        // 20.220 after the take-down at 19.786, and stand into the next
        // range. Taken down where it would go up instead, the take-down came
        // after the next range's first unit (`--keep 80-84.5 --keep 86-95`:
        // 5.039 after 4.471), out of the index's order, and the line before
        // it stood past the end. Withdrawn, the line before it is taken down
        // here, as the converted subtitle is (see `pgs`'s Composer), and the
        // next range carries it if its picture is up there.
        self.side.withdraw_late(at);
        for id in standing {
            self.side.add(id as u8, at, &crate::vobsub::take_down());
        }
        self.standing.clear();
    }
}

/// One subpicture stream on its way into the cut as a Blu-ray's kind of
/// subtitle.
///
/// The reader takes the picture out of a DVD's unit and the composer decides
/// what display sets say it: see [`crate::vobsub::Reader`] and
/// [`crate::pgs::write::Composer`]. What comes out goes down the same track
/// a Blu-ray's own graphics would have gone down.
struct Converted {
    /// Which of the writer's graphics tracks this is written on.
    track: usize,
    /// The substream id the disc knew it by, which is how packets are
    /// matched to it.
    id: i32,
    screen: (u16, u16),
    reader: crate::vobsub::Reader,
    /// Which also counts the pictures it put up, for the note that says
    /// how many were converted.
    composer: crate::pgs::write::Composer,
}

/// What each stream's `.sup` is called beside the cut, in the order given,
/// or `None` where it is the only one and takes the cut's own name.
///
/// A pair holds as many streams as the disc had; a `.sup` holds one. So where
/// there are several, each takes the language the disc says it is in --
/// `cut_title.eng.sup` -- and the number it sits on where the disc says
/// nothing, or says the same thing for two of them.
///
/// Each entry is the stream's language, its number (a PID, a DVD's substream
/// id) and, for a stream read off the recording, its index there.
///
/// **The number is the stream's index where two share it.** Only a transport
/// stream and a DVD number their streams; a Matroska file leaves every one at
/// 0, so a rip with two English PGS tracks (one of them forced) named both
/// `cut_title.0000.sup`, and the second written over the first while the run
/// said of each what it carried. A number nobody else has is used as it
/// always was, so every transport stream's and every disc's names are as
/// before. And whatever still comes out twice -- a crafted file -- takes its
/// place in the list after it, so no `.sup` is ever written over another.
fn sup_tags(streams: &[(Option<String>, i32, Option<usize>)]) -> Vec<Option<String>> {
    if streams.len() < 2 {
        return vec![None; streams.len()];
    }
    // The same when written: `eng` and `ENG` are one file where names fold
    // case, and `a/b` and `a:b` are both `a_b` once [`crate::vobsub::named_after`]
    // has made them a name. Two streams under one name, the second
    // overwrites the first.
    let written = |l: &str| {
        crate::vobsub::named_after("x", l).to_string_lossy().to_lowercase()
    };
    let tags: Vec<String> = streams
        .iter()
        .map(|(language, id, index)| {
            let alone = language.as_deref().is_some_and(|l| {
                let l = written(l);
                streams
                    .iter()
                    .filter(|(other, _, _)| other.as_deref().is_some_and(|o| written(o) == l))
                    .count()
                    == 1
            });
            let shared = streams.iter().filter(|(_, other, _)| other == id).count() > 1;
            match (alone, language, index) {
                (true, Some(language), _) => language.clone(),
                (_, _, Some(index)) if shared => format!("{index:04x}"),
                _ => format!("{id:04x}"),
            }
        })
        .collect();
    let mut taken: Vec<String> = Vec::new();
    tags.into_iter()
        .enumerate()
        .map(|(k, tag)| {
            let tag = if taken.contains(&written(&tag)) {
                format!("{tag}-{}", k + 1)
            } else {
                tag
            };
            taken.push(written(&tag));
            Some(tag)
        })
        .collect()
}

/// Where a graphics track goes when it does not go into the cut.
///
/// It hangs off the track rather than standing beside one because everything
/// that reaches a track is a display set -- whether the recording sent it,
/// the cut wrote it to mend a range's end, or a DVD's unit was converted into
/// it -- and all of it has to go the same way.
///
/// Two of them, and the difference is how much is converted. **Redrawn**
/// takes the picture out and writes it as the kind a DVD draws, for the pair
/// beside the cut. **Sup** writes the display sets down as they are. See
/// [`Subtitles`].
enum Aside {
    Redrawn(Redrawn),
    Sup(crate::pgs::Sup),
}

/// One graphics stream on its way *out* of the cut, as a DVD's kind of
/// subtitle.
///
/// The mirror of [`Converted`]. See [`crate::pgs::read`] and
/// [`crate::vobsub::unit`].
struct Redrawn {
    /// The substream id the pair knows it by. A DVD's own subtitles are
    /// numbered 0x20 upwards and there is no other convention to follow, so
    /// a Blu-ray's are numbered into the same run.
    id: i32,
    reader: crate::pgs::read::Reader,
    /// The set being gathered, end to end. A display set arrives a packet at
    /// a time and means nothing until its END: the decoder is given the whole
    /// of one, which is how it is given the composition, the palette and the
    /// picture together.
    building: Vec<u8>,
    /// When that set puts its subtitle up, on the output's own clock.
    at: Option<f64>,
    /// The unit last drawn and when it went up, held back until the set that
    /// ends it arrives.
    ///
    /// Held because a display set does not say how long its subtitle stands
    /// -- what takes it down is a later set -- and a unit can say, in the
    /// sequence that stops it. Waiting one set is what turns the one into the
    /// other. Left standing instead, the pair is still right on a player that
    /// follows a DVD's own rule, and is a subtitle of no duration at all to
    /// everything built on libavcodec.
    pending: Option<(f64, Vec<u8>)>,
}

/// One graphics track being written, and what it has on screen.
///
/// The plane is here rather than beside the read because it is a fact about
/// the whole cut and not about one segment of it: what a range has to put up
/// when it opens was read before the range began, and what it has to take
/// down when it ends was read inside it.
struct GraphicsTrack {
    out_index: usize,
    out_tb: f64,
    in_index: usize,
    in_tb: f64,
    /// What to call it where a person will read about it.
    pid: i32,
    /// Packets carried across as they arrived.
    written: i64,
    /// Packets written that the recording never sent here: a subtitle put up
    /// again at a range's opening, or taken down at its end. Counted apart
    /// because they are this program's own words rather than the disc's.
    mended: i64,
    plane: crate::pgs::Plane,
    /// The plane as it stood before the set being read began, for putting
    /// back when that set turns out to be shown past the range's end. See
    /// [`take_graphics`].
    before_set: Option<crate::pgs::Plane>,
    /// The decode time given to the last packet written. Two pieces of one
    /// display set are microseconds apart and the output counts in 90 kHz,
    /// so they can land on the same tick honestly -- and a muxer refuses a
    /// packet that does not come after the one before it.
    last_out: Option<i64>,
    /// Set where this track goes beside the cut instead of into it, which is
    /// the one case where `out_index` names no stream. See [`Aside`].
    aside: Option<Aside>,
}

impl Writer {
    /// A segment of the plan begins. See [`Mpeg4Delay::next_segment`].
    fn next_segment(&mut self) {
        if let Some(Some(delay)) = self.mpeg4_delay.as_mut() {
            delay.next_segment();
        }
    }

    /// Queue a picture. Writing is delayed by the reorder depth so that its
    /// DTS can be taken from the display order rather than the decode order.
    ///
    /// DTS has to be the display timeline shifted back, not a running sum of
    /// each picture's own length: under pulldown the lengths differ, and a
    /// decode-order sum overtakes the presentation time it is supposed to
    /// precede. The muxer rejects that outright -- `pts < dts`.
    fn push(&mut self, kind: SegmentKind, mut e: Emitted) -> Result<()> {
        if let Some(config) = self.av1_mp4.as_mut() {
            config.packet(&mut e.packet, kind)?;
        }
        let octx = &self.octx;
        let delay = self.mpeg4_delay.get_or_insert_with(|| {
            let params = octx.stream(0)?.parameters();
            (params.id() == ff::codec::Id::MPEG4)
                .then(|| Mpeg4Delay::record(&mpeg4_config(&params).unwrap_or_default()))
        });
        if let Some(data) = delay.as_mut().and_then(|d| d.pass(e.packet.data().unwrap_or(&[]))) {
            let mut out = ff::Packet::copy(&data);
            out.set_flags(e.packet.flags());
            out.set_stream(e.packet.stream());
            out.set_pts(e.packet.pts());
            out.set_dts(e.packet.dts());
            out.set_duration(e.packet.duration());
            out.set_position(e.packet.position());
            e.packet = out;
        }
        // A copy after a re-encoded picture opens on a splice as well: its
        // first picture follows the encoder's, not the recording's own. See
        // [`copy_segment`] for what an HEVC copy does with that.
        self.opening = kind == SegmentKind::Reencode;
        if let Some(held) = self.held.as_mut() {
            if !held.sealed {
                held.pictures += 1;
            } else {
                let held = self.held.take().expect("held");
                self.release(held, Some(&e))?;
            }
        }
        self.queue(e)
    }

    /// Hold back everything written from here until [`Writer::seal`] and
    /// the first picture after it. See [`poc_seam`].
    fn hold(&mut self, head: NalFraming, copy: NalFraming) -> Result<()> {
        if let Some(held) = self.held.take() {
            self.release(held, None)?;
        }
        self.held = Some(Held {
            written: Vec::new(),
            pictures: 0,
            bytes: 0,
            sealed: false,
            skipped: self.skipped,
            head,
            copy,
        });
        Ok(())
    }

    /// The segment being held has written all it will.
    fn seal(&mut self) {
        if let Some(held) = self.held.as_mut() {
            held.sealed = true;
        }
    }

    /// Hand a packet to the muxer, or put it by while a head is held.
    /// `sound` names the track whose frame this is where the muxer may turn
    /// it away without that stopping the cut; see [`Writer::push_audio`].
    ///
    /// The inner answer is the muxer's about this packet; the outer one is
    /// about what was held before it, let go here because there was too
    /// much of it.
    fn write(
        &mut self,
        packet: ff::Packet,
        sound: Option<usize>,
    ) -> Result<std::result::Result<(), ff::Error>> {
        if let Some(held) = self.held.as_mut() {
            if held.bytes + packet.size() <= HELD_AT_MOST {
                held.bytes += packet.size();
                held.written.push((packet, sound));
                return Ok(Ok(()));
            }
            let held = self.held.take().expect("held");
            self.release(held, None)?;
        }
        Ok(packet.write_interleaved(&mut self.octx))
    }

    /// Let a held head go, renumbered to carry on into `next` where it has
    /// to be and can be, and exactly as it was encoded otherwise.
    ///
    /// **Everything is held, not only the head.** The muxer interleaves by
    /// what it has been handed so far, and a head held back while the sound
    /// beside it went on being written came out in a different order --
    /// seventeen seconds of a recorder's disc, where the muxer gives up
    /// waiting after ten. Held together and let go in the order they were
    /// written, the file is the one that would have been written anyway,
    /// byte for byte, wherever nothing had to be renumbered.
    fn release(&mut self, mut held: Held, next: Option<&Emitted>) -> Result<()> {
        // A picture left out in the meantime (see `emit_one`) leaves the
        // last `pictures` of the stream not the head's; it goes as it is.
        let counted = self.skipped == held.skipped;
        if let Some(next) = next.filter(|_| counted).and_then(|n| n.packet.data()) {
            // The head is the last pictures to have come in: the ones the
            // muxer would already have had, then the ones still waiting to
            // be given their decode times.
            let mut head: Vec<&mut ff::Packet> = held
                .written
                .iter_mut()
                .filter(|(p, _)| p.stream() == 0)
                .map(|(p, _)| p)
                .chain(self.pending.iter_mut().map(|e| &mut e.packet))
                .collect();
            let from = head.len().saturating_sub(held.pictures);
            let head = &mut head[from..];
            let data: Vec<&[u8]> = head.iter().map(|p| p.data().unwrap_or(&[])).collect();
            if let Some(data) = poc_seam::carry_on(&data, held.head, next, held.copy) {
                for (packet, data) in head.iter_mut().zip(data) {
                    let mut out = ff::Packet::copy(&data);
                    out.set_flags(packet.flags());
                    out.set_stream(packet.stream());
                    out.set_pts(packet.pts());
                    out.set_dts(packet.dts());
                    out.set_duration(packet.duration());
                    out.set_position(packet.position());
                    **packet = out;
                }
            }
        }
        for (packet, sound) in held.written {
            match packet.write_interleaved(&mut self.octx) {
                // As where the frame was first written; see `push_audio`.
                Err(ff::Error::PatchWelcome | ff::Error::InvalidData) if sound.is_some() => {
                    // Counted as written when it was put by; it was not.
                    if let Some(t) = sound.and_then(|k| self.audio.get_mut(k)) {
                        t.refused += 1;
                        t.written = t.written.saturating_sub(1);
                    }
                }
                r => r.context("writing what was held back at a seam")?,
            }
        }
        Ok(())
    }

    fn queue(&mut self, e: Emitted) -> Result<()> {
        // **A picture of no bytes is the one before it again** (Theora's
        // repeat; see [`Writer::emit_one`]), and no muxer takes it. Left out
        // after the picture before it was written, that picture stopped
        // where the repeat began: a sound-less `.ogv` of a nearly still
        // scene re-encoded at a range's end, `--keep 5-11.5 -o x.mkv`, came
        // out 4.04 s long, the last 2.46 s gone. So it is taken into the picture
        // before it while that one still waits, which is then up until the
        // repeat would have ended -- and the next picture, or the end, says
        // the rest. Only where pictures are written in the order they show,
        // and not into Ogg: there a picture's length is no length at all but
        // the granule it is filed under (its start and length added), and a
        // picture made longer was filed as shown where its hold ends.
        if e.packet.size() == 0 && self.depth <= 0 && self.takes_repeats_in() {
            if let Some(back) =
                self.pending.back_mut().filter(|b| b.packet.size() > 0 && b.display < e.display)
            {
                back.fields = back.fields.max(e.display + e.fields - back.display);
                self.repeats += 1;
                return Ok(());
            }
        }
        self.seen.push(std::cmp::Reverse(e.display));
        self.pending.push_back(e);
        // **The queue is measured in halves of a frame, not in pictures.**
        // The reorder depth is the source's own and counts frames, and for
        // as long as a picture is a whole frame the two are the same number.
        // A recording coded as field pairs hands over two pictures per frame,
        // and a queue of one picture then settles a P frame's decode time
        // before the B frames that display ahead of it have arrived -- which
        // leaves every one of those with nowhere to go. That was half the
        // pictures of a recorder's own disc, and the cut it wrote was blocky
        // mush from the first copied picture on.
        //
        // Counted in halves rather than scaled by what the recording is,
        // because a recording is not all one thing: a broadcast in the
        // sample here is frame-coded but for seven field pairs in half a
        // minute, and only those seven want the extra room. A picture shown
        // for *three* fields is still one frame and still counts two, so
        // pulldown does not move the boundary either.
        //
        // And one picture more where the pictures are Theora, whose encoder
        // writes the repeats taken in above: the last one waits for the one
        // after it, which may be a repeat it has to take in.
        let theora = self.takes_repeats_in()
            && self.octx.stream(0).is_some_and(|s| s.parameters().id() == ff::codec::Id::THEORA);
        let keep = (self.depth * 2).max(0) + if self.keep_last || theora { 2 } else { 0 };
        while self.held_halves() > keep {
            // A copied P picture can be followed by three B pictures while
            // has_b_frames says two. Writing it now loses the chance to set
            // its final hold: a 40/40/80 ms cut ended 27 ms early. Let it go
            // when a later displayed picture arrives, or lengthen it in
            // flush. Apply only to the clocks this change refines. A bounded
            // hold is best effort: over the limit, emit the picture as before
            // rather than refuse the cut for a longer final hold.
            if self.hold_latest && self.pending.front().is_some_and(|front|
                self.pending.iter().all(|p| p.display <= front.display))
                && self.pending.iter().map(|p| p.packet.size()).sum::<usize>() <= HELD_AT_MOST
            {
                break;
            }
            self.emit_one()?;
        }
        Ok(())
    }

    /// Whether a picture of no bytes is taken into the one before it rather
    /// than left out. See [`Writer::queue`].
    fn takes_repeats_in(&self) -> bool {
        !matches!(self.octx.format().name(), "ogg" | "ogv" | "oga")
    }

    /// Halves of a frame the queue is holding. See [`Writer::push`].
    fn held_halves(&self) -> i64 {
        self.pending
            .iter()
            .map(|e| if e.fields < 2 * self.sub { 1 } else { 2 })
            .sum()
    }

    /// The fewest units between two decode times for the output to keep
    /// them apart. One wherever a unit is no finer than the output's own
    /// tick, which is every grid but a variable recording's own clock (see
    /// [`Grid::on_clock`]) written into the 90 kHz of MPEG-TS or -PS: those
    /// muxers refuse a decode time that does not move on.
    fn dts_gap(&self) -> i64 {
        if !matches!(self.octx.format().name(), "mpegts" | "mpeg" | "vob" | "dvd" | "svcd" | "vcd") {
            return 1;
        }
        let (our, out) = (self.our_tb, self.out_tb);
        if our.numerator() <= 0 || out.denominator() <= 0 || self.field_ticks <= 0 {
            return 1;
        }
        // One output tick, in units.
        let tick = f64::from(out.numerator()) * f64::from(our.denominator())
            / (f64::from(out.denominator()) * f64::from(our.numerator()));
        ((tick / self.field_ticks as f64).ceil() as i64).max(1)
    }

    /// Whether the decode times are those of the MPEG model itself: MPEG-1
    /// or MPEG-2 pictures into a program stream. See [`Writer::emit_one`].
    fn mpeg_model(&self) -> bool {
        matches!(self.octx.format().name(), "mpeg" | "vob" | "dvd" | "svcd" | "vcd")
            && self.octx.stream(0).is_some_and(|s| {
                matches!(s.parameters().id(), ff::codec::Id::MPEG1VIDEO | ff::codec::Id::MPEG2VIDEO)
            })
    }

    fn emit_one(&mut self) -> Result<()> {
        let Some(mut e) = self.pending.pop_front() else {
            return Ok(());
        };
        let Some(std::cmp::Reverse(next_in_display)) = self.seen.pop() else {
            return Ok(());
        };
        // Three fields of lead-in per level of reordering, and then the
        // picture's own display position as a ceiling.
        //
        // The lead-in alone does not settle it. Three fields is generous
        // while the pictures sit two fields apart and is nothing else: a
        // recording with holes in it puts them further apart -- the pictures
        // inside a damaged stretch never decode, so their display positions
        // are simply missing -- and so does a stream that shows some pictures
        // for three fields. There the derived time overtakes the picture it
        // belongs to, the muxer refuses `pts < dts` outright, and the whole
        // cut stopped over it. A picture is never decoded after it is shown,
        // so that is the ceiling.
        //
        // **Three fields per level is a guess at how far apart the pictures
        // are, and a variable-rate recording that holds some of them breaks
        // it.** What the depth really bounds is a count of pictures: none is
        // shown more than `depth` places before where it is decoded. Count it
        // in ticks and a B pyramid reaching across a picture held for two
        // slots wants more lead-in than three fields a level gives; the decode
        // time settled here then runs past a B picture still waiting in the
        // queue, every one after it is pushed up a tick at a time, and that B
        // has nowhere to go -- a phone recording re-encoded with B pictures
        // lost one at a hold, and the cut said it was damaged.
        //
        // So where the waiting pictures say this one's decode time would
        // leave one of them no room, it goes back to where the picture
        // `depth` places back in display order was shown. That is always
        // early enough -- this picture and every one still to come are shown
        // at or after it, each a tick or more later than the one before --
        // and it is taken only there, so a recording the lead-in already
        // suited is written exactly as it was.
        let past = match self.first_shown {
            _ if self.depth <= 0 => next_in_display,
            _ if self.shown.len() as i64 >= self.depth => self.shown[0],
            // Before `depth` pictures have gone, as many ticks before the
            // first as are missing: still climbing, still early.
            Some(first) => first - (self.depth - self.shown.len() as i64),
            None => next_in_display - self.depth,
        };
        if self.first_shown.is_none() {
            self.first_shown = Some(next_in_display);
        }
        self.shown.push_back(next_in_display);
        while self.shown.len() as i64 > self.depth.max(0) {
            self.shown.pop_front();
        }
        // **A program stream of MPEG-1/MPEG-2 is given the MPEG model's own
        // decode times**: a B picture is decoded as it is shown, and an I or
        // P picture as the one `depth` places before it in display order is
        // shown -- `past`, which is what the model's buffer does and which
        // holds under pulldown as well. That is also what a PS demuxer
        // assumes of a picture whose PES header carries no time, and
        // libavformat's PS muxer stamps only the first picture to start in a
        // PES and packs small pictures several to one. Three fields put
        // every B picture's decode time half a frame before its display, and
        // the unstamped ones were read back half a frame early, twice at the
        // same instant or going backwards -- 39 of 291 pictures of a VCD-shape
        // `.mpg`, and a DVD title's slice cut to `.vob` read pictures twice.
        // A transport stream stamps every PES, and everything else keeps the
        // three fields.
        let lead = if self.mpeg_model() {
            past
        } else {
            next_in_display - self.depth * 3 * self.sub
        };
        // And never behind the picture before it. The value above is the
        // smallest display position still waiting, which climbs while the
        // pictures arrive in one of the orders a coder produces and does not
        // where a damaged stretch hands them over out of any order at all.
        let last_dts = self.last_dts;
        // One unit apart is apart on the timeline, and not always in the
        // file: a recording on a 10 MHz or 90 kHz clock is counted in units
        // finer than the 90 kHz a transport stream keeps (see
        // [`Grid::on_clock`]), and two decode times a unit apart came out as
        // one there -- the muxer refused the cut with "Invalid argument".
        let gap = self.dts_gap();
        let settle = |c: i64| {
            let dts = c.min(e.display);
            last_dts.map_or(dts, |prev| dts.max(prev + gap))
        };
        let mut dts = settle(lead);
        let crowds = |dts: i64| {
            self.pending
                .iter()
                .zip(1..)
                .any(|(p, k): (&Emitted, i64)| dts + k * gap > p.display)
        };
        if crowds(dts) {
            dts = settle(lead.min(past));
        }
        // Where the two cannot both be met the picture has nowhere to go: its
        // display position is behind one already written, which is what a
        // damaged stretch does to the order pictures arrive in. Left out
        // rather than allowed to stop the cut -- the muxer would refuse it,
        // and the stretch it belongs to is the damage.
        if dts > e.display {
            self.skipped += 1;
            return Ok(());
        }
        self.last_dts = Some(dts);
        self.top_written = Some(self.top_written.map_or(e.display, |t| t.max(e.display)));
        e.packet.set_stream(0);
        e.packet.set_pts(Some(e.display * self.field_ticks));
        e.packet.set_dts(Some(dts * self.field_ticks));
        // Matroska takes the file's length from the latest any block is up
        // until, the ones before the last included. On a variable recording
        // a picture's coded length is a frame of the average, and the picture
        // before the last one -- 33 ms before the end of a range of
        // pictures in bursts averaging 1.19 a second -- said 0.84 s: the
        // file ran 0.78 s past the range on a frozen picture, whatever the
        // last block was held to (see [`Writer::ends`]). Where a picture
        // shown after it is still waiting, its length is no more than the
        // gap; where one was written already -- the P picture a B picture is
        // decoded after -- no more than up to that one. The last B of a
        // range ending in motion, 33 ms before a P picture held to the end,
        // otherwise said the average's 0.2 s and the file ran 133 ms past
        // the range. Only where the last picture is held to the end at all:
        // everywhere else the coded length is the gap.
        //
        // An MP4 is the same: its edit list ends where the latest picture
        // is up until, and a range of that recording re-encoded whole,
        // `--keep 1-3.9`, ran on the same 133 ms.
        //
        // The last picture written of all, once [`Writer::flush`] knows where
        // the pictures end, is up until there: in decode order it is the B
        // picture that [`Writer::flush`] stretches for an MP4's decode
        // times, and capped here it would lose that again; left at its coded
        // length, the average's frame, it passed the end.
        let mut fields = e.fields;
        //
        // Every muxer of the MP4 family, as `cut_into` names them for its
        // edit list: a `.3gp` or `.f4v` is the same box structure, and a
        // variable recording cut into one ran past the range as an MP4 did.
        if self.keep_last
            && matches!(
                self.octx.format().name(),
                "matroska" | "webm" | "mp4" | "mov" | "ipod" | "3gp" | "3g2" | "psp" | "ismv" | "f4v"
            )
        {
            match self.ends {
                Some(end) if self.pending.is_empty() && end > e.display => fields = end - e.display,
                _ => {
                    let waiting =
                        self.pending.iter().map(|p| p.display).filter(|&d| d > e.display).min();
                    // Includes this picture by now, hence the strict test.
                    let written = self.top_written.filter(|&t| t > e.display);
                    if let Some(next) = waiting.into_iter().chain(written).min() {
                        fields = fields.min(next - e.display);
                    }
                }
            }
        }
        e.packet.set_duration(fields * self.field_ticks);
        e.packet.set_position(-1);
        e.packet.rescale_ts(self.our_tb, self.out_tb);
        // The muxer refuses a picture whose timestamps it cannot place and
        // says only "Invalid argument" about it, the same way it does for
        // sound. Which picture, and what was wrong with it, is the whole of
        // what makes that answerable -- and on a recording with holes in it
        // the answer is usually the holes.
        let (pts, dts) = (e.packet.pts().unwrap_or(0), e.packet.dts().unwrap_or(0));
        let (written, display) = (self.written, e.display);
        // **A picture of no bytes is the one before it again.** Theora codes
        // a picture that does not change as an empty packet, and libtheora
        // writes one wherever a re-encoded picture repeats the one before:
        // a still or a held picture re-encoded at a range's head or tail
        // (`--keep 3-7` of an .ogv of a slide, of a variable .ogv whose range
        // opens in a hold), and writing the empty packet failed with "Invalid
        // data found" -- no cut at all. (The binding refuses it; handed to
        // libav directly, its muxers drop it without a word.) Not written,
        // the picture before stays up until the next one, which is what the
        // empty packet says. No other encoder here writes one. Most never get
        // here: [`Writer::queue`] takes them into the picture before, except
        // into Ogg.
        //
        // **Into Ogg the empty packet is a picture that codes nothing,** and
        // so is every frame between two pictures. See [`OggTheora`].
        if self.ogg_theora.is_some() {
            if e.packet.size() == 0 && self.written > 0 {
                let still = self.ogg_still(&e.packet, e.packet.pts().unwrap_or(0), e.packet.duration());
                e.packet = still;
            }
            if e.packet.size() > 0 {
                self.ogg_fill(&mut e.packet)?;
            }
        }
        if e.packet.size() == 0 && self.written > 0 {
            self.written += 1;
            return Ok(());
        }
        self.write(e.packet, None)?.with_context(|| {
            format!(
                "writing picture {} of the output (display {display}, pts {pts}, dts {dts})",
                written + 1,
            )
        })?;
        self.written += 1;
        if e.fields < 2 * self.sub {
            self.halves += 1;
        }
        if let Some(report) = &self.progress {
            if self.expected > 0 && self.written % 16 == 0 {
                let done = self.written as f64 - self.halves as f64 / 2.0;
                report((done / self.expected as f64).min(1.0));
            }
        }
        Ok(())
    }

    /// Frames the [`crate::audio::Mender`] gives back, each where the frame
    /// it stands in for was to go.
    fn push_mended(&mut self, track: usize, ready: Vec<(Vec<u8>, Mended)>) -> Result<()> {
        for (bytes, m) in ready {
            let mut packet = ff::Packet::copy(&bytes);
            packet.set_flags(ff::packet::Flags::KEY);
            packet.set_duration(m.duration);
            self.push_audio(track, packet, m.at, m.dur, m.cut_away)?;
        }
        Ok(())
    }

    fn push_audio_encoded(&mut self, track: usize, mut packet: ff::Packet, pts: i64) -> Result<()> {
        let Some(t) = self.audio.get(track) else {
            return Ok(());
        };
        let (index, tb, rate) = (t.out_index, t.out_tb, t.out_rate);
        packet.set_stream(index);
        // `pts` counts samples, because that is the encoder's own clock. The
        // container keeps time in whatever it likes -- MP4 happens to use the
        // sample rate, which hid this for a long time, while MPEG-TS insists
        // on 90 kHz and turned a 799-second track into a 426-second one.
        let at = ((pts as f64 / rate.max(1) as f64) / tb).round() as i64;
        packet.set_pts(Some(at));
        packet.set_dts(Some(at));
        // And the length, which the encoder counts in samples as well. Left
        // as it came, Matroska's milliseconds took the last frame of a
        // re-encoded track for a thousand of them, and the track outran the
        // pictures by a second.
        if packet.duration() > 0 {
            packet.set_duration(((packet.duration() as f64 / rate.max(1) as f64) / tb).round() as i64);
        }
        packet.set_position(-1);
        let packet = self.audio[track].opening(packet);
        let opens = self.audio[track].opens_on_pce(&packet);
        self.write(packet, None)??;
        self.audio[track].written += 1;
        if opens {
            self.audio[track].pce = None;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        if let Some(held) = self.held.take() {
            self.release(held, None)?;
        }
        // The last picture shown, where it is still waiting: up until the
        // pictures end. See [`Writer::ends`].
        // Read and left for [`Writer::emit_one`] until the last picture is out.
        if let Some(ends) = self.ends {
            let top = self.top_written;
            let unwritten = |e: &Emitted| top.is_none_or(|t| e.display > t) && ends > e.display;
            let last = (0..self.pending.len()).max_by_key(|&k| self.pending[k].display);
            if let Some(k) = last.filter(|&k| unwritten(&self.pending[k])) {
                let e = &mut self.pending[k];
                e.fields = ends - e.display;
                // And the last in decode order as far, where that is another
                // picture -- a B picture shown just before it. An MP4 takes
                // its track's length off the decode times and the last
                // sample's duration, not off the pictures shown, and was
                // still a frame long after a re-encoded tail ending in a
                // still. Matroska takes the latest a block is up until,
                // which this does not pass.
                if let Some(b) = self.pending.back_mut() {
                    if ends > b.display {
                        b.fields = b.fields.max(ends - b.display);
                    }
                }
            }
        }
        while !self.pending.is_empty() {
            self.emit_one()?;
        }
        self.ends = None;
        self.ogg_close()
    }

    /// A picture that codes nothing, in the place of `like`: Theora's
    /// repeat of the picture before. See [`OggTheora`].
    fn ogg_still(&self, like: &ff::Packet, pts: i64, duration: i64) -> ff::Packet {
        let bytes = self.ogg_theora.as_ref().map_or_else(Vec::new, |o| theora_still(o.superblocks, &o.qis));
        let mut packet = ff::Packet::copy(&bytes);
        packet.set_stream(like.stream());
        packet.set_pts(Some(pts));
        packet.set_dts(Some(pts));
        packet.set_duration(duration);
        packet.set_position(-1);
        packet
    }

    /// Stills over the frames between the last picture and `packet`, which
    /// is then made one frame long. See [`OggTheora`].
    fn ogg_fill(&mut self, packet: &mut ff::Packet) -> Result<()> {
        let Some(ogg) = self.ogg_theora.as_ref() else { return Ok(()) };
        let (Some(tick), Some(pts)) = (ogg.tick, packet.pts()) else { return Ok(()) };
        if let Some(at) = ogg.next {
            self.ogg_stills(packet.stream(), at, pts)?;
        }
        let until = pts + packet.duration().max(tick);
        packet.set_duration(tick);
        let ogg = self.ogg_theora.as_mut().expect("ogg");
        ogg.filed(pts, tick, packet.is_key());
        ogg.next = Some(pts + tick);
        ogg.until = Some(until);
        ogg.like = Some(packet.stream());
        if let Some(qis) = packet.data().and_then(theora_qis) {
            ogg.qis = qis;
        }
        Ok(())
    }

    /// Stills up until the last picture's end. See [`OggTheora`].
    fn ogg_close(&mut self) -> Result<()> {
        let Some(ogg) = self.ogg_theora.as_ref() else { return Ok(()) };
        let (Some(at), Some(until), Some(stream)) = (ogg.next, ogg.until, ogg.like) else {
            return Ok(());
        };
        let at = self.ogg_stills(stream, at, until)?;
        let ogg = self.ogg_theora.as_mut().expect("ogg");
        ogg.next = Some(at);
        Ok(())
    }

    /// Stills from `at` up until `to`, one a frame; the answer is where
    /// they ended. See [`OggTheora`].
    ///
    /// **Not one a frame past where Ogg would file a still as a key.** The
    /// muxer counts the frames since the last key in the low bits of a
    /// granule, and where they no longer fit it starts the count again as
    /// though the packet were a key. A player that seeks by granule then
    /// takes that still for the key to decode from, and has nothing to show
    /// until a real one: a range kept past its last picture -- the sound
    /// running on, the picture held 8 s -- showed no picture at all after a
    /// seek into the last 6 s in GStreamer. So where the next still would be
    /// filed so, one still is up for the rest of the stretch instead: filed
    /// where the stretch ends, as a picture held there always was.
    fn ogg_stills(&mut self, stream: usize, mut at: i64, to: i64) -> Result<i64> {
        let Some(tick) = self.ogg_theora.as_ref().and_then(|o| o.tick) else { return Ok(at) };
        let mut like = ff::Packet::empty();
        like.set_stream(stream);
        while at < to {
            let ogg = self.ogg_theora.as_ref().expect("ogg");
            let length = if ogg.files_as_key(at, tick) { to - at } else { tick.min(to - at) };
            let still = self.ogg_still(&like, at, length);
            self.write(still, None)?
                .with_context(|| format!("writing a repeated picture of the output (pts {at})"))?;
            self.ogg_theora.as_mut().expect("ogg").filed(at, length, false);
            at += length;
        }
        Ok(at)
    }

    /// A sound frame's length as the frame itself has it, where the
    /// container rounds it (`said`). One reading per recording and stream,
    /// built the first time it is asked from the stream's own parameters --
    /// a reel joined on is another recording, and a Vorbis track's block
    /// sizes are its own -- and fed that stream's frames in the order they
    /// are read. See `dur` in [`take_audio`] and [`crate::sound::Lengths`].
    fn frame_length(&mut self, url: &str, stream: usize, packet: &ff::Packet, tb: f64, said: f64) -> f64 {
        self.lengths_of(url, stream).of(packet, tb, said)
    }

    /// A sound frame's length as the frame itself has it, for a packet the
    /// container hands over with none: nought where the frame does not say
    /// either. Fed from the same reading as [`Self::frame_length`].
    fn own_length(&mut self, url: &str, stream: usize, packet: &ff::Packet) -> f64 {
        self.lengths_of(url, stream).own(packet).unwrap_or(0.0)
    }

    /// **One open for every sound track of a recording**, not one each: a
    /// two-hour `.mp4` with three tracks read its index three times over
    /// (28 MB more per cut than one open, 9.4 MB each), where one open has
    /// every track's parameters. Each track's reading is still its own.
    ///
    /// Taken from the segment's own open where there is one (see
    /// [`Self::lengths_from`]): the open here is only for a reading asked
    /// before any. The parameters are copied, so the open is not held for
    /// the rest of the cut.
    fn lengths_of(&mut self, url: &str, stream: usize) -> &mut crate::sound::Lengths {
        let key = (url.to_string(), stream);
        if !self.lengths.contains_key(&key) {
            if let Ok(probe) = crate::input::demux(url) {
                for s in probe.streams() {
                    if s.index() == stream || s.parameters().medium() == ff::media::Type::Audio {
                        let at = (url.to_string(), s.index());
                        self.lengths.entry(at).or_insert_with(|| crate::sound::Lengths::new(Some(s.parameters().clone())));
                    }
                }
            }
        }
        self.lengths.entry(key).or_insert_with(|| crate::sound::Lengths::new(None))
    }

    /// **The readings of [`Self::lengths_of`] from the open a segment has
    /// just made**, before it reads or seeks: the same open
    /// ([`crate::input::demux`]) of the same recording, so the same
    /// parameters, without one more open of its own: on a disc title read
    /// through its image that open was 6 to 22 MB a cut, made for the first
    /// sound frame that runs past a range's end.
    fn lengths_from(&mut self, url: &str, ictx: &ff::format::context::Input) {
        for s in ictx.streams() {
            let par = s.parameters();
            if par.medium() != ff::media::Type::Audio || self.lengths.contains_key(&(url.to_string(), s.index())) {
                continue;
            }
            self.lengths.insert((url.to_string(), s.index()), crate::sound::Lengths::new(Some(par.clone())));
        }
    }

    fn push_audio(
        &mut self,
        track: usize,
        mut packet: ff::Packet,
        out_start: f64,
        out_dur: f64,
        cut_away: bool,
    ) -> Result<()> {
        let Some(t) = self.audio.get(track) else {
            return Ok(());
        };
        let (index, tb) = (t.out_index, t.out_tb);
        // A frame with no length is a frame there is nowhere to put: the
        // output lays its sound end to end, and a length of nought would
        // leave the next frame where this one is. Every track whose packets
        // carry their own durations is past this in the ordinary way, and
        // the ones that do not have a length measured for them before the
        // cut starts -- see [`assumed_frame`]. What reaches here is a track
        // that has neither, and it is counted rather than passed over: a
        // cut that wrote no sound at all used to say nothing about it.
        if out_dur <= 0.0 {
            self.audio[track].no_length += 1;
            return Ok(());
        }
        packet.set_stream(index);
        // Where this frame goes. The instant the recording gives it, except
        // on a track whose frames had to have their length measured: there
        // the timestamps are the container's own and are kept at the
        // container's resolution, which is coarser than the frames are.
        // Matroska counts in milliseconds and a TrueHD frame is 1/1200 of a
        // second, so one frame in six carries the timestamp of the frame
        // before it and would be written where that one already is. Such a
        // track is laid from where it has reached instead -- end to end,
        // which is how its sound is played back anyway -- and the
        // recording's own instant is still what carries it forward at the
        // start of a kept range, where it is the later of the two.
        let out_start = match self.audio[track].end {
            Some(end) if self.audio[track].frame_secs > 0.0 => out_start.max(end),
            _ => out_start,
        };
        let mut pts = (out_start.max(0.0) / tb).round() as i64;
        // A frame that does not come after the last one written is a frame
        // the muxer refuses, and refusing it stopped the whole cut. It
        // happens where a recording is damaged: the timestamps inside a burst
        // of noise jump about, and two frames arrive claiming the same
        // instant or an earlier one. The frame is left out instead. The sound
        // in that stretch is lost either way -- it is the damage -- and how
        // much was left out is said when the cut finishes.
        //
        // Two frames at the *same* instant are a different matter, and only
        // a muxer that insists on strictly rising timestamps minds them.
        // They are what a container keeping time more coarsely than its
        // frames are long hands over: Matroska counts in milliseconds, a
        // TrueHD frame is 1/1200 of a second, and a sixth of them round onto
        // the instant before. Written back into a Matroska file they go where
        // they came from and nothing is lost; left out, a sixth of the sound
        // would be.
        //
        // **An MP4 minds them as much as a transport stream does.** Every
        // muxer libavformat does not mark as non-strict refuses a frame at
        // the instant of the one before, with "Invalid argument" -- except
        // after a frame at nought, which it lets pass, and which is left to
        // pass here too. It is met in MPEG program streams (.mpg/.vob). Read
        // straight through, an AC-3 frame whose start straddles two packs
        // can come with the next pack's stamp, so two frames share it (ten
        // in 90 s of an `ffmpeg -f vob` file; none on a pressed DVD) --
        // which the read now puts back where it belongs before it gets here
        // ([`crate::input::LateFrames`]), so this is only for one it could
        // not tell, such as the first frame read after a seek. And
        // sought into the middle of an MP2 frame, the MPEG audio parser can
        // lock onto a false sync inside the frames and hand over pieces of
        // them with made-up stamps until the next stamped pack steps back
        // onto one of them; a steady tone (a line-up tone) keeps it locked.
        // Cut to .mp4, either stopped the whole cut with "Invalid argument";
        // the frame is left out instead, as in a transport stream.
        let strict = self.into_ts || {
            use ff::format::Flags;
            !self.octx.format().flags().intersects(Flags::TS_NONSTRICT | Flags::NO_TIMESTAMPS)
        };
        // **On a clock whose tick is a frame long, a frame half a tick off
        // the tick rounds either way.** An .avi keeps MP3, MP2 and AC-3 in
        // ticks of one frame (3/125 s for MP3 at 48 kHz), and a range whose
        // offset puts every frame half a tick off one rounded some frames up
        // and the next down onto the same tick, by nothing but float error:
        // left out as damage, 400 frames of a 300 s range, the sound ending
        // 9.6 s early. Such a frame starts at least half a frame after the
        // last one written was laid, so it goes on the next tick. A frame
        // stamped where the last one was -- damage -- is not, and is still
        // left out; a finer clock never gets here.
        if strict && tb * 2.0 >= out_dur {
            let laid = self.laid.get(&track).copied();
            if let (Some(last), Some(laid)) = (self.audio[track].last_out, laid) {
                if pts == last && out_start - laid >= out_dur / 2.0 {
                    pts = last + 1;
                }
            }
        }
        let clashes = self.audio[track].last_out.is_some_and(|last| {
            pts < last || (strict && pts == last && (self.into_ts || last != 0))
        });
        // Not counted where the frame is one of the sound the cut took
        // away, claimed only because the track looked behind: see
        // `cut_away` in [`take_audio`]. Left out, it is what the cut asked
        // for, and nothing was lost.
        if clashes {
            if !cut_away {
                self.audio[track].dropped += 1;
            }
            // **At the same instant as the last frame written, the instant is
            // spent all the same.** Where two frames of a program stream share
            // a stamp, the first is the frame before stamped a frame late:
            // laid in the second's place, it left a hole of a frame where it
            // belonged, and `end`, which sums the lengths of the frames
            // written, fell a frame behind where the sound reaches. The next
            // range took that for sound still owed and opened a frame early
            // -- a frame of the sound the cut took away, laid a millisecond
            // after the last one written, over it. A Matroska file, which
            // writes both frames, did not. So `end` is brought up to where
            // the last frame written runs to, where it has fallen more than
            // half a frame behind it; nearer, it is the rounding of the stamp.
            if let Some(last) = self.audio[track].last_out.filter(|&l| l == pts) {
                let reach = last as f64 * tb + out_dur;
                let t = &mut self.audio[track];
                if t.end.is_some_and(|end| reach - end > out_dur / 2.0) {
                    t.end = Some(reach);
                    // Measured from where the sound reaches now.
                    if t.head.is_some() {
                        t.head = Some(0.0);
                    }
                }
            }
            return Ok(());
        }
        packet.set_pts(Some(pts));
        packet.set_dts(Some(pts));
        packet.set_duration((out_dur / tb).round() as i64);
        packet.set_position(-1);
        // The muxer refuses a timestamp that does not follow the last one it
        // was given, and says only "Invalid argument" about it. Which track
        // and which instant is the whole of what makes that answerable.
        let named = {
            let t = &self.audio[track].info;
            crate::track_name(self.on_a_ts, t.pid, t.stream_index)
        };
        let tolerated = (!self.into_ts && self.audio[track].adts.is_some()).then_some(track);
        let packet = self.audio[track].opening(packet);
        let opens = self.audio[track].opens_on_pce(&packet);
        match self.write(packet, tolerated)? {
            // An MP4 or Matroska muxer runs AAC through aac_adtstoasc, which
            // turns away a frame whose ADTS header is damaged -- one bad
            // header in an hour of broadcast -- and until this, the whole cut
            // failed with it. The frame is lost either way; the cut is not.
            Err(ff::Error::PatchWelcome | ff::Error::InvalidData)
                if !self.into_ts && self.audio[track].adts.is_some() =>
            {
                self.audio[track].refused += 1;
                return Ok(());
            }
            r => r.with_context(|| {
                format!("writing sound on {named} at {out_start:.4}s (pts {pts})")
            })?,
        }
        let t = &mut self.audio[track];
        t.written += 1;
        if opens {
            t.pce = None;
        }
        t.last_out = Some(pts);
        self.laid.insert(track, out_start);
        // On a track laid end to end, from where this frame was laid: the
        // later of its own instant and where the sound had reached. Summed
        // from where the sound had reached instead, a frame that went down
        // at its own, later instant -- a reel joined on, whose sound opens
        // after a wait -- left `end` behind it for good once the frames were
        // counted at their own 1/1200 s and no longer at an average a little
        // longer than that: every frame after went at its own millisecond,
        // and the sixth of them that share one were left out of a transport
        // stream, or stopped an MP4 with "Invalid argument". Every other
        // track sums as it always did --
        //
        // **except across a hole the cut keeps.** A frame laid at its own
        // instant more than half a frame after where the sound had reached
        // leaves a gap in the output, a stretch of the recording with none of
        // the track in it, and the sound now reaches from the frame's own
        // instant. Summed past it, `end` stayed behind by the hole, and the
        // next range took that for sound still owed: it opened the hole's
        // length early, on frames the cut had taken away that clashed with
        // the last one written, and went down on the first that did not --
        // up to a frame from the nearest (a recorder BD-RE title: 0.255 s
        // owed at one seam that was not). Nearer than half a frame, the gap
        // is the rounding of the stamps, and is summed past as before.
        //
        // **Measured past where the range opened (`head`).** A range opens
        // on the frame nearest where the sound is owed, up to half a frame
        // either side, and every frame of it after is as far from `end`: on
        // a millisecond clock, where the stamps of 21.33 ms AAC frames step
        // 21 and 22, a range that opened just under half a frame late went
        // over by the rounding a few frames in, with nothing missing, and
        // every range after it opened a frame off from the cut before (from
        // the tenth range on, in 25 cut from an ordinary `ffmpeg -c copy`
        // .mkv of a broadcast). The range's first frame itself is a hole only past a
        // whole frame and 50 ms, which no frame nearest the owed instant is.
        let late = t.end.map(|reached| out_start - reached);
        let hole = match (late, t.head) {
            (Some(late), None) => late > out_dur.max(0.05),
            (Some(late), Some(head)) => late - head > out_dur / 2.0,
            (None, _) => false,
        };
        t.end = Some(match t.end {
            Some(_) if t.frame_secs > 0.0 => out_start.max(0.0) + out_dur,
            Some(_) if hole => out_start + out_dur,
            reached => reached.unwrap_or(out_start.max(0.0)) + out_dur,
        });
        t.head = Some(match late {
            Some(_) if hole => 0.0,
            Some(late) => t.head.unwrap_or(late),
            None => out_start.min(0.0),
        });
        Ok(())
    }

    /// Write one caption statement at the output time it now belongs at.
    ///
    /// No duration is set. A caption is displayed until the next statement
    /// replaces or clears it, which is a property of the stream and not of
    /// the packet, and a duration invented here would only be a claim the
    /// muxer then has to reconcile with the next packet's timestamp.
    fn push_caption(&mut self, track: usize, mut packet: ff::Packet, at: f64) -> Result<()> {
        let Some(t) = self.captions.get(track) else {
            return Ok(());
        };
        let (index, tb, last) = (t.out_index, t.out_tb, t.last_out);
        packet.set_stream(index);
        // Nudged rather than dropped, which is what a display set gets and
        // for the same reason: a statement is a line of the programme, and a
        // tick of 90 kHz is a ninetieth of a millisecond. The sound is the
        // one that drops instead, because a frame moved off its own instant
        // is a frame in the wrong place.
        let mut pts = (at.max(0.0) / tb).round() as i64;
        if let Some(last) = last {
            pts = pts.max(last + 1);
        }
        packet.set_pts(Some(pts));
        packet.set_dts(Some(pts));
        packet.set_duration(0);
        packet.set_position(-1);
        self.write(packet, None)??;
        let t = &mut self.captions[track];
        t.written += 1;
        t.last_out = Some(pts);
        Ok(())
    }

    /// Write one packet of a display set at the output time it now belongs
    /// at.
    ///
    /// Both times travel, where a caption's do not. A display set is decoded
    /// over the few milliseconds before it is shown and says so in its own
    /// packets -- the picture is handed over first and the composition that
    /// puts it up last -- and a decoder given that spacing has the subtitle
    /// ready at the instant it is called for.
    ///
    /// `mended` is for the packets this program wrote rather than carried:
    /// the set put up again at a range's opening and the one that takes it
    /// down at the end.
    fn push_graphics(
        &mut self,
        track: usize,
        held: &crate::pgs::Held,
        offset: f64,
        mended: bool,
    ) -> Result<()> {
        let Some(t) = self.graphics.get(track) else {
            return Ok(());
        };
        // A track going beside the cut has no stream to be written to. What
        // reaches it is the same display set either way -- carried, replayed
        // at a range's opening, or written to clear one at its end -- so the
        // turning aside is here, where all three meet.
        if t.aside.is_some() {
            return self.push_aside(track, held, offset, mended);
        }
        let (index, tb, last) = (t.out_index, t.out_tb, t.last_out);
        let mut dts = ((held.dts + offset).max(0.0) / tb).round() as i64;
        // Nudged rather than dropped: half a display set is not a subtitle,
        // and a tick of 90 kHz is a ninetieth of a millisecond.
        if let Some(last) = last {
            dts = dts.max(last + 1);
        }
        let pts = (((held.pts + offset).max(0.0) / tb).round() as i64).max(dts);
        let mut packet = ff::Packet::copy(&held.data);
        packet.set_stream(index);
        packet.set_pts(Some(pts));
        packet.set_dts(Some(dts));
        packet.set_duration(0);
        packet.set_position(-1);
        self.write(packet, None)??;
        let t = &mut self.graphics[track];
        t.last_out = Some(dts);
        if mended {
            t.mended += 1;
        } else {
            t.written += 1;
        }
        Ok(())
    }

    /// Take one packet of a display set for a track that goes beside the cut
    /// rather than into it.
    fn push_aside(
        &mut self,
        track: usize,
        held: &crate::pgs::Held,
        offset: f64,
        mended: bool,
    ) -> Result<()> {
        let t = &mut self.graphics[track];
        if mended {
            t.mended += 1;
        } else {
            t.written += 1;
        }
        match t.aside.as_mut() {
            None => Ok(()),
            // The display sets as they are. Nothing to gather and nothing to
            // decide: a `.sup` is the packets with their times in front of
            // them, which is what is in hand.
            Some(Aside::Sup(sup)) => {
                sup.take(held, offset);
                Ok(())
            }
            Some(Aside::Redrawn(_)) => self.push_redrawn(track, held, offset),
        }
    }

    /// The same, for a track being written back into the units a DVD draws.
    ///
    /// Gathered until the END that finishes the set, then read back into the
    /// picture it draws and drawn again as a DVD's kind of unit. A set that
    /// draws nothing is the one that clears the plane, and beside the cut
    /// that is what fills in how long the last subtitle stood.
    fn push_redrawn(&mut self, track: usize, held: &crate::pgs::Held, offset: f64) -> Result<()> {
        let opens = crate::pgs::segments(&held.data).any(|(kind, _)| kind == crate::pgs::PCS);
        let ends = crate::pgs::segments(&held.data).any(|(kind, _)| kind == crate::pgs::END);
        let Some(Aside::Redrawn(aside)) = self.graphics[track].aside.as_mut() else {
            return Ok(());
        };
        aside.building.extend_from_slice(&held.data);
        // The composition is what says when the subtitle appears; the pieces
        // around it carry the times they are handed over at, which are a
        // decoder's business and not a subtitle's.
        if opens || aside.at.is_none() {
            aside.at = Some((held.pts + offset).max(0.0));
        }
        if !ends {
            return Ok(());
        }
        let set = std::mem::take(&mut aside.building);
        let at = aside.at.take().unwrap_or(0.0);
        let id = aside.id;
        // One set the decoder turns away costs that subtitle, not the cut
        // (as `take_subpicture` does for a DVD's units): it reads as a set
        // that draws nothing.
        let drawn = match aside.reader.read(&set) {
            Ok(drawn) => drawn,
            Err(e) => {
                crate::say!("note: a subtitle at {at:.3}s could not be read: {e}");
                None
            }
        };
        let pending = aside.pending.take();
        let screen = drawn.as_ref().and(aside.reader.screen());
        let Some(subs) = self.subpictures.as_mut() else {
            return Ok(());
        };
        // Placed on the screen the set was composed for, which is not always
        // the recording's: see `pgs::read::Reader::screen`.
        if let Some((w, h)) = screen {
            subs.side.resize(w, h);
        }
        // Whatever was on screen ends where this set begins -- it is either
        // replaced by it or cleared by it -- and now that that is known the
        // unit can be written saying so itself.
        if let Some((shown, unit)) = pending {
            subs.take(id, shown, &crate::vobsub::stopped_after(&unit, at - shown));
        }
        // And this one waits for the same answer. A set that draws nothing
        // is the one that cleared the screen, and it has now been spent
        // saying when the last subtitle went: there is nothing else it has
        // to put in the pair.
        let Some(drawn) = drawn else {
            return Ok(());
        };
        let Some(unit) = subs.drew(&drawn) else {
            return Ok(());
        };
        if let Some(Aside::Redrawn(aside)) = self.graphics[track].aside.as_mut() {
            aside.pending = Some((at, unit));
        }
        Ok(())
    }
}

/// A re-encoded head held back until the copy after it shows where its
/// picture order has to end. See [`poc_seam`].
struct Held {
    /// Every packet written since the hold began, in the order it was
    /// written, with the sound track it belongs to where the muxer may turn
    /// it away. See [`Writer::write`].
    written: Vec<(ff::Packet, Option<usize>)>,
    /// How many pictures the head is.
    pictures: usize,
    /// What the packets come to, against [`HELD_AT_MOST`].
    bytes: usize,
    /// The segment that made them has finished, so the next picture pushed
    /// is the copy's first.
    sealed: bool,
    /// [`Writer::skipped`] when the hold began.
    skipped: i64,
    /// How the NALs of each side are framed on their way out.
    head: NalFraming,
    copy: NalFraming,
}

/// More than this and a head is let go as it is. A head runs to the next
/// entry point a copy can start on, which on a recorder's own disc was
/// measured at 21 seconds of 1440x1080 -- some tens of megabytes. This is
/// only there so that a recording with no entry points to speak of cannot
/// have minutes of pictures sit in memory.
const HELD_AT_MOST: usize = 256 << 20;

/// **A re-encoded head has to hand the copy a picture order it can follow.**
///
/// An H.264 picture states only the low bits of where it is shown, and the
/// decoder works out the rest from the reference picture before it. The
/// head this program writes opens on its own IDR and counts up from nought;
/// the copy after it opens on the recording's I picture -- which, on the
/// discs one authoring tool writes and on a recorder's own, is not an IDR,
/// so nothing resets -- and that picture's low bits are read against the
/// last ones the *head* wrote. Where they came out lower, the decoder took
/// the copy's first pictures for ones already shown, and libavcodec does not
/// show a picture twice: it drops it. Measured on two such discs: 714
/// pictures written, 707 decoded, the seven just after the seam missing
/// (`--verify` found them), while the same pictures decoded from the
/// recording from that same I came out bit for bit. On a recorder's disc
/// coded as field pairs it was 15 of 1379. The copy is right; only the
/// order the head leaves behind is not.
///
/// So the head's pictures are all moved along by one amount, chosen so that
/// the copy's first picture lands just after the last of them. The pictures
/// themselves are untouched: only the one field in each slice header that
/// holds the order changes, every difference between two of the head's
/// pictures stays what it was -- and those differences are all the decoding
/// of the head uses -- and the copy is not touched at all. Where the order
/// already carries on, which is every recording whose entry points are IDRs
/// and many whose are not, nothing is rewritten and the bytes are what they
/// were.
///
/// **Sometimes the field is too narrow to say it.** x264 writes as few bits
/// of order as its own pictures need -- four, on the recorder's disc, where
/// the recording writes eight -- and the copy's first picture is read
/// against the head's last low bits by the recording's rules: 232 against
/// anything under 16 is always taken as a step back. There the field is
/// widened by a whole byte, in the head's sequence header and in every one
/// of its slices. A byte, because then everything after the field moves by
/// exactly one byte: an arithmetic-coded slice starts its pictures on a byte
/// boundary, and that boundary stays where the header left it without the
/// rest of the header having to be read.
///
/// Every answer here is `None` where anything could not be read or is not
/// the simple case -- a picture-order scheme other than the one written out,
/// a slice whose escaping does not come back the same, a field that would
/// grow past sixteen bits -- and `None` means the head goes out exactly as
/// encoded.
pub(crate) mod poc_seam {
    use crate::bitstream::NalFraming;
    use std::collections::HashMap;

    /// What a sequence header says about the fields in front of
    /// `pic_order_cnt_lsb`, and where its own width is written.
    #[derive(Clone, Copy)]
    struct Sps {
        frame_num_bits: usize,
        /// `None` unless `pic_order_cnt_type` is 0, the only scheme that
        /// writes the order into each slice.
        lsb_bits: Option<usize>,
        /// Bit position of `log2_max_pic_order_cnt_lsb_minus4`, and how many
        /// bits it takes.
        lsb_width_at: (usize, usize),
        frame_mbs_only: bool,
        separate_colour_planes: bool,
        /// `max_num_ref_frames`.
        refs: i64,
        /// Where `pic_order_cnt_type` is 2 -- a stream with no B pictures,
        /// shown in the order it is decoded -- whether its pictures are all
        /// frames. Read for [`Order`] alone.
        in_decode_order: Option<bool>,
    }

    #[derive(Default)]
    struct Sets {
        sps: HashMap<u32, Sps>,
        /// Picture parameter set to the sequence it names, and whether a
        /// frame's slices say how far its bottom field is from its top.
        pps: HashMap<u32, (u32, bool)>,
    }

    /// Where a slice's order field is, and what it says.
    struct Slice {
        idr: bool,
        reference: bool,
        first: bool,
        /// Bit position of `pic_order_cnt_lsb` in the unescaped payload.
        at: usize,
        bits: usize,
        lsb: i64,
        /// How far the bottom field of a frame is shown after its top;
        /// nothing for a field picture.
        bottom: i64,
        /// `max_num_ref_frames` of the sequence it belongs to.
        refs: i64,
    }

    enum Unit {
        Sps(Sps),
        Slice(Slice),
    }

    struct Bits<'a> {
        data: &'a [u8],
        pos: usize,
    }

    impl Bits<'_> {
        fn u(&mut self, n: usize) -> Option<u32> {
            if n > 32 {
                return None;
            }
            let mut v = 0u32;
            for _ in 0..n {
                let byte = *self.data.get(self.pos >> 3)?;
                v = (v << 1) | u32::from((byte >> (7 - (self.pos & 7))) & 1);
                self.pos += 1;
            }
            Some(v)
        }

        fn ue(&mut self) -> Option<u32> {
            let mut zeros = 0;
            while self.u(1)? == 0 {
                zeros += 1;
                if zeros > 31 {
                    return None;
                }
            }
            ((1u32 << zeros) - 1).checked_add(self.u(zeros)?)
        }

        fn se(&mut self) -> Option<i32> {
            let k = self.ue()?;
            Some(if k % 2 == 1 { k.div_ceil(2) as i32 } else { -((k / 2) as i32) })
        }
    }

    /// Bits written one after another, most significant first.
    #[derive(Default)]
    struct Out {
        data: Vec<u8>,
        bits: usize,
    }

    impl Out {
        fn put(&mut self, n: usize, v: u64) {
            for k in (0..n).rev() {
                if self.bits.is_multiple_of(8) {
                    self.data.push(0);
                }
                if (v >> k) & 1 == 1 {
                    *self.data.last_mut().expect("pushed") |= 0x80 >> (self.bits % 8);
                }
                self.bits += 1;
            }
        }

        /// `from..to` of `src`, counted in bits.
        fn copy(&mut self, src: &[u8], from: usize, to: usize) {
            let mut pos = from;
            while pos < to {
                // Whole bytes where both sides are on a boundary, which is
                // all of a slice's pictures once its header is past.
                if pos.is_multiple_of(8) && self.bits.is_multiple_of(8) && to - pos >= 8 {
                    let bytes = (to - pos) / 8;
                    self.data.extend_from_slice(&src[pos / 8..pos / 8 + bytes]);
                    self.bits += bytes * 8;
                    pos += bytes * 8;
                    continue;
                }
                self.put(1, u64::from((src[pos >> 3] >> (7 - (pos & 7))) & 1));
                pos += 1;
            }
        }

        fn ue(&mut self, v: u32) {
            let n = 64 - (u64::from(v) + 1).leading_zeros() as usize;
            self.put(n - 1, 0);
            self.put(n, u64::from(v) + 1);
        }
    }

    fn unescape(nal: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(nal.len());
        let mut zeros = 0;
        for &b in nal {
            if zeros >= 2 && b == 3 {
                zeros = 0;
                continue;
            }
            out.push(b);
            zeros = if b == 0 { zeros + 1 } else { 0 };
        }
        out
    }

    fn escape(rbsp: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(rbsp.len() + rbsp.len() / 64);
        let mut zeros = 0;
        for &b in rbsp {
            if zeros >= 2 && b <= 3 {
                out.push(3);
                zeros = 0;
            }
            out.push(b);
            zeros = if b == 0 { zeros + 1 } else { 0 };
        }
        out
    }

    /// From byte `s` of a packet in start codes: where the NAL starting
    /// there ends, as [`nals`] ends it, and where the next one starts. Where
    /// the NAL runs on past `cap` bytes the scan stops there, at `s + cap`,
    /// with no next.
    fn next_nal(data: &[u8], s: usize, cap: usize) -> (usize, Option<usize>) {
        let (mut end, mut next) = (data.len(), None);
        let mut i = s;
        while i + 3 <= data.len() {
            if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
                (end, next) = (i, Some(i + 3));
                break;
            }
            // A byte that is not zero this far in: the NAL ends after it.
            if data[i] != 0 && i - s >= cap.saturating_sub(1) {
                return (s + cap, None);
            }
            i += 1;
        }
        while end > s && data[end - 1] == 0 {
            end -= 1;
        }
        (end.min(s.saturating_add(cap)), next)
    }

    /// Each NAL of a packet as (start, end) byte offsets of its payload.
    fn nals(data: &[u8], framing: NalFraming) -> Option<Vec<(usize, usize)>> {
        let mut out = Vec::new();
        match framing {
            NalFraming::Length(n) => {
                if n == 0 || n > 4 {
                    return None;
                }
                let mut i = 0;
                while i < data.len() {
                    let len = data.get(i..i + n)?.iter().fold(0usize, |a, &b| (a << 8) | b as usize);
                    i += n;
                    let end = i.checked_add(len).filter(|&e| e <= data.len())?;
                    out.push((i, end));
                    i = end;
                }
            }
            NalFraming::AnnexB => {
                let mut starts = Vec::new();
                let mut i = 0;
                while i + 3 <= data.len() {
                    if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
                        starts.push(i + 3);
                        i += 3;
                    } else {
                        i += 1;
                    }
                }
                for (k, &s) in starts.iter().enumerate() {
                    let mut end = starts.get(k + 1).map_or(data.len(), |&n| n - 3);
                    // Trailing zeros belong to the next start code, or are
                    // padding; a NAL does not end in one.
                    while end > s && data[end - 1] == 0 {
                        end -= 1;
                    }
                    out.push((s, end));
                }
            }
        }
        Some(out)
    }

    fn read_sps(rbsp: &[u8]) -> Option<(u32, Sps)> {
        let mut b = Bits { data: rbsp, pos: 8 };
        let profile = b.u(8)?;
        b.u(16)?; // constraint flags, reserved, level_idc
        let id = b.ue()?;
        let mut separate_colour_planes = false;
        if [100, 110, 122, 244, 44, 83, 86, 118, 128, 134, 135, 138, 139].contains(&profile) {
            let chroma = b.ue()?;
            if chroma == 3 {
                separate_colour_planes = b.u(1)? == 1;
            }
            b.ue()?; // bit_depth_luma_minus8
            b.ue()?; // bit_depth_chroma_minus8
            b.u(1)?; // qpprime_y_zero_transform_bypass_flag
            if b.u(1)? == 1 {
                for i in 0..if chroma == 3 { 12 } else { 8 } {
                    if b.u(1)? == 0 {
                        continue;
                    }
                    let (mut last, mut next) = (8i64, 8i64);
                    for _ in 0..if i < 6 { 16 } else { 64 } {
                        if next != 0 {
                            next = (last + i64::from(b.se()?) + 256).rem_euclid(256);
                        }
                        if next != 0 {
                            last = next;
                        }
                    }
                }
            }
        }
        let frame_num_bits = b.ue()? as usize + 4;
        let order_type = b.ue()?;
        let (lsb_bits, lsb_width_at) = match order_type {
            0 => {
                let at = b.pos;
                let bits = b.ue()? as usize + 4;
                (Some(bits), (at, b.pos - at))
            }
            _ => (None, (0, 0)),
        };
        if frame_num_bits > 16 || lsb_bits.is_some_and(|n| n > 16) {
            return None;
        }
        let mut sps = Sps {
            frame_num_bits,
            lsb_bits,
            lsb_width_at,
            frame_mbs_only: true,
            separate_colour_planes,
            refs: 0,
            in_decode_order: None,
        };
        if lsb_bits.is_some() {
            sps.refs = i64::from(b.ue()?);
            b.u(1)?; // gaps_in_frame_num_value_allowed_flag
            b.ue()?; // pic_width_in_mbs_minus1
            b.ue()?; // pic_height_in_map_units_minus1
            sps.frame_mbs_only = b.u(1)? == 1;
        } else if order_type == 2 {
            // The same fields; what they say is left as it was read before
            // for everything else, and a sequence cut short reads as it did.
            sps.in_decode_order = (|| {
                b.ue()?; // max_num_ref_frames
                b.u(1)?; // gaps_in_frame_num_value_allowed_flag
                b.ue()?; // pic_width_in_mbs_minus1
                b.ue()?; // pic_height_in_map_units_minus1
                Some(b.u(1)? == 1)
            })();
        }
        Some((id, sps))
    }

    fn read_pps(rbsp: &[u8]) -> Option<(u32, (u32, bool))> {
        let mut b = Bits { data: rbsp, pos: 8 };
        let (id, sps) = (b.ue()?, b.ue()?);
        b.u(1)?; // entropy_coding_mode_flag
        Some((id, (sps, b.u(1)? == 1)))
    }

    fn read_slice(rbsp: &[u8], sets: &Sets) -> Option<Slice> {
        let header = *rbsp.first()?;
        let idr = header & 0x1F == 5;
        let mut b = Bits { data: rbsp, pos: 8 };
        let first = b.ue()? == 0;
        b.ue()?; // slice_type
        let (sps, bottom_stated) = *sets.pps.get(&b.ue()?)?;
        let sps = sets.sps.get(&sps)?;
        let bits = sps.lsb_bits?;
        if sps.separate_colour_planes {
            b.u(2)?;
        }
        b.u(sps.frame_num_bits)?;
        let field = !sps.frame_mbs_only && b.u(1)? == 1;
        if field {
            b.u(1)?; // bottom_field_flag
        }
        if idr {
            b.ue()?; // idr_pic_id
        }
        let at = b.pos;
        let lsb = i64::from(b.u(bits)?);
        let bottom = if bottom_stated && !field { i64::from(b.se()?) } else { 0 };
        Some(Slice {
            idr,
            reference: header & 0x60 != 0,
            first,
            at,
            bits,
            lsb,
            bottom,
            refs: sps.refs,
        })
    }

    /// Read a packet's parameter sets into `sets`, and hand back each NAL
    /// this has to do with.
    fn walk(data: &[u8], framing: NalFraming, sets: &mut Sets) -> Option<Vec<((usize, usize), Unit)>> {
        let mut units = Vec::new();
        for (s, e) in nals(data, framing)? {
            let nal = &data[s..e];
            match nal.first().map(|b| b & 0x1F) {
                Some(7) => {
                    let (id, sps) = read_sps(&unescape(nal))?;
                    sets.sps.insert(id, sps);
                    units.push(((s, e), Unit::Sps(sps)));
                }
                Some(8) => {
                    let (id, pps) = read_pps(&unescape(nal))?;
                    sets.pps.insert(id, pps);
                }
                Some(1 | 5) => units.push(((s, e), Unit::Slice(read_slice(&unescape(nal), sets)?))),
                _ => {}
            }
        }
        Some(units)
    }

    /// The order a picture of `lsb` is given after a reference picture
    /// whose order was `prev` and whose own low bits were `prev_lsb`, in a
    /// sequence that writes `bits` of them. H.264 8.2.1.1.
    fn follows(prev: i64, prev_lsb: i64, lsb: i64, bits: usize) -> i64 {
        let max = 1i64 << bits;
        let msb = prev - prev_lsb;
        let msb = if lsb < prev_lsb && prev_lsb - lsb >= max / 2 {
            msb + max
        } else if lsb > prev_lsb && lsb - prev_lsb > max / 2 {
            msb - max
        } else {
            msb
        };
        msb + lsb
    }

    /// The last bit set in a payload, which is the stop bit that ends it.
    fn stop_bit(rbsp: &[u8]) -> Option<usize> {
        let byte = rbsp.iter().rposition(|&b| b != 0)?;
        Some(byte * 8 + 7 - rbsp[byte].trailing_zeros() as usize)
    }

    /// **Where a picture whose packet carries no time is shown**, from its
    /// order field against the last picture read that had a time. See where
    /// [`super::copy_segment`] reads a packet's time.
    ///
    /// Only pictures of a sequence that writes the order into each slice
    /// (`pic_order_cnt_type` 0; frames and fields alike), or frames of one
    /// that shows its pictures in the order they
    /// are decoded (2: no B pictures, so the next picture decoded is the
    /// next one shown), and only once two pictures with times have said how
    /// far apart one step of the order is (or, for the second kind, the
    /// stream's rate has: [`Order::paced`]); anything else answers nothing,
    /// and the picture is passed over as before. An IDR of the first kind,
    /// which starts its order afresh, is shown one picture after the last of
    /// those before it.
    #[derive(Default)]
    pub(crate) struct Order {
        sets: Sets,
        /// The last picture read: its time, in the stream's ticks, and its
        /// order as counted here, **whether it could be placed or not** -- the
        /// next picture's order is counted from it. (Its time is never read.)
        last: Option<(i64, i64)>,
        /// The last picture read with a time (or an IDR placed without one),
        /// and its order: what the next ones are counted from.
        measured: Option<(i64, i64)>,
        /// Ticks per step of the order, measured between pictures with times.
        step: Option<f64>,
        /// The last few measures of [`Self::step`]: ticks and steps of the
        /// order between two pictures with times. See [`Self::settled`].
        spans: std::collections::VecDeque<(f64, f64)>,
        /// The fewest steps of the order seen between two pictures, which is
        /// one picture's.
        gap: Option<i64>,
        /// The latest time placed since the last IDR, where the order is read
        /// from the slices.
        shown: Option<i64>,
        /// Ticks per picture by the stream's own rate: the step of a sequence
        /// in decode order (one picture per step) until two pictures with
        /// times have measured it. See [`Self::paced`].
        pace: Option<f64>,
    }

    /// Steps of the order field (`pic_order_cnt_type` 0) from one frame to
    /// the next, as encoders count it -- a field's apart from its pair's, two
    /// to a frame -- taken for the step until two pictures with times have
    /// measured it. **Before then a picture with no time was passed over**,
    /// and a fade up from black at the head of an `ffmpeg -f mpeg` of an x264
    /// encode with B pictures has only its first picture timed among some
    /// forty: a cut of the whole lost all of them (261 of 300 written).
    const ORDER_PER_FRAME: f64 = 2.0;

    /// How many times the flattest of the last steps measured a step may be
    /// and still be one: 2:3 pulldown's are one and a half. See
    /// [`Order::settled`].
    const HELD: f64 = 1.75;

    /// How a picture says where it is shown.
    #[derive(Clone, Copy)]
    enum Told {
        /// Its order field, and the field's width.
        Lsb(i64, usize),
        /// Right after the picture decoded before it.
        Next,
    }

    /// **Two pictures that begin in one PES are handed over by libav with one
    /// time between them, and it is the second's.** The pictures' packets
    /// are held one behind the read so that each can be told whether the
    /// next has its very time and place (pts and byte); where it has, the
    /// first is placed by its order ([`Order::doubted`]) instead. Taken at
    /// their word, an x264 baseline `.mpg` (`ffmpeg -f mpeg`) had two
    /// pictures on one slot: a whole-file copy wrote 149 of its 150, and 59
    /// after the one lost decoded wrong; and a still asked on the first of
    /// such a pair in a B-pyramid `.mpg` was the second. Every reader that
    /// places pictures by [`Order`] reads through this; nothing else in the
    /// read moves (the other streams' packets keep their places between the
    /// pictures), and a recording whose packets never share a time and a
    /// byte -- every transport stream measured -- is read as before.
    pub(crate) struct Pairs<T> {
        /// The pictures' stream; `None` where every item is a picture's.
        video: Option<usize>,
        queue: std::collections::VecDeque<T>,
        /// The read is over: what is held goes as it is.
        ending: bool,
    }

    /// How many packets of the other streams a picture is held behind
    /// before it goes without its next one. A PES's second picture is handed
    /// over with the next picture's packet, a few of the sound's after it.
    const HOLD_MOST: usize = 1024;

    /// What [`Pairs`] holds: a packet, with or without its stream.
    pub(crate) trait HoldsPacket {
        fn packet(&self) -> &ffmpeg_next::Packet;
    }

    impl HoldsPacket for ffmpeg_next::Packet {
        fn packet(&self) -> &ffmpeg_next::Packet {
            self
        }
    }

    impl HoldsPacket for (ffmpeg_next::format::stream::Stream<'_>, ffmpeg_next::Packet) {
        fn packet(&self) -> &ffmpeg_next::Packet {
            &self.1
        }
    }

    /// Whether `next`, the picture read after `held`, has its time and byte.
    fn one_time(held: &ffmpeg_next::Packet, next: &ffmpeg_next::Packet) -> bool {
        held.pts().is_some()
            && held.pts() == next.pts()
            && held.position() >= 0
            && held.position() == next.position()
    }

    impl<T: HoldsPacket> Pairs<T> {
        /// For the pictures of stream `video`, or (`None`) where only
        /// pictures are put in.
        pub(crate) fn new(video: Option<usize>) -> Self {
            Pairs { video, queue: Default::default(), ending: false }
        }

        fn is_video(&self, packet: &ffmpeg_next::Packet) -> bool {
            self.video.is_none_or(|v| packet.stream() == v)
        }

        /// The next packet read, in file order.
        pub(crate) fn push(&mut self, item: T) {
            self.queue.push_back(item);
        }

        /// The read is over: the last picture has no next one to be told by.
        pub(crate) fn end(&mut self) {
            self.ending = true;
        }

        /// What can go now, in the order it was read, and whether its time is
        /// the next picture's; `None` until the picture in front has its next
        /// one behind it (or the read is over).
        pub(crate) fn pop(&mut self) -> Option<(T, bool)> {
            let front = self.queue.front()?.packet();
            let doubted = if self.is_video(front) {
                match self.queue.iter().skip(1).map(HoldsPacket::packet).find(|p| self.is_video(p)) {
                    Some(next) => one_time(front, next),
                    // Nor where the pictures have stopped and the sound goes
                    // on: held for the next one, the read of a recording whose
                    // sound runs past its last picture went to the end of the
                    // file before the sound was handed on.
                    None if self.ending || self.queue.len() > HOLD_MOST => false,
                    None => return None,
                }
            } else {
                false
            };
            let item = self.queue.pop_front()?;
            if self.queue.is_empty() {
                self.ending = false;
            }
            Some((item, doubted))
        }

        /// After a seek: what was held is from before it.
        pub(crate) fn restart(&mut self) {
            self.queue.clear();
            self.ending = false;
        }
    }

    /// A read through [`Pairs`]: each packet as it came, and whether its
    /// time is the next picture's. Straight through where `on` is false.
    pub(crate) struct Paired<'a, I> {
        inner: I,
        on: bool,
        /// The read below has ended: it is not asked again (a read that was
        /// stopped would carry on).
        done: bool,
        pairs: Pairs<(ffmpeg_next::format::stream::Stream<'a>, ffmpeg_next::Packet)>,
    }

    impl<'a, I> Paired<'a, I>
    where
        I: Iterator<Item = (ffmpeg_next::format::stream::Stream<'a>, ffmpeg_next::Packet)>,
    {
        /// Over `inner`, for the pictures of stream `video`.
        pub(crate) fn new(inner: I, video: usize, on: bool) -> Self {
            Paired { inner, on, done: false, pairs: Pairs::new(Some(video)) }
        }

        /// The next packet, its stream, and whether its time is in doubt.
        pub(crate) fn read(
            &mut self,
        ) -> Option<(ffmpeg_next::format::stream::Stream<'a>, ffmpeg_next::Packet, bool)> {
            if !self.on {
                return self.inner.next().map(|(s, p)| (s, p, false));
            }
            loop {
                if let Some(((s, p), doubted)) = self.pairs.pop() {
                    return Some((s, p, doubted));
                }
                if self.done {
                    return None;
                }
                match self.inner.next() {
                    Some(item) => self.pairs.push(item),
                    None => {
                        self.done = true;
                        self.pairs.end();
                    }
                }
            }
        }

        /// The read below.
        pub(crate) fn inner(&self) -> &I {
            &self.inner
        }
    }

    impl Order {
        /// The time of a packet in the stream's ticks: its own, or the one
        /// its order says where it has none and that can be told. Every
        /// packet read goes through this in file order, timed or not; only
        /// H.264 in start codes is asked. Shared with [`crate::preview`], so
        /// the walk, the editor and `--verify` place such a picture where the
        /// cut does.
        /// `doubted`: its time is the next picture's ([`Pairs`]).
        pub(crate) fn pts_of(&mut self, packet: &ffmpeg_next::Packet, doubted: bool) -> Option<i64> {
            let data = packet.data().unwrap_or(&[]);
            match packet.pts() {
                Some(pts) if doubted => Some(self.doubted(data, pts)),
                Some(pts) => {
                    self.timed(data, pts);
                    Some(pts)
                }
                None => self.untimed(data),
            }
        }

        /// Knowing `sets` (a stream record's NALs, start codes off) before any
        /// packet restates them. **A read that starts from a seek meets only
        /// the sets restated after it**, and a stream that states them at its
        /// head alone -- an open-GOP x264 `.mp4` remuxed to `.mpg` (`-c copy
        /// -bsf:v h264_mp4toannexb -f mpeg`), whose I pictures past the first
        /// carry none -- left every picture of the read unreadable here: the
        /// key picture with no time that the walk (which reads from the head)
        /// had placed at 10.01 s was passed over, and `--keep 8-12` failed with
        /// "the entry point ... was passed without being met".
        pub(crate) fn knowing(sets: &[Vec<u8>]) -> Self {
            let mut order = Self::default();
            order.learn(sets);
            order
        }

        /// Told the stream's rate, `ticks` per picture. **A read that starts
        /// from a seek meets its first picture with no time before two with
        /// times have measured a step**: in a sequence in decode order (no B
        /// pictures) that one is placed a picture after the one before it by
        /// this, where it was passed over -- the picture after a key picture
        /// with no time, in an `ffmpeg -f mpeg` of a B-less x264 encode, could
        /// not be stood on in the editor, and a still asked there was the
        /// picture after it. Only that kind; and only until two times say.
        pub(crate) fn paced(mut self, ticks: f64) -> Self {
            self.pace = (ticks.is_finite() && ticks > 0.0).then_some(ticks);
            self
        }

        /// `sets` (NALs, start codes off) taken in, each in place of
        /// the set of its kind and number: what a look-back found in force.
        pub(crate) fn learn(&mut self, sets: &[Vec<u8>]) {
            for nal in sets {
                match nal.first().map(|b| b & 0x1F) {
                    Some(7) => {
                        if let Some((id, sps)) = read_sps(&unescape(nal)) {
                            self.sets.sps.insert(id, sps);
                        }
                    }
                    Some(8) => {
                        if let Some((id, pps)) = read_pps(&unescape(nal)) {
                            self.sets.pps.insert(id, pps);
                        }
                    }
                    _ => {}
                }
            }
        }

        /// After a seek: the picture before is no longer the one before. How
        /// far apart the pictures are, and the sets, still hold.
        pub(crate) fn restart(&mut self) {
            self.last = None;
            self.measured = None;
            self.shown = None;
        }

        /// How a packet's first slice says where it is shown, and whether it
        /// is an IDR; `None` where it cannot be read. The packet's own sets
        /// are learnt first.
        ///
        /// **A field is counted as a frame is**: its order field is its own,
        /// one step from its pair's, and a frame's is its top field's, so the
        /// steps are the same ones. Answered with nothing, a field whose
        /// packet carries no time -- a field-coded H.264 recording remuxed
        /// into a `.mpg` packs small fields several to a PES -- was passed
        /// over: a whole copy of a recorder's 1080i clip lost the key field
        /// near its end and the five frames after it. A copy places a second
        /// field after its first, whatever time it is given.
        ///
        /// Read up to the first slice's header and no further: an access
        /// unit's sets come before its slices, and every H.264 packet of a
        /// transport stream comes through here, so a scan of the whole packet
        /// for start codes made a plain copy of an x264 `.ts` 8 % slower. The
        /// NALs read are cut where [`nals`] cuts them.
        fn lsb(&mut self, data: &[u8]) -> Option<(Told, bool)> {
            let mut at = next_nal(data, 0, usize::MAX).1;
            while let Some(s) = at {
                match data.get(s).map(|b| b & 0x1F) {
                    // The header alone: the order field is in its first bytes.
                    Some(1 | 5) => {
                        let rbsp = unescape(&data[s..next_nal(data, s, 64).0]);
                        return match read_slice(&rbsp, &self.sets) {
                            Some(s) => Some((Told::Lsb(s.lsb, s.bits), s.idr)),
                            None => in_decode_order(&rbsp, &self.sets).map(|idr| (Told::Next, idr)),
                        };
                    }
                    kind => {
                        let (e, next) = next_nal(data, s, usize::MAX);
                        let nal = &data[s..e];
                        match kind {
                            Some(7) => {
                                if let Some((id, sps)) = read_sps(&unescape(nal)) {
                                    self.sets.sps.insert(id, sps);
                                }
                            }
                            Some(8) => {
                                if let Some((id, pps)) = read_pps(&unescape(nal)) {
                                    self.sets.pps.insert(id, pps);
                                }
                            }
                            _ => {}
                        }
                        at = next;
                    }
                }
            }
            None
        }

        /// A picture read with its time `pts`.
        pub(crate) fn timed(&mut self, data: &[u8], pts: i64) {
            let Some((told, idr)) = self.lsb(data) else {
                self.last = None;
                self.measured = None;
                return;
            };
            // A sequence in decode order is counted on across an IDR: the
            // pictures before it have all been shown.
            let afresh = idr && matches!(told, Told::Lsb(..));
            let order = match (told, self.last) {
                (Told::Lsb(lsb, bits), Some((_, prev))) if !afresh => {
                    follows(prev, prev.rem_euclid(1 << bits), lsb, bits)
                }
                (Told::Lsb(lsb, _), _) => lsb,
                (Told::Next, Some((_, prev))) => prev + 1,
                (Told::Next, None) => 0,
            };
            if let Some((then, from)) = self.measured.filter(|_| !afresh) {
                if order != from {
                    let step = (pts - then) as f64 / (order - from) as f64;
                    if step > 0.0 {
                        self.step = Some(self.settled((pts - then).abs() as f64, (order - from).abs() as f64));
                        let gap = (order - from).abs();
                        self.gap = Some(self.gap.map_or(gap, |g| g.min(gap)));
                    }
                }
            }
            self.shown = Some(if afresh { pts } else { self.shown.map_or(pts, |s| s.max(pts)) });
            self.last = Some((pts, order));
            self.measured = Some((pts, order));
        }

        /// The time of a picture read with none, where it can be told.
        ///
        /// **Its order is counted, and kept as the last, whether or not it
        /// can be placed**, as [`Self::timed`] counts a picture's: counted
        /// from the last picture with a time instead, a run of more than half
        /// the order field's range with no times (a second of black, which
        /// packs some twenty pictures into PES packets with none) wrapped the
        /// wrong way -- five pictures placed 32 pictures early on ones already
        /// shown, the IDR after them five early, 65 of 70 written and the
        /// references lost -- and a picture passed over in a sequence in
        /// decode order had the next one counted a step too early, every
        /// picture after it one off.
        pub(crate) fn untimed(&mut self, data: &[u8]) -> Option<i64> {
            let (told, idr) = self.lsb(data)?;
            // As in `timed`: an IDR of the first kind starts afresh.
            let afresh = idr && matches!(told, Told::Lsb(..));
            let order = match (told, self.last) {
                (Told::Lsb(lsb, bits), Some((_, prev))) if !afresh => {
                    follows(prev, prev.rem_euclid(1 << bits), lsb, bits)
                }
                (Told::Lsb(lsb, _), _) => lsb,
                (Told::Next, Some((_, prev))) => prev + 1,
                (Told::Next, None) => 0,
            };
            // Counted from the last picture with a time (`measured` is never
            // set without `last`).
            let pts = (|| {
                let (then, from) = self.measured?;
                let step = match told {
                    // One picture after the latest shown before it.
                    Told::Lsb(..) if afresh => {
                        return Some(self.shown? + self.one_picture()?.round() as i64);
                    }
                    // Before two times have measured a step, as a frame's
                    // order is counted: see [`ORDER_PER_FRAME`].
                    Told::Lsb(..) => self.step.or(self.pace.map(|p| p / ORDER_PER_FRAME))?,
                    Told::Next => self.step.or(self.pace)?,
                };
                Some(then + ((order - from) as f64 * step).round() as i64)
            })();
            self.last = Some((pts.unwrap_or(0), order));
            match pts {
                Some(pts) if afresh => {
                    self.shown = Some(pts);
                    self.measured = Some((pts, order));
                }
                Some(pts) => self.shown = self.shown.map(|s| s.max(pts)),
                // Counted afresh, the time before is no anchor for what follows.
                None if afresh => self.measured = None,
                None => {}
            }
            pts
        }

        /// The step to count by, now that two pictures with times have been
        /// `ticks` and `steps` of the order apart. **Where the pictures are
        /// not evenly spaced -- 2:3 pulldown laid on a field grid, three
        /// fields and two in turn -- one such measure is a step and a half or
        /// one field where the pictures average a field and a quarter**, and
        /// a run of pictures with no time counted on by it (a black stretch
        /// of an H.264 `.vob`) was laid a field too far or too near every
        /// two steps: a whole copy left 9 of 288 out, and a range over the
        /// black wrote pictures that would not decode. So where the last few
        /// measures differ by more than 5 %, the step is their average --
        /// leaving out any more than [`HELD`] times the flattest: a picture
        /// held, or a clock that jumps, is not a step (one such measure, taken
        /// as the step, laid the run after it seconds late). Otherwise, as on
        /// every evenly spaced recording, the last measure as it is.
        fn settled(&mut self, ticks: f64, steps: f64) -> f64 {
            const KEPT: usize = 8;
            const UNEVEN: f64 = 1.05;
            self.spans.push_back((ticks, steps));
            if self.spans.len() > KEPT {
                self.spans.pop_front();
            }
            let last = ticks / steps;
            let each = || self.spans.iter().map(|&(t, s)| t / s);
            let low = each().fold(f64::INFINITY, f64::min);
            if self.spans.len() < 4 || each().fold(0.0, f64::max) <= low * UNEVEN {
                return last;
            }
            let steps: Vec<&(f64, f64)> = self.spans.iter().filter(|&&(t, s)| t / s <= low * HELD).collect();
            // Held pictures are the few; where most are "held", the flattest
            // is the odd one out, and the last measure stands.
            if steps.len() * 2 < self.spans.len() {
                return last;
            }
            let (t, s) = steps.into_iter().fold((0.0, 0.0), |(t, s), &(a, b)| (t + a, s + b));
            t / s
        }

        /// How long one picture lasts, in ticks, where the order is read from
        /// the slices: the fewest steps seen between two pictures with times,
        /// at the step measured -- **or the stream's rate in steps, where
        /// that is fewer**, and the rate alone before any step is measured.
        /// The fewest steps seen is one picture's only where two pictures
        /// shown one after the other both had times: in a fade up from black
        /// at the head of an `ffmpeg -f mpeg` of an x264 encode with B
        /// pictures, the first 47 pictures came with two times between them,
        /// 25 pictures apart, so the IDR after them with none was placed 25
        /// pictures late and 19 of the next GOP could not be placed.
        fn one_picture(&self) -> Option<f64> {
            let Some((step, gap)) = self.step.zip(self.gap) else {
                return self.pace;
            };
            let paced = self.pace.map(|p| (p / step).round() as i64).filter(|&g| g >= 1 && g < gap);
            Some(paced.unwrap_or(gap) as f64 * step)
        }

        /// The time of a picture read with `pts`, which is the next
        /// picture's ([`Pairs`]): where its order says, as if it had come with
        /// none -- and `pts`, read as it always was, where that cannot be
        /// told (a field, a header it cannot read, no step yet after a seek).
        pub(crate) fn doubted(&mut self, data: &[u8], pts: i64) -> i64 {
            let kept = (self.last, self.measured, self.shown);
            if let Some(placed) = self.untimed(data) {
                return placed;
            }
            (self.last, self.measured, self.shown) = kept;
            self.timed(data, pts);
            pts
        }
    }

    /// Whether a slice is the first of a frame of a sequence shown in the
    /// order it is decoded (see [`Told::Next`]), and an IDR; `None` for a
    /// field, a slice that is not a picture's first, or any other sequence.
    fn in_decode_order(rbsp: &[u8], sets: &Sets) -> Option<bool> {
        let header = *rbsp.first()?;
        let mut b = Bits { data: rbsp, pos: 8 };
        if b.ue()? != 0 {
            return None;
        }
        b.ue()?; // slice_type
        let (sps, _) = *sets.pps.get(&b.ue()?)?;
        let sps = sets.sps.get(&sps)?;
        let frames_only = sps.in_decode_order?;
        if sps.separate_colour_planes {
            b.u(2)?;
        }
        b.u(sps.frame_num_bits)?;
        if !frames_only && b.u(1)? == 1 {
            return None;
        }
        Some(header & 0x1F == 5)
    }

    /// The number a sequence or picture parameter set NAL is filed under.
    /// See [`super::seam_set_id`].
    pub(super) fn set_id(nal: &[u8]) -> Option<u32> {
        let rbsp = unescape(nal);
        let mut b = Bits { data: &rbsp, pos: 8 };
        match rbsp.first()? & 0x1F {
            7 => {
                b.u(24)?; // profile, constraint flags, level
                b.ue()
            }
            8 => b.ue(),
            _ => None,
        }
    }

    /// The picture parameter set a slice NAL names. See
    /// [`super::with_record_sets`].
    pub(super) fn slice_pps(nal: &[u8]) -> Option<u32> {
        let rbsp = unescape(&nal[..nal.len().min(32)]);
        let mut b = Bits { data: &rbsp, pos: 8 };
        match rbsp.first()? & 0x1F {
            1 | 5 => {
                b.ue()?; // first_mb_in_slice
                b.ue()?; // slice_type
                b.ue()
            }
            _ => None,
        }
    }

    /// `max_num_ref_frames` of the sequence header a packet restates ahead
    /// of its picture, where that picture is not an IDR. `None` for an IDR,
    /// a packet with no header ahead of its picture, or one this cannot read.
    /// See [`super::refs_before`].
    pub(super) fn restated_refs(data: &[u8], framing: NalFraming) -> Option<i64> {
        let mut refs = None;
        for (s, e) in nals(data, framing)? {
            let nal = &data[s..e];
            match nal.first().map(|b| b & 0x1F) {
                Some(5) => return None,
                Some(1) => return refs,
                Some(7) if refs.is_none() => {
                    refs = read_sps(&unescape(nal))
                        .filter(|(_, sps)| sps.lsb_bits.is_some())
                        .map(|(_, sps)| sps.refs);
                }
                _ => {}
            }
        }
        None
    }

    /// The head's packets rewritten so that `copy`, the first packet after
    /// them, is shown after every one of them. `None` where nothing has to
    /// change, or where it cannot be done safely.
    pub(super) fn carry_on(
        head: &[&[u8]],
        head_framing: NalFraming,
        copy: &[u8],
        copy_framing: NalFraming,
    ) -> Option<Vec<Vec<u8>>> {
        // The head, in decode order: where each picture is shown, the
        // largest of those, and the last reference picture, which is what
        // the copy's first picture is read against.
        let mut sets = Sets::default();
        let mut units = Vec::with_capacity(head.len());
        // Where each of the head's slices is shown, alongside it.
        let mut orders = Vec::with_capacity(head.len());
        let mut bits = None;
        // The smallest and largest order an IDR of the head was given, which
        // bound how far the whole head may be moved: an IDR's order is its
        // low bits and nothing else, so it has to stay within what the field
        // holds.
        let mut idrs: Option<(i64, i64)> = None;
        let mut prev: Option<(i64, i64)> = None;
        // Where the last reference picture is, as a frame: the earlier of
        // its two fields.
        let mut last_ref = 0;
        let mut order = 0;
        let mut top = i64::MIN;
        for data in head {
            let here = walk(data, head_framing, &mut sets)?;
            let mut shown = Vec::with_capacity(here.len());
            for (_, unit) in &here {
                let Unit::Slice(s) = unit else {
                    shown.push(0);
                    continue;
                };
                if *bits.get_or_insert(s.bits) != s.bits {
                    return None;
                }
                if s.first {
                    order = if s.idr {
                        // The encoder may start again at a change of
                        // scene; what was before that is shown before it,
                        // whatever order it had.
                        idrs = Some(idrs.map_or((s.lsb, s.lsb), |(lo, hi)| {
                            (lo.min(s.lsb), hi.max(s.lsb))
                        }));
                        top = i64::MIN;
                        s.lsb
                    } else {
                        let (p, pl) = prev?;
                        follows(p, pl, s.lsb, s.bits)
                    };
                    top = top.max(order).max(order + s.bottom);
                    if s.reference {
                        prev = Some((order, s.lsb));
                        last_ref = order.min(order + s.bottom);
                    }
                }
                shown.push(order);
            }
            units.push(here);
            orders.push(shown);
        }
        let (bits, (idr_lo, idr_hi), (last, _)) = (bits?, idrs?, prev?);

        // The copy's first picture, read against that.
        let mut copy_sets = Sets::default();
        let first = walk(copy, copy_framing, &mut copy_sets)?;
        let s = first.iter().find_map(|(_, u)| match u {
            Unit::Slice(s) if s.first => Some(s),
            _ => None,
        })?;
        if s.idr {
            return None; // it starts afresh by itself
        }
        let shown_at = |shift: i64, bits: usize| {
            let l = last + shift;
            follows(l, l.rem_euclid(1 << bits), s.lsb, s.bits) - (top + shift)
        };
        // The IDR may be given any order the field holds; every other
        // picture of the head moves with it. Two apart is what one frame
        // is. The field as it is if that will do, a byte wider if not.
        //
        // **And clear of the pictures libavcodec makes up.** The copy's
        // frame_num does not follow the head's, and for that gap the decoder
        // invents up to `max_num_ref_frames` of the copy's sequence, each
        // shown two after the one before, starting from the head's last
        // reference picture. Left above the copy's first picture, they sort
        // into the lists its B pictures are predicted from: on the
        // recorder's disc coded as field pairs, two apart put one in front
        // of the copy's first P and the two B frames after the I came out
        // wrong (`--verify`: 2 of 718 copied frames differ); six apart,
        // they were the recording's to the bit. Kept clear where the field
        // allows it; two apart otherwise, which is still every picture.
        let invented = 2 * s.refs.clamp(0, 16);
        // **In order is not enough; clear is the test.** A copy already
        // shown after the head was let through as it was, and the invented
        // pictures above were never asked about: on the recorder's disc, a
        // range opening on an entry point whose leading pictures are cut
        // away, after a head of a dozen pictures, had its two B frames
        // after the I predicted from them (`--verify`: 2 of 1183 copied
        // frames differ, 28.5 dB).
        let clear_of_invented = |shift: i64, bits: usize| {
            shown_at(shift, bits) + top - last_ref > invented
        };
        let in_order = shown_at(0, bits) > 0;
        if in_order && clear_of_invented(0, bits) {
            return None; // already in order, and clear
        }
        let settle = |bits: usize, clear: bool| {
            (-idr_lo..(1i64 << bits) - idr_hi)
                .filter(|&k| shown_at(k, bits) >= 2 && (!clear || clear_of_invented(k, bits)))
                .min_by_key(|&k| shown_at(k, bits))
        };
        // Clear before merely in order, and a field a byte wider before
        // either falls back to that. A four-bit field cannot say more than
        // eight frames ahead, so the head x264 writes in front of the
        // recorder's eight-bit copy was only ever put in order -- and its
        // invented pictures were above the copy's I again (2 of 1183 copied
        // frames differ, 28.5 dB). Already in order, the head is moved only
        // where that makes it clear, and otherwise left as it was.
        let wide = bits + 8 <= 16;
        let (shift, wider) = if let Some(k) = settle(bits, true) {
            (k, 0)
        } else if let Some(k) = wide.then(|| settle(bits + 8, true)).flatten() {
            (k, 8)
        } else if in_order {
            return None;
        } else if let Some(k) = settle(bits, false) {
            (k, 0)
        } else if wide {
            (settle(bits + 8, false)?, 8)
        } else {
            return None;
        };

        let mut out = Vec::with_capacity(head.len());
        for ((data, here), shown) in head.iter().zip(&units).zip(&orders) {
            let mut packet = Vec::with_capacity(data.len() + here.len());
            let mut from = 0;
            for (((s, e), unit), &order) in here.iter().zip(shown) {
                let nal = &data[*s..*e];
                let rbsp = unescape(nal);
                // Put back exactly as it came, or not touched at all: the
                // escaping is written from the payload again, so it has to be
                // the escaping the encoder wrote.
                if escape(&rbsp) != nal {
                    return None;
                }
                let mut w = Out::default();
                match unit {
                    // Only where the field is being widened.
                    Unit::Sps(_) if wider == 0 => continue,
                    Unit::Sps(sps) => {
                        let (at, len) = sps.lsb_width_at;
                        let end = stop_bit(&rbsp)?;
                        w.copy(&rbsp, 0, at);
                        w.ue((sps.lsb_bits? + wider - 4) as u32);
                        w.copy(&rbsp, at + len, end);
                        w.put(1, 1);
                        while !w.bits.is_multiple_of(8) {
                            w.put(1, 0);
                        }
                    }
                    Unit::Slice(slice) => {
                        let width = slice.bits + wider;
                        w.copy(&rbsp, 0, slice.at);
                        w.put(width, (order + shift).rem_euclid(1 << width) as u64);
                        w.copy(&rbsp, slice.at + slice.bits, rbsp.len() * 8);
                    }
                }
                let nal = escape(&w.data);
                match head_framing {
                    NalFraming::AnnexB => {
                        packet.extend_from_slice(&data[from..*s]);
                    }
                    NalFraming::Length(n) => {
                        packet.extend_from_slice(&data[from..*s - n]);
                        if nal.len() >> (8 * n) != 0 {
                            return None;
                        }
                        for k in (0..n).rev() {
                            packet.push((nal.len() >> (8 * k)) as u8);
                        }
                    }
                }
                packet.extend_from_slice(&nal);
                from = *e;
            }
            packet.extend_from_slice(&data[from..]);
            out.push(packet);
        }
        Some(out)
    }

    #[cfg(test)]
    mod tests {
        /// [`super::next_nal`] cuts every NAL where [`super::nals`] does, and
        /// to the first `cap` bytes exactly as a slice of it would be.
        #[test]
        fn next_nal_cuts_where_nals_does() {
            let mut seed = 52u32;
            let mut byte = || {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                // Mostly zeros and ones, so that start codes and trailing
                // zeros come often.
                match (seed >> 16) % 7 {
                    0..=3 => 0,
                    4 => 1,
                    5 => 3,
                    _ => (seed >> 8) as u8,
                }
            };
            for len in 0..300 {
                for _ in 0..20 {
                    let data: Vec<u8> = (0..len).map(|_| byte()).collect();
                    let whole = super::nals(&data, super::NalFraming::AnnexB).unwrap();
                    let mut at = super::next_nal(&data, 0, usize::MAX).1;
                    let mut stepped = Vec::new();
                    while let Some(s) = at {
                        let (e, next) = super::next_nal(&data, s, usize::MAX);
                        for cap in [1, 2, 5, 64] {
                            assert_eq!(super::next_nal(&data, s, cap).0, e.min(s + cap), "{data:?} {s} {cap}");
                        }
                        stepped.push((s, e));
                        at = next;
                    }
                    assert_eq!(stepped, whole, "{data:?}");
                }
            }
        }
    }
}

/// Emit an audio packet if it belongs to this segment's stretch of time.
///
/// A packet is claimed by whichever segment contains the instant it starts,
/// so the segments tile the range without dropping or duplicating anything.
/// The range's own edges are the exception: the frame straddling the start
/// belongs to the first segment even though it begins earlier, and the frame
/// straddling the end overruns. What becomes of those two is what the audio
/// mode decides -- rounded away, re-encoded in place, or decoded into a track
/// that is re-encoded whole.
///
/// `next` is where the track's next frame is stamped, on the recording's
/// clock, where the read was asked it ([`asks_next`]): what tells a frame
/// whose stamp alone is out of place inside the range. `None` everywhere
/// else.
fn take_audio(
    audio: &AudioCtx,
    src: &Source,
    seg: &Segment,
    first_segment: bool,
    packet: ff::Packet,
    next: Option<f64>,
    writer: &mut Writer,
) -> Result<bool> {
    let Some(pts) = packet.pts() else {
        return Ok(false);
    };
    let mut t = pts as f64 * audio.in_tb - src.start_time;
    // The packet's own length, or -- where it has none -- the one measured
    // off the spacing of this track's timestamps before the cut started.
    // Matroska stores a TrueHD track's access units without durations, each
    // being 1/1200 of a second and the container leaving that to be worked
    // out from the timestamps; every frame of such a track was being left
    // out of the cut, which wrote a file declaring sound it did not contain.
    // See [`assumed_frame`].
    //
    // And the packet's own length as the frame has it, where the container
    // keeps time more coarsely than that: Matroska's milliseconds hand a
    // 1024-sample frame at 48 kHz over as 21 of its 21.33. Summed into where
    // the sound reaches (`end`), a range came up a third of a millisecond
    // short per frame, the next range took the shortfall for sound still
    // owed and opened a frame early, on top of the last -- and a player lays
    // sound end to end, so every cut of an ordinary AAC, PCM, DTS or Vorbis
    // .mkv put the rest of its sound later, 95 ms after ten cuts, and said
    // "frames ... lost" that were not. The same reading the sound-only
    // writer lays its frames by, from the same frames. A clock as fine as a
    // transport stream's or an MP4's already says it, and is left alone.
    let dur = match packet.duration() {
        own if own > 0 && audio.in_tb >= 1e-4 => {
            let said = own as f64 * audio.in_tb;
            writer.frame_length(&src.input.url, audio.in_index, &packet, audio.in_tb, said)
        }
        own if own > 0 => own as f64 * audio.in_tb,
        // The measured length is an average of millisecond stamps, and a
        // TrueHD .mkv that ffmpeg remuxed starts on gaps of 13 or 75 ms
        // where 0.83 is due: laid end to end at it, one 60 s range of sound
        // ran out over 63.5 s and the next range opened 1.8 s late. The
        // frame's own length, as for a frame with a rounded one above and
        // as the sound-only writer reads it.
        _ if audio.in_tb >= 1e-4 && writer.audio[audio.track].frame_secs > 0.0 => {
            let said = writer.audio[audio.track].frame_secs;
            writer.frame_length(&src.input.url, audio.in_index, &packet, audio.in_tb, said)
        }
        // A frame of a track whose packets carry their lengths that comes
        // with none: the first sound block of an `ffmpeg -c copy` .mkv of a
        // broadcast says nothing, and read as the open read it -- a range
        // from the head, every recording joined on -- it is handed over so.
        // Of no length, it is nowhere: the frame the range opens on was
        // left out, 21 ms of sound the sound-only writer keeps. Its own
        // length, as a seek back to it used to have libavformat fill in.
        _ if writer.audio[audio.track].frame_secs <= 0.0 => {
            writer.own_length(&src.input.url, audio.in_index, &packet)
        }
        _ => writer.audio[audio.track].frame_secs,
    };
    // The range's last segment runs its sound on to where its last picture
    // stops being shown. See [`sound_span`].
    //
    // **And no further on a constant-rate recording of stills**, whose last
    // picture stops on whole fields, which can be before the range's own end
    // ([`still_up_from`]): run on to the asked end, a half-second recording
    // cut `--keep 21.75-27.25 --keep 32.25-38.75` laid the quarter second
    // of sound after 27 s over the next range's first picture and lost that
    // range's own first quarter second -- up to half a field, two and a half
    // seconds at a tenth a second. As the sound-only writer ends it.
    let stills_end = comes_as_stills(&src.video)
        && !src.video.variable_rate
        && audio.range_out < seg.end - on_a_picture_slack(&src.video);
    let seg_end = if seg.end < audio.planned_out {
        seg.end
    } else if stills_end {
        audio.range_out
    } else {
        audio.range_out.max(seg.end)
    };
    let past_end = t >= seg_end;

    // **Not ended by one frame whose stamp alone is past the range.** A
    // frame knocked seconds ahead by a damaged header, after sound that
    // runs on to it with no gap, ended the range's sound there: the rest of
    // the range was left out (`--keep 20-25` of a broadcast with one sound
    // frame's stamp 23 s ahead at 21 s: 4 s of its 5 lost). So a frame past
    // the end that does not carry on from what was written -- more than
    // half a frame after where the sound reaches -- is passed over, and the
    // frame after it says whether the range has ended: past the end as
    // well, it has, as it always did; inside the range, the sound goes on.
    // Every frame of an ordinary recording comes after the one before it,
    // so that one is past the end too and nothing it writes changes: a
    // hole in the sound at the range's end costs one more frame read.
    // `sound::take_range` asks the same of the same frame, and lays it
    // where it belongs; here it is left out, a frame's hole.
    //
    // **A re-encoded track as well.** Asked only of the copy, a frame
    // stamped 23 s ahead at 22.5 s of `--keep 20-25 --audio-mode reencode`
    // still ended the range there, and the encoder filled the rest of it
    // with 2.5 s of silence. Its sound is not written as it is read, so
    // what the frame has to carry on from is where the last frame handed
    // to the encoder reaches (`fed_to`), on the recording's clock.
    if !past_end {
        writer.audio[audio.track].end_doubted = false;
    } else if !writer.audio[audio.track].end_doubted {
        let track = &mut writer.audio[audio.track];
        // Nothing written yet -- the output's first range -- the sound
        // reaches the range's start: a frame stamped ahead as the first one
        // in it left the whole range silent.
        let reach = if audio.mode == AudioMode::Reencode {
            track.fed_to
        } else {
            track.end.map(|end| end - audio.offset)
        }
        .unwrap_or(audio.range_in);
        if t - reach > dur / 2.0 + 1e-3 {
            track.end_doubted = true;
            if std::env::var("SMARTCUT_DEBUG").is_ok() {
                crate::say!("  sound frame at {t:.4} past {seg_end:.4} does not carry on; the next one decides");
            }
            return Ok(false);
        }
    }
    if audio.mode == AudioMode::Reencode {
        // Claim exclusively, exactly as the copy path does, or a frame lying
        // across an internal seam is fed by both neighbours and the whole
        // track drifts a frame later each time. The opening segment also
        // takes the frame straddling the range's start; the sample window
        // trims whatever of it belongs to the material before the cut.
        //
        // And the frame before that one, which the window drops whole. A
        // frame of AAC, AC-3 or MP2 is decoded against the one before it,
        // and the decoder's last was the end of the previous range: the
        // opening frame of every range came out mixed with sound the cut
        // had taken away, a click at each seam.
        // A packet with no duration to go by is taken too, as
        // `sound::take_range` takes it: left out, the one the range opens in
        // went missing, a whole frame of sound.
        let claimed = if first_segment {
            (dur <= 0.0 || t + 2.0 * dur > audio.range_in) && t < seg_end
        } else {
            t >= seg.start && t < seg_end
        };
        if claimed {
            writer.audio[audio.track].fed_to = Some(t + dur.max(0.0));
            let mut out = Vec::new();
            if let Some(re) = writer.audio[audio.track].reencoder.as_mut() {
                re.take(
                    &packet,
                    audio.info,
                    src.start_time,
                    audio.window,
                    audio.fades,
                    Some(audio.offset + audio.range_in),
                )?;
                re.drain(&mut out)?;
            }
            for (p, pts) in out {
                writer.push_audio_encoded(audio.track, p, pts)?;
            }
        }
        return Ok(past_end);
    }

    // Open on whichever frame sits nearest the chosen start, so the error is
    // at most half a frame either way rather than a whole frame late. Later
    // segments claim strictly by start time, or the frame straddling an
    // internal seam would be emitted twice.
    //
    // Smart mode does not get to be cleverer here, and the reason is worth
    // recording. Opening on the frame the boundary falls *inside* would lose
    // nothing at all -- but that frame begins before the boundary, so it
    // reaches back into the range before it, where the previous range's own
    // overrunning last frame already is. Two frames cannot share an instant:
    // an MP4 lays its samples end to end, and MPEG-TS rejects a timestamp
    // that goes backwards outright. Keeping a whole number of frames per
    // range and centring the error is the only arrangement that neither
    // overlaps nor accumulates, so it is what every mode uses.
    let claimed = if first_segment {
        t + dur / 2.0 > audio.pick_from && t >= audio.min_start
    } else {
        t >= seg.start
    };
    if !claimed || past_end {
        return Ok(past_end);
    }
    // **One frame stamped ahead inside the range.** A frame whose stamp alone
    // was knocked ahead by a damaged header, but not past the range's end,
    // was written at its stamp, and every frame after it up to that stamp
    // clashed with it and was left out: `--keep 19.5-50` of a broadcast
    // whose frame at 22.0 s is stamped 45.3 s kept 338 of its 1430 sound
    // frames, a stamp 91 ms ahead at a range's head lost four frames. So a
    // frame more than half itself past where the sound reaches, whose next
    // frame is stamped BEFORE it -- the clock going back from this frame
    // alone; by a hair over a frame too, a stamp 22.8 ms ahead of a 21.3 ms
    // AAC frame, whose next frame clashed with it and was left out -- goes
    // down where that next frame says it belongs (end to end where the
    // range has written sound, never over it),
    // as `sound::take_range` lays it; where that is before the range opens,
    // it is passed over as the frame there would be. A real gap is followed
    // by frames that carry on from the frame after it, and every frame of
    // an ordinary recording is stamped after the one before it, a frame
    // sharing its stamp included: neither is asked about, and nothing they
    // write changes. Two frames knocked ahead together are written as before.
    if let Some(next) = next {
        let written = writer.audio[audio.track].end.map(|end| end - audio.offset);
        let reach = written.unwrap_or(audio.range_in);
        if dur > 0.0 && t - reach > dur / 2.0 + 1e-3 && (next <= t - dur / 2.0 || next < t - 1e-3) {
            let at = match written {
                Some(reach) => (next - dur).max(reach),
                None => next - dur,
            };
            if std::env::var("SMARTCUT_DEBUG").is_ok() {
                crate::say!("  sound stamp {t:.4} out of place in range {:.4}-{seg_end:.4}, laid at {at:.4}", seg.start);
            }
            let claimed = if first_segment {
                at + dur / 2.0 > audio.pick_from && at >= audio.min_start
            } else {
                at >= seg.start
            };
            if !claimed {
                return Ok(false);
            }
            t = at;
        }
    }
    // **A dropout counts only up to where the range ends.** An MP4 states the
    // frame before a hole in its sound as long as the hole (a sample lasts
    // until the next one). Where a range ended inside such a hole, the
    // frame's stated length was summed into where the sound reaches (`end`)
    // past the range's own end, and the next range took that for sound
    // already written and opened late by it: `--keep 6.3-9.0 --keep
    // 9.8-17.1` of an `.mp4` whose AAC dropped out from 8.5 s to 9.45 s lost
    // 0.21 s of kept sound at 9.8. So a frame stated past four of its own
    // length counts up to the range's end and no further -- never less than
    // its own length. Held to its own length alone, the next range would
    // open early on sound the cut took away instead. The same rule as
    // [`crate::sound`]'s. Looked at only for a frame stated to run past the
    // range's end, the only one the rule can change: the frame's own length
    // is read from the stream's parameters, an open of its own. Vorbis, whose
    // own length depends on the block before, is left as it is, and so are
    // TrueHD and MLP, whose MP4 samples hold several frames.
    let dur = {
        let range_end = if comes_as_stills(&src.video)
            && !src.video.variable_rate
            && audio.range_out < audio.planned_out - on_a_picture_slack(&src.video)
        {
            audio.range_out
        } else {
            audio.range_out.max(audio.planned_out)
        };
        let stated = packet.duration();
        if stated > 0
            && t + dur > range_end
            && !matches!(audio.info.codec.as_str(), "vorbis" | "truehd" | "mlp")
        {
            let own = writer.own_length(&src.input.url, audio.in_index, &packet);
            if own > 0.0 && dur > 4.0 * own {
                (range_end - t).min(dur).max(own)
            } else {
                dur
            }
        } else {
            dur
        }
    };
    // Trimming the frame that straddles a boundary was tried with
    // AV_PKT_DATA_SKIP_SAMPLES; the MP4 muxer does not act on it, and the
    // skipped samples came back through intact. So a boundary either snaps to
    // a whole audio frame, or -- in smart mode -- the frame it lands inside
    // was re-encoded beforehand with the far side faded out, and stands here
    // in place of the recording's own.
    if writer.audio[audio.track].need_sync {
        if !opens_a_truehd_track(packet.data()) {
            // The frame is not written, but the instant it occupied is still
            // spent: what follows belongs where the recording had it, not a
            // frame earlier. Counting it keeps `end` on the output clock, so
            // the next range measures its drift against where the sound
            // actually reaches -- and, in a transport stream, so the muxer is
            // never handed a timestamp behind the one before it.
            let track = &mut writer.audio[audio.track];
            track.end = Some(track.end.unwrap_or((t + audio.offset).max(0.0)) + dur);
            return Ok(past_end);
        }
        writer.audio[audio.track].need_sync = false;
    }
    let track = &writer.audio[audio.track];
    // Not a patch in the track's shape where the file's track is another's.
    // See [`crate::audio::Mender::fits_patch`].
    let patch = track
        .patches
        .get(&pts)
        .filter(|p| p.after.is_none() || p.after == track.prev)
        .filter(|_| track.mender.as_ref().is_none_or(|m| m.fits_patch(packet.data().unwrap_or(&[]))));
    let patched = patch.is_some();
    let packet = match patch {
        Some(p) => {
            let mut patched = ff::Packet::copy(&p.bytes);
            patched.set_flags(ff::packet::Flags::KEY);
            patched.set_duration(packet.duration());
            patched
        }
        None => track.framed(packet),
    };
    writer.audio[audio.track].prev = Some(pts);
    // A frame the range opens on early, more of it before the range's start
    // than after: claimed only because the sound so far looked short of the
    // pictures (`pick_from`). Where it clashes with what is already written,
    // the track was not short, and the frame is sound the cut took away:
    // left out, it is what the cut asked for, so it is not counted as lost.
    // (Where a Matroska track's lengths were summed in whole milliseconds,
    // every range after the first looked short and opened early this way;
    // the lengths are the frames' own now -- see `dur` above.)
    let cut_away = first_segment && t + dur / 2.0 <= audio.range_in;
    // A frame of another channel count, into a file that describes its
    // track once: written again in the track's shape, or it does not decode.
    // See [`crate::audio::Mender`]. Every other frame goes through it too, so
    // that a run is finished before what follows it is written.
    if let Some(m) = writer.audio[audio.track].mender.as_mut() {
        let data = packet.data().unwrap_or(&[]);
        if !patched && m.off_shape(data) {
            let tag = Mended { at: t + audio.offset, dur, cut_away, duration: packet.duration() };
            let ready = m.take(&src.input.url, audio.in_index, data, t, dur, tag);
            writer.push_mended(audio.track, ready)?;
            return Ok(past_end);
        }
        let ready = m.through(data, t, dur);
        writer.push_mended(audio.track, ready)?;
    }
    writer.push_audio(audio.track, packet, t + audio.offset, dur, cut_away)?;
    Ok(past_end)
}

/// Whether a TrueHD packet is one a track may open on.
///
/// TrueHD carries its format in a *major sync* that recurs through the
/// stream -- every 16 access units in the first streams measured here, and
/// about every 106 ms on the Blu-ray this was measured against later, which
/// is the figure to plan around. Everything between two of them is read
/// against the last one, so a track opening anywhere else is a track whose
/// first frames say nothing about themselves.
///
/// **This is why every kept range waits, not only the first.** A transport
/// stream is forgiving about the file's own opening -- it declares the track
/// in its programme map, and a decoder joining mid-stream waits for the next
/// sync, which is what a decoder joining a broadcast does anyway. A seam is
/// not that. There the decoder is already reading, and a frame from another
/// part of the recording is read against the header it happens to be holding:
/// the restart header stops matching, the matrix count runs past what the
/// format allows, and what comes out is noise or nothing. Measured on a
/// two-track Blu-ray, one seam was worth 79 complaints from the decoder and
/// 76 ms of sound that never arrived. An MP4 cares about the opening as well
/// -- it builds the track's `dmlp` box out of the first packet it is handed,
/// and refuses the file outright when that packet has no sync in it.
///
/// The price either way is up to one sync interval of silence at each seam,
/// which is the smallest price available while the cut lands where the
/// pictures say. Landing it on a sync instead is a question for the planner.
fn opens_a_truehd_track(data: Option<&[u8]>) -> bool {
    // TrueHD's major sync ends in BA and MLP's in BB. The wait is set for
    // both (`joins_at_sync`), and answered for TrueHD alone it never ended
    // on an MLP track: every frame after the first range was left out.
    data.is_some_and(|d| d.len() >= 8 && matches!(d[4..8], [0xF8, 0x72, 0x6F, 0xBA | 0xBB]))
}

/// Emit a caption statement if it falls inside this segment's stretch.
///
/// Returns whether the segment's end has been passed, so the reader can stop
/// once every stream it is gathering has run out.
///
/// A statement carried across a cut is not always the whole story. What is
/// on screen at the moment a range ends stays on screen into the next one,
/// because what would have cleared it lives in the material that was
/// removed. In practice the case this tool exists for does not run into it:
/// a broadcaster who marks a commercial junction marks it by clearing the
/// caption plane, so the statement that opens the next range is the clear
/// itself. Where the marks are absent, a caption can outlive its scene by a
/// line.
///
/// **At a dissolve or a wipe between two reels the caption plane is the
/// incoming reel's from the instant the crossing begins** -- the instant its
/// pictures start to show. One plane cannot show two recordings' lines, and
/// what the crossing leads into is the incoming reel; its statements are
/// carried at their own times from there on, the line it has up at that
/// instant included (see [`read_caption_before`] and where each range opens
/// in [`cut_into`]). So what the outgoing reel sends inside the crossing
/// (`yields_from` on) is not carried: written too, it went out after the
/// incoming reel's earlier statements and pushed them back to its own time
/// -- up to the length of the crossing late, with the outgoing line standing
/// through it. The line the outgoing reel had up when the crossing began
/// stands until the incoming reel's first statement replaces it, as a line
/// up at any range's end does -- and so does what the outgoing reel sends
/// before that statement, its clear among it: held aside here and written
/// where the incoming reel's first range opens. Dropped whole, a line the
/// outgoing reel took down inside the crossing stood until the incoming
/// reel's first line, seconds on where it opens on a silence. A fade to a
/// colour is not a crossing: the two reels' pictures follow one another, and
/// so do their captions.
fn take_caption(
    caption: &CaptionCtx,
    src: &Source,
    seg: &Segment,
    first_segment: bool,
    packet: ff::Packet,
    writer: &mut Writer,
) -> Result<bool> {
    if caption.ttml {
        return take_ttml(caption, src, seg, first_segment, packet, writer);
    }
    let Some(pts) = packet.pts() else {
        return Ok(false);
    };
    let t = pts as f64 * caption.in_tb - src.start_time;
    if t >= seg.end {
        return Ok(true);
    }
    if t >= seg.start {
        if t < caption.yields_from {
            writer.push_caption(caption.track, packet, t + caption.offset)?;
        } else if let Some(track) = writer.captions.get_mut(caption.track) {
            track.yielded.push((t + caption.offset, packet));
        }
    }
    Ok(false)
}

/// Take one document of a 4K recording's subtitles.
///
/// **The times are in the document and the packet has none**, so none of
/// what [`take_caption`] does applies: a recorder stamps these packets with
/// a counter, and the document says `begin` and `end` on the clip's own
/// presentation clock. See [`crate::ttml`].
///
/// So a document is claimed by the segment its beginning falls in -- and one
/// already on screen when the range opened is written by the opening of the
/// range, which reads back for it ([`read_ttml_before`]) -- and what is written is the same document with its times moved onto the
/// output's clock and clipped to the range. A caption that would have run
/// past the end of a range ends with it; a caption that belongs to no kept
/// range is not carried at all.
///
/// At a dissolve or a wipe between two reels the subtitles are the incoming
/// reel's from the instant the crossing begins, as a broadcast's captions are
/// ([`take_caption`]): the outgoing reel's range is cut short, for its
/// documents, where the incoming reel's first one goes up inside the
/// crossing (`range.1`), and the incoming reel's are read from where its
/// pictures start to show ([`read_ttml_crossing`]).
fn take_ttml(
    caption: &CaptionCtx,
    src: &Source,
    seg: &Segment,
    first_segment: bool,
    packet: ff::Packet,
    writer: &mut Writer,
) -> Result<bool> {
    let Some(data) = packet.data() else {
        return Ok(false);
    };
    // Placed as the preview places it: see [`crate::ttml::placed`]. Timed
    // by its own `begin` alone, a document on a clip whose captions' clock
    // had fallen behind the pictures went into the cut up to 12 s before its
    // line, and the last seconds of each range lost theirs.
    let shown = crate::ttml::shown_at(&src.points, packet.position() as i64);
    let Some((begin, _, shift)) = crate::ttml::placed(data, shown, caption.base) else {
        return Ok(false);
    };
    // Claimed by the segment its `begin` falls in -- or, for one sent well
    // ahead of its own time, the segment its bytes are in, which is the only
    // one sure to read them: see [`crate::ttml::decided_at`]. Such a one
    // can begin in the next segment, or past the range's end, which
    // [`write_ttml`] clips it to.
    let decided = crate::ttml::decided_at(begin, shown);
    // Documents arrive in the order they are shown, give or take
    // [`crate::ttml::DECIDED_SPREAD`], so one that begins that far past this
    // segment is the end of what this segment can hold.
    if decided >= seg.end + crate::ttml::DECIDED_SPREAD {
        return Ok(true);
    }
    if decided >= seg.end {
        return Ok(false);
    }
    // One already up when the range opens is the range's opening's to
    // write: see [`read_ttml_before`]. Claimed here, it was only ever the
    // ones inside the seek margin in front of the first segment.
    let claimed = decided >= seg.start || (first_segment && decided >= caption.range.0);
    if !claimed {
        return Ok(false);
    }
    write_ttml(caption, data, begin, shift, writer)?;
    Ok(false)
}

/// Write one TTML document, moved onto the output's clock and clipped to the
/// kept range. `shift` is what puts the document's own times on the
/// recording's clock ([`crate::ttml::placed`]).
fn write_ttml(
    caption: &CaptionCtx,
    data: &[u8],
    begin: f64,
    shift: f64,
    writer: &mut Writer,
) -> Result<()> {
    // The document counts from the clip's presentation start and the cut
    // counts from the file's beginning, so both the window the document is
    // clipped to and the move it is given are put on the document's own
    // clock. What comes out is counted from the first picture of the cut,
    // which is where a file with no playlist in front of it begins.
    let window = (caption.range.0 - shift, caption.range.1 - shift);
    let Some(bytes) = crate::ttml::retimed(data, shift + caption.offset, window) else {
        return Ok(());
    };
    let at = begin.max(caption.range.0) + caption.offset;
    let mut out = ff::Packet::copy(&bytes);
    out.set_flags(ff::packet::Flags::KEY);
    writer.push_caption(caption.track, out, at)
}

/// How far in front of a range to look for a TTML document still on screen
/// when it opens: the preview's look back ([`crate::subs::TTML_LOOKBACK`]),
/// so that a line the editor shows where a range opens is the line the cut
/// carries. A 4K drama's music mark stands for the whole of the music --
/// 38 to 54 s over the opening titles and up to 157 s in the middle of an
/// episode on the recordings measured here -- and with 40 s here a range
/// opening 40 s or more into one went without it.
const TTML_LOOKBACK: f64 = crate::subs::TTML_LOOKBACK;

/// How much of [`TTML_LOOKBACK`] is read at a time, nearest the range
/// first. See [`read_ttml_before`].
const TTML_STEP: f64 = 40.0;

/// One TTML document read in front of a range: placed and decided as
/// [`take_ttml`] places and decides it.
struct TtmlRead {
    begin: f64,
    end: f64,
    shift: f64,
    decided: f64,
    data: Vec<u8>,
}

/// The TTML documents on screen at `until`: begun before it, and not yet
/// ended.
///
/// A document is sent once, when it goes up, so one that a range opens in
/// the middle of was sent before the range -- and before the seek margin
/// the first segment reads from, as often as not. Read here, as the DVD's
/// and the Blu-ray's are (see [`read_subpictures_before`]); until 0.8.4 a
/// line already up when a range began was left out of the cut.
///
/// **Read back a step at a time, and only as far as the last document.** A
/// document is the whole of what is on screen until the next one goes up --
/// the preview shows the last one begun and no other ([`crate::subs`]) -- so
/// once a document begun before `until` has been read, nothing older can be
/// on screen there, and the read stops. Most openings find one in the first
/// [`TTML_STEP`] and read no more than they always did; only an opening in a
/// long music mark, or with no line at all for a minute, reads further, and
/// no further than [`TTML_LOOKBACK`].
fn read_ttml_before(
    src: &Source,
    caption: &CaptionCtx,
    until: f64,
) -> Result<Vec<(f64, f64, Vec<u8>)>> {
    let mut read: Vec<TtmlRead> = Vec::new();
    let mut back = 0.0;
    loop {
        let reach = (back + TTML_STEP).min(TTML_LOOKBACK);
        // The nearest step reads on past `until`, for the documents sent
        // ahead of their time ([`crate::ttml::decided_at`]). Each one
        // further back reads on past where the step after it began --
        // which is in front of `until - back` by up to the seek margin --
        // so that a document between the two is read by one of them.
        let stop = if back > 0.0 {
            until - back + PAST_UNTIL
        } else {
            until
        };
        let whole = until - reach - src.seek_margin <= 0.0;
        if !read_ttml_span(src, caption, until - reach, stop, back > 0.0, &mut read)? {
            break;
        }
        if whole || reach >= TTML_LOOKBACK || read.iter().any(|d| d.begin < until) {
            break;
        }
        back = reach;
    }
    Ok(read
        .into_iter()
        .filter(|d| d.decided < until && d.end > until && d.begin < caption.range.1)
        .map(|d| (d.begin, d.shift, d.data))
        .collect())
}

/// The TTML documents a reel that a dissolve or a wipe opens has to show
/// inside the crossing: the ones on screen at `theirs`, where its pictures
/// start to show, and the ones decided from there to `until`, where its first
/// range begins claiming them ([`take_ttml`]). In the order they go up, by
/// `begin` -- clipped to `caption.range.0`, as [`write_ttml`] places them.
///
/// The same rule as a broadcast's captions at a crossing (see
/// [`take_caption`]): the subtitles are the incoming reel's from the instant
/// the crossing begins. Looked back from where its first range begins
/// instead, its line was held to the crossing's end and a line it put up and
/// took down inside the crossing was lost.
fn read_ttml_crossing(
    src: &Source,
    caption: &CaptionCtx,
    theirs: f64,
    until: f64,
) -> Result<Vec<(f64, f64, Vec<u8>)>> {
    let mut docs = read_ttml_before(src, caption, theirs)?;
    let mut read: Vec<TtmlRead> = Vec::new();
    read_ttml_span(src, caption, theirs, until, false, &mut read)?;
    docs.extend(
        read.into_iter()
            .filter(|d| d.decided >= theirs && d.decided < until)
            .filter(|d| d.end > caption.range.0 && d.begin < caption.range.1)
            .map(|d| (d.begin, d.shift, d.data)),
    );
    let from = caption.range.0;
    docs.sort_by(|a, b| a.0.max(from).total_cmp(&b.0.max(from)));
    Ok(docs)
}

/// Read the TTML documents from `from` (less the seek margin) to `stop`
/// into the front of `read`, leaving out any it holds already. Whether the
/// read happened: a step further back that cannot seek is not read from the
/// front of the file instead.
fn read_ttml_span(
    src: &Source,
    caption: &CaptionCtx,
    from: f64,
    stop: f64,
    further: bool,
    read: &mut Vec<TtmlRead>,
) -> Result<bool> {
    let mut ictx = crate::input::demux(&src.input.url)?;
    if from - src.seek_margin > 0.0 {
        let sought = seek_to(&mut ictx, src, from);
        if further && sought.is_err() {
            return Ok(false);
        }
    }
    // The pictures as the clock, for the reason [`read_subpictures_before`]
    // gives: a track with nothing after the range's start never says so.
    crate::input::keep_with_pictures(&mut ictx, &[caption.in_index]);
    let mut span: Vec<TtmlRead> = Vec::new();
    let mut past_stop = crate::index::PastStop::default();
    for (stream, packet) in ictx.read_packets() {
        if stream.index() != caption.in_index {
            // Past one picture whose time alone is damage: see
            // [`crate::index::PastStop`].
            if let Some(t) = look_back_clock(&stream, &packet, src.start_time) {
                if past_stop.ends(t, stop + PAST_UNTIL, t >= stop + PAST_UNTIL) {
                    break;
                }
            }
            continue;
        }
        let Some(data) = packet.data() else { continue };
        // Placed as [`take_ttml`] places it.
        let shown = crate::ttml::shown_at(&src.points, packet.position() as i64);
        let Some((begin, end, shift)) = crate::ttml::placed(data, shown, caption.base) else {
            continue;
        };
        // Decided as [`take_ttml`] decides it. One sent well ahead of its
        // time whose bytes are in front of the range is this read's to
        // write even where it begins inside the range: the first segment's
        // read starts a second or so in front of the range and may well be
        // past its bytes. Its time stays its own (see [`write_ttml`]).
        let decided = crate::ttml::decided_at(begin, shown);
        if decided >= stop + crate::ttml::DECIDED_SPREAD {
            break;
        }
        // Two steps overlap, and what both read is the same document.
        if read.iter().any(|d| d.begin == begin && d.data == data) {
            continue;
        }
        span.push(TtmlRead {
            begin,
            end,
            shift,
            decided,
            data: data.to_vec(),
        });
    }
    // In the order they were sent: a step further back read older ones.
    span.append(read);
    *read = span;
    Ok(true)
}

/// Caption packets with the times they were sent at, on the recording's
/// clock. See [`read_caption_before`].
type Sent = Vec<(f64, ff::Packet)>;

/// How far in front of a range to look for an ARIB caption still on screen
/// when it opens. A broadcaster's line stands for a few seconds; a minute's
/// look back would cost a minute's read at every range for the rare line
/// that stands longer than this.
const CAPTION_LOOKBACK: f64 = 30.0;

/// The ARIB caption statements on screen at `until`, as the packets that
/// sent them, in the order they were sent.
///
/// A statement is sent once, when the line goes up, and stands until the
/// next one replaces or clears it -- so a range that opens in the middle of
/// a line has the statement that put it there in front of it, outside every
/// segment, and [`take_caption`] claims only what is sent inside one. Up to
/// 0.8.23 the line was left out: up to several seconds of caption at every
/// range's opening, while the editor's preview (which looks back) showed it.
/// Read as the preview reads it ([`crate::caption::left_up`]): the last
/// statement of each language before `until` that writes something and has
/// not been cleared by then. A bare reset -- what a broadcaster that marks
/// its junctions sends just before one -- writes nothing, so a cut on a
/// junction is given nothing here.
///
/// A line the statement takes down after its own wait (`TIME`) is written
/// with what is left of the wait ([`crate::caption::waited`]); one paced
/// in any other shape is not carried, since written again at the opening
/// it would run its clock again from the start.
/// With a statement goes the last management data before it, which is what
/// tells a receiver the languages; the next one may be seconds into the
/// range.
///
/// And, second, every packet of the stream sent from `until` up to
/// `through`, with its time, as [`take_caption`] would have carried it: the
/// statements a reel sends inside the crossing that opens it, which no
/// segment of its own reads (see [`take_caption`]). Nothing where `through`
/// is `until`, which is every range but a reel's first after a dissolve or a
/// wipe.
fn read_caption_before(
    src: &Source,
    caption: &CaptionCtx,
    until: f64,
    through: f64,
) -> Result<(Vec<ff::Packet>, Sent)> {
    let through = through.max(until);
    // **Nothing of the recording before a join of recordings put end to
    // end** ([`crate::restamp::cat_of`]): its last line was on screen in
    // another recording, and the next one's receiver had shown nothing yet.
    // Looked back past the join, a range opening on the second recording's
    // first picture of a `cat` of two broadcast recordings went out with the
    // first one's last caption up until the second's first statement. A
    // recorder's seam joins one programme, and is looked back over as always.
    let last_join = src.input.found_joined().and_then(|_| src.joins.iter().rfind(|j| j.time <= until));
    let mut from_byte = last_join.map(|j| j.at);
    // **Except where the two are one channel whose recordings overlapped**
    // (`ends` in front of `time`: [`crate::restamp::Restamp::seams`]). There
    // the recording before holds the broadcast up to where the one after
    // began, and a line it put up just before that was on screen where a
    // range opening in the one after begins: left out, a cut of such a
    // `cat` opening a second into the later recording had no caption until
    // its next statement, while the same place cut from one recording of the
    // channel had the line. So the one before is looked back over too, up
    // to the instant the one after began, each of its statements moved onto
    // the later recording's clock by the overlap -- the same instant of the
    // broadcast -- and nothing of the recording in front of it.
    //
    // **Up to where the earlier one stops (`ends`), as the preview has it,
    // not where the later one's bytes begin.** A statement is stamped with
    // when it goes up, a few tenths of a second after it is sent: one sent
    // just before the later recording's first byte, stamped just after the
    // instant that recording began, is in the earlier recording only. Left
    // out by its stamp, a range opening just after a 4.7 s overlap's hole
    // went out with the line that statement had replaced (2.5 s of the
    // previous sentence) where the one recording of the channel, and the
    // editor's preview, had the new one. What both recordings hold of the
    // stretch in front of the later one's first entry point is read from
    // each, the same statement at the same instant, and kept once.
    let mut overlapped: Option<(u64, f64, f64, f64)> = None;
    if let Some(j) = last_join.filter(|j| j.ends < j.time) {
        let fd = src.video.frame_duration();
        let first = src.points.iter().find(|p| p.time >= j.time - fd / 2.0).map(|p| p.time);
        // Where `crate::assemble` moved `ends`: onto the later recording's
        // first entry point, on the earlier one's clock.
        let shift = first.map_or(j.time - j.ends, |f| f - j.ends);
        if shift.is_finite() && shift > 0.0 {
            from_byte = src.joins.iter().filter(|k| k.at < j.at).map(|k| k.at).next_back();
            overlapped = Some((j.at, shift, j.time, j.ends + shift));
        }
    }
    let mut ictx = crate::input::demux(&src.input.url)?;
    // Failing to look back costs the line, not the cut: see
    // [`read_subpictures_before`].
    // Near the head `seek_to` decides: it leaves the open where it is,
    // except on the files whose open lost part of the head (see
    // [`read_subpictures_before`]).
    //
    // Where the look-back reaches into the recording before an overlap
    // join, as far back in that recording as in the broadcast: aimed on the
    // joined clock, it landed in the stretch the later recording holds again
    // and read none of what the earlier one sent before it.
    let back = overlapped.map_or(0.0, |(_, shift, began, _)| if until - CAPTION_LOOKBACK < began { shift } else { 0.0 });
    if seek_to(&mut ictx, src, until - CAPTION_LOOKBACK - back).is_err() {
        return Ok(Default::default());
    }
    crate::input::keep_with_pictures(&mut ictx, &[caption.in_index]);
    let mut sent: Sent = Vec::new();
    // One reader of the format per language, as a receiver keeps one.
    let mut layouts: std::collections::HashMap<u8, crate::caption::Layout> =
        std::collections::HashMap::new();
    // Per language: the packet whose statement is up, with when it was sent.
    let mut up: std::collections::BTreeMap<u8, (f64, ff::Packet)> = Default::default();
    let mut management: Option<(f64, ff::Packet)> = None;
    let mut past_stop = crate::index::PastStop::default();
    for (stream, packet) in ictx.read_packets() {
        if stream.index() != caption.in_index {
            // Past one picture whose time alone is damage: see
            // [`crate::index::PastStop`].
            if let Some(t) = look_back_clock(&stream, &packet, src.start_time) {
                if past_stop.ends(t, through + PAST_UNTIL, t >= through + PAST_UNTIL) {
                    break;
                }
            }
            continue;
        }
        // Timed as [`take_caption`] times it; one with no time (a crawl's)
        // is not carried there either.
        let Some(pts) = packet.pts() else { continue };
        let mut t = pts as f64 * caption.in_tb - src.start_time;
        if let Some((at, shift, _, stops)) = overlapped {
            if u64::try_from(packet.position()).is_ok_and(|p| p < at) {
                // The recording before the join: only what it put up before
                // it stops, at that instant of the broadcast.
                if t + shift >= stops {
                    continue;
                }
                t += shift;
            }
        }
        if t >= through {
            break;
        }
        if t >= until {
            // Once, where both recordings of an overlap hold it: the
            // statement read from the one before (moved onto the later
            // one's clock) and from the one after, at the same instant of
            // the broadcast, went into the crossing twice.
            let again = overlapped.is_some()
                && sent.iter().any(|(at, p)| (at - t).abs() < 1e-3 && p.data() == packet.data());
            if !again {
                sent.push((t, packet));
            }
            continue;
        }
        if from_byte.is_some_and(|at| u64::try_from(packet.position()).is_ok_and(|p| p < at)) {
            continue;
        }
        let Some(data) = packet.data() else { continue };
        let mut said: Vec<(u8, Option<crate::caption::Left>)> = Vec::new();
        let mut manages = false;
        crate::caption::data_groups(data, |id, body| {
            if !crate::caption::is_statement(id) {
                manages = true;
                return;
            }
            let language = id & 0x0F;
            let layout = layouts.entry(language).or_default();
            said.push((language, crate::caption::left_up(layout, body, until - t)));
        });
        if manages && said.is_empty() {
            management = Some((t, packet.clone()));
        }
        // Written again with what is left of its wait, as the preview shows
        // it for what is left. The packet's bytes are carried one way only:
        // where one language of it waits and another stands, both are the
        // shortened bytes (which leave the standing one's statement as it
        // was). Carried as sent for the standing one as well, the packet went
        // out twice and the second put the waiting line back up for its
        // whole wait.
        let shortened = said
            .iter()
            .any(|(_, left)| matches!(left, Some(crate::caption::Left::Waits)))
            .then(|| crate::caption::waited(data, until - t))
            .flatten()
            .map(|bytes| {
                let mut p = ff::Packet::copy(&bytes);
                p.set_pts(packet.pts());
                p.set_flags(packet.flags());
                p
            });
        for (language, left) in said {
            use crate::caption::Left;
            let carried = match left {
                None => continue,
                Some(Left::Standing) => Some(shortened.clone().unwrap_or_else(|| packet.clone())),
                Some(Left::Waits) => shortened.clone(),
                Some(Left::Nothing | Left::Timed) => None,
            };
            match carried {
                Some(p) => up.insert(language, (t, p)),
                None => up.remove(&language),
            };
        }
    }
    let mut carried: Vec<(f64, ff::Packet)> = Vec::new();
    for (t, packet) in up.into_values() {
        // One packet can carry the statements of two languages.
        if !carried.iter().any(|(at, p)| *at == t && p.data() == packet.data()) {
            carried.push((t, packet));
        }
    }
    if carried.is_empty() {
        return Ok((Vec::new(), sent));
    }
    carried.sort_by(|a, b| a.0.total_cmp(&b.0));
    if let Some(m) = management {
        carried.insert(0, m);
    }
    Ok((carried.into_iter().map(|(_, p)| p).collect(), sent))
}

/// Take one packet of a graphics stream: give it to the plane, and carry the
/// display set it completes if the whole of that set falls inside this
/// segment's stretch.
///
/// Returns whether the segment's end has been passed, as [`take_caption`]
/// does.
///
/// Every packet is fed to the plane, carried or not. The ones before the
/// segment begins are how the plane knows which subtitle is on screen when
/// it does -- which is the question the opening of a range turns on -- and
/// the ones inside it leave the plane knowing what is on screen at the end.
///
/// A set is carried whole or not at all. One that straddles the end of a
/// range is simply not carried: its pieces would arrive without the
/// composition that gives them meaning, and what it would have shown is put
/// up by the next range's opening instead.
fn take_graphics(
    graphics: &GraphicsCtx,
    src: &Source,
    seg: &Segment,
    packet: ff::Packet,
    writer: &mut Writer,
) -> Result<bool> {
    let Some(pts) = packet.pts() else {
        return Ok(false);
    };
    let at = |stamp: i64| stamp as f64 * graphics.in_tb - src.start_time;
    let t = at(pts);
    let dts = packet.dts().map_or(t, at);
    // When this packet *arrives*, which is the earlier of the two times it
    // carries and not the one it is shown at. A display set is sent a
    // fraction of a second before it appears -- the picture first, the
    // composition that puts it up last -- so the first packet of a set is
    // the one whose presentation time is furthest ahead. Judged by that, a
    // reader stops on the packet that opens the last set it should have
    // carried, and the set is lost between two segments: this one never
    // finished it, and the next one starts inside it.
    let arrives = t.min(dts);
    let plane = &mut writer.graphics[graphics.track].plane;
    // Past the end, and not in the middle of anything: the segment is done
    // with this stream. A set that *is* part-read runs on past the end
    // instead, because this read is the only one that will ever hold all of
    // it -- the next segment starts inside the set, misses the composition,
    // and throws the rest away. The bound is there for a recording that
    // sends a composition and never ends it.
    if arrives >= seg.end && (!plane.building() || arrives >= seg.end + TRAIL) {
        return Ok(true);
    }
    // What was on screen before this set, for when the set turns out to be
    // one this range does not carry -- see below.
    if !plane.building() {
        let was = plane.clone();
        writer.graphics[graphics.track].before_set = Some(was);
    }
    let plane = &mut writer.graphics[graphics.track].plane;
    let held = crate::pgs::Held {
        pts: t,
        dts,
        data: packet.data().unwrap_or(&[]).to_vec(),
    };
    let set = plane.feed(held);
    if let Some(set) = set {
        // Where the set began is where it is claimed: one that opened before
        // this segment did belongs to whatever came before, and one that
        // opened inside it belongs here however far past the end it runs.
        let opened = set
            .iter()
            .map(|h| h.pts.min(h.dts))
            .fold(f64::INFINITY, f64::min);
        // Except past the end of the range. A set begins to be decoded 2 to
        // 70 ms before it is shown, and one shown just after the range ended
        // was carried and landed after the clear that ends the range: the
        // line it put up stood into whatever came next.
        let shown = set.iter().map(|h| h.pts).fold(f64::NEG_INFINITY, f64::max);
        if (seg.start..seg.end).contains(&opened) && shown < graphics.ends {
            for held in &set {
                writer.push_graphics(graphics.track, held, graphics.offset, false)?;
            }
        } else if shown >= graphics.ends {
            // Not carried, so not what is on screen at the range's end
            // either: the plane goes back to how it stood before the set.
            // Left fed, a set shown just after the range that takes the
            // subtitle down told the range's end there was nothing up to
            // take down -- and on a pressed disc, whose clears sit exactly on
            // a picture and are decoded a few milliseconds ahead of it, an
            // OUT on the picture a line goes off on left that line up into
            // the next range, or to the end of the file. The same as
            // `read_graphics_before` does with a set shown after its range
            // opens.
            let track = &mut writer.graphics[graphics.track];
            if let Some(was) = track.before_set.take() {
                track.plane = was;
            }
        }
    }
    // Done only once the set in hand is whole. Saying so a packet early is
    // how the reader stops in the middle of one.
    Ok(arrives >= seg.end && !writer.graphics[graphics.track].plane.building())
}

/// **A reel whose codec keeps its configuration in the stream's record, and
/// whose record is not the master's.** Its pictures are copied under the
/// master's record, the only one the output has, and decoded by it: two Ut
/// Video recordings cut into different numbers of slices (`-slices 8`
/// against libavcodec's own count, or the Windows codec's count by cores)
/// joined into one file had every picture of the second "Incorrect slice
/// size", and an FFV1 recording made with `-slices 16` joined onto one made
/// with the default lost every picture the same way, silently. Written
/// afresh in the master's shape they are what they were: both codecs are
/// lossless. What is said in the note, or `None` where the reel's record
/// decodes its pictures as the master's does.
fn record_unlike(master: &Source, reel: &Source) -> Option<&'static str> {
    let codec = master.video.codec.as_str();
    if reel.video.codec != codec || !matches!(codec, "utvideo" | "ffv1") {
        return None;
    }
    let record = |s: &Source| -> Option<Vec<u8>> {
        let (ictx, index) = open_input(&s.input.url).ok()?;
        let params = ictx.stream(index)?.parameters();
        // SAFETY: the stream's own record, read while its demuxer is open.
        Some(unsafe {
            let p = params.as_ptr();
            if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize).to_vec()
            }
        })
    };
    let (ours, theirs) = (record(master)?, record(reel)?);
    match codec {
        // Its version and the format it was made from (bytes 0..8) are only
        // said; the frame header's size and the flags -- slices, compression,
        // interlacing -- are what the decoder goes by.
        "utvideo" if ours.get(8..16) != theirs.get(8..16) => {
            Some("the Ut Video record (slices, compression or interlacing) differs")
        }
        "ffv1" if ours != theirs => Some("the FFV1 record (slices, coder or tables) differs"),
        _ => None,
    }
}

fn open_input(path: &str) -> Result<(crate::input::Demux, usize)> {
    let ictx = crate::input::demux(&path)?;
    let index = crate::input::main_pictures(&ictx)
        .ok_or_else(|| anyhow!("no video stream"))?
        .index();
    Ok((ictx, index))
}

/// **A palette recording's palette, which only its first packet carries.**
/// QuickTime's and AVI's palette pictures (`raw ` or `qtrle` at 8 bits or
/// fewer, an 8-bit `.avi`) keep their palette in the stream's header, and
/// libavformat hands it on once, as `AV_PKT_DATA_PALETTE` on the first
/// packet read after the open. The muxers take it from there. A copy that
/// opens anywhere but the head seeks past that packet, so the output was
/// written with no palette and played in colours the recording never had.
///
/// Read off an opening of its own (the copy's own read may not seek at all
/// from the head, and must not lose its first packets to this one), and
/// only where there can be one: a stream of eight bits a pixel or fewer (33
/// to 40 are QuickTime's greys), or one libav already calls a palette.
/// Every other recording opens and reads nothing more.
fn head_palette(ictx: &ff::format::context::Input, path: &str, video: usize) -> Option<Vec<u8>> {
    let par = ictx.stream(video)?.parameters();
    // SAFETY: the parameters belong to a stream of the open context.
    let (bits, format) = unsafe { ((*par.as_ptr()).bits_per_coded_sample, (*par.as_ptr()).format) };
    drop(par);
    if !(matches!(bits, 1..=8 | 33..=40) || format == ff::ffi::AVPixelFormat::AV_PIX_FMT_PAL8 as i32) {
        return None;
    }
    let mut head = crate::input::demux(path).ok()?;
    // The first picture, which is at most a few packets in.
    for (stream, packet) in head.read_packets().take(64) {
        if stream.index() == video {
            return packet_palette(&packet);
        }
    }
    None
}

// What [`head_palette`] reads off the head and puts back on the copy's first
// picture, one helper for the cut and the preview's decoders alike.
use crate::preview::{give_palette, packet_palette};

/// The streams a segment's read takes anything from: the pictures, the sound,
/// the captions, the graphics and a DVD's subpictures. See
/// [`crate::input::keep_only`] for what is gained by switching the rest off.
///
/// **What it keeps rather than what it drops.** A DVD's subpictures are
/// matched on what the stream *is*, and those streams may not exist until
/// the demuxer has read a long way in -- so they are named here by codec,
/// and one that only turns up later is never switched off at all, having not
/// been there to switch off. They are kept whether this cut carries them or
/// not: there are a handful of them and only on a DVD, and a stream left on
/// costs nothing where nothing asks for it.
fn segment_streams(ictx: &crate::input::Demux, ctx: &SegmentCtx, ist: usize) -> Vec<usize> {
    let mut keep = vec![ist];
    keep.extend(ctx.audio.iter().map(|a| a.in_index));
    keep.extend(ctx.captions.iter().map(|c| c.in_index));
    keep.extend(ctx.graphics.iter().map(|g| g.in_index));
    keep.extend(
        ictx.streams()
            .filter(|s| s.parameters().id() == ff::codec::Id::DVD_SUBTITLE)
            .map(|s| s.index()),
    );
    keep
}

/// Which of a segment's graphics tracks the read starts out done with.
///
/// A DVD's subtitles converted on their way into the cut are written on a
/// graphics track that no stream of the recording feeds -- its packets come
/// in as subpictures (see [`convert_subpicture`]) -- so nothing would ever
/// say that track had run past the segment, and every segment read on to
/// [`TRAIL`] waiting for it.
fn graphics_read(ctx: &SegmentCtx) -> Vec<bool> {
    ctx.graphics.iter().map(|g| g.in_index == usize::MAX).collect()
}

/// Write the audio of a finished cut out on its own, as an elementary stream.
///
/// The chain a broadcast recording usually goes down -- index, encode the
/// video, mux the two back together -- wants the audio as a bare ADTS file,
/// and the demuxers that produce one are a weak link: one was seen writing a
/// header claiming Main profile at 88.2 kHz with no channels, from a stream
/// that plainly says LC, 48 kHz, stereo. Writing it here removes that step.
///
/// Reads back what was just written rather than cutting again, so the file
/// beside the video is by construction the audio that is *in* the video.
///
/// Frames that arrive framed already are written as they are, headers and
/// all, so an MPEG-2 AAC recording stays MPEG-2 AAC without anything being
/// said. `aac` only reaches the frames this has to frame itself, which is
/// what audio taken back out of an MP4 amounts to.
pub fn write_audio_es(cut: &str, output: &str, aac: AacVersion) -> Result<usize> {
    let ours = !std::path::Path::new(output).exists();
    let done = write_one_track_out(cut, output, aac);
    // Only a file this made: one that was there before the run is somebody's.
    if done.is_err() && ours {
        // What a refused stream leaves behind is a nought-byte file with an
        // `.aac` on the end of it, which reads as an AAC stream and is not
        // one. Worse than no file at all, and this is the only place that
        // knows it is not wanted.
        let _ = std::fs::remove_file(output);
    }
    done
}

fn write_one_track_out(cut: &str, output: &str, aac: AacVersion) -> Result<usize> {
    crate::init()?;
    crate::input::refuse_url_output(output)?;
    let mut ictx = crate::input::demux(&cut)?;
    // The cut's first sound track, which is the one the command line asks
    // about before the cut (`--audio-es` is declined unless that one is AAC)
    // and the one the editor plays. libav's "best" is the widest instead: a
    // cut keeping an AAC stereo track first and an AC-3 5.1 one after it had
    // the AC-3 handed to the ADTS muxer, which refused it.
    let ist = ictx
        .streams()
        .find(|s| s.parameters().medium() == ff::media::Type::Audio)
        .ok_or_else(|| anyhow!("{cut} has no audio to write out"))?;
    let index = ist.index();
    let params = ist.parameters();
    let in_tb = ist.time_base();
    // Said in words rather than as the muxer's "Invalid argument", for a cut
    // whose first track turned out not to be AAC after all (one left out as
    // silent in the ranges kept, say).
    if params.id() != ff::codec::Id::AAC
        && std::path::Path::new(output)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("aac"))
    {
        bail!(
            "the cut's first sound track is {}, not AAC, so it cannot be written out as {output}",
            params.id().name()
        );
    }

    let mut octx = ff::format::output(&*crate::input::as_output(output)).map_err(|e| anyhow!("{output}: {e}"))?;
    {
        let mut ost = octx.add_stream(ff::encoder::find(ff::codec::Id::None))?;
        ost.set_parameters(params);
        ost.set_time_base(in_tb);
        unsafe {
            (*ost.parameters().as_mut_ptr()).codec_tag = 0;
        }
    }
    let mut muxer_opts = ff::Dictionary::new();
    if octx.format().name().contains("adts") && aac == AacVersion::Mpeg2 {
        muxer_opts.set("write_mpeg2", "1");
    }
    octx.write_header_with(muxer_opts)?;
    let out_tb = octx
        .stream(0)
        .ok_or_else(|| anyhow!("no output stream"))?
        .time_base();

    let mut written = 0usize;
    let mut packets = ictx.read_packets();
    for (stream, mut packet) in packets.by_ref() {
        if stream.index() != index {
            continue;
        }
        packet.rescale_ts(in_tb, out_tb);
        packet.set_stream(0);
        packet.set_position(-1);
        packet.write(&mut octx)?;
        written += 1;
    }
    packets.finished()?;
    octx.write_trailer()?;
    Ok(written)
}

/// The PIDs and service number a transport stream was carrying.
struct TsLayout {
    pmt_pid: i32,
    first_pid: i32,
    service_id: i32,
}

/// The muxer for `output` -- by its name, or the one `format` names -- with
/// nothing done to the file yet: what `ff::format::output` (`output_as`)
/// gives, less the `avio_open` that creates the file, which empties one
/// that is there. See [`open_file`].
///
/// **A refusal comes before the file is touched.** Opened first, every
/// "cannot hold" the writer says once it can ask the muxer -- a `.flac`
/// asked to hold AAC, an encoder that will not open -- was said over a
/// file it had already emptied: `--sound-only -o existing.flac` of a
/// broadcast's AAC left nought bytes where the file had been.
pub(crate) fn unopened(output: &str, format: Option<&str>) -> Result<ff::format::context::Output> {
    let named = std::ffi::CString::new(&*crate::input::as_output(output))
        .map_err(|_| anyhow!("{output}: the name holds a NUL"))?;
    let format = format
        .map(std::ffi::CString::new)
        .transpose()
        .map_err(|_| anyhow!("{output}: the format name holds a NUL"))?;
    unsafe {
        let mut ps = std::ptr::null_mut();
        let err = ff::ffi::avformat_alloc_output_context2(
            &mut ps,
            std::ptr::null_mut(),
            format.as_ref().map_or(std::ptr::null(), |f| f.as_ptr()),
            named.as_ptr(),
        );
        if err < 0 || ps.is_null() {
            return Err(anyhow!("{output}: {}", ff::Error::from(err.min(-1))));
        }
        Ok(ff::format::context::Output::wrap(ps))
    }
}

/// Create (or empty) the file an [`unopened`] muxer writes, as
/// `ff::format::output` would have at the start. Called right before the
/// header is written, once nothing is left to refuse.
pub(crate) fn open_file(octx: &mut ff::format::context::Output, output: &str) -> Result<()> {
    let named = std::ffi::CString::new(&*crate::input::as_output(output))
        .map_err(|_| anyhow!("{output}: the name holds a NUL"))?;
    unsafe {
        let ps = octx.as_mut_ptr();
        if !(*ps).pb.is_null() {
            return Ok(());
        }
        let err = ff::ffi::avio_open(&mut (*ps).pb, named.as_ptr(), ff::ffi::AVIO_FLAG_WRITE);
        if err < 0 {
            return Err(anyhow!("{output}: {}", ff::Error::from(err)));
        }
    }
    Ok(())
}

/// Whether the output is Blu-ray's own shape of transport stream.
///
/// The two differ in the framing -- a `.m2ts` puts four bytes of arrival
/// time in front of every packet -- and in the numbering: see [`Pids`].
///
/// By the name's ending as libavformat reads it ([`crate::carry::extension`]):
/// a file named just `.m2ts` is written as one.
fn writing_m2ts(path: &str) -> bool {
    crate::carry::extension(path) == "m2ts"
}

/// Whether the output is a clip in a disc's folder, `BDAV/STREAM/00001.m2ts`,
/// as [`crate::bdav::prepare`] names them.
fn onto_a_disc(path: &str) -> bool {
    let p = std::path::Path::new(path);
    let name = |q: Option<&std::path::Path>| {
        q.and_then(|q| q.file_name()).and_then(|n| n.to_str()).map(str::to_ascii_uppercase)
    };
    writing_m2ts(path)
        && name(p.parent()).as_deref() == Some("STREAM")
        && name(p.parent().and_then(|q| q.parent())).as_deref() == Some("BDAV")
}

/// Whether the output is a transport stream, in either of the two shapes one
/// is written in.
///
/// Asked for a `.m2ts`, libavformat writes Blu-ray's own framing: the same
/// packets with four bytes of arrival time in front of each. The recording's
/// own tables go into that as they go into a `.ts` -- the pass that puts
/// them back reads whichever framing it finds -- which is what lets a cut be
/// written straight onto a disc. See [`crate::bdav`].
///
/// By the name's ending as libavformat reads it, as [`writing_m2ts`]: a file
/// named just `.ts` is a transport stream to the muxer, and was judged here
/// not to be one.
fn writing_ts(path: &str) -> bool {
    matches!(
        crate::carry::extension(path).as_str(),
        "ts" | "m2ts" | "mts" | "m2t"
    )
}

/// Which account of itself a cut carries where the caller has not said.
///
/// There are two honest answers and the file name picks between them,
/// because what is being written decides which is right.
///
/// A Blu-ray clip is a partial transport stream. That is not a preference;
/// it is what the format is, and it is what a recorder's own disc and every
/// authoring tool's disc carries -- one selection information table and
/// none of the tables that describe a live multiplex. So a `.m2ts` -- the
/// standalone one as much as the one being written onto a disc -- gets
/// [`crate::si::Tables::Partial`]. It is the same test the framing is
/// chosen by ([`writing_m2ts`]), because it is the same question: this is
/// the shape a disc's stream is written in.
///
/// Everything else is a file, and the software that opens one reads the
/// broadcast's own tables. A player shows the programme name, the station
/// and the clock out of EIT, SDT and TOT, on the PIDs a broadcast puts them
/// on; handed a cut that says all of it in a SIT instead, it finds nothing
/// and shows nothing. The standards' answer to "what is a recording" is the
/// partial stream, but nothing downstream of here asks that question -- so a
/// `.ts` gets [`crate::si::Tables::Broadcast`], and `--tables partial` is
/// how to ask for the other one anyway.
///
/// Anything that is not a transport stream at all ignores the answer.
pub fn tables_for(output: &str, asked: Option<crate::si::Tables>) -> crate::si::Tables {
    asked.unwrap_or(if writing_m2ts(output) {
        crate::si::Tables::Partial
    } else {
        crate::si::Tables::Broadcast
    })
}

/// Whether a cut written here can hold the recording's data broadcast.
///
/// Three things have to be true together, and this is the one place that
/// says so -- the run that writes the cut and the run that tells the user
/// what is going into it both ask here, because a summary that promises a
/// carousel the cut does not carry is worse than no summary.
///
/// It has to be a transport stream, since nothing else has a PID to put one
/// on. Its tables have to be the recording's own, since the carousel is
/// written by the pass that puts those back and by nothing else. And it must
/// not be Blu-ray's own framing: a disc's stream carries pictures, sound and
/// subtitles, and neither a clip index nor a player has anywhere to put the
/// pages behind the d button. See [`crate::carousel`].
pub fn can_carry_data_broadcast(output: &str, tables: Option<crate::si::Tables>) -> bool {
    writing_ts(output)
        && !writing_m2ts(output)
        && tables_for(output, tables) != crate::si::Tables::Muxer
}

/// Read the layout off the input, when the input is a transport stream at all.
///
/// The video's own PID is the starting point, not the lowest PID in the file:
/// a broadcast recording carries service tables as streams too, and their
/// PIDs sit below the range a muxer will accept. The muxer numbers the
/// streams it writes from here in the order they were added, so the video
/// keeps its PID and the audio lands beside it.
fn ts_layout(ictx: &ff::format::context::Input, video_index: usize) -> Option<TsLayout> {
    // What the mpegts muxer will take; anything else is left to its defaults.
    const PID_MIN: i32 = 0x0020;
    const PID_MAX: i32 = 0x1FFA;
    unsafe {
        let ic = ictx.as_ptr();
        let iformat = (*ic).iformat;
        if iformat.is_null() || (*iformat).name.is_null() {
            return None;
        }
        let name = std::ffi::CStr::from_ptr((*iformat).name).to_string_lossy();
        if !name.contains("mpegts") {
            return None;
        }
        let video_pid = ictx.stream(video_index).map(|s| s.id()).unwrap_or(0);
        let first_pid = if (PID_MIN..=PID_MAX).contains(&video_pid) {
            video_pid
        } else {
            0
        };
        // The service this recording is of, which is the one whose map names
        // the pictures. A recorder that keeps the multiplex's own PAT names
        // the neighbouring services too, and the first of them is as likely
        // to be one that was never recorded as the one that was -- taking it
        // would label the output with somebody else's service number.
        let programs: &[*mut ff::ffi::AVProgram] = if (*ic).nb_programs > 0 {
            std::slice::from_raw_parts((*ic).programs, (*ic).nb_programs as usize)
        } else {
            &[]
        };
        // The first is the answer only when none of them names the video,
        // which is a container that groups its streams some other way.
        let mut ours = programs.first().copied();
        for &p in programs {
            let n = (*p).nb_stream_indexes as usize;
            let in_it: &[u32] = if n > 0 {
                std::slice::from_raw_parts((*p).stream_index, n)
            } else {
                &[]
            };
            if in_it.contains(&(video_index as u32)) {
                ours = Some(p);
                break;
            }
        }
        let (mut pmt_pid, service_id) = match ours {
            Some(p) => ((*p).pmt_pid, (*p).id),
            None => (0, 0),
        };
        // The muxer's own range for the map, which is the streams' range: a
        // map on 0x0010-0x001F is a PID it will not take, and handed one it
        // stops the cut with "Numerical result out of range".
        if !(PID_MIN..=PID_MAX).contains(&pmt_pid) {
            pmt_pid = 0;
        }
        // The muxer hands out PIDs in a run from `first_pid`; a PMT sitting
        // inside that run would be written over.
        if first_pid > 0 && (first_pid..first_pid + 8).contains(&pmt_pid) {
            pmt_pid = 0;
        }
        Some(TsLayout {
            pmt_pid,
            first_pid,
            service_id: if (1..=0xFFFF).contains(&service_id) {
                service_id
            } else {
                0
            },
        })
    }
}

/// The bytes of the clip one segment's pictures come out of.
///
/// **A stretch is told from the one beside it by where it is in the file, not
/// by when it plays.** Where a stretch begins is read off an index that
/// understates it at both ends -- see [`crate::disc`] -- so two stretches can
/// overlap by a fraction of a second on the joined clock, and on one recorder
/// clip measured here they overlap by 0.46 of one. A packet's time then says
/// nothing about which of the two wrote it; its position says exactly.
///
/// A segment never spans a seam, because [`crate::plan::plan_on`] cuts at
/// them, so the stretch is the one this segment's times fall in and what
/// comes back is that stretch's first and last byte. `None` either side where
/// there is no seam that way, which for an ordinary recording is both.
fn stretch_bytes(
    src: &Source,
    seg: &Segment,
    tol: f64,
) -> (Option<crate::restamp::Seam>, Option<u64>) {
    let floor = src
        .joins
        .iter()
        .copied()
        .filter(|j| j.time <= seg.start + tol)
        .next_back();
    let wall = src
        .joins
        .iter()
        .find(|j| j.time >= seg.end - tol)
        .map(|j| j.at);
    (floor, wall)
}

/// Put the read where a segment begins, and never in front of the stretch
/// that segment belongs to.
///
/// **A time on the far side of a seam cannot be seeked to as a time.**
/// libavformat searches a transport stream by reading timestamps at byte
/// positions, which works only while the times climb with the bytes. Over a
/// seam they do not: the stretches can overlap, and the search then settles
/// past the entry point it was asked for -- which the copy reads, rightly, as
/// a seek that overshot, and the cut stops. It stopped on a whole recording
/// here, every time.
///
/// So where the landing would fall in front of the seam, the seam's own byte
/// is seeked to instead. That is where the stretch begins, so the read picks
/// up ahead of the entry point with none of the stretch before it in the way.
fn seek_into(
    ictx: &mut crate::input::Demux,
    src: &Source,
    time: f64,
    floor: Option<crate::restamp::Seam>,
) -> Result<()> {
    if let Some(seam) = floor.filter(|_| src.byte_seekable) {
        if time - src.seek_margin < seam.time {
            // Stream index -1 with AVSEEK_FLAG_BYTE means the timestamp is a
            // byte offset. See [`crate::index`], which seeks the same way.
            let placed = unsafe {
                ff::ffi::av_seek_frame(
                    ictx.as_mut_ptr(),
                    -1,
                    seam.at as i64,
                    ff::ffi::AVSEEK_FLAG_BYTE,
                ) >= 0
            };
            if placed {
                return Ok(());
            }
        }
    }
    seek_to(ictx, src, time)
}

/// Whether a picture read after a seek may go to the decoder yet.
///
/// **Nothing before the read's first key picture is decoded.** A seek lands
/// ahead of the entry point it aimed at, and the pictures between are the
/// tail of a GOP whose start was skipped: nothing of them can be shown, and
/// handed over they are not merely wasted. A transport stream states its
/// sequence header once, in the stream's record, as the FIRST one the file
/// carries -- in a cut SmartCut wrote, the re-encoded head's, under the same
/// numbers as the copied pictures' own and with other contents. A picture
/// of the run-up, ahead of the next header restated in-band, was parsed by
/// the head's, accepted, and left wrong references in the decoder: on an
/// x264 recording with no IDR, every B picture of the re-encoded stretch
/// came out damaged (28-35 dB) in a re-cut of such a cut. The preview's
/// glance has never fed them (see [`crate::preview`]).
///
/// Fed from the first key packet; or from the entry point the read was
/// aimed at, on a recording that does not mark its key packets -- whatever
/// comes from there on is what was always decoded -- and after a few hundred
/// pictures on one that says nothing at all.
pub(super) struct RunUp {
    started: bool,
    waiting: u32,
    from: f64,
}

impl RunUp {
    pub(super) fn new(from: f64) -> RunUp {
        RunUp {
            started: false,
            waiting: 0,
            from,
        }
    }

    pub(super) fn passes(&mut self, packet: &ff::Packet, in_tb: f64, start_time: f64) -> bool {
        if !self.started {
            self.waiting += 1;
            let at = packet.pts().or(packet.dts()).map(|p| p as f64 * in_tb - start_time);
            self.started = packet.is_key()
                || at.is_some_and(|t| t >= self.from - 1e-6)
                || self.waiting > 300;
        }
        self.started
    }
}

/// Seek so that the next read is safely *before* `time` (rebased seconds).
///
/// The margin matters: MPEG-TS seeking is byte-position based and only
/// approximates timestamps, so asking for exactly the target can land past
/// it. Reading a few extra GOPs forward is cheap; overshooting is not
/// recoverable.
fn seek_to(ictx: &mut crate::input::Demux, src: &Source, time: f64) -> Result<()> {
    let landing = (time - src.seek_margin).max(0.0);
    // Asking for the beginning has to mean the beginning. Aiming at the
    // container's own start time is not the same thing: a transport stream
    // is searched by timestamp over byte positions, and the first PES it
    // finds can carry a stamp later than the one the header advertises --
    // which lands the read *after* the file's first entry point, the one
    // place there is nothing earlier to fall back to.
    //
    // **And the beginning is where a demuxer just opened already is, so it
    // is not sought at all.** Every caller that can land there has opened
    // the recording a moment before, and reading on from the open is how
    // `ffmpeg` itself reads a file from its head: the probe's packets come
    // first, as they were read. A seek there is not that. libavformat
    // flushes what it knows of the timestamps, and a Matroska file whose
    // first key picture has open-GOP leading pictures in front of it --
    // `ffmpeg -i broadcast.ts -c copy x.mkv` writes exactly that, at
    // -0.066 and -0.033 -- came back from the seek with those two at
    // +0.033 and +0.066, among the key picture's own: the copy kept the
    // two broken pictures, left out the real one at 0.033, and a re-encode
    // from the head decoded them as pictures of the range.
    //
    // **Except a Matroska file with WebVTT in it whose open has already
    // lost some of the head, which is sought as it always was.** What the
    // open read is read with every stream switched on, and the open's packets
    // are handed over first. A WebVTT block libavformat cannot parse -- a
    // video site's, see [`crate::input::keep_only`] -- makes it drop the rest
    // of the cluster the block is in, pictures and sound alike: read from the
    // open, a cut of such a file from its head lost its first two seconds
    // (527 pictures of 584 in `tests/run_demux_tests.sh`). Sought, the read
    // starts again with the subtitles switched off (the callers switch them
    // off after the seek), and nothing is lost.
    //
    // **WebVTT only, not every subtitle,** and only where the open really
    // lost something. It is the one subtitle block the Matroska demuxer
    // parses rather than hands over, so the only one whose shape can cost the
    // cluster. Every other kind -- SubRip, ASS, PGS, VobSub, a remux of a
    // broadcast's -- is read from the open like the pictures, and has to be:
    // sought, the open-GOP leading pictures in front of the first key picture
    // were dropped again, and a cut from the head of a remuxed recording with
    // an .srt beside its pictures copied the two broken ones and lost a
    // picture (143 of 144, 10 dB) -- and so did the same recording with a
    // WebVTT track every block of which reads. The rule is the sound-only
    // writer's as well; see [`crate::sound::sought_at_head`].
    //
    // **And sought from the cluster the sound starts in, where that is ahead
    // of the first key picture's** -- as the sound-only writer seeks the same
    // head ([`crate::sound::sound_from_head`]). The file's index names key
    // pictures only, so the head seek lands on the key picture's cluster and
    // passes over a first cluster that holds only the sound a broadcast sends
    // ahead of its pictures, and whatever else is in it: the subtitle up at
    // the start of such a remux with PGS beside the WebVTT, which the open
    // still had, was carried by neither the look back nor the cut from 0.
    let sought_anyway =
        landing <= 0.0 && crate::sound::sought_at_head(ictx, &src.input.url);
    if landing <= 0.0 && !sought_anyway {
        return Ok(());
    }
    if sought_anyway {
        if let Some(sound) = src.audios.first() {
            crate::sound::sound_from_head(ictx, &src.input.url, sound.stream_index)
                .context("seek failed")?;
            return Ok(());
        }
    }
    let target = if landing <= 0.0 {
        crate::input::head_seek(ictx)
    } else {
        ((landing + src.start_time) * ff::ffi::AV_TIME_BASE as f64) as i64
    };
    ictx.seek(target, ..target).context("seek failed")?;
    Ok(())
}

/// Which of a DVD's subtitle streams a segment's read still waits on: each
/// until a unit of its own turns up past the segment's end, as the sound's
/// and the captions' streams are waited on one by one.
///
/// **One flag for them all stopped every stream at the first.** A DVD muxes
/// a unit ahead of and around its time, so on a title with two languages
/// the first unit of either past the end stopped the read, and a unit of the
/// other that came after it in the file -- still inside the segment -- was
/// never taken: the line left out of the `.idx/.sub` or the PGS at a range's
/// end.
///
/// The streams owed are the ones the cut writes: listed for the title, not
/// left out, and going somewhere (beside the cut, or converted). A listed
/// stream with no unit past the end leaves the read to stop where the
/// pictures say (see [`TRAIL`]).
struct SubsOwed {
    owed: Vec<i32>,
    past: Vec<i32>,
}

impl SubsOwed {
    /// `reading` is whether the segment reads subtitles at all
    /// (`ctx.subpictures`).
    fn new(reading: bool, src: &Source, writer: &Writer) -> Self {
        let owed = if reading {
            src.subpictures
                .iter()
                .map(|s| s.id)
                .filter(|id| {
                    writer.subpictures.as_ref().is_some_and(|s| !s.dropped.contains(id))
                        || writer.converted.iter().any(|c| c.id == *id)
                })
                .collect()
        } else {
            Vec::new()
        };
        SubsOwed { owed, past: Vec::new() }
    }

    /// Whether no stream is owed any more.
    fn done(&self) -> bool {
        self.owed.is_empty()
    }

    /// Take a unit of stream `id` with `take` (which says whether it was past
    /// the segment), unless that stream has run past it already; then whether
    /// every stream owed is done.
    fn take(&mut self, id: i32, take: impl FnOnce() -> bool) -> bool {
        if !self.past.contains(&id) && take() {
            self.past.push(id);
            self.owed.retain(|&o| o != id);
        }
        self.done()
    }
}

/// Put one subtitle of a DVD aside, if it falls inside this segment's
/// stretch.
///
/// Nothing here is written to the output: see [`Subpictures`]. The unit is
/// whole in one packet -- libavformat joins the pieces a DVD splits it into
/// -- so unlike a Blu-ray's graphics there is no grouping to respect and no
/// straddling to think about.
fn take_subpicture(
    seg: &Segment,
    offset: f64,
    id: i32,
    in_tb: f64,
    src: &Source,
    packet: &ff::Packet,
    writer: &mut Writer,
) -> bool {
    let Some(pts) = packet.pts() else {
        return false;
    };
    let t = pts as f64 * in_tb - src.start_time;
    if t >= seg.end {
        return true;
    }
    if t < seg.start {
        return false;
    }
    let Some(data) = packet.data() else {
        return false;
    };
    if let Some(subs) = writer.subpictures.as_mut() {
        subs.take(id, t + offset, data);
    }
    if let Err(e) = convert_subpicture(id, t + offset, data, false, writer) {
        crate::say!("note: a subtitle at {:.3}s could not be converted: {e}", t);
    }
    false
}

/// Turn one of a DVD's units into the display sets that say the same thing,
/// and write them.
///
/// Nothing at all where this cut is not converting: the two destinations are
/// exclusive, and [`Subtitles::Beside`] leaves this untouched.
///
/// A unit that carries no picture is one that only takes the last one down:
/// libavcodec answers a unit with nothing to show -- a stop on its own, or a
/// picture that is all transparent -- by decoding nothing, and that is how a
/// disc with no stop times takes its subtitles off the screen. Left to the
/// next unit, a line stood through the silence after it.
fn convert_subpicture(
    id: i32,
    at: f64,
    unit: &[u8],
    mended: bool,
    writer: &mut Writer,
) -> Result<()> {
    let Some(which) = writer.converted.iter().position(|c| c.id == id) else {
        return Ok(());
    };
    let (track, sets) = {
        let c = &mut writer.converted[which];
        let Some(drawn) = c.reader.read(unit)? else {
            // Where the unit acts, which for one that only stops can be some
            // way after its time: see `pgs::write::Composer::stop`.
            let after = crate::vobsub::acts_after(unit);
            let (track, sets) = (c.track, c.composer.stop(c.screen, at, after));
            for held in &sets {
                writer.push_graphics(track, held, 0.0, mended)?;
            }
            return Ok(());
        };
        // Up where the unit's own start puts it, down where its stop does
        // (both counted from `at`), and forced where it says so. See
        // [`crate::pgs::write::Composer::show_drawn`].
        (c.track, c.composer.show_drawn(c.screen, at, &drawn))
    };
    for held in &sets {
        writer.push_graphics(track, held, 0.0, mended)?;
    }
    Ok(())
}

/// How far behind the pictures the clock a converted subtitle is taken down
/// by runs. See [`Writer::converted_due`].
///
/// A disc's subtitle is muxed ahead of its time, but the pictures are muxed
/// further ahead still, so a unit can be read after pictures shown a little
/// later than it. Taken down by the pictures' own clock, a line whose stop
/// falls after the next unit's start would be taken down first and the
/// next one put up after it, late. Two seconds is far more than a DVD's
/// buffers allow either stream, and far less than the ten the muxer holds
/// the pictures for, so the set still lands where its time says.
const DUE_BEHIND: f64 = 2.0;

impl Writer {
    /// Write the set that takes a converted subtitle down once the pictures
    /// have passed the stop its own unit named. `now` is on the clock the
    /// units are stamped on: see [`take_subpicture`].
    ///
    /// Left to the next unit of the stream, the set was written only when
    /// that unit was read -- on a pressed DVD often half a minute later --
    /// and the muxer, which holds ten seconds of the other streams for it,
    /// had let them go by then: a set due at 6 s sat behind 15 s of
    /// pictures, and a player kept the line up until it got there. The
    /// sets and their times are those [`crate::pgs::write::Composer::show`]
    /// would have written; only where they sit in the file changes.
    fn converted_due(&mut self, now: f64) -> Result<()> {
        for which in 0..self.converted.len() {
            let c = &mut self.converted[which];
            let (track, sets) = (c.track, c.composer.due(c.screen, now - DUE_BEHIND));
            for held in &sets {
                self.push_graphics(track, held, 0.0, false)?;
            }
        }
        Ok(())
    }
}

/// How far past a range's start the pictures may run, in a look back for
/// subtitles, before the look back is over. Leeway for a stream that is
/// muxed a little ahead of the pictures it goes with.
const PAST_UNTIL: f64 = 2.0;

/// Where a look back for the subtitles up at a range's opening has got to, by
/// a packet of the pictures it reads as its clock: a key picture's own time,
/// and any other picture's decode time -- none where it states none.
///
/// **A slide show coded with B pictures is decoded far ahead of the
/// screen**: a picture shown at 80 s is decoded at 30 s. Stopped by when it
/// is shown, a look back meant to end two seconds past a range's start
/// ended up to tens of seconds early, and a range of such a recording with
/// PGS beside it opened on the set from before the last one sent there. A
/// key picture stops the read by its shown time as it always did, and on
/// every recording whose pictures are decoded within a few frames of being
/// shown the read ends a few pictures later at the most. The rule the
/// preview's subtitle reader goes by ([`crate::subs`]).
fn look_back_clock(stream: &ff::format::stream::Stream, packet: &ff::Packet, start_time: f64) -> Option<f64> {
    if packet.is_key() {
        crate::input::packet_time(stream, packet, start_time)
    } else {
        packet.dts().map(|d| d as f64 * f64::from(stream.time_base()) - start_time)
    }
}

/// Read the subtitles of the stretch in front of a kept range, so that one
/// already on screen when it opens can be written again at its first frame.
///
/// The same shape as [`read_graphics_before`] and the same reason for
/// existing. What comes back is, for each stream, the unit on screen at the
/// range's opening -- the one that acted last, which with no delays is the
/// last one sent -- and those sent before the range that act only after it
/// opens (see [`carried_up`]), each with the time it was handed over at; whether the
/// one on screen had already taken itself down by the time the range begins
/// is decided by the caller.
///
/// And, where `through` is past `until`, every unit shown from `until` up to
/// `through`: a reel a dissolve or a wipe opens shows from `until` and its
/// first segment takes units only from `through`. See
/// [`read_graphics_before`].
fn read_subpictures_before(src: &Source, until: f64, through: f64) -> Result<SubpicturesBefore> {
    let mut ictx = crate::input::demux(&src.input.url)?;
    // Seeked before anything is discarded, and only where there is somewhere
    // to seek to. **Both halves of that are load-bearing.** A recording is
    // seeked by one of its streams, and libavformat refuses outright to seek
    // one that has been thrown away -- which leaves the context in no state
    // to read from at all, so the discards go on afterwards. And a range
    // that opens inside the first few seconds has nothing behind it to seek
    // to: a fresh context is already at the top, which is where the look
    // back wants to start -- which `seek_to` knows, and decides there: it
    // reads on from the open, except on a Matroska file with WebVTT whose
    // open lost part of the head (`sound::sought_at_head`). Read from that
    // open, the look back of a range within the first few seconds started
    // after the rest of the first cluster, and the subtitle up at the range's
    // opening was not carried -- while the preview showed it.
    //
    // Failing to look back is not a reason to fail a cut. What it costs is
    // one subtitle at one boundary.
    let _ = seek_to(&mut ictx, src, until - crate::pgs::LOOKBACK);
    // The sound is walked past rather than assembled. The pictures are kept,
    // though never decoded: they are the clock that says the look back is
    // over. A range after the last subtitle of a title has no subtitle packet
    // to say so, and without the pictures the read went on to the end of the
    // title looking for one -- once per such range.
    let heavy: Vec<usize> = src.audios.iter().map(|a| a.stream_index).collect();
    for stream in ictx.streams() {
        if heavy.contains(&stream.index()) {
            unsafe {
                (*(stream.as_ptr() as *mut ff::ffi::AVStream)).discard = ff::Discard::All.into();
            }
        }
    }
    let through = through.max(until);
    // Every unit handed over in front of `until`, in the order read: which
    // of them is on screen there is decided by when each acts, not by which
    // came last. See [`carried_up`].
    let mut handed: Vec<(i32, f64, Vec<u8>)> = Vec::new();
    let mut sent: Vec<(i32, f64, Vec<u8>)> = Vec::new();
    let mut past_stop = crate::index::PastStop::default();
    for (stream, packet) in ictx.read_packets() {
        if stream.parameters().id() != ff::codec::Id::DVD_SUBTITLE {
            // Past one picture whose time alone is damage: see
            // [`crate::index::PastStop`].
            if stream.index() == src.video.stream_index {
                if let Some(t) = look_back_clock(&stream, &packet, src.start_time) {
                    if past_stop.ends(t, through + PAST_UNTIL, t >= through + PAST_UNTIL) {
                        break;
                    }
                }
            }
            continue;
        }
        let Some(pts) = packet.pts() else { continue };
        let t = pts as f64 * f64::from(stream.time_base()) - src.start_time;
        if t >= through {
            break;
        }
        let id = stream.id();
        let unit = (id, t, packet.data().unwrap_or(&[]).to_vec());
        if t >= until {
            sent.push(unit);
        } else {
            handed.push(unit);
        }
    }
    Ok(SubpicturesBefore { up: carried_up(handed, until), sent })
}

/// A DVD subtitle unit read off a recording: its stream, time and bytes.
type Unit = (i32, f64, Vec<u8>);

/// What each stream has on screen at `until`, out of the units it handed
/// over in front of it (`handed`, in the order read), and what it has still
/// to do there. See [`read_subpictures_before`].
///
/// **On screen is the unit that acted last, not the one handed over last**
/// -- the rule [`Subpictures::take`] and the preview (`subs`) go by. Where
/// each acts is `vobsub::acts_after`: its start, or, for a unit that only
/// stops, its stop; of two acting at once, the one handed over later. A unit
/// whose start runs at a delay can go up after a later one: handed at
/// 130.246 and up at 133.250 until 135.241, with the next handed at 133.015,
/// up at once and down at 133.163. Kept as the last, that one was down by a
/// range opening at 134 and nothing was carried, while the preview showed
/// the earlier one there until 135.241.
///
/// And the units handed over in front of `until` that act only after it --
/// a start or a stop at a delay still to run -- are carried behind it, in
/// the order handed, the one on screen taking itself down where the first
/// of them acts. Carried alone, a last unit still to act left the line up
/// at the opening missing for as long as its delay had left to run.
///
/// With no delays -- every pressed disc -- this is each stream's last unit
/// alone, the streams in the order of their last units, as it always was.
fn carried_up(handed: Vec<Unit>, until: f64) -> Vec<Unit> {
    let acts = |unit: &Unit| unit.1 + crate::vobsub::acts_after(&unit.2);
    // The streams in the order their last units were handed over.
    let mut ids: Vec<i32> = Vec::new();
    for (id, _, _) in &handed {
        ids.retain(|other| other != id);
        ids.push(*id);
    }
    let mut up = Vec::with_capacity(ids.len());
    for id in ids {
        let mut shown: Option<&Unit> = None;
        let mut pending: Vec<&Unit> = Vec::new();
        for unit in handed.iter().filter(|u| u.0 == id) {
            let at = acts(unit);
            // Counted as the preview counts it: acted where `at <= t` there,
            // and only a delay can put `at` past `until` (`t < until`).
            if at > until {
                pending.push(unit);
            } else if shown.is_none_or(|s| at >= acts(s)) {
                shown = Some(unit);
            }
        }
        if let Some(unit) = shown {
            let first = pending.iter().map(|u| acts(u)).fold(f64::INFINITY, f64::min);
            if first.is_finite() {
                up.push((id, unit.1, crate::vobsub::stopped_after(&unit.2, first - unit.1)));
            } else {
                up.push(unit.clone());
            }
        }
        up.extend(pending.into_iter().cloned());
    }
    up
}

#[cfg(test)]
mod carried_up_tests {
    /// A unit put up `start` ticks and taken down `stop` ticks after it is
    /// handed over (`None`: never).
    fn unit(start: u16, stop: Option<u16>) -> Vec<u8> {
        let mut u = vec![0, 0, 0, 4];
        let s = start.to_be_bytes();
        match stop {
            Some(stop) => {
                let p = stop.to_be_bytes();
                u.extend_from_slice(&[s[0], s[1], 0, 10, 0x01, 0xFF, p[0], p[1], 0, 10, 0x02, 0xFF]);
            }
            None => u.extend_from_slice(&[s[0], s[1], 0, 4, 0x01, 0xFF]),
        }
        let n = u.len() as u16;
        u[0..2].copy_from_slice(&n.to_be_bytes());
        u
    }

    #[test]
    fn the_unit_before_a_late_one_is_carried_until_it_goes_up() {
        use crate::vobsub::{starts_after, stops_after, TICK};
        let tick = |s: f64| (s / TICK).round() as u16;
        // Up at 10.0 for good; the next handed at 19.5, up at 20.5.
        let prev = (0x20, 10.0, unit(0, None));
        let late = (0x20, 19.5, unit(tick(1.0), Some(tick(3.0))));
        let up = super::carried_up(vec![prev.clone(), late.clone()], 20.0);
        assert_eq!(up.len(), 2);
        assert_eq!(up[0].1, 10.0);
        let stop = stops_after(&up[0].2).expect("stops");
        assert!((10.0 + stop - 20.5).abs() <= TICK);
        assert_eq!(up[1], late);
        assert!(starts_after(&up[1].2).is_some());
        // Already up at the opening: the last alone, as before.
        let up = super::carried_up(vec![prev.clone(), late.clone()], 20.6);
        assert_eq!(up, vec![late.clone()]);
        // Another stream's unit before is not this one's: carried as it is.
        let other = (0x21, 10.0, unit(0, None));
        assert_eq!(
            super::carried_up(vec![other.clone(), late.clone()], 20.0),
            vec![other, late]
        );
    }

    /// A last unit that only stops, at a delay still to run at the
    /// opening, leaves the line before it up until then: carried in front.
    #[test]
    fn the_line_before_a_delayed_stop_is_carried_until_it_stops() {
        use crate::vobsub::{stops_after, TICK};
        let tick = |s: f64| (s / TICK).round() as u16;
        let prev = (0x20, 10.0, unit(0, None));
        // No start: a stop alone, handed at 19.5 and acting at 20.5.
        let mut stop = vec![0, 0, 0, 4];
        stop.extend_from_slice(&tick(1.0).to_be_bytes());
        stop.extend_from_slice(&[0, 4, 0x02, 0xFF]);
        let n = stop.len() as u16;
        stop[0..2].copy_from_slice(&n.to_be_bytes());
        let last = (0x20, 19.5, stop);
        let up = super::carried_up(vec![prev.clone(), last.clone()], 20.0);
        assert_eq!(up.len(), 2);
        assert_eq!(up[0].1, 10.0);
        let down = stops_after(&up[0].2).expect("stops");
        assert!((10.0 + down - 20.5).abs() <= TICK);
        assert_eq!(up[1], last);
        // Its stop already run: the last alone, as before.
        assert_eq!(super::carried_up(vec![prev, last.clone()], 20.6), vec![last]);
    }

    /// What is on screen is the unit that acted last: one handed earlier
    /// whose start runs at a delay goes up after a later one that is up at
    /// once and soon down, and is the one carried.
    #[test]
    fn the_unit_that_acted_last_is_carried_not_the_last_handed() {
        use crate::vobsub::{stops_after, TICK};
        let tick = |s: f64| (s / TICK).round() as u16;
        // Handed at 130.246, up at 133.250 until 135.241; handed at
        // 133.015, up at once, down at 133.163.
        let k = (0x20, 130.246, unit(tick(3.0), Some(tick(5.0))));
        let u = (0x20, 133.015, unit(0, Some(tick(0.15))));
        assert_eq!(super::carried_up(vec![k.clone(), u.clone()], 134.0), vec![k.clone()]);
        // Before it goes up, the line up at once is on screen, taken down
        // where the delayed one goes up, which comes behind it.
        let up = super::carried_up(vec![k.clone(), u.clone()], 133.1);
        assert_eq!(up.len(), 2);
        assert_eq!(up[0].1, 133.015);
        assert!((133.015 + stops_after(&up[0].2).expect("stops") - 133.163).abs() <= TICK);
        assert_eq!(up[1], k);
        // Two still to act: the line up is taken down where the first of
        // them acts, and both come behind it in the order handed.
        let p = (0x20, 10.0, unit(0, None));
        let a = (0x20, 19.0, unit(tick(3.0), None)); // up at 22.0
        let b = (0x20, 19.5, unit(tick(1.0), None)); // up at 20.5
        let up = super::carried_up(vec![p.clone(), a.clone(), b.clone()], 20.0);
        assert_eq!(up.len(), 3);
        assert!((10.0 + stops_after(&up[0].2).expect("stops") - 20.5).abs() <= TICK);
        assert_eq!(&up[1..], &[a, b]);
        // No delays: each stream's last alone, in the order of the lasts.
        let x = (0x21, 11.0, unit(0, None));
        let y = (0x20, 12.0, unit(0, None));
        assert_eq!(super::carried_up(vec![p, x.clone(), y.clone()], 20.0), vec![x, y]);
    }
}

#[cfg(test)]
mod subpictures_tests {
    /// A unit put up `start` ticks and taken down `stop` ticks after it is
    /// handed over (`None`: never).
    fn unit(start: u16, stop: Option<u16>) -> Vec<u8> {
        let mut u = vec![0, 0, 0, 4];
        let s = start.to_be_bytes();
        match stop {
            Some(stop) => {
                let p = stop.to_be_bytes();
                u.extend_from_slice(&[s[0], s[1], 0, 10, 0x01, 0xFF, p[0], p[1], 0, 10, 0x02, 0xFF]);
            }
            None => u.extend_from_slice(&[s[0], s[1], 0, 4, 0x01, 0xFF]),
        }
        let n = u.len() as u16;
        u[0..2].copy_from_slice(&n.to_be_bytes());
        u
    }

    fn subs() -> super::Subpictures {
        super::Subpictures {
            side: crate::vobsub::Sidecar::new(720, 480, crate::vobsub::Palette::grey()),
            ink: None,
            standing: Vec::new(),
            refused: 0,
            dropped: Vec::new(),
        }
    }

    /// The line on screen at a range's end is the one that went up last,
    /// which a start delay can make an earlier-handed one: it is taken down.
    #[test]
    fn the_unit_up_last_is_the_one_taken_down() {
        let tick = |s: f64| (s / crate::vobsub::TICK).round() as u16;
        let mut subs = subs();
        // Handed at 10.0, up at 11.0 for good; handed at 10.5, up at once
        // and down at 10.7.
        subs.take(0x20, 10.0, &unit(tick(1.0), None));
        subs.take(0x20, 10.5, &unit(0, Some(tick(0.2))));
        subs.end_range(12.0);
        assert_eq!(subs.side.counts(), vec![(0x20, 3)], "the take-down written");
        // Without delays the last handed is the one up, as before: down by
        // itself before the end, nothing more to write.
        let mut subs = self::subs();
        subs.take(0x20, 10.0, &unit(0, None));
        subs.take(0x20, 10.5, &unit(0, Some(tick(0.2))));
        subs.end_range(12.0);
        assert_eq!(subs.side.counts(), vec![(0x20, 2)]);
    }
}

/// What [`read_subpictures_before`] hands back: the last unit of each stream
/// in front of `until` (with the one before it in front of it, where the
/// last has yet to put its line up), and the units from there to `through`
/// in the order they were read.
struct SubpicturesBefore {
    up: Vec<(i32, f64, Vec<u8>)>,
    sent: Vec<(i32, f64, Vec<u8>)>,
}

/// Read the graphics of the stretch in front of a kept range, so that
/// whatever is on screen when the range opens is known.
///
/// A subtitle a range opens in the middle of was put up by a display set
/// that the cut left behind, and there is no way to know which set that was
/// except to have read it. So the stretch before the range is read -- see
/// [`crate::pgs::LOOKBACK`] for how much and why that is enough -- and the
/// plane is left describing the moment the range begins.
///
/// This is a read and not a demux: every stream but the graphics is
/// discarded inside libavformat, so the pictures and the sound are walked
/// past rather than assembled. What it costs is the disc reading a few
/// seconds of itself, once per kept range, on a recording that has graphics
/// in it at all.
///
/// Handed back: the sets begun in front of the range and shown inside it. A
/// set is sent 2 to 70 ms ahead of the moment it is shown, so the one a
/// range opens on can be half read by then; stopping at the first packet
/// timed past the range's start left it unfinished, and the first segment
/// does not carry a set begun before it -- the subtitle shown a moment into
/// the range was carried by nobody. They are finished here, left off the
/// plane (what is on screen at the opening is what was up before them), and
/// written at their own time by the caller.
///
/// `through` past `until` reads on to there, for a reel a dissolve or a wipe
/// opens: its pictures show from `until` (where the crossing begins, on its
/// own clock) and its first segment claims sets only from `through`. The sets
/// begun in between are handed back with the late ones, and the plane at
/// `until` -- what the crossing opens on -- comes back beside them; the
/// writer's plane is left at `through`, where the segment carries on. With
/// `through == until` the read is the one it always was.
fn read_graphics_before(
    src: &Source,
    until: f64,
    through: f64,
    writer: &mut Writer,
) -> Result<GraphicsBefore> {
    for t in writer.graphics.iter_mut() {
        t.plane.reset();
        // A previous range's: `take_graphics` puts it back only for the set
        // it was taken in front of, and a set left part-read here has none.
        t.before_set = None;
    }
    let wanted: Vec<usize> = writer.graphics.iter().map(|t| t.in_index).collect();
    let mut ictx = crate::input::demux(&src.input.url)?;
    // Seeked first, and only where there is somewhere to seek to. See
    // [`read_subpictures_before`], where both halves of that were learnt.
    // Nor is failing to look back a reason to fail the cut here: what it
    // costs is the subtitle up at the opening.
    if seek_to(&mut ictx, src, until - crate::pgs::LOOKBACK).is_err() {
        return Ok(GraphicsBefore { late: Vec::new(), opening: vec![None; writer.graphics.len()] });
    }
    // The graphics, and the pictures as the clock: a track with no display
    // set after the range begins -- forced subtitles only, or a range past
    // the last line -- never says it is done, and the read went on to the
    // end of the clip once per range. See [`read_subpictures_before`].
    crate::input::keep_with_pictures(&mut ictx, &wanted);
    let through = through.max(until);
    let mut done = vec![false; writer.graphics.len()];
    let mut before: Vec<Option<crate::pgs::Plane>> = vec![None; writer.graphics.len()];
    let mut opening: Vec<Option<crate::pgs::Plane>> = vec![None; writer.graphics.len()];
    let mut late = Vec::new();
    let mut past_stop = crate::index::PastStop::default();
    for (stream, packet) in ictx.read_packets() {
        let Some(k) = wanted.iter().position(|i| *i == stream.index()) else {
            // Past one picture whose time alone is damage: see
            // [`crate::index::PastStop`].
            if let Some(t) = look_back_clock(&stream, &packet, src.start_time) {
                if past_stop.ends(t, through + PAST_UNTIL, t >= through + PAST_UNTIL) {
                    break;
                }
            }
            continue;
        };
        if done[k] {
            continue;
        }
        let Some(pts) = packet.pts() else { continue };
        let tb = writer.graphics[k].in_tb;
        let at = |stamp: i64| stamp as f64 * tb - src.start_time;
        let t = at(pts);
        let dts = packet.dts().map_or(t, at);
        // Past the start, and not in the middle of a set: done. A set that
        // is part read is finished first, within reason.
        let arrives = t.min(dts);
        let plane = &mut writer.graphics[k].plane;
        let settled = |bound: f64| arrives >= bound && (!plane.building() || arrives >= bound + TRAIL);
        if opening[k].is_none() && settled(until) {
            opening[k] = Some(plane.clone());
        }
        if settled(through) {
            done[k] = true;
            if done.iter().all(|&d| d) {
                break;
            }
            continue;
        }
        if !plane.building() {
            before[k] = Some(plane.clone());
        }
        let set = plane.feed(crate::pgs::Held {
            pts: t,
            dts,
            data: packet.data().unwrap_or(&[]).to_vec(),
        });
        if let Some(set) = set {
            let opened = set.iter().map(|h| h.pts.min(h.dts)).fold(f64::INFINITY, f64::min);
            let shown = set.iter().map(|h| h.pts).fold(f64::NEG_INFINITY, f64::max);
            if shown >= until || opened >= until {
                // One begun in front of `until` is not what the crossing
                // opens on, whether or not it is still up at `through`.
                if opened < until && opening[k].is_none() {
                    opening[k] = before[k].clone();
                }
                if shown >= through {
                    if let Some(was) = before[k].take() {
                        *plane = was;
                    }
                }
                late.push((k, set));
            }
        }
    }
    Ok(GraphicsBefore { late, opening })
}

/// What [`read_graphics_before`] hands back.
struct GraphicsBefore {
    /// The sets to write at their own time, in the order they were read.
    late: Vec<(usize, Vec<crate::pgs::Held>)>,
    /// Per track, the plane as it stood at `until`, where the read went on
    /// past it; `None` where it never got there, and the writer's plane is
    /// the answer.
    opening: Vec<Option<crate::pgs::Plane>>,
}

// Writing one reel's pictures into another's shape. A submodule rather than
// a module of the crate because everything it works on is in this file; see
// its own head for what it does.
#[path = "cut_conform.rs"]
mod conformed;
// The numbers an HEVC seam's parameter sets are written under; see its head.
#[path = "hevc_ids.rs"]
mod hevc_ids;
use conformed::conform_segment;
// The seam window scales a reel into the master the way the cut does.
pub(crate) use conformed::{convert_matrices, far_slack, matrices};

/// Where a picture read at `t` really belongs, when its time is damage
/// rather than the recording's: `None` where it is the recording's.
///
/// The walk's rule, asked as the walk asks it ([`crate::index::stray_at`]):
/// a picture shown more than [`crate::index::STRAY`] after both the one
/// decoded before it (`recent`, the last first, as put back; `before_dts`
/// that one's decode time) and the one decoded after it is damage when it
/// is decoded out of place, or when the [`crate::index::REORDERED`]-th
/// picture decoded after it is shown that far before it too -- or, where
/// the recording ends first, more than [`crate::index::TAIL`] of them all
/// are. After a long hold, the pictures decoded next are soon shown after
/// it; at a clock that jumps, all of them are; the last picture of a
/// recording has no more after it than the stream reorders, and stays
/// unless it leaves a gap among them (see [`crate::index::stray_at`]). The
/// mirror of it, a time damaged backwards, is asked the same way
/// ([`crate::index::is_stray_back`]).
///
/// **A key picture the walk put back is put where the walk put it**, as the
/// index says (`walked`): its entry point is where a copy ends or opens,
/// and the copy has to meet it there. Asked of the read only where the
/// index does not say -- an index kept from before the walk put such
/// pictures back -- or of a picture that is not a key.
///
/// The read goes on into `ahead` for as long as the question takes, and the
/// copy reads those packets next. `shown` gives the time of a packet that is
/// one of the pictures, and its decode time (its shown time where it has
/// none).
#[allow(clippy::too_many_arguments)]
pub(crate) fn stray_place<'a, I>(
    t: f64,
    dts: Option<f64>,
    before_dts: Option<f64>,
    walked: Option<f64>,
    fd: f64,
    recent: &std::collections::VecDeque<f64>,
    ahead: &mut std::collections::VecDeque<(ff::format::stream::Stream<'a>, ff::Packet, bool)>,
    packets: &mut poc_seam::Paired<'a, I>,
    shown: impl Fn(&(ff::format::stream::Stream<'a>, ff::Packet, bool)) -> Option<(f64, f64)>,
) -> Option<f64>
where
    I: Iterator<Item = (ff::format::stream::Stream<'a>, ff::Packet)>,
{
    use crate::index::REORDERED;
    if walked.is_some() {
        return walked;
    }
    recent.front()?;
    let mut after: Vec<(f64, f64)> = ahead.iter().filter_map(&shown).collect();
    // Bounded by the packets, not only the pictures: a recording whose
    // pictures stop here would have the read run on through its sound, and
    // the pictures are then at their end, as the walk's are.
    let mut read = ahead.len();
    while after.len() < REORDERED && read < 64 * REORDERED {
        if after.first().is_some_and(|&(a, _)| !crate::index::far_from(t, a)) {
            return None;
        }
        let Some(item) = packets.read() else { break };
        if let Some(a) = shown(&item) {
            after.push(a);
        }
        ahead.push_back(item);
        read += 1;
    }
    // Out of place only by decode times the demuxer stated, as the walk asks
    // it: see [`crate::index::decoded_in_place`].
    let in_place = crate::index::decoded_in_place(before_dts, dts, after.first().map(|a| a.1));
    let recent: Vec<f64> = recent.iter().copied().collect();
    let times: Vec<f64> = after.iter().map(|a| a.0).collect();
    crate::index::stray_at(t, dts, in_place, fd, &recent, &times)
}

/// The time the walk put a key picture back at whose own time is damage:
/// that of `src`'s entry point at the packet's byte, where it is more than
/// [`crate::index::STRAY`] before `t`. `None` for every other picture, and
/// for an index that kept the damaged time.
pub(crate) fn walked_place(src: &Source, packet: &ff::Packet, t: f64) -> Option<f64> {
    let pos = packet.position() as i64;
    if !packet.is_key() || pos < 0 {
        return None;
    }
    src.points.iter().find(|p| p.pos == pos && crate::index::far_from(t, p.time)).map(|p| p.time)
}

/// The judgement of [`stray_place`] on what it read: `recent` the pictures'
/// times decoded before the one at `t` (the last first), `after` those
/// decoded after it, in order -- [`crate::index::REORDERED`] of them, or
/// all there are where the recording ends first. Its decode time is taken
/// to be in its place; see [`crate::index::stray_at`].
pub(crate) fn stray_slot(t: f64, dts: Option<f64>, fd: f64, recent: &[f64], after: &[f64]) -> Option<f64> {
    crate::index::stray_at(t, dts, true, fd, recent, after)
}

/// How far before the byte of the entry point that ends a copy a picture
/// has to be read for the copy to take it for one decoded ahead of that
/// point: more than the few bytes two readers can differ by over where a
/// packet begins, and less than any picture.
const UNTIL_SLACK: u64 = 4096;

/// The shown time of the next picture of the stream `video` the read hands
/// over, read into `ahead` (which the copy reads next) where it is not there
/// already. `None` where none comes within as many packets as
/// [`stray_place`] reads.
fn next_picture_shown<'a, I>(
    video: usize,
    in_tb: f64,
    start: f64,
    ahead: &mut std::collections::VecDeque<(ff::format::stream::Stream<'a>, ff::Packet, bool)>,
    packets: &mut poc_seam::Paired<'a, I>,
) -> Option<f64>
where
    I: Iterator<Item = (ff::format::stream::Stream<'a>, ff::Packet)>,
{
    let shown = |p: &(ff::format::stream::Stream<'a>, ff::Packet, bool)| {
        (p.0.index() == video).then(|| p.1.pts()).flatten().map(|q| q as f64 * in_tb - start)
    };
    if let Some(t) = ahead.iter().find_map(shown) {
        return Some(t);
    }
    while ahead.len() < 64 * crate::index::REORDERED {
        let item = packets.read()?;
        let t = shown(&item);
        ahead.push_back(item);
        if t.is_some() {
            return t;
        }
    }
    None
}

/// Whether [`take_audio`] is to be told where the track's next frame is
/// stamped before it takes `packet`: a copied track's frame more than half
/// itself past where the sound reaches (the range's start where nothing is
/// written yet), the only one the answer can change. Asked of the length the
/// packet states, or the measured one: a little more often than
/// `take_audio`'s own test, which decides.
fn asks_next(audio: &AudioCtx, src: &Source, packet: &ff::Packet, writer: &Writer) -> bool {
    if audio.mode == AudioMode::Reencode {
        return false;
    }
    let (Some(pts), Some(track)) = (packet.pts(), writer.audio.get(audio.track)) else {
        return false;
    };
    let t = pts as f64 * audio.in_tb - src.start_time;
    let reach = track.end.map(|end| end - audio.offset).unwrap_or(audio.range_in);
    let said = if packet.duration() > 0 { packet.duration() as f64 * audio.in_tb } else { track.frame_secs.max(0.0) };
    t - reach > said / 2.0 + 1e-3
}

/// Where the next frame of the sound stream `stream` the read hands over is
/// stamped, read into `ahead` (which the copy reads next) where it is not
/// there already: as [`next_picture_shown`] reads, and as far. `None` where
/// none comes within that, or it has no stamp.
fn next_sound_at<'a, I>(
    stream: usize,
    in_tb: f64,
    start: f64,
    ahead: &mut std::collections::VecDeque<(ff::format::stream::Stream<'a>, ff::Packet, bool)>,
    packets: &mut poc_seam::Paired<'a, I>,
) -> Option<f64>
where
    I: Iterator<Item = (ff::format::stream::Stream<'a>, ff::Packet)>,
{
    let at = |p: &ff::Packet| p.pts().map(|q| q as f64 * in_tb - start);
    if let Some(item) = ahead.iter().find(|p| p.0.index() == stream) {
        return at(&item.1);
    }
    while ahead.len() < 64 * crate::index::REORDERED {
        let item = packets.read()?;
        let found = (item.0.index() == stream).then(|| at(&item.1));
        ahead.push_back(item);
        if let Some(t) = found {
            return t;
        }
    }
    None
}

/// One sound packet of track `k` read by a segment's loop, through
/// [`crate::input::LateFrames`] into [`take_audio`], with where the track's
/// next frame is stamped wherever [`asks_next`] wants it: for a frame held
/// back by `late`, the packet just read; for the packet itself, the next one
/// of its stream the read hands over.
#[allow(clippy::too_many_arguments)]
fn take_sound<'a, I>(
    audio: &AudioCtx,
    src: &Source,
    seg: &Segment,
    first_segment: bool,
    k: usize,
    packet: ff::Packet,
    late: &mut crate::input::LateFrames,
    ahead: &mut std::collections::VecDeque<(ff::format::stream::Stream<'a>, ff::Packet, bool)>,
    packets: &mut poc_seam::Paired<'a, I>,
    writer: &mut Writer,
    done: &mut bool,
) -> Result<()>
where
    I: Iterator<Item = (ff::format::stream::Stream<'a>, ff::Packet)>,
{
    let read = packet.pts();
    let read_now = read.map(|p| p as f64 * audio.in_tb - src.start_time);
    // What `late` hands on: the packet just read, or a frame it held back
    // before it, or both (a program stream only).
    for p in late.pass(k, packet).into_iter().flatten() {
        if *done {
            break;
        }
        let next = if !asks_next(audio, src, &p, writer) {
            None
        } else if p.pts() != read {
            read_now
        } else {
            next_sound_at(audio.in_index, audio.in_tb, src.start_time, ahead, packets)
        };
        *done = take_audio(audio, src, seg, first_segment, p, next, writer)?;
    }
    Ok(())
}

/// Take the segment's packets straight from the source, untouched.
fn copy_segment(
    src: &Source,
    seg: &Segment,
    ctx: &SegmentCtx,
    writer: &mut Writer,
) -> Result<Span> {
    writer.next_segment();
    let (display_base, reframe, first_segment) = (ctx.display_base, ctx.reframe, ctx.first);
    let (mut ictx, ist_index) = open_input(&src.input.url)?;
    writer.lengths_from(&src.input.url, &ictx);
    let in_tb = f64::from(ictx.stream(ist_index).unwrap().time_base());
    let fd = src.video.frame_duration();
    let field = ctx.grid.unit();
    // The aspect this recording's own sequence headers state, where the
    // output needs another one said in them. See [`restated_sar`].
    let mut restate = match restated_sar(
        ctx.signalling,
        &src.video.codec,
        unsafe { (*ictx.stream(ist_index).unwrap().parameters().as_ptr()).sample_aspect_ratio },
        src.video.width,
        src.video.height,
    ) {
        Some(sar) => match SarRestate::new(&src.video.codec, sar, src.video.width, src.video.height) {
            Ok(r) => Some(r),
            Err(e) => {
                crate::note_once(format!(
                    "note: the pictures' aspect ({}:{}) could not be written into their sequence \
                     headers ({e}), so the output plays at the shape the bitstream states",
                    sar.0, sar.1
                ));
                None
            }
        },
        None => None,
    };
    // The stretch this segment copies, as bytes. A copy that begins just
    // after a seam is looking for an entry point that the stretch before it
    // can reach over: the last entry point of that stretch is written earlier
    // in the file but presents later on the joined clock, so it arrived
    // first, looked like a seek that had overshot, and stopped the cut. See
    // [`stretch_bytes`].
    let (floor, wall) = stretch_bytes(src, seg, fd / 2.0);
    let mut read_at: Option<u64> = None;
    // Owed to the copy's first picture: see [`head_palette`].
    let mut palette_owed = head_palette(&ictx, &src.input.url, ist_index);
    seek_into(&mut ictx, src, seg.start, floor)?;
    // After the seek, for the reason [`crate::input::keep_only`] gives.
    let keep = segment_streams(&ictx, ctx, ist_index);
    crate::input::keep_only(&mut ictx, &keep);
    // Anchored on the first picture actually emitted, not on the planner's
    // idealised time for it.
    let mut anchor: Option<f64> = None;
    let mut span = Span::default();
    // Where the previous picture went, when it was the first field of a pair
    // and the next one completes it. See where the pair is placed.
    let mut first_field: Option<i64> = None;
    // The sequence a picture's slices are read by, as the stream restates it
    // in front of each entry point -- not only the one the recording opened
    // on. A cut of a recorder's PAFF recording opens on the encoder's MBAFF
    // pictures, whose `frame_num` is four bits against the recorder's eight;
    // cut again across that seam and read by the first sequence, the
    // recorder's fields were taken for frames, each put in a frame's place,
    // and one of every pair that collided was dropped: 52 of 450 pictures
    // lost in a fifteen-second recut. Asked only where the recording's own
    // sequence allows fields at all, as [`crate::index::walk`] asks it.
    let mut shape = src.video.field_shape;
    // The MPEG-4 Part 2 headers this recording's pictures are decoded by,
    // owed in front of the copy's first picture. See [`mpeg4_config`].
    //
    // Not where the copy opens the output and the output keeps the record
    // itself (MP4, Matroska): nothing has been written for the record to be
    // restated over, and restated in band it is read differently. An Xvid
    // recording with MPEG quantisation decoded its very first copied GOP at
    // 41 dB off the source in libavcodec, with no seam anywhere.
    let opens_output = writer.written == 0
        && writer.pending.is_empty()
        && writer.octx.format().flags().contains(ff::format::Flags::GLOBAL_HEADER);
    let mut config_owed = if src.video.codec == "mpeg4" && !opens_output {
        mpeg4_config(&ictx.stream(ist_index).unwrap().parameters())
    } else {
        None
    };
    // **Nor the record's, where another VOL is in force.** Two encodes put
    // one after the other in a file, each stating its VOL in its first
    // picture only (Xvid's habit), keep the first one's as the record; a copy
    // opening inside the second -- `--keep 8-10` of a progressive encode
    // joined to an interlaced one -- went out behind the first one's VOL and
    // decoded none of its 50 pictures right. Asked only where the copy's
    // first picture states no VOL of its own; see [`mpeg4_vol_in_force`].
    let mut vol_record = (src.video.codec == "mpeg4")
        .then(|| mpeg4_config(&ictx.stream(ist_index).unwrap().parameters()))
        .flatten();
    // The H.264 parameter sets in force, owed in front of a copied key
    // picture that does not carry them, where the pictures go out in start
    // codes as they came in: the record's, until the pictures read here
    // restate them -- or, where the first key picture met carries none, the
    // ones in force where it is (see [`sets_in_force`]). See
    // [`with_record_sets`].
    let restating = src.video.codec == "h264"
        && src.video.framing == NalFraming::AnnexB
        && reframe.is_none()
        && ctx.unframe.is_none();
    // **Into a container that keeps a record of its own, only the sets it
    // does not hold.** An MP4 or Matroska output states its header's sets
    // (the master's record) to a decoder that has nothing else, so a copied
    // key picture there needs the sets in force only where they are not
    // those: the second of two encodes spliced into one transport stream, cut
    // from past its IDR into `.mkv` or `.mp4`, was decoded by the first
    // encode's -- `--keep 16-20`, 88 pictures, none of them right. Where the
    // sets in force are the header's, the copy goes out as it always did.
    //
    // Nor the header's alone, but what the output stated last: a range of
    // the first encode after one of the second (two divided rows of the
    // splice joined in reverse) is decoded by the second's sets its pictures
    // carried, however the header reads.
    let mut stated: Option<Vec<Vec<u8>>> = (restating
        && writer.octx.format().flags().contains(ff::format::Flags::GLOBAL_HEADER))
    .then(|| {
        writer.h264_sets.as_mut().and_then(|h| h.stated.take()).unwrap_or_else(|| header_sets(writer))
    });
    // Whether the sets in force are known: restated by a picture read here,
    // or looked back for at the first key picture.
    let mut settled = false;
    // Where they were last restated, or looked back for.
    let mut known_from: Option<u64> = None;
    let mut learnt_to: Option<u64> = None;
    // **A reel out of a transport stream, into a file that keeps lengths,
    // has its sets in force put in front of a key that carries none, too.**
    // Its record is in start codes, which the reframing does not read, so
    // nothing went in front of its keys: a key without sets of its own was
    // decoded by whatever the output stated last -- the master's `avcC`. A
    // range inside the second of two encodes spliced into a `.ts`, joined
    // onto an `.mp4` master (`ce.ts --keep 16-20 --join c.mp4 --master 2`),
    // had 14 of its 48 copied pictures wrong in `.mp4` and `.mkv`; and an
    // open-GOP x264 `.ts` remux joined the same way lost 13 pictures at its
    // second range's head seam, which [`poc_seam::carry_on`] could not
    // renumber without the sets in the key. Every key is restated, as the
    // reframing restates an MP4 reel's own: the output is `avc3`, and a key
    // that carries its sets -- every broadcast's, every IDR of an x264
    // `.ts` -- goes out as it always did.
    let reframed_from_start_codes = src.video.codec == "h264"
        && src.video.framing == NalFraming::AnnexB
        && reframe.is_some_and(|r| r.from == NalFraming::AnnexB)
        && ctx.unframe.is_none();
    let mut record_sets: Option<Vec<Vec<u8>>> = (restating || reframed_from_start_codes)
        .then(|| record_sets_of(&ictx.stream(ist_index).unwrap().parameters()));

    // See where a packet's time is read below.
    // Knowing the record's sets and the rate: see [`poc_seam::Order::knowing`]
    // and [`poc_seam::Order::paced`].
    let mut order = (src.video.codec == "h264" && src.video.framing == NalFraming::AnnexB).then(|| {
        poc_seam::Order::knowing(&record_sets_of(&ictx.stream(ist_index).unwrap().parameters()))
            .paced(src.video.frame_duration() / in_tb)
    });
    // **Pictures out of an MP4 or Matroska file get the sets in force put in
    // front of their keys, not the record's.** The reframing puts the
    // record's sets in front of every key, in lengths or in start codes, and
    // a recording that restates other ones in band -- two encodes spliced
    // into a transport stream and remuxed into an `.mp4` (`ffmpeg -i
    // spliced.ts -c copy x.mp4`) -- had every key after the second encode's
    // IDR decoded by the first encode's: a whole-file cut of such an open-GOP
    // x264 splice to `.mkv`, `.mp4` or `.ts` decoded 302 of its 500
    // pictures. What a key restates is put in front of the keys after it;
    // where nothing is restated -- every ordinary MP4 -- the record's go out
    // as they always did.
    let (mut length_sets, length_from) = match (reframe, ctx.unframe) {
        _ if src.video.codec != "h264" => (None, None),
        (Some(r), _) => match r.from {
            NalFraming::Length(n) => (Some(r.sets.clone()), Some(n)),
            NalFraming::AnnexB => (None, None),
        },
        (None, Some(u)) => (Some(u.sets.clone()), Some(u.nal_length)),
        (None, None) => (None, None),
    };
    // Whether the read has met a restatement or a key picture yet: the first
    // key before either looks back for the sets in force. See
    // [`length_sets_at`].
    let mut length_settled = false;

    let mut started = false;
    let mut overshot = false;
    // The first picture met past the entry point that was asked for, where
    // the entry point itself never turned up.
    let mut instead: Option<f64> = None;
    let mut video_done = false;
    // Whether the picture just copied is the last; see where the copy ends.
    let mut last_copied = false;
    // The byte of the entry point that ends the copy, where the index has
    // it: see where the copy ends. Only on a transport or program stream,
    // whose pictures carry their PES's own times -- the damage that rule is
    // for is a reception fault in one -- not where the times are worked out
    // (an `.avi` with B pictures, timed on asking: at the join of two
    // encodes its last P picture came out a picture's slot past the entry
    // point, and left out as damage it took the pictures after it with it).
    let pes_timed = ictx.format().name().split(',').any(|n| matches!(n.trim(), "mpegts" | "mpeg"));
    let until_at: Option<u64> = seg.copy_until.filter(|_| pes_timed).and_then(|until| {
        src.points
            .iter()
            .find(|p| (p.time - until).abs() < fd / 2.0)
            .and_then(|p| u64::try_from(p.pos).ok())
    });
    // One flag per stream being gathered. The read stops when every one of
    // them has run past this segment, not when the first does: the sound of
    // a bilingual recording arrives on two PIDs that are interleaved but not
    // in step, and stopping on either would truncate the other.
    let mut audio_done = vec![false; ctx.audio.len()];
    // See [`SoundRead`].
    let mut heard = SoundRead::new(ctx.audio.len());
    let mut caption_done = vec![false; ctx.captions.len()];
    let mut graphics_done = graphics_read(ctx);
    // A recording with no subtitles of this kind is done with them before it
    // begins, which is what keeps the read from waiting on packets that are
    // never coming.
    // Per stream: see [`SubsOwed`].
    let mut subs_owed = SubsOwed::new(ctx.subpictures, src, writer);
    let mut sub_done = subs_owed.done();

    // See [`crate::input::LateFrames`].
    let mut late = crate::input::LateFrames::new(&ictx, ctx.audio.len());
    // One picture behind the read: see [`poc_seam::Pairs`].
    let mut packets = poc_seam::Paired::new(ictx.read_packets(), ist_index, order.is_some());
    // Read ahead of the copy, to judge a picture whose time may be damage:
    // see [`stray_place`]. Empty but for that.
    let mut ahead = std::collections::VecDeque::new();
    // The pictures' times as they were read (put back where damaged), last
    // first, and the last one's decode time where the demuxer stated one.
    let mut recent: std::collections::VecDeque<f64> = std::collections::VecDeque::new();
    let mut last_dts: Option<f64> = None;
    while let Some((stream, packet, doubted)) = ahead.pop_front().or_else(|| packets.read()) {
        let index = stream.index();
        // Where the pictures have got to, in bytes into the clip. Not every
        // packet says -- the second field of a pair does not -- so the last
        // one that did stands in for those that do not, which is what the
        // position means anyway: the read goes one way through the file.
        //
        // **The pictures' own positions, not the read's.** A second field
        // leaves the parser only once the next picture's packet has begun,
        // and the sound and captions read in between are already the next
        // stretch's at a seam. Placed by them, the last picture's second
        // field stood past the wall: a recorder BD-RE PAFF title lost the
        // last picture before a seam, "1 picture(s) could not be placed".
        // And how far, in their decode time; see [`SoundRead`].
        if index == ist_index {
            if let Some(p) = packet.dts().or(packet.pts()) {
                heard.seen(p as f64 * in_tb - src.start_time);
            }
        }
        if index == ist_index && packet.position() >= 0 {
            read_at = Some(packet.position() as u64);
        }
        if index != ist_index {
            if let Some(k) = ctx.audio.iter().position(|a| a.in_index == index) {
                if let Some(p) = packet.pts().or(packet.dts()) {
                    heard.heard(k, p as f64 * ctx.audio[k].in_tb - src.start_time);
                }
                if !audio_done[k] {
                    let mut done = false;
                    take_sound(
                        &ctx.audio[k],
                        src,
                        seg,
                        first_segment,
                        k,
                        packet,
                        &mut late,
                        &mut ahead,
                        &mut packets,
                        writer,
                        &mut done,
                    )?;
                    audio_done[k] = done;
                }
            } else if let Some(k) = ctx.captions.iter().position(|c| c.in_index == index) {
                if !caption_done[k] {
                    caption_done[k] =
                        take_caption(&ctx.captions[k], src, seg, first_segment, packet, writer)?;
                }
            } else if let Some(k) = ctx.graphics.iter().position(|g| g.in_index == index) {
                if !graphics_done[k] {
                    graphics_done[k] = take_graphics(&ctx.graphics[k], src, seg, packet, writer)?;
                }
            } else if !sub_done && stream.parameters().id() == ff::codec::Id::DVD_SUBTITLE {
                // Matched on what the stream *is* rather than on an index
                // settled in advance: a DVD's subtitles may not exist as
                // streams until the demuxer has read a long way into the
                // recording. See [`crate::SubpictureInfo`].
                let id = stream.id();
                let tb = f64::from(stream.time_base());
                sub_done = subs_owed
                    .take(id, || take_subpicture(seg, ctx.offset, id, tb, src, &packet, writer));
            }
            if video_done
                && audio_done.iter().all(|&d| d)
                && caption_done.iter().all(|&d| d)
                && graphics_done.iter().all(|&d| d)
                && sub_done
            {
                break;
            }
            continue;
        }
        // The picture before was the copy's last (both its fields); see
        // where the copy ends.
        video_done |= last_copied && first_field.is_none();
        if video_done {
            if audio_done.iter().all(|&d| d)
                && caption_done.iter().all(|&d| d)
                && graphics_done.iter().all(|&d| d)
                && sub_done
            {
                break;
            }
            // See [`TRAIL`]. The pictures are still arriving, so they are
            // what says how far past the end the read has gone.
            //
            // **By when they are decoded, not when they are shown.** A muxer
            // interleaves by decode time, and a picture after a hold is
            // decoded right behind the one before it and shown seconds
            // later: a screen recording's P picture shown 6 s after the copy's
            // terminating entry point came in the file just before the sound
            // frame lying across that entry point, and the read stopped on
            // it -- 21 ms of sound gone at every such seam.
            if let Some(at) = packet.dts().or(packet.pts()) {
                let at = at as f64 * in_tb - src.start_time;
                if at > seg.end + TRAIL && !heard.lags(&audio_done, at, seg.end) {
                    break;
                }
            }
            continue;
        }
        // Pictures from the stretches either side of this one are not this
        // segment's to copy, whatever their times say. See `floor`/`wall`.
        if read_at.zip(floor).is_some_and(|(at, f)| at < f.at) {
            continue;
        }
        // Past the wall there is no picture of this segment left to come, so
        // the pictures are done, as [`reencode_segment`] says at the same
        // place. Only skipped, the copy whose terminating access point is the
        // next stretch's first -- a copy that runs right up to the seam --
        // never met it, and read the rest of the clip to its end for nothing.
        if read_at.zip(wall).is_some_and(|(at, w)| at >= w) {
            video_done = true;
            continue;
        }
        // The sets this stretch states, whether or not its picture is copied:
        // see [`with_record_sets`].
        let mut restated_here = false;
        if let Some(sets) = record_sets.as_mut() {
            if learn_sets(sets, packet.data().unwrap_or(&[])) {
                settled = true;
                restated_here = true;
                known_from = read_at;
            }
            learnt_to = read_at;
        }
        // What this picture goes out with: what was in force before it. See
        // `length_sets`.
        let mut sets_before: Option<Vec<Vec<u8>>> = None;
        if let (Some(sets), Some(n)) = (length_sets.as_mut(), length_from) {
            let data = packet.data().unwrap_or(&[]);
            let nals = crate::bitstream::nal_payloads(data, NalFraming::Length(n));
            let carries = nals.iter().any(|nal| matches!(nal.first().map(|b| b & 0x1F), Some(7 | 8)));
            // **The first key picture read, carrying none, is decoded by the
            // sets in force where it is**, which the read can have landed past
            // the restatement of: a range more than the seek margin after the
            // second encode's IDR, in such a splice remuxed into `.mp4` or
            // `.mkv`, went out with the first encode's sets in front of its
            // keys. See [`length_sets_at`].
            if !carries && !length_settled && packet.is_key() {
                if let Some(t) = packet.pts().map(|p| p as f64 * in_tb - src.start_time) {
                    if let Some((found, _)) = length_sets_known(src, t, Some(sets)) {
                        *sets = found;
                    }
                }
            }
            length_settled |= carries || packet.is_key();
            if carries {
                sets_before = Some(sets.clone());
                for nal in nals {
                    if matches!(nal.first().map(|b| b & 0x1F), Some(7 | 8)) {
                        put_set(sets, nal);
                    }
                }
                // Sequence sets first: a picture set is read against one.
                sets.sort_by_key(|s| s.first().is_none_or(|b| b & 0x1F != 7));
            }
        }
        let in_force = sets_before.as_deref().or(length_sets.as_deref());
        // **A picture whose packet carries no time is placed by its order.**
        // A program stream puts a time on a PES, not on each picture in it,
        // and an H.264 `.mpg` (`ffmpeg -f mpeg`, a surveillance recorder's
        // export) holds two pictures in about one PES of eleven: the second
        // came with neither pts nor dts, was passed over here, and the
        // pictures that referred to it decoded broken -- a whole-file cut kept
        // 98 of 100 pictures, 7 of them wrong. Every picture that has a time
        // is placed by it as before.
        // So is one whose time is the next picture's: see [`poc_seam::Pairs`].
        //
        // **A first key picture with no time is placed by the sets in force
        // where it is, so they are looked back for before it is placed**, not
        // after (below). Two encodes spliced into one `.mpg`, each stating
        // its sets at its head only, had such a key in the second encode
        // read by the first one's sequence set and placed wrong: a range
        // starting there was refused, "the entry point ... was passed
        // without being met". A key with a time, or one that states its own
        // sets, is looked back for where it always was; this one has no byte
        // of its own as often as not, and the last picture's that had one
        // stands in for it, as in [`reencode_segment`].
        if !settled && packet.is_key() && packet.pts().is_none() {
            let data = packet.data().unwrap_or(&[]);
            let at = u64::try_from(packet.position()).ok().or(read_at);
            if let (Some(sets), Some(order), Some(at)) = (record_sets.as_mut(), order.as_mut(), at) {
                if !crate::bitstream::nal_payloads(data, NalFraming::AnnexB)
                    .iter()
                    .any(|n| n.first().is_some_and(|b| matches!(b & 0x1F, 7 | 8)))
                {
                    settled = true;
                    *sets = sets_at_key(src, writer, at, sets);
                    known_from = Some(at);
                    order.learn(sets);
                }
            }
        }
        let pts = match (packet.pts(), order.as_mut()) {
            (Some(pts), Some(order)) if doubted => order.doubted(packet.data().unwrap_or(&[]), pts),
            (Some(pts), Some(order)) => {
                order.timed(packet.data().unwrap_or(&[]), pts);
                pts
            }
            (Some(pts), None) => pts,
            (None, Some(order)) => match order.untimed(packet.data().unwrap_or(&[])) {
                Some(pts) => pts,
                None => continue,
            },
            (None, None) => continue,
        };
        let mut t = pts as f64 * in_tb - src.start_time;
        // As it was read, for an index that kept a damaged time: see where
        // the copy ends.
        let read_t = t;
        // The packet's own decode time, and only where its shown time is its
        // own too: one placed by its order (see [`poc_seam::Pairs`]) has no
        // decode time of its own, as the walk takes it.
        let dts = packet
            .dts()
            .filter(|_| packet.pts() == Some(pts))
            .map(|d| d as f64 * in_tb - src.start_time);
        // **A picture whose time alone is damaged is placed among its
        // neighbours**, not where the damage puts it. One I picture of an SD
        // broadcast whose PES time was hit, 4444 s ahead at 40 s, was taken
        // for the copy's end: `--keep 30-60` wrote 313 of its 899 pictures
        // and held the last for 20 s. Asked only of a picture shown more than
        // [`crate::index::STRAY`] after or before the one decoded before it
        // ([`crate::index::far_from`]) -- or of the first read, where there
        // is none before it and only the index can say.
        if recent.front().is_none_or(|&before| crate::index::far_from(t, before)) {
            let walked = walked_place(src, &packet, t);
            if let Some(at) = stray_place(t, dts, last_dts, walked, fd, &recent, &mut ahead, &mut packets, |p| {
                (p.0.index() == ist_index)
                    .then(|| p.1.pts().map(|q| q as f64 * in_tb - src.start_time))
                    .flatten()
                    .map(|q| (q, p.1.dts().map_or(q, |d| d as f64 * in_tb - src.start_time)))
            }) {
                crate::note_once(format!(
                    "note: a picture at about {at:.3}s carries a time {:.0}s {}, which \
                     only damage gives; it is copied in its place among the pictures around it",
                    (t - at).abs(),
                    if t > at { "further on" } else { "earlier" }
                ));
                t = at;
            }
        }
        recent.push_front(t);
        recent.truncate(crate::index::REORDERED);
        last_dts = dts;
        // A converted subtitle whose stop the pictures have passed comes down
        // here, not when the next one arrives. See [`Writer::converted_due`].
        if !writer.converted.is_empty() && t >= seg.start && t < seg.end {
            writer.converted_due(t + ctx.offset)?;
        }

        // **An entry point libavformat does not flag**: an AVCHD disc's map
        // enters on I pictures that are not IDR and carry no recovery point,
        // which libavformat does not call key, and every copy there was
        // refused, "could not find the entry point". Such a picture is taken
        // as a key where an entry point is looked for -- at the time the
        // index gave, and nowhere else -- and the decoder of a re-encoded
        // stretch is told to show from it (see `reencode_segment`). An
        // index read off the key flags has a flagged picture there, so for
        // it nothing changes.
        // Asked only at those times: it reads the packet's NAL units.
        let entry_like = |p: &ff::Packet| {
            p.is_key()
                || (src.video.codec == "h264"
                    && crate::bitstream::h264_unmarked_intra(p.data().unwrap_or(&[]), src.video.framing))
        };
        if !started {
            // Roll forward to the entry point.
            if !((t - seg.start).abs() < fd / 2.0 && entry_like(&packet)) {
                // A keyframe beyond the target means the entry point is
                // already behind us, and this is the first picture a copy
                // could have started on instead.
                if packet.is_key() && t > seg.start + fd {
                    overshot = true;
                    instead = Some(t);
                    break;
                }
                continue;
            }
            started = true;
        }
        // The copy ends when the terminating access point turns up. Its own
        // leading pictures are decoded after it, so stopping here leaves them
        // out -- which is exactly the display range the planner asked for.
        //
        // Never in the middle of a field pair, though: half a frame is not a
        // frame, and the access point that ends a copy opens one, so a pair
        // left open here can only be one the fallback below caught partway.
        if let Some(until) = seg.copy_until.filter(|_| first_field.is_none()) {
            // **Or where it was read**, for an index kept from before the
            // walk put a damaged key picture back ([`crate::index::strays`]):
            // it holds the entry point at the damaged time, which a copy that
            // puts the picture back never meets nor passes, and a copy of a
            // range ending before it ran on to the end of the recording
            // (`--keep 30-40.7`: 1803 pictures for 321). And past the
            // segment's end where the point is one no picture before it can
            // be shown after -- its leading pictures are never that many --
            // which only such a time gives.
            //
            // Met where it was read, the picture put back can lie inside the
            // copy, before the end such an index gives it: the leading
            // pictures it measured at the damaged time were every picture of
            // a closed GOP, and the end was the second. Copied, and the copy
            // ends after it; left out, the re-encode after the copy, which
            // begins at that end, never had it (`--keep 30-40.7`: 320 of 321).
            let unmet = until - seg.end > crate::index::STRAY && t > seg.end + fd;
            let met_as_read =
                (t - until).abs() >= fd / 2.0 && (read_t - until).abs() < fd / 2.0 && entry_like(&packet);
            // **Not on a picture before that entry point whose time alone is
            // past it.** Every picture decoded ahead of an entry point is shown
            // ahead of it, so one read before the point's byte and shown past
            // it, while the picture decoded next is not, carries damage too
            // short for [`stray_place`] to put back (under
            // [`crate::index::STRAY`]): one B picture of a broadcast whose PES
            // time was hit 30 s ahead ended `--keep 50-70` there, 321 of its
            // 599 pictures. It is left out, the one picture it is, and the
            // copy goes on to its entry point. A copy that has reached the
            // point's byte, or whose next picture is past it as well, ends
            // as it always did. **Only on a time the packet states itself**:
            // one its order placed (an `.avi` of two MPEG-4 encodes with B
            // pictures joined, whose reference P before the join has none)
            // is the order's guess, and left out by this a P was lost and
            // the pictures after it decoded wrong.
            let damage_past = !met_as_read
                && !doubted
                && packet.pts() == Some(pts)
                && t > until + fd
                && (t - until).abs() >= fd / 2.0
                && read_at.zip(until_at).is_some_and(|(at, k)| at.saturating_add(UNTIL_SLACK) < k)
                && next_picture_shown(ist_index, in_tb, src.start_time, &mut ahead, &mut packets)
                    .is_some_and(|next| next <= until + fd);
            if damage_past {
                crate::note_once(format!(
                    "note: a picture read before the entry point at {until:.3}s carries a time \
                     {:.3}s past it, which only damage gives; it is left out of the copy",
                    t - until
                ));
                continue;
            }
            if met_as_read && t < seg.end - fd / 2.0 {
                last_copied = true;
            } else if (((t - until).abs() < fd / 2.0 || met_as_read) && entry_like(&packet))
                || t > until + fd
                || unmet
            {
                video_done = true;
                if audio_done.iter().all(|&d| d)
                    && caption_done.iter().all(|&d| d)
                    && graphics_done.iter().all(|&d| d)
                    && sub_done
                {
                    break;
                }
                continue;
            }
        }
        // Leading pictures of an open-GOP entry point present before it, so
        // they have no display slot here -- and the planner has established
        // that none of them is a reference.
        let a = *anchor.get_or_insert(t);
        if t < a - fd / 4.0 {
            continue;
        }
        let data = packet.data().unwrap_or(&[]);
        // Where this picture lands, counted from the anchor. A copy to the
        // end of the file has nothing past the anchor to stop it, so a
        // timestamp that leaps years ahead -- a crafted Matroska file can
        // say anything in 64 bits -- saturated the cast, and the sums and
        // the tick conversion after it overflowed. Held to a bound no
        // recording reaches, the arithmetic stays whole; the damage is then
        // one picture far out, and the ones after it share its place and are
        // left out as any misplaced picture is.
        let slot = ((t - a).min(FAR) / field).round() as i64;
        // Two field pictures are one frame between them, and the timeline
        // counts in fields, so a pair takes two places on it and lasts a
        // field each. The second field is placed after the first rather than
        // by its own timestamp: a recording that gives a pair one timestamp
        // between them -- or two close enough to round together -- would
        // otherwise put both fields in the same place, and the muxer would
        // take only one of them. The two are always next to each other in
        // decode order, so the first is always the one just seen.
        if src.video.field_shape.is_some() {
            if let Some(restated) =
                crate::bitstream::restated_field_shape(&src.video.codec, data, src.video.framing)
            {
                shape = restated;
            }
        }
        // Whether this picture is the second field of a pair, which goes out
        // as it came: see [`with_record_sets`].
        let mut second_field = false;
        let (display, fields) = match (
            crate::bitstream::is_field_picture(
                data,
                &src.video.codec,
                src.video.framing,
                shape.as_ref(),
            ),
            first_field.take(),
        ) {
            (true, Some(first)) => {
                second_field = true;
                (first + ctx.grid.sub, ctx.grid.sub)
            }
            (true, None) => {
                let at = display_base + slot;
                first_field = Some(at);
                // A field, in the timeline's units, as the second one is.
                (at, ctx.grid.sub)
            }
            (false, _) => (
                display_base + slot,
                ctx.grid.fields(crate::bitstream::display_fields(
                    data,
                    &src.video.codec,
                    src.video.vc1.as_ref(),
                )),
            ),
        };
        span.fields = span.fields.max(display - display_base + fields);
        span.pictures += 1;
        // The first key picture met, carrying no sets (it would have
        // restated them above): the ones it is decoded by are from before
        // this copy's read.
        if !settled && packet.is_key() && !second_field {
            settled = true;
            if let (Some(sets), Ok(at)) = (record_sets.as_mut(), u64::try_from(packet.position())) {
                *sets = sets_at_key(src, writer, at, sets);
                known_from = Some(at);
                // And the pictures after it are placed by them.
                if let Some(order) = order.as_mut() {
                    order.learn(sets);
                }
            }
        }
        // In start codes still, before the reframing below. See
        // `reframed_from_start_codes`.
        let packet = match record_sets.as_deref() {
            Some(sets) if reframed_from_start_codes && packet.is_key() && !second_field => {
                match with_record_sets(packet.data().unwrap_or(&[]), sets) {
                    Some(data) => {
                        let mut out = ff::Packet::copy(&data);
                        out.set_flags(packet.flags());
                        out
                    }
                    None => packet,
                }
            }
            _ => packet,
        };
        let packet = match (reframe, ctx.unframe) {
            (Some(r), _) if packet.is_key() || r.from != NalFraming::Length(r.nal_length) => {
                let data = packet.data().unwrap_or(&[]);
                let body = match r.from {
                    NalFraming::Length(k) if k == r.nal_length => std::borrow::Cow::Borrowed(data),
                    NalFraming::Length(k) => std::borrow::Cow::Owned(annexb_to_length(
                        &length_to_annexb(data, k),
                        r.nal_length,
                    )?),
                    NalFraming::AnnexB => {
                        std::borrow::Cow::Owned(annexb_to_length(data, r.nal_length)?)
                    }
                };
                let mut out = if packet.is_key() {
                    let sets = in_force.unwrap_or(&r.sets);
                    ff::Packet::copy(&prepend_parameter_sets(&body, sets, r.nal_length)?)
                } else {
                    ff::Packet::copy(&body)
                };
                if packet.is_key() {
                    out.set_flags(ff::packet::Flags::KEY);
                }
                out
            }
            (_, Some(u)) => {
                let annexb = length_to_annexb(packet.data().unwrap_or(&[]), u.nal_length);
                let data = if packet.is_key() {
                    prepend_parameter_sets_annexb(&annexb, in_force.unwrap_or(&u.sets))
                } else {
                    annexb
                };
                // **What these keys state is what the output last stated.**
                // An MP4 reel's sets go in front of each of its keys, under
                // the numbers the master's own use, and a copy of a `.ts`
                // after it into `.mkv`/`.mp4` compares its sets in force with
                // [`H264Sets::stated`]: left at the header's, a key of the
                // master's that matched the header went out bare and was
                // decoded by the reel's sets.
                if packet.is_key()
                    && src.video.codec == "h264"
                    && writer.octx.format().flags().contains(ff::format::Flags::GLOBAL_HEADER)
                {
                    let mut st = writer
                        .h264_sets
                        .as_mut()
                        .and_then(|h| h.stated.take())
                        .unwrap_or_else(|| header_sets(writer));
                    learn_sets(&mut st, &data);
                    writer.h264_sets.get_or_insert_with(Default::default).stated = Some(st);
                }
                let mut out = ff::Packet::copy(&data);
                if packet.is_key() {
                    out.set_flags(ff::packet::Flags::KEY);
                }
                out
            }
            (None, None) if packet.is_key() && !second_field => {
                match record_sets
                    .as_deref()
                    // **And in front of the copy a held head carries on
                    // into, whatever the output states.** The head is
                    // renumbered by the copy's first slice (see
                    // [`poc_seam::carry_on`]), which it can read only with
                    // the sets in the packet: an open-GOP x264 `.ts` remux
                    // cut into `.mkv`/`.mp4` left the head unmoved, and the
                    // decoder dropped the copy's I and the pictures after it
                    // that sorted before the head (8 of 233 lost over two
                    // ranges, silently).
                    .filter(|sets| {
                        writer.held.is_some()
                            || stated.as_deref().is_none_or(|st| sets.iter().any(|s| !st.contains(s)))
                    })
                    .and_then(|sets| with_record_sets(packet.data().unwrap_or(&[]), sets))
                {
                    Some(data) => {
                        restated_here = true;
                        let mut out = ff::Packet::copy(&data);
                        out.set_flags(packet.flags());
                        out
                    }
                    None => packet,
                }
            }
            _ => packet,
        };
        // What the output now states, from the picture as it goes out.
        if let (Some(st), true) = (stated.as_mut(), restated_here) {
            learn_sets(st, packet.data().unwrap_or(&[]));
        }
        // Dolby Vision the output has given up comes off the copied pictures
        // as well as the stream, framed however they now are.
        let packet = if ctx.signalling.strip_dovi && src.video.codec == "hevc" {
            let framing = match (reframe, ctx.unframe) {
                (Some(r), _) => NalFraming::Length(r.nal_length),
                (None, Some(_)) => NalFraming::AnnexB,
                (None, None) => src.video.framing,
            };
            // A packet of nothing but Dolby Vision (a crafted one: a real
            // access unit carries its base layer too) is left whole rather
            // than written as an empty packet.
            match crate::bitstream::strip_dolby_vision(packet.data().unwrap_or(&[]), framing) {
                Some(data) if !data.is_empty() => {
                    let mut out = ff::Packet::copy(&data);
                    out.set_flags(packet.flags());
                    out
                }
                _ => packet,
            }
        } else {
            packet
        };
        // **A joined HEVC recording that opens on a clean random access opens
        // on a broken link instead.** A CRA's picture order is read against
        // the last pictures of the recording before it, and where it read as
        // a step back the decoder put this recording's first pictures in
        // among that one's last (3 of 282 out of place, measured with x265
        // clips). A BLA is the same picture said to follow a splice: it
        // restarts the count and the pictures before it are shown first,
        // which is what the format provides the type for. Its leading
        // pictures are already gone -- the copy opens on the entry point --
        // so the ones a BLA has a decoder skip are not there. An end of
        // sequence in front of the CRA would restart the count too, but a
        // CRA after one throws away the pictures not yet shown (two, there).
        // An IDR restarts everything itself and is left as it is. A range
        // whose copy follows a copy it does not carry on from is answered
        // the same way (see [`after_a_copy`]), and so is a copy right after
        // a re-encoded stretch of its own recording: its CRA was read
        // against the encoder's last pictures, which only libav's habit of
        // starting afresh at a changed sequence header made right. See
        // [`open_the_reel`] for H.264, which has no such type.
        let packet = if writer.opening && src.video.codec == "hevc" {
            let framing = match (reframe, ctx.unframe) {
                (Some(r), _) => NalFraming::Length(r.nal_length),
                (None, Some(_)) => NalFraming::AnnexB,
                (None, None) => src.video.framing,
            };
            match broken_link(packet.data().unwrap_or(&[]), framing) {
                Some(data) => {
                    let mut out = ff::Packet::copy(&data);
                    out.set_flags(packet.flags());
                    out
                }
                None => packet,
            }
        } else {
            packet
        };
        // The one place a copied picture is not the recording's own bytes:
        // where the run has to fit a size, every picture goes through the
        // requantiser on its way out. See [`Shrink`].
        let packet = match writer.shrink.as_mut() {
            Some(shrink) => match shrink.picture(packet.data().unwrap_or(&[])) {
                Some(data) => {
                    let mut out = ff::Packet::copy(&data);
                    out.set_flags(packet.flags());
                    out
                }
                None => packet,
            },
            None => packet,
        };
        let packet = match restate.as_mut().map(|r| r.packet(packet.data().unwrap_or(&[]))) {
            Some(Ok(Some(data))) => {
                let mut out = ff::Packet::copy(&data);
                out.set_flags(packet.flags());
                out
            }
            Some(Err(e)) => {
                crate::note_once(format!(
                    "note: the pictures' aspect could not be written into a copied sequence \
                     header ({e}); that one is left as the recording states it"
                ));
                packet
            }
            _ => packet,
        };
        // Once, at the copy's first picture: see `vol_record`.
        if let Some(record) = vol_record.take() {
            if !mpeg4_has_vol(packet.data().unwrap_or(&[])) {
                if let Some(in_force) = mpeg4_vol_in_force(src, t, &record) {
                    config_owed = Some(in_force);
                }
            }
        }
        let packet = match config_owed.take() {
            Some(config) if !mpeg4_has_vol(packet.data().unwrap_or(&[])) => {
                let mut data = config;
                data.extend_from_slice(packet.data().unwrap_or(&[]));
                let mut out = ff::Packet::copy(&data);
                out.set_flags(packet.flags());
                out
            }
            _ => packet,
        };
        let mut packet = packet;
        if let Some(palette) = palette_owed.take() {
            give_palette(&mut packet, &palette);
        }
        writer.push(SegmentKind::Copy, Emitted {
            packet,
            display,
            fields,
        })?;
    }
    // Up to the last packet the sets were learnt from, not `read_at`: the
    // read goes on past the pictures for the sound, and a restatement there
    // was never looked at.
    if let (Some(sets), Some(from), Some(to)) = (record_sets, known_from, learnt_to) {
        writer.h264_sets.get_or_insert_with(Default::default).known =
            Some((src.input.url.clone(), from, to, sets));
    }
    if let Some(stated) = stated {
        writer.h264_sets.get_or_insert_with(Default::default).stated = Some(stated);
    }
    for (k, packet) in late.rest() {
        if !audio_done[k] {
            audio_done[k] = take_audio(&ctx.audio[k], src, seg, first_segment, packet, None, writer)?;
        }
    }
    packets.inner().finished()?;
    if !started {
        // **Two things look the same here and only one of them is a seek.**
        // Either the read landed past the entry point, which a larger margin
        // would cure, or the recording carries no picture there at all --
        // which is what a disc index that disagrees with its own stream reads
        // like, and measured here on one clip of one recorder's disc, where a
        // whole stretch of the entry-point map states times six seconds in
        // front of the pictures it indexes. How far the first picture that
        // could have started a copy is past the entry point tells them apart,
        // so it is said rather than guessed at.
        if let Some(found) = instead.filter(|_| overshot) {
            bail!(
                "the entry point at {:.3}s was passed without being met, and the first picture a \
                 copy could start on is {:.3}s further on, at {found:.3}s. Either the read \
                 overshot it, with {:.1}s of margin allowed for that, or the recording carries no \
                 entry point there and its index is describing something else.",
                seg.start,
                found - seg.start,
                src.seek_margin
            );
        }
        bail!("could not find the entry point at {:.3}s", seg.start);
    }
    Ok(held_to_the_end(span, anchor, seg, src, ctx))
}

/// How the pictures of a re-encoded segment are produced.
///
/// Every codec this program cuts has an encoder in libavcodec, bar one.
/// There is no VC-1 encoder anywhere -- not in libavcodec, not on a graphics
/// card -- so a Blu-ray written in VC-1 had nothing to build its partial
/// GOPs with, and a cut of one could only ever be a copy that began and
/// ended where the recording's own entry points happened to fall. See
/// [`smartcut_vc1`], which writes the few dozen pictures such a cut needs.
enum Pictures {
    Libav(Box<SeamEncoder>),
    Vc1(Box<smartcut_vc1::Encoder>),
}

/// A libavcodec encoder, and the format it is handed its pictures in where
/// it cannot take the decoder's own. See [`taken_as`].
///
/// Everything but the sending is the encoder's own, through `Deref`; the
/// sending converts first, so that a caller handing it decoded pictures need
/// not know.
struct SeamEncoder {
    encoder: ff::encoder::video::Encoder,
    /// The format the encoder was opened at, where that is not the
    /// recording's; the scaler is built for the first picture's shape and
    /// again whenever that changes.
    into: Option<ff::format::Pixel>,
    scaler: Option<((u32, u32, ff::format::Pixel), ff::software::scaling::Context)>,
    /// What an HEVC encoder writes is renumbered with. See [`hevc_ids`].
    hevc_ids: Option<hevc_ids::Renumber>,
}

impl std::ops::Deref for SeamEncoder {
    type Target = ff::encoder::video::Encoder;
    fn deref(&self) -> &Self::Target {
        &self.encoder
    }
}

impl std::ops::DerefMut for SeamEncoder {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.encoder
    }
}

impl SeamEncoder {
    fn send_frame(&mut self, frame: &ff::frame::Video) -> Result<()> {
        let Some(into) = self.into.filter(|&f| f != frame.format()) else {
            self.encoder.send_frame(frame)?;
            return Ok(());
        };
        let shape = (frame.width(), frame.height(), frame.format());
        if self.scaler.as_ref().is_none_or(|(was, _)| *was != shape) {
            let ctx = ff::software::scaling::Context::get(
                shape.2,
                shape.0,
                shape.1,
                into,
                shape.0,
                shape.1,
                ff::software::scaling::Flags::POINT | ff::software::scaling::Flags::BITEXACT,
            )?;
            self.scaler = Some((shape, ctx));
        }
        let (_, ctx) = self.scaler.as_mut().expect("built just above");
        let mut out = ff::frame::Video::empty();
        ctx.run(frame, &mut out)?;
        // The picture's own time, kind, fields and colour go with it.
        unsafe {
            if ff::ffi::av_frame_copy_props(out.as_mut_ptr(), frame.as_ptr()) < 0 {
                bail!("cannot carry a picture's properties into {into:?}");
            }
        }
        self.encoder.send_frame(&out)?;
        Ok(())
    }
}

/// The format an encoder is to be opened at for a recording whose own it
/// does not take, where there is one that loses nothing the encoder could
/// have kept; `None` where it takes the recording's, or has nothing to offer
/// in its place (and then refuses to open, as it always did).
///
/// **Two shapes no encoder here writes as they are decoded.** ProRes 4444
/// and 4444 XQ decode to twelve bits, and libavcodec's ProRes encoders take
/// ten: every re-encode of such a recording -- a range shorter than the
/// shortest copy, any transition at a join -- stopped at "cannot open
/// encoder: Invalid argument". The seam is written from ten, which is what
/// the ProRes encoders have; the copied pictures keep their twelve. And an
/// RGB H.264 (libx264rgb's, OBS's lossless RGB) decodes to planar GBR, which
/// libx264rgb takes packed: the same samples in another order. QuickTime
/// Animation in "thousands of colours" decodes to 15-bit RGB in the
/// machine's byte order and is written in the other one: the same samples
/// again.
fn taken_as(codec: &ff::codec::codec::Codec, from: i32) -> Option<ff::format::Pixel> {
    use ff::ffi::AVPixelFormat as F;
    use ff::format::Pixel as P;
    let listed: Vec<P> = codec.video().ok()?.formats()?.collect();
    let raw = |p: P| F::from(p) as i32;
    if listed.is_empty() || listed.iter().any(|&p| raw(p) == from) {
        return None;
    }
    // Only for the shapes named above. A twelve-bit H.264, HEVC or
    // DNxHR whose encoder stops at ten is refused as it always was: its
    // seams would state another bit depth than the pictures copied around
    // them, inside one stream. A ProRes picture states none.
    let id = codec.id();
    let instead: &[P] = match from {
        f if id == ff::codec::Id::PRORES && f == F::AV_PIX_FMT_YUV444P12LE as i32 => {
            &[P::YUV444P10LE]
        }
        f if id == ff::codec::Id::PRORES && f == F::AV_PIX_FMT_YUVA444P12LE as i32 => {
            &[P::YUVA444P10LE]
        }
        f if id == ff::codec::Id::PRORES && f == F::AV_PIX_FMT_YUV422P12LE as i32 => {
            &[P::YUV422P10LE]
        }
        f if id == ff::codec::Id::H264 && f == F::AV_PIX_FMT_GBRP as i32 => {
            &[P::BGRZ, P::BGR24, P::RGB24]
        }
        f if id == ff::codec::Id::QTRLE && f == F::AV_PIX_FMT_RGB555LE as i32 => &[P::RGB555BE],
        _ => &[],
    };
    instead.iter().copied().find(|p| listed.contains(p))
}

/// The quantizer step VC-1 pictures are written at when nothing says
/// otherwise.
///
/// Fine. What this encoder writes is intra pictures, which are several times
/// the size of the predicted ones they stand in for, so a step that would be
/// extravagant over a whole recording costs a fraction of a second of it
/// here -- and what it buys is that the splice cannot be seen. Measured
/// against the pictures it replaces, this lands around 46dB.
pub const VC1_DEFAULT_QUANT: u8 = 4;

impl Pictures {
    /// Pictures of a stated shape, whoever is being decoded into them.
    ///
    /// Two callers and two meanings. A seam passes the recording's own
    /// shape, because what it writes stands among that recording's pictures.
    /// A reel that does not match the master passes the *master's*, because
    /// what it writes stands among the master's -- and the size, the rate
    /// and the codec then describe a recording other than the one being
    /// read. See [`crate::conform`].
    fn open_into(
        video: &crate::VideoInfo,
        bit_rate: usize,
        params: &ff::codec::Parameters,
        opts: &CutOptions,
        signalling: &Signalling,
    ) -> Result<Self> {
        if matches!(video.codec.as_str(), "vc1" | "wmv3") {
            let shape = video.vc1.as_ref().ok_or_else(|| {
                anyhow!(
                    "this recording never states an advanced-profile sequence header, which is \
                     what a picture has to be written against, so the partial GOPs at the ends \
                     of a range cannot be re-encoded. A range whose ends fall on the \
                     recording's own entry points can still be cut"
                )
            })?;
            let step = opts.vc1_quant.unwrap_or(VC1_DEFAULT_QUANT);
            let encoder = smartcut_vc1::Encoder::new(shape, video.width, video.height, step)
                .map_err(|e| anyhow!("cannot write VC-1 for this recording: {e}"))?;
            return Ok(Pictures::Vc1(Box::new(encoder)));
        }
        Ok(Pictures::Libav(Box::new(open_encoder(
            video, bit_rate, params, opts, signalling,
        )?)))
    }
}

/// Turn a decoded picture into a VC-1 one.
///
/// The pulldown flags come back off the frame the decoder handed over, so
/// the re-encoded pictures are shown for exactly as long as the ones they
/// replace -- which is what keeps a 2:3 pattern intact across the splice.
fn encode_vc1(
    encoder: &smartcut_vc1::Encoder,
    frame: &ff::frame::Video,
    fields: i64,
) -> Result<ff::Packet> {
    if frame.format() != ff::format::Pixel::YUV420P {
        bail!(
            "a VC-1 picture came back as {:?}, which is not 4:2:0",
            frame.format()
        );
    }
    let (width, height) = (frame.width() as usize, frame.height() as usize);
    let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
    let plane = |i: usize, w: usize, h: usize| smartcut_vc1::Plane {
        data: frame.data(i),
        stride: frame.stride(i),
        width: w,
        height: h,
    };
    let tff =
        unsafe { (*frame.as_ptr()).flags & ff::ffi::AV_FRAME_FLAG_TOP_FIELD_FIRST as i32 != 0 };
    // A picture shown for three fields is one whose first field is repeated;
    // anything longer is a whole frame shown again, which only a progressive
    // stream says.
    let (rff, rptfrm) = match fields {
        3 => (true, 0),
        // RPTFRM is two bits wide.
        n if n > 3 => (false, ((n - 2) / 2).min(3) as u8),
        _ => (false, 0),
    };
    let picture = smartcut_vc1::Frame {
        y: plane(0, width, height),
        u: plane(1, cw, ch),
        v: plane(2, cw, ch),
        tff,
        rff,
        rptfrm,
    };
    let mut packet = ff::Packet::copy(&encoder.encode(&picture));
    packet.set_flags(ff::packet::Flags::KEY);
    Ok(packet)
}

/// What a recording says about the display it was mastered on, and about the
/// brightest thing in it.
///
/// **HDR10 is two SEI messages, and they travel in the pictures.** Not in the
/// container -- the files measured here have nothing at stream level -- so a
/// stretch written by this program's encoder arrives without them while the
/// copied pictures on either side still carry theirs. A player reads them to
/// decide how to fit the picture to the screen in front of it, so what that
/// costs is the tone mapping changing partway through: on a 20 second cut of
/// a 4K HDR clip, the first 2.8 seconds were the re-encoded ones and the only
/// ones with nothing to say.
///
/// Read by decoding one picture, which is what turns the SEI into something
/// that can be handed to an encoder. Done once per cut, and only when there
/// is a stretch to re-encode at all.
type Mastering = Vec<(ff::ffi::AVFrameSideDataType, Vec<u8>)>;

/// Everything a re-encoded picture has to be told so that it describes itself
/// the way the copied pictures around it do.
///
/// Three separate things travel in the pictures rather than the container,
/// and every one of them is a way for a cut to change how a player fits the
/// picture to the screen partway through.
#[derive(Default, Clone)]
struct Signalling {
    /// Mastering display, content light level, and one picture's Dolby
    /// Vision metadata, handed to the encoder as `decoded_side_data` --
    /// which is where libx265 looks. Empty for everything that is not HDR.
    side: Mastering,
    /// The transfer characteristic the recording's own sequence header
    /// writes, where a decoder resolves a different one. See
    /// [`crate::bitstream::coded_transfer`].
    coded_transfer: Option<u8>,
    /// Whether the re-encoded pictures can carry the recording's Dolby
    /// Vision. False where it has none, and where the encoder refuses it.
    dovi: bool,
    /// Whether the recording carries Dolby Vision at all, which is what
    /// decides whether `dovi` being false is worth saying out loud.
    has_dovi: bool,
    /// Whether the output gives up Dolby Vision altogether: the stream's
    /// record comes off, and so do the RPUs and the enhancement layer of
    /// every copied picture. Only where the encoder refuses it *and* the
    /// pictures have something to fall back to. See [`dovi_fallback`].
    strip_dovi: bool,
    /// The rate and the decoder buffer the recording's own MPEG-2 sequence
    /// header states, in the units it states them in. See
    /// [`crate::bitstream::mpeg2_rate`].
    mpeg2_rate: Option<(u32, u32)>,
    /// The most reference frames an H.264 seam may keep, where the copy it
    /// stands in front of opens on a picture other than an IDR: that copy's
    /// own `max_num_ref_frames`. Set per seam, never for the whole cut; see
    /// [`refs_before`].
    refs: Option<i64>,
    /// The pixel aspect the pictures have to state themselves, where the
    /// output keeps no aspect of its own to state it for them. See
    /// [`restated_sar`].
    restate_sar: Option<(i32, i32)>,
    /// The H.264 parameter set numbers (sequence and picture, one bit each
    /// below 64) the recording's own record and opening packets use. A seam
    /// is written under a number none of them has; see [`seam_set_id`].
    h264_ids: u64,
    /// The HEVC parameter set numbers the recording's own record and
    /// opening packets use. A seam's sets are renumbered to ones none of
    /// them has; see [`hevc_ids`].
    hevc_ids: hevc_ids::Used,
    /// How many slices the recording's first key picture is coded in, where
    /// that is more than one. See [`open_encoder_as`].
    h264_slices: Option<usize>,
    /// How many pictures apart the encoder puts its key pictures, where that
    /// is the master's own GOP rather than "never": a whole reel written in
    /// the master's shape. Never set for a seam. See [`master_gop`].
    gop: Option<i32>,
}

/// How many pictures apart a master's own key pictures come, as the median
/// of its entry points' spacing; `None` where it has too few to say.
///
/// **A reel written whole into the master's shape is not a seam.** A seam
/// is a partial GOP, shorter than the GOPs either side of it, and is written
/// with no key picture past its first. A reel that does not match the
/// master is re-encoded from its first picture to its last, and written that
/// way it had one key picture for up to 600 pictures: a phone clip joined
/// onto a camera's 720p master went into a `.ts` as one IDR and 199 pictures
/// after it, a seek into the reel decoded nothing, and an hour of a DVD
/// conformed onto a DVD master had a key picture every 20 seconds where a
/// DVD has one every half. Held to the master's own spacing, the reel can be
/// entered where the master's pictures can.
fn master_gop(src: &Source) -> Option<i32> {
    let mut gaps: Vec<f64> = src
        .points
        .windows(2)
        .map(|w| w[1].time - w[0].time)
        .filter(|g| g.is_finite() && *g > 0.0)
        .collect();
    if gaps.len() < 2 || !(src.video.frame_rate.is_finite() && src.video.frame_rate > 0.0) {
        return None;
    }
    gaps.sort_by(f64::total_cmp);
    let median = gaps[gaps.len() / 2];
    Some(((median * src.video.frame_rate).round() as i32).clamp(1, 600))
}

/// The parameter set number an H.264 seam is written under: the lowest from
/// one up that the recording's own sets (`ids`, see [`Signalling::h264_ids`])
/// do not use.
///
/// **A seam's sets differ from the copy's, and under the same number they
/// replace them.** x264 numbers its sequence and picture sets 0, and so does
/// nearly every recording. Written as 0, the seam's set redefined the
/// recording's in the middle of its sequence -- after a copy that opens on
/// an I picture that is not an IDR there is nothing to restart it -- and a
/// player that seeks into the first copied group after a seam, before the
/// recording restates its own set, decodes the copy by the seam's: an x264
/// open-GOP recording cut to `.ts` showed broken B pictures to the end of
/// the file after 4-15 % of `ffmpeg -ss` seeks. Never 0, so that a cut of a
/// cut whose first range was re-encoded (its opening packets say the old
/// seam's number) does not take the number its copies use.
fn seam_set_id(ids: u64) -> u32 {
    (1..32).find(|&i| ids & (1u64 << i) == 0).unwrap_or(31)
}

/// The reference frames an x264 seam is held to, where it is held: the
/// copy's own count (see [`refs_before`]), x264's three included -- a seam
/// with a B pyramid keeps four unless told otherwise (see
/// [`open_encoder_as`]), so a copy keeping three is not left to the default.
fn capped_refs(signalling: &Signalling) -> Option<i64> {
    signalling.refs.filter(|&r| (1..=X264_REFS).contains(&r))
}

/// The parameter set numbers among `nals`, one bit each. See
/// [`Signalling::h264_ids`].
fn h264_set_ids<'a>(nals: impl IntoIterator<Item = &'a [u8]>) -> u64 {
    nals.into_iter()
        .filter_map(poc_seam::set_id)
        .filter(|&id| id < 64)
        .fold(0, |ids, id| ids | (1u64 << id))
}

/// A copied H.264 key picture with the recording's own parameter sets
/// (`sets`, from its record) put in front of its slices, after its access
/// unit delimiter; `None` where it carries a set of its own already, or its
/// first slice names a picture set the record does not hold.
///
/// **A seam's sets are numbered apart from the recording's, so they no
/// longer stand in for them.** A transport stream that an MP4 or Matroska
/// file was copied into (`ffmpeg -c copy x.ts`) carries the sets in front of
/// its IDRs alone: the I pictures of an open-GOP x264 encode, which are its
/// entry points, have none, and a decoder knows the sets from the head of
/// the file. A cut that opens on a seam writes the seam's sets at its head
/// and nothing else, so the copy after it named a set the cut never stated:
/// "non-existing PPS 0 referenced", 40 of 137 pictures decoded. A recording
/// that restates its sets at every entry point -- every broadcast, every
/// disc -- is not touched.
///
/// **The sets in force, not the record's.** The record holds the sets the
/// recording opened with; two encodes put one after the other into a
/// transport stream (`ffmpeg -f concat -c copy`) state the second one's
/// under the same numbers in front of its own IDR, and the record's put in
/// front of each of its I pictures had them decoded by the first encode's
/// sets from there on: a range from the first encode into the second
/// decoded 49 of the 149 pictures it copied. `sets` is what the pictures
/// read so far have restated (see [`learn_sets`]), and is the record only
/// until they have.
pub(crate) fn with_record_sets(data: &[u8], sets: &[Vec<u8>]) -> Option<Vec<u8>> {
    let kind = |nal: &[u8]| nal.first().map(|b| b & 0x1F);
    let nals = crate::bitstream::nal_payloads(data, NalFraming::AnnexB);
    if nals.iter().any(|n| matches!(kind(n), Some(7 | 8))) {
        return None;
    }
    let slice = nals.iter().find(|n| matches!(kind(n), Some(1 | 5)))?;
    let pps = poc_seam::slice_pps(slice)?;
    if !sets.iter().any(|s| kind(s) == Some(8) && poc_seam::set_id(s) == Some(pps)) {
        return None;
    }
    // After the delimiter, which opens the access unit where there is one.
    let at = match (nals.first(), nals.get(1)) {
        (Some(aud), Some(next)) if kind(aud) == Some(9) => {
            let mut at = (next.as_ptr() as usize - data.as_ptr() as usize).checked_sub(3)?;
            if at > 0 && data[at - 1] == 0 {
                at -= 1;
            }
            at
        }
        _ => 0,
    };
    let mut out = Vec::with_capacity(data.len() + sets.iter().map(|s| s.len() + 4).sum::<usize>());
    out.extend_from_slice(&data[..at]);
    // Sequence sets first: a picture set is read against its sequence set.
    let sequence = sets.iter().filter(|s| kind(s) == Some(7));
    for s in sequence.chain(sets.iter().filter(|s| kind(s) == Some(8))) {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(s);
    }
    out.extend_from_slice(&data[at..]);
    Some(out)
}

/// `sets` with a packet's own H.264 parameter sets taken in, as a decoder
/// takes them: each replaces the set of its kind and number. Whether the
/// packet restated any. See [`with_record_sets`].
fn learn_sets(sets: &mut Vec<Vec<u8>>, data: &[u8]) -> bool {
    let mut restated = false;
    for nal in crate::bitstream::nal_payloads(data, NalFraming::AnnexB) {
        if !matches!(nal.first().map(|b| b & 0x1F), Some(7 | 8)) {
            continue;
        }
        restated = true;
        put_set(sets, nal);
    }
    restated
}

/// `sets` with `nal` in place of the set of its kind and number.
fn put_set(sets: &mut Vec<Vec<u8>>, nal: &[u8]) {
    let kind = |nal: &[u8]| nal.first().map(|b| b & 0x1F);
    let (k, id) = (kind(nal), poc_seam::set_id(nal));
    match sets.iter_mut().find(|s| kind(s) == k && poc_seam::set_id(s) == id) {
        Some(s) => {
            if s.as_slice() != nal {
                *s = nal.to_vec();
            }
        }
        None => sets.push(nal.to_vec()),
    }
}

/// The H.264 parameter sets an MP4 or Matroska output's header states: its
/// video stream's `avcC` (an MP4 master's), else its record in start codes.
/// See [`H264Sets::stated`].
fn header_sets(writer: &Writer) -> Vec<Vec<u8>> {
    writer.octx.stream(0).map_or_else(Vec::new, |s| {
        let params = s.parameters();
        let extradata = unsafe {
            let p = params.as_ptr();
            if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize).to_vec()
            }
        };
        match parameter_sets("h264", &extradata) {
            sets if sets.is_empty() => record_sets_of(&params),
            sets => sets,
        }
    })
}

/// The H.264 parameter sets a stream's record holds.
pub(crate) fn record_sets_of(params: &ff::codec::Parameters) -> Vec<Vec<u8>> {
    let record = unsafe {
        let p = params.as_ptr();
        if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize).to_vec()
        }
    };
    crate::bitstream::nal_payloads(&record, NalFraming::AnnexB)
        .into_iter()
        .filter(|nal| nal.first().is_some_and(|b| matches!(b & 0x1F, 7 | 8)))
        .map(<[u8]>::to_vec)
        .collect()
}

/// [`sets_in_force`] at byte `at` of `src`: what the last read of the same
/// recording knew, where `at` lies in the bytes it read after the sets were
/// last restated; else read back no further than where it stopped, where
/// that is in front of `at`; and remembered for the next. `record` is what
/// is in force where nothing is known. A range's re-encoded tail lies in
/// the bytes its copy read, and reads nothing.
fn sets_at_key(src: &Source, writer: &mut Writer, at: u64, record: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let sets = match writer.h264_sets.as_ref().and_then(|h| h.known.as_ref()) {
        Some((url, from, to, known)) if *url == src.input.url && (*from..=*to).contains(&at) => {
            known.clone()
        }
        Some((url, _, to, known)) if *url == src.input.url && *to < at => {
            sets_in_force(src, at, *to, known)
        }
        _ => sets_in_force(src, at, 0, record),
    };
    writer.h264_sets.get_or_insert_with(Default::default).known =
        Some((src.input.url.clone(), at, at, sets.clone()));
    sets
}

/// What a walk of an H.264 recording in start codes meets of its parameter
/// sets in band: every SPS and PPS whose bytes are not those of the last set
/// of its kind and number met before it, with the byte its packet starts at,
/// in file order. See [`Source::sets_restated`], which is where it ends up,
/// and [`sets_in_force`], which answers from it without reading.
///
/// A recording that restates the same sets at every IDR keeps the first of
/// them and nothing more; a splice of two encodes keeps the second's where
/// its IDR is, however far that is from the range that needs them.
#[derive(Default)]
pub(crate) struct SetsMet {
    now: Vec<Vec<u8>>,
    changes: Vec<(u64, Vec<u8>)>,
    /// A change met in a packet with no byte, or more of them than a
    /// recording has any business making: nothing is kept, and the look-back
    /// answers as it did before there was this.
    lost: bool,
}

/// More changes than this and [`SetsMet`] keeps none.
const SETS_MET_MOST: usize = 1 << 16;

impl SetsMet {
    /// One packet of the pictures, in file order.
    pub(crate) fn see(&mut self, position: i64, data: &[u8]) {
        if self.lost {
            return;
        }
        for nal in crate::preview::restated(data, NalFraming::AnnexB) {
            if self.now.iter().any(|s| s.as_slice() == nal) {
                continue;
            }
            match u64::try_from(position) {
                Ok(at) if self.changes.len() < SETS_MET_MOST => self.changes.push((at, nal.to_vec())),
                _ => {
                    self.lost = true;
                    self.changes = Vec::new();
                    return;
                }
            }
            put_set(&mut self.now, nal);
        }
    }

    /// What was met, where all of it could be kept.
    pub(crate) fn finish(self) -> Option<Vec<(u64, Vec<u8>)>> {
        (!self.lost).then_some(self.changes)
    }
}

#[cfg(test)]
mod sets_met_tests {
    use super::SetsMet;

    /// An access unit in start codes: a delimiter, `sets`, then a slice.
    fn unit(sets: &[&[u8]], slice: u8) -> Vec<u8> {
        let mut out = vec![0, 0, 0, 1, 0x09, 0xf0];
        for s in sets {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(s);
        }
        out.extend_from_slice(&[0, 0, 1, slice, 0x88, 0x84, 0x21]);
        out
    }

    #[test]
    fn a_splice_keeps_the_second_encodes_sets_and_a_restatement_keeps_nothing() {
        // Both numbered 0: the first encode's, then the second's.
        let (sps_a, pps_a): (&[u8], &[u8]) = (&[0x67, 0x64, 0x00, 0x1e, 0xac, 0xd9], &[0x68, 0xeb, 0xe3, 0xcb]);
        let (sps_b, pps_b): (&[u8], &[u8]) = (&[0x67, 0x4d, 0x00, 0x1f, 0xac, 0xd8], &[0x68, 0xea, 0xe3, 0xc9]);
        let mut met = SetsMet::default();
        met.see(0, &unit(&[sps_a, pps_a], 0x65));
        met.see(9_000, &unit(&[], 0x41));
        met.see(20_000, &unit(&[sps_a, pps_a], 0x65));
        met.see(40_000_000, &unit(&[sps_b, pps_b], 0x65));
        met.see(90_000_000, &unit(&[], 0x01));
        met.see(95_000_000, &unit(&[sps_b], 0x65));
        assert_eq!(
            met.finish(),
            Some(vec![
                (0, sps_a.to_vec()),
                (0, pps_a.to_vec()),
                (40_000_000, sps_b.to_vec()),
                (40_000_000, pps_b.to_vec()),
            ])
        );
        // A change that cannot be placed: nothing is kept.
        let mut met = SetsMet::default();
        met.see(0, &unit(&[sps_a, pps_a], 0x65));
        met.see(-1, &unit(&[sps_b], 0x65));
        assert_eq!(met.finish(), None);
        // One that restates what is in force, without a byte, loses nothing.
        let mut met = SetsMet::default();
        met.see(0, &unit(&[sps_a, pps_a], 0x65));
        met.see(-1, &unit(&[sps_a, pps_a], 0x65));
        assert_eq!(met.finish().map(|m| m.len()), Some(2));
    }
}

/// How far in front of a copy's first key picture [`sets_in_force`] reads,
/// nearest first: 32 MiB in all.
const SETS_LOOK_BACK: [u64; 3] = [2 << 20, 8 << 20, 32 << 20];

/// The H.264 parameter sets in force at byte `at` of a recording whose key
/// picture there carries none: `known` (what is in force at byte `floor`)
/// with what the pictures between restate: what the walk met there, where it
/// kept that ([`Source::sets_restated`]), and nothing is read; else the
/// nearest restatement found reading back from `at` (see
/// [`SETS_LOOK_BACK`]); `known` where none is found that far back, or the
/// recording cannot be read by bytes.
///
/// **What a copy's own read meets is not enough.** Two encodes put one after
/// the other into a transport stream (`ffmpeg -f concat -c copy`) restate
/// the second one's sets, under the same numbers, only in front of its IDR.
/// A range that opens past that IDR, with the seek landing after it, meets
/// nothing but the record's -- the first encode's -- and the copy was
/// decoded by them: `--keep 16-20` of such a splice, 90 pictures, none of
/// them right. Nor is what an earlier copy of the recording left, unless it
/// was read in front of this one: a join of two pieces of one file, the
/// later piece first, opened the earlier piece on the later part's sets.
/// Only a recording whose key pictures carry no sets reads here, so a
/// broadcast or a disc reads nothing more.
pub(crate) fn sets_in_force(src: &Source, at: u64, floor: u64, known: &[Vec<u8>]) -> Vec<Vec<u8>> {
    if !src.byte_seekable || at <= floor {
        return known.to_vec();
    }
    // **What the walk met, where it was kept: nothing is read.** The
    // look-back below reads up to 32 MiB a range on a remux whose sets are
    // stated at its head alone, finding nothing, and it stops there: a
    // splice whose second encode's IDR lies further back than that was
    // copied, previewed and checked by the first encode's sets.
    if let Some(met) = &src.sets_restated {
        let mut sets = known.to_vec();
        for (_, s) in met.iter().filter(|(p, _)| (floor..at).contains(p)) {
            put_set(&mut sets, s);
        }
        return sets;
    }
    let Ok((mut ictx, ist_index)) = open_input(&src.input.url) else {
        return known.to_vec();
    };
    // The nearest restatement of each set, nearest window first. Read on
    // until both kinds are found: a window that restates a picture set alone
    // is read against a sequence set stated further back, not the record's.
    let kind = |nal: &[u8]| nal.first().map(|b| b & 0x1F);
    let mut found: Vec<Vec<u8>> = Vec::new();
    let mut end = at;
    for back in SETS_LOOK_BACK {
        let from = at.saturating_sub(back).max(floor);
        if from >= end {
            continue;
        }
        // Stream index -1 with AVSEEK_FLAG_BYTE: the timestamp is a byte.
        let placed = unsafe {
            ff::ffi::av_seek_frame(ictx.as_mut_ptr(), -1, from as i64, ff::ffi::AVSEEK_FLAG_BYTE) >= 0
        };
        if !placed {
            break;
        }
        let mut window = Vec::new();
        for (stream, packet) in ictx.read_packets() {
            if stream.index() != ist_index {
                continue;
            }
            let Ok(pos) = u64::try_from(packet.position()) else { continue };
            if pos >= end {
                break;
            }
            if pos >= from {
                learn_sets(&mut window, packet.data().unwrap_or(&[]));
            }
        }
        for s in window {
            if !found.iter().any(|f| kind(f) == kind(&s) && poc_seam::set_id(f) == poc_seam::set_id(&s)) {
                found.push(s);
            }
        }
        let has = |k: u8| found.iter().any(|f| kind(f) == Some(k));
        if (has(7) && has(8)) || from <= floor {
            break;
        }
        end = from;
    }
    let mut sets = known.to_vec();
    for s in &found {
        put_set(&mut sets, s);
    }
    sets
}

/// What [`length_sets_at`] has learnt of one recording: whether its first
/// key picture carries parameter sets in band, and the sets each key picture
/// it read carries (by its time in microseconds; `None` where the key
/// picture could not be read).
///
/// Kept by the file's name, length and time of writing, as [`crate::preview`]
/// keeps what it found in force: a file written again at the same name in
/// one process (the GUI's) is read again, not answered for by the old one's
/// key pictures.
#[derive(Default)]
pub(crate) struct LengthKeys {
    url: String,
    length: u64,
    modified: Option<std::time::SystemTime>,
    restates: Option<bool>,
    carried: std::collections::HashMap<i64, Option<Vec<Vec<u8>>>>,
    /// The stream record's (`avcC`'s) sets, taken from the open that read
    /// the first key picture, for a caller that has no record of its own at
    /// hand (see [`length_sets_known`]).
    record: Option<Vec<Vec<u8>>>,
}

/// The name, length and time of writing [`LengthKeys`] are kept by.
fn length_keys_of(src: &Source) -> (String, u64, Option<std::time::SystemTime>) {
    let meta = std::fs::metadata(&src.path).ok();
    (
        src.input.url.clone(),
        meta.as_ref().map_or(0, |m| m.len()),
        meta.and_then(|m| m.modified().ok()),
    )
}

/// What [`length_sets_at`] has read of the last few recordings, for the
/// whole process: every cut, every check and every preview of a recording
/// asks its first key picture once, not once a range.
static LENGTH_KEYS: std::sync::Mutex<Vec<LengthKeys>> = std::sync::Mutex::new(Vec::new());

/// [`length_sets_at`] with what this process already knows of the recording
/// ([`LENGTH_KEYS`]). `record` is the stream record's sets; `None` takes
/// them from the open that read the first key picture -- `--verify`, which
/// otherwise opened and probed the recording once a range only to read it.
pub(crate) fn length_sets_known(
    src: &Source,
    time: f64,
    record: Option<&[Vec<u8>]>,
) -> Option<(Vec<Vec<u8>>, f64)> {
    if src.video.codec != "h264" || !matches!(src.video.framing, NalFraming::Length(_)) || src.points.is_empty() {
        return None;
    }
    let (url, length, modified) = length_keys_of(src);
    // Taken out while the file is read, so that a read of another file is not
    // held up behind it; a read of the same one meanwhile starts afresh.
    let mut memo = LENGTH_KEYS
        .lock()
        .ok()
        .and_then(|mut all| {
            let i = all
                .iter()
                .position(|m| m.url == url && m.length == length && m.modified == modified)?;
            Some(all.remove(i))
        })
        .unwrap_or_default();
    let found = length_sets_at(src, &mut memo, time, record);
    if let Ok(mut all) = LENGTH_KEYS.lock() {
        all.retain(|m| m.url != memo.url);
        if all.len() >= 8 {
            all.remove(0);
        }
        all.push(memo);
    }
    found
}

/// The H.264 parameter sets in force at the key picture shown at `time` of
/// a recording in lengths (MP4, Matroska) whose key picture there carries
/// none, where they are not `record` (its `avcC`'s): `record` with what the
/// nearest key pictures before it restate, read back key picture by key
/// picture until a sequence and a picture set are found, and the time of the
/// key picture the look-back stopped at. `None` where nothing before it
/// restates other sets.
///
/// **What a copy's own read meets is not enough, and a file in lengths cannot
/// be read back by bytes.** Two encodes spliced into a transport stream and
/// remuxed (`ffmpeg -i spliced.ts -c copy x.mp4`) restate the second one's
/// sets in front of its IDR only. A range opening further past that IDR than
/// the seek margin reaches met nothing but the `avcC`'s -- the first
/// encode's -- and its copy and its re-encoded head were decoded by them.
///
/// Only a recording whose first key picture carries sets in band can restate
/// others, so that is asked once (memoised in `memo`), and every other one --
/// every encoder's own MP4 or Matroska file, which keeps its sets in the
/// record alone -- reads one packet more and no further. A phone's file that
/// restates its sets at every key picture never asks: its copy's first key
/// picture carries its own. Each key picture is read once per recording.
///
/// `record` `None`: the record the open that read the first key picture
/// found. Asked through [`length_sets_known`], which keeps `memo` for the
/// process.
pub(crate) fn length_sets_at(
    src: &Source,
    memo: &mut LengthKeys,
    time: f64,
    record: Option<&[Vec<u8>]>,
) -> Option<(Vec<Vec<u8>>, f64)> {
    let NalFraming::Length(n) = src.video.framing else {
        return None;
    };
    if src.video.codec != "h264" || src.points.is_empty() {
        return None;
    }
    let (url, length, modified) = length_keys_of(src);
    if memo.url != url || memo.length != length || memo.modified != modified {
        *memo = LengthKeys {
            url,
            length,
            modified,
            ..Default::default()
        };
    }
    let fd = src.video.frame_duration();
    let kind = |nal: &[u8]| nal.first().map(|b| b & 0x1F);
    // Opened once the first key picture has to be read, and only then.
    let mut opened: Option<Option<(crate::input::Demux, usize)>> = None;
    let mut carried = |i: usize, memo: &mut LengthKeys| -> Option<Vec<Vec<u8>>> {
        // By the key picture's time, not its place in the list: the memo
        // outlives one Source, and another index of the same file (the
        // container's, then a walk's) can list other key pictures.
        let stamp = (src.points[i].time * 1e6).round() as i64;
        if let Some(c) = memo.carried.get(&stamp) {
            return c.clone();
        }
        let (ictx, index) = opened.get_or_insert_with(|| open_input(&src.input.url).ok()).as_mut()?;
        if memo.record.is_none() {
            memo.record = ictx.stream(src.video.stream_index).map(|stream| {
                let params = stream.parameters();
                let extradata = unsafe {
                    let p = params.as_ptr();
                    if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
                        Vec::new()
                    } else {
                        std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize).to_vec()
                    }
                };
                parameter_sets("h264", &extradata)
            });
        }
        let at = src.points[i].time;
        let sets = (|| {
            let tb = f64::from(ictx.stream(*index)?.time_base());
            // A quarter of a picture past it, and back to the key picture
            // at or before: a table of decode times finds it all the same.
            let ts = ((at + fd / 4.0 + src.start_time) / tb).round() as i64;
            let placed = unsafe {
                ff::ffi::av_seek_frame(ictx.as_mut_ptr(), *index as i32, ts, ff::ffi::AVSEEK_FLAG_BACKWARD) >= 0
            };
            if !placed {
                return None;
            }
            let (_, key) = ictx.read_packets().take(4096).find(|(s, _)| s.index() == *index)?;
            let t = key.pts()? as f64 * tb - src.start_time;
            if !key.is_key() || (t - at).abs() >= fd / 2.0 {
                return None;
            }
            Some(
                crate::bitstream::nal_payloads(key.data().unwrap_or(&[]), NalFraming::Length(n))
                    .into_iter()
                    .filter(|nal| matches!(kind(nal), Some(7 | 8)))
                    .map(<[u8]>::to_vec)
                    .collect::<Vec<_>>(),
            )
        })();
        memo.carried.insert(stamp, sets.clone());
        sets
    };
    let restates = match memo.restates {
        Some(r) => r,
        None => {
            let r = carried(0, memo).is_some_and(|s| !s.is_empty());
            memo.restates = Some(r);
            r
        }
    };
    if !restates {
        return None;
    }
    // The key pictures in front of this one, its own place in the list left
    // out where it is on it.
    let mut before = src.points.partition_point(|p| p.time < time + fd / 2.0);
    if before > 0 && (src.points[before - 1].time - time).abs() < fd / 2.0 {
        before -= 1;
    }
    let mut found: Vec<Vec<u8>> = Vec::new();
    let mut from = None;
    for i in (0..before).rev() {
        let Some(sets) = carried(i, memo) else { break };
        for s in sets {
            if !found.iter().any(|f| kind(f) == kind(&s) && poc_seam::set_id(f) == poc_seam::set_id(&s)) {
                found.push(s);
            }
        }
        let has = |k: u8| found.iter().any(|f| kind(f) == Some(k));
        if has(7) && has(8) {
            from = Some(src.points[i].time);
            break;
        }
    }
    let from = from?;
    let record = match record {
        Some(r) => r.to_vec(),
        None => memo.record.clone()?,
    };
    let mut sets = record.clone();
    for s in &found {
        put_set(&mut sets, s);
    }
    // Sequence sets first: a picture set is read against one.
    sets.sort_by_key(|s| kind(s) != Some(7));
    (sets != record).then_some((sets, from))
}

#[cfg(test)]
mod seam_set_id_tests {
    use super::{h264_set_ids, seam_set_id};

    #[test]
    fn a_seam_takes_a_number_the_recording_does_not_use() {
        // x264's SPS and PPS numbered 0 (High, level 3.0), then numbered 2.
        let sps0: &[u8] = &[0x67, 0x64, 0x00, 0x1e, 0xac, 0xd9];
        let pps0: &[u8] = &[0x68, 0xeb, 0xe3, 0xcb];
        let sps2: &[u8] = &[0x67, 0x64, 0x00, 0x1e, 0x6a, 0xd9];
        let pps2: &[u8] = &[0x68, 0x6b, 0xe3, 0xcb];
        assert_eq!(h264_set_ids([sps0, pps0]), 1);
        assert_eq!(h264_set_ids([sps2, pps2]), 1 << 2);
        assert_eq!(h264_set_ids([&[0x65u8, 0x88][..]]), 0);
        assert_eq!(seam_set_id(0), 1);
        assert_eq!(seam_set_id(1), 1);
        // A cut of a cut that opened on its seam: never 0, never the seam's.
        assert_eq!(seam_set_id(1 << 1), 2);
        assert_eq!(seam_set_id(0b111), 3);
    }

    #[test]
    fn a_key_picture_without_sets_gets_the_record_s_after_its_delimiter() {
        use super::with_record_sets;
        let sps0: Vec<u8> = vec![0x67, 0x64, 0x00, 0x1e, 0xac, 0xd9];
        let pps0: Vec<u8> = vec![0x68, 0xeb, 0xe3, 0xcb];
        let pps2: Vec<u8> = vec![0x68, 0x6b, 0xe3, 0xcb];
        // AUD, then a non-IDR I slice naming PPS 0 (first_mb 0, type 7, pps 0).
        let au = [0, 0, 0, 1, 0x09, 0x10, 0, 0, 0, 1, 0x01, 0b1000_1000, 0x80];
        let out = with_record_sets(&au, &[sps0.clone(), pps0.clone()]).expect("restated");
        let mut want = vec![0, 0, 0, 1, 0x09, 0x10];
        for s in [&sps0, &pps0] {
            want.extend_from_slice(&[0, 0, 0, 1]);
            want.extend_from_slice(s);
        }
        want.extend_from_slice(&au[6..]);
        assert_eq!(out, want);
        // A record whose picture set is another number: left alone.
        assert!(with_record_sets(&au, &[sps0.clone(), pps2]).is_none());
        // A key picture carrying its own: left alone.
        let own = [&[0u8, 0, 0, 1][..], &sps0, &[0, 0, 0, 1], &pps0, &au[6..]].concat();
        assert!(with_record_sets(&own, &[sps0.clone(), pps0.clone()]).is_none());
        // What a later IDR restates replaces the record's sets of its number.
        let sps0b: Vec<u8> = vec![0x67, 0x4d, 0x00, 0x1e, 0xac, 0xd9];
        let pps0b: Vec<u8> = vec![0x68, 0xee, 0x3c, 0x80];
        let mut sets = vec![sps0.clone(), pps0.clone()];
        let idr = [&[0u8, 0, 0, 1][..], &sps0b, &[0, 0, 0, 1], &pps0b, &[0, 0, 0, 1, 0x65, 0x88]].concat();
        super::learn_sets(&mut sets, &idr);
        assert_eq!(sets, vec![sps0b.clone(), pps0b.clone()]);
        let out = with_record_sets(&au, &sets).expect("restated");
        assert_eq!(out[10..16], sps0b[..]);
    }
}

/// The pixel aspect a picture coded with `coded` has to be rewritten to
/// state in this output, or `None` where what it states already shows the
/// same shape.
///
/// **A container may say the pictures' shape over their heads**
/// (`mkvmerge --aspect-ratio`, `ffmpeg -c copy -aspect`, an MP4's `pasp`
/// over a sequence header saying 1:1), and that shape is the one a player
/// shows and the editor's outline shows. An MP4 or Matroska output says it
/// again for the stream. A transport stream (or a program stream) has
/// nowhere to say it but the sequence headers, so a cut of such a recording
/// into `.ts`, `.m2ts` or a disc played at the bitstream's shape: 720x480
/// stated 16:9 by its container came out 3:2. There the copied sequence
/// headers are rewritten and the seams are encoded to say the same, so every
/// one in the output agrees.
///
/// Compared on the picture's width in pixels: a container states its shape
/// as a display width rounded to a whole pixel (an anamorphic DVD rip in
/// Matroska says 853 for 32:27, which libavformat reads back as a ratio
/// near it, not equal to it), and a recording whose two statements are a
/// pixel or less apart is left exactly as it was. MPEG-2 can only say one of
/// four display shapes, so there the question is which of them each SAR is
/// nearest.
fn restated_sar(
    signalling: &Signalling,
    codec: &str,
    coded: ff::ffi::AVRational,
    width: u32,
    height: u32,
) -> Option<(i32, i32)> {
    let (num, den) = signalling.restate_sar?;
    let ratio = |n: i32, d: i32| if n > 0 && d > 0 { f64::from(n) / f64::from(d) } else { 1.0 };
    let (had, want) = (ratio(coded.num, coded.den), ratio(num, den));
    match codec {
        "h264" | "hevc" => ((had - want).abs() * f64::from(width.max(1)) > 1.0).then_some((num, den)),
        "mpeg2video" if width > 0 && height > 0 => {
            let (had, want) = (
                mpeg2_aspect_code(had, width, height),
                mpeg2_aspect_code(want, width, height),
            );
            (had != want).then(|| mpeg2_code_sar(want, width, height))
        }
        _ => None,
    }
}

/// The display shapes an MPEG-2 sequence header can state, by its
/// `aspect_ratio_information`: square pixels, 4:3, 16:9, 2.21:1.
const MPEG2_ASPECTS: [(u8, i64, i64); 3] = [(2, 4, 3), (3, 16, 9), (4, 221, 100)];

/// Which `aspect_ratio_information` shows pixels of this aspect nearest.
fn mpeg2_aspect_code(sar: f64, width: u32, height: u32) -> u8 {
    let dar = sar * f64::from(width) / f64::from(height);
    let off = |d: f64| (dar / d).ln().abs();
    let square = f64::from(width) / f64::from(height);
    MPEG2_ASPECTS
        .iter()
        .map(|&(code, n, d)| (code, off(n as f64 / d as f64)))
        .fold((1u8, off(square)), |best, c| if c.1 < best.1 { c } else { best })
        .0
}

/// The pixel aspect an `aspect_ratio_information` means at this size.
fn mpeg2_code_sar(code: u8, width: u32, height: u32) -> (i32, i32) {
    let Some(&(_, n, d)) = MPEG2_ASPECTS.iter().find(|a| a.0 == code) else {
        return (1, 1);
    };
    let (num, den) = (n * i64::from(height), d * i64::from(width));
    let mut g = (num, den);
    while g.1 != 0 {
        g = (g.1, g.0 % g.1);
    }
    let g = g.0.max(1);
    ((num / g) as i32, (den / g) as i32)
}

// ffmpeg-sys-next 7.1 omits bsf.h; the public FFmpeg 7.1 declarations, as
// in [`crate::av1_mp4`] (the same layout, so the two agree).
#[repr(C)]
struct SarBsf {
    class: *const std::ffi::c_void,
    filter: *const std::ffi::c_void,
    private: *mut std::ffi::c_void,
    par_in: *mut ff::ffi::AVCodecParameters,
    par_out: *mut ff::ffi::AVCodecParameters,
    time_base_in: ff::ffi::AVRational,
    time_base_out: ff::ffi::AVRational,
}
extern "C" {
    fn av_bsf_get_by_name(name: *const std::ffi::c_char) -> *const std::ffi::c_void;
    fn av_bsf_alloc(filter: *const std::ffi::c_void, context: *mut *mut SarBsf) -> std::ffi::c_int;
    fn av_bsf_init(context: *mut SarBsf) -> std::ffi::c_int;
    fn av_bsf_free(context: *mut *mut SarBsf);
    fn av_bsf_send_packet(context: *mut SarBsf, packet: *mut ff::ffi::AVPacket) -> std::ffi::c_int;
    fn av_bsf_receive_packet(context: *mut SarBsf, packet: *mut ff::ffi::AVPacket) -> std::ffi::c_int;
}

/// Rewrites the pixel aspect the copied pictures' sequence headers state.
/// See [`restated_sar`].
///
/// **Only the sequence headers are touched.** H.264 and HEVC go through
/// libavcodec's own `h264_metadata` / `hevc_metadata`, which re-write an SPS
/// from its parsed fields -- but they are handed the parameter sets alone,
/// never a picture's slices, which go out as the recording's own bytes. An
/// MPEG-2 sequence header states its shape in four fixed bits.
struct SarRestate {
    codec: String,
    /// `aspect_ratio_information`, for MPEG-2.
    code: u8,
    filter: *mut SarBsf,
    /// The parameter sets already rewritten, and the sequence headers they
    /// came out as: an MP4's are restated in front of every entry point.
    done: std::collections::HashMap<Vec<u8>, Vec<Vec<u8>>>,
}

impl Drop for SarRestate {
    fn drop(&mut self) {
        if !self.filter.is_null() {
            unsafe { av_bsf_free(&mut self.filter) }
        }
    }
}

impl SarRestate {
    fn new(codec: &str, (num, den): (i32, i32), width: u32, height: u32) -> Result<Self> {
        let mut out = SarRestate {
            codec: codec.to_string(),
            code: mpeg2_aspect_code(f64::from(num) / f64::from(den.max(1)), width, height.max(1)),
            filter: std::ptr::null_mut(),
            done: Default::default(),
        };
        let (name, id) = match codec {
            "h264" => (c"h264_metadata", ff::ffi::AVCodecID::AV_CODEC_ID_H264),
            "hevc" => (c"hevc_metadata", ff::ffi::AVCodecID::AV_CODEC_ID_HEVC),
            _ => return Ok(out),
        };
        let check = |code: std::ffi::c_int| -> Result<()> {
            if code < 0 {
                return Err(ff::Error::from(code).into());
            }
            Ok(())
        };
        unsafe {
            let filter = av_bsf_get_by_name(name.as_ptr());
            if filter.is_null() {
                bail!("this FFmpeg has no {}", name.to_string_lossy());
            }
            check(av_bsf_alloc(filter, &mut out.filter))?;
            // No extradata: what it is handed is start-coded.
            (*(*out.filter).par_in).codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_VIDEO;
            (*(*out.filter).par_in).codec_id = id;
            (*out.filter).time_base_in = ff::ffi::AVRational { num: 1, den: 1 };
            check(ff::ffi::av_opt_set_q(
                out.filter.cast(),
                c"sample_aspect_ratio".as_ptr(),
                ff::ffi::AVRational { num, den },
                ff::ffi::AV_OPT_SEARCH_CHILDREN,
            ))?;
            check(av_bsf_init(out.filter))?;
        }
        Ok(out)
    }

    /// The packet with its sequence headers saying the new aspect, or
    /// `None` where it carries none (or says it already).
    fn packet(&mut self, data: &[u8]) -> Result<Option<Vec<u8>>> {
        if !is_annexb(data) {
            return Ok(None);
        }
        if self.codec == "mpeg2video" {
            let mut out: Option<Vec<u8>> = None;
            let mut i = 0;
            while i + 8 <= data.len() {
                if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 && data[i + 3] == 0xB3 {
                    let at = i + 7;
                    if data[at] >> 4 != self.code {
                        let o = out.get_or_insert_with(|| data.to_vec());
                        o[at] = (self.code << 4) | (data[at] & 0x0F);
                    }
                    i += 8;
                } else {
                    i += 1;
                }
            }
            return Ok(out);
        }
        let hevc = self.codec == "hevc";
        let kind = |n: &[u8]| -> u8 {
            match n.first() {
                Some(b) if hevc => (b >> 1) & 0x3F,
                Some(b) => b & 0x1F,
                None => 0,
            }
        };
        let sps = if hevc { 33 } else { 7 };
        let nals = crate::bitstream::nal_payloads(data, NalFraming::AnnexB);
        if !nals.iter().any(|n| kind(n) == sps) {
            return Ok(None);
        }
        // HEVC's sequence header is read against the video parameter set
        // it names, so that goes in with it.
        let sets: Vec<&[u8]> = nals
            .iter()
            .copied()
            .filter(|n| kind(n) == sps || (hevc && kind(n) == 32))
            .collect();
        let key = prepend_parameter_sets_annexb(&[], &sets.iter().map(|s| s.to_vec()).collect::<Vec<_>>());
        if !self.done.contains_key(&key) {
            let mut packet = ff::Packet::copy(&key);
            let written = unsafe {
                let code = av_bsf_send_packet(self.filter, ff::packet::Mut::as_mut_ptr(&mut packet));
                if code < 0 {
                    return Err(ff::Error::from(code).into());
                }
                let code = av_bsf_receive_packet(self.filter, ff::packet::Mut::as_mut_ptr(&mut packet));
                if code < 0 {
                    return Err(ff::Error::from(code).into());
                }
                packet.data().unwrap_or(&[]).to_vec()
            };
            let rewritten: Vec<Vec<u8>> = crate::bitstream::nal_payloads(&written, NalFraming::AnnexB)
                .into_iter()
                .filter(|n| kind(n) == sps)
                .map(<[u8]>::to_vec)
                .collect();
            self.done.insert(key.clone(), rewritten);
        }
        let rewritten = &self.done[&key];
        if rewritten.len() != sets.iter().filter(|n| kind(n) == sps).count() {
            bail!(
                "{} sequence header(s) went in and {} came out",
                sets.iter().filter(|n| kind(n) == sps).count(),
                rewritten.len()
            );
        }
        let mut out = Vec::with_capacity(data.len() + 16);
        let mut from = 0;
        let mut next = rewritten.iter();
        for nal in nals.iter().filter(|n| kind(n) == sps) {
            let at = nal.as_ptr() as usize - data.as_ptr() as usize;
            out.extend_from_slice(&data[from..at]);
            out.extend_from_slice(next.next().map_or(*nal, Vec::as_slice));
            from = at + nal.len();
        }
        out.extend_from_slice(&data[from..]);
        Ok((out != data).then_some(out))
    }
}

/// Does this stream declare Dolby Vision?
///
/// The configuration record is what makes a player treat the pictures as
/// Dolby Vision at all, and it rides at stream level -- so it survives a cut
/// whether or not the RPUs inside the pictures do. That is the trap this is
/// asked about: a stream that says Dolby Vision and then hands a player no
/// RPU to drive it is worse off than one that never said so.
fn declares_dovi(params: &ff::codec::Parameters) -> bool {
    unsafe {
        let p = params.as_ptr();
        !ff::ffi::av_packet_side_data_get(
            (*p).coded_side_data,
            (*p).nb_coded_side_data,
            ff::ffi::AVPacketSideDataType::AV_PKT_DATA_DOVI_CONF,
        )
        .is_null()
    }
}

/// Whether the pictures under this stream's Dolby Vision mean anything
/// without it.
///
/// **Taking Dolby Vision off is only an improvement where something is left
/// underneath.** The record's `dv_bl_signal_compatibility_id` says what the
/// base layer is on its own: HDR10, SDR, HLG, or -- at 0 -- nothing a player
/// can show, with no colour stated anywhere but in the RPUs. One such
/// recording measured here, a profile 4 with an enhancement layer, writes no
/// colour in its sequence header at all. Taken off that, the whole output
/// becomes ten-bit pictures in no stated colour, which is every picture wrong
/// to spare the handful a seam rewrites. False where the stream declares no
/// Dolby Vision.
///
/// **Nought is also what libav says where the record never said.** A
/// transport stream's 0xB0 descriptor may stop before the compatibility byte
/// -- the profile 4 recording above is written that way -- and the demuxer
/// then fills in 0. For profiles 7 and 8 that cannot be the answer: a
/// profile 7 base layer is a Blu-ray's HDR10 by definition, and profile 8
/// exists only as 8.1, 8.2 and 8.4, each a base layer that stands on its own.
fn dovi_fallback(params: &ff::codec::Parameters) -> bool {
    unsafe {
        let p = params.as_ptr();
        let sd = ff::ffi::av_packet_side_data_get(
            (*p).coded_side_data,
            (*p).nb_coded_side_data,
            ff::ffi::AVPacketSideDataType::AV_PKT_DATA_DOVI_CONF,
        );
        // AVDOVIDecoderConfigurationRecord is nine bytes, one per field;
        // the profile is the third and the compatibility id the eighth.
        if sd.is_null() || (*sd).data.is_null() || (*sd).size < 8 {
            return false;
        }
        *(*sd).data.add(7) != 0 || matches!(*(*sd).data.add(2), 7 | 8)
    }
}

/// Take that record off a stream, so it stops claiming what it cannot back up.
unsafe fn drop_dovi(params: *mut ff::ffi::AVCodecParameters) {
    ff::ffi::av_packet_side_data_remove(
        (*params).coded_side_data,
        &mut (*params).nb_coded_side_data,
        ff::ffi::AVPacketSideDataType::AV_PKT_DATA_DOVI_CONF,
    );
}

fn signalling_of(src: &Source, opts: &CutOptions) -> Signalling {
    const WANTED: [ff::ffi::AVFrameSideDataType; 3] = [
        ff::ffi::AVFrameSideDataType::AV_FRAME_DATA_MASTERING_DISPLAY_METADATA,
        ff::ffi::AVFrameSideDataType::AV_FRAME_DATA_CONTENT_LIGHT_LEVEL,
        // What one picture's RPU works out to, which is what libx265 is
        // configured from. The RPUs themselves ride on the frames handed to
        // it, one per picture.
        ff::ffi::AVFrameSideDataType::AV_FRAME_DATA_DOVI_METADATA,
    ];
    let mut out = Signalling::default();
    let Ok((mut ictx, ist)) = open_input(&src.input.url) else {
        return out;
    };
    let Some(params) = ictx.stream(ist).map(|s| s.parameters()) else {
        return out;
    };
    // Only the pictures are looked at, and the reads below are bounded at
    // sixty-four packets: a stream left on spends that budget on packets
    // this cannot use. See [`crate::input::keep_only`].
    crate::input::keep_only(&mut ictx, &[ist]);
    out.has_dovi = declares_dovi(&params);
    // Nothing to look for outside HDR, and a picture not decoded is a picture
    // not paid for. `bt2020-10` is Blu-ray's wide-gamut SDR and carries none
    // of this; PQ and HLG are the two transfers that do. A Dolby Vision
    // recording states no transfer at all -- its RPU carries the colour --
    // so the record it declares is the other way in.
    let resolved = unsafe { crate::raw_enum(std::ptr::addr_of!((*params.as_ptr()).color_trc)) };
    let hdr = resolved == ff::ffi::AVColorTransferCharacteristic::AVCOL_TRC_SMPTE2084 as i32
        || resolved == ff::ffi::AVColorTransferCharacteristic::AVCOL_TRC_ARIB_STD_B67 as i32;
    // The parameter set numbers the recording uses, from its record and from
    // the packets read below. See [`seam_set_id`].
    let h264 = src.video.codec == "h264";
    if h264 {
        let record = unsafe {
            let p = params.as_ptr();
            if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
                &[][..]
            } else {
                std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize)
            }
        };
        let sets = parameter_sets("h264", record);
        out.h264_ids = if sets.is_empty() {
            // A record in start codes, as one read from a transport stream.
            h264_set_ids(crate::bitstream::nal_payloads(record, NalFraming::AnnexB))
        } else {
            h264_set_ids(sets.iter().map(|s| s.as_slice()))
        };
    }
    // And HEVC's, for the same reason. See [`hevc_ids`].
    let hevc = src.video.codec == "hevc";
    if hevc {
        let record = unsafe {
            let p = params.as_ptr();
            if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
                &[][..]
            } else {
                std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize)
            }
        };
        let sets = parameter_sets("hevc", record);
        if sets.is_empty() {
            for nal in crate::bitstream::nal_payloads(record, NalFraming::AnnexB) {
                out.hevc_ids.take(nal);
            }
        } else {
            for set in &sets {
                out.hevc_ids.take(set);
            }
        }
    }
    let hevc_ids_of = |packet: &ff::Packet, ids: &mut hevc_ids::Used| {
        for nal in crate::bitstream::nal_payloads(packet.data().unwrap_or(&[]), src.video.framing) {
            ids.take(nal);
        }
    };
    let slices_of = |packet: &ff::Packet| {
        packet.data().map_or(0, |d| {
            crate::bitstream::nal_payloads(d, src.video.framing)
                .iter()
                .filter(|nal| nal.first().is_some_and(|b| matches!(b & 0x1F, 1 | 5)))
                .count()
        })
    };
    let ids_of = |packet: &ff::Packet| {
        packet.data().map_or(0, |d| h264_set_ids(crate::bitstream::nal_payloads(d, src.video.framing)))
    };
    if !hdr && !out.has_dovi {
        if h264 {
            for (stream, packet) in ictx.read_packets().take(64) {
                if stream.index() == ist {
                    out.h264_ids |= ids_of(&packet);
                    if packet.is_key() && out.h264_slices.is_none() {
                        out.h264_slices = Some(slices_of(&packet));
                    }
                }
            }
            out.h264_slices = out.h264_slices.filter(|&n| n > 1);
            return out;
        }
        if hevc {
            for (stream, packet) in ictx.read_packets().take(64) {
                if stream.index() == ist {
                    hevc_ids_of(&packet, &mut out.hevc_ids);
                }
            }
            return out;
        }
        // **Before the way out, not after it.** What the recording's own
        // sequence header states about its rate is wanted for every
        // re-encode, and an ordinary broadcast is exactly the case this
        // return sends home. It costs no decoding: the header is in the
        // bytes, restated at every entry point of a transport stream.
        if matches!(src.video.codec.as_str(), "mpeg2video" | "mpeg1video") {
            for (stream, packet) in ictx.read_packets().take(64) {
                if stream.index() != ist {
                    continue;
                }
                out.mpeg2_rate = packet.data().and_then(crate::bitstream::mpeg2_rate);
                if out.mpeg2_rate.is_some() {
                    break;
                }
            }
        }
        return out;
    }
    let Ok(mut decoder) = crate::video_context(params.clone())
        .and_then(|c| Ok(c.decoder().video()?))
    else {
        return out;
    };
    let mut frame = ff::frame::Video::empty();
    let mut picture = false;
    // However many pictures it takes to get one out, which for a stream that
    // reorders is the reorder depth and for anything else is one. Bounded so
    // a stream that never decodes does not turn this into a second pass. The
    // sequence header is looked for over the same packets: on a transport
    // stream it is restated at every entry point, and on an MP4 it is in the
    // extradata instead, which is read first.
    let extradata = unsafe {
        let p = params.as_ptr();
        if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize).to_vec()
        }
    };
    // Only HEVC: `coded_transfer` reads an HEVC sequence header, and an
    // H.264 one handed to it would be read as though it were one.
    if src.video.codec == "hevc" {
        out.coded_transfer = crate::bitstream::parameter_sets(&src.video.codec, &extradata)
            .iter()
            .find_map(|set| crate::bitstream::coded_transfer(set));
    }
    for (stream, packet) in ictx.read_packets().take(64) {
        if stream.index() != ist {
            continue;
        }
        if h264 {
            out.h264_ids |= ids_of(&packet);
            if packet.is_key() && out.h264_slices.is_none() {
                out.h264_slices = Some(slices_of(&packet));
            }
        }
        if hevc {
            hevc_ids_of(&packet, &mut out.hevc_ids);
        }
        if out.coded_transfer.is_none() {
            out.coded_transfer = packet
                .data()
                .and_then(|d| {
                    crate::bitstream::sequence_header(&src.video.codec, d, src.video.framing)
                })
                .and_then(crate::bitstream::coded_transfer);
        }
        if picture || decoder.send_packet(&packet).is_err() {
            continue;
        }
        if decoder.receive_frame(&mut frame).is_err() {
            continue;
        }
        unsafe {
            let f = frame.as_ptr();
            for i in 0..(*f).nb_side_data {
                let sd = *(*f).side_data.add(i as usize);
                if sd.is_null() || !WANTED.contains(&(*sd).type_) {
                    continue;
                }
                let bytes = std::slice::from_raw_parts((*sd).data, (*sd).size).to_vec();
                out.side.push(((*sd).type_, bytes));
            }
        }
        picture = true;
        // The header may still be ahead of the first picture on a stream
        // that keeps it out of band, so the walk goes on until both are had.
        if out.coded_transfer.is_some() {
            break;
        }
    }
    // Only worth carrying where it says something different from what a
    // decoder already worked out; anywhere else it is the same answer twice.
    // And only where libav has a name for it: the field is an enumeration,
    // and a recording is free to write a number that is not one of its
    // members.
    out.coded_transfer = out.coded_transfer.filter(|coded| {
        u32::from(*coded) != resolved as u32
            && u32::from(*coded) < ff::ffi::AVColorTransferCharacteristic::AVCOL_TRC_NB as u32
    });
    // **A picture's Dolby Vision under a stream that declares none** -- an
    // HLG .mp4 or .ts that SmartCut or ffmpeg wrote from an iPhone's, which
    // keeps the RPUs on the pictures and has no record to say so -- is not
    // handed on either: libx265, left to decide from what it is handed,
    // turned Dolby Vision on and would not open ("Invalid data found when
    // processing input"), and no range with a seam could be cut. The seams
    // are the plain HLG under it, as the stream states it.
    if !out.has_dovi {
        out.side.retain(|(kind, _)| *kind != ff::ffi::AVFrameSideDataType::AV_FRAME_DATA_DOVI_METADATA);
    }
    // Whether the encoder will take the Dolby Vision is settled here, once,
    // by asking it -- rather than at the first seam, by which time the
    // output's stream header has been written and cannot be taken back.
    if out.has_dovi {
        out.dovi = true;
        if let Err(e) = open_encoder(&src.video, default_bit_rate(src), &params, opts, &out) {
            out.dovi = false;
            // And it is not left in the side data to be found again: the
            // encoder's own default is to decide for itself whether to write
            // Dolby Vision from what it is handed, and it has just said it
            // cannot. Every seam after this asks a plain question.
            out.side.retain(|(kind, _)| {
                *kind != ff::ffi::AVFrameSideDataType::AV_FRAME_DATA_DOVI_METADATA
            });
            // What happens next turns on what is under the Dolby Vision.
            // With a base layer that stands on its own, the output becomes
            // that throughout: the record comes off, and so do the RPUs and
            // the enhancement layer of the copied pictures -- a transport
            // stream has no record to take off, and a player finding RPUs
            // there takes the stream for Dolby Vision regardless. With none,
            // the Dolby Vision is the only colour the recording has, and it
            // stays everywhere a seam did not rewrite.
            //
            // Only HEVC's RPUs and enhancement layer can be taken off the
            // copied pictures ([`crate::bitstream::strip_dolby_vision`]). On
            // any other codec, dropping the record would leave them in place
            // under a stream that no longer declares them -- the half-way
            // state this is here to avoid -- so it is kept, as at nought.
            let stands = dovi_fallback(&params);
            out.strip_dovi = stands && src.video.codec == "hevc";
            if stands && !out.strip_dovi {
                crate::say!(
                    "note: this recording is Dolby Vision, and the encoder here will not write \
                     it ({e}). The pictures rewritten at each seam carry no RPU, so the Dolby \
                     Vision stops for those pictures; the copied pictures keep theirs, and the \
                     stream still declares it. Its RPUs can be taken off only HEVC pictures, so \
                     it is not given up. A range whose ends fall on the recording's own entry \
                     points is copied whole and comes through intact."
                );
            } else if out.strip_dovi {
                crate::say!(
                    "note: this recording is Dolby Vision, and the encoder here will not write \
                     it ({e}). The pictures rewritten at each seam could carry no RPU, so the \
                     output is written without Dolby Vision throughout: the RPUs and the \
                     enhancement layer come off the copied pictures too, and the stream no \
                     longer declares it. What remains is the recording's own base layer, which \
                     stands on its own. A cut whose every range starts and ends on the \
                     recording's own entry points rewrites nothing, and keeps its Dolby Vision."
                );
            } else {
                crate::say!(
                    "note: this recording is Dolby Vision, and the encoder here will not write \
                     it ({e}). The pictures rewritten at each seam carry no RPU, so the Dolby \
                     Vision stops for those pictures; the copied pictures keep theirs, and the \
                     stream still declares it. It is kept because this recording's base layer \
                     means nothing without it: there is no colour stated anywhere else, and \
                     taking it off would leave every picture wrong rather than a few. A range \
                     whose ends fall on the recording's own entry points is copied whole and \
                     comes through intact."
                );
            }
        }
    }
    out
}

/// Which encoders may write a codec's partial GOPs, best first.
///
/// Empty for everything libavcodec has one sensible answer for, where
/// [`ff::encoder::find`] is asked instead. Three are named outright.
///
/// **AV1.** What `find` returns is libaom-av1, whose default `cpu-used` is 0:
/// measured here at 348 seconds for two seconds of 1080p24, which is not a
/// seam being written but an export that looks hung. SVT-AV1 writes the same
/// two seconds in 3.97 and lands within 0.002 dB of it, so which encoder is
/// used is settled here rather than by whichever a build happens to register
/// first. A build with none of the three still reaches `find`.
///
/// **VP9.** There is only one either way. It is named so that the speed set
/// below does not depend on what `find` answered.
///
/// **H.264 in RGB.** libx264 writes YUV only and refuses planar GBR when it
/// is opened; libx264rgb is the same encoder taking RGB. See [`taken_as`].
fn encoders_for(id: ff::codec::Id, format: i32) -> &'static [&'static str] {
    match id {
        ff::codec::Id::AV1 => &["libsvtav1", "librav1e", "libaom-av1"],
        ff::codec::Id::VP9 => &["libvpx-vp9"],
        ff::codec::Id::H264 if format == ff::ffi::AVPixelFormat::AV_PIX_FMT_GBRP as i32 => {
            &["libx264rgb"]
        }
        _ => &[],
    }
}

/// The headers an MPEG-4 Part 2 recording keeps out of band -- the visual
/// object sequence, the object and its object layer -- when they include a
/// VOL to restate.
///
/// **A VOL configures every picture after it, and a seam writes its own.**
/// What the encoder at a seam puts in its VOL is libavcodec's defaults: its
/// own time resolution, H.263 quantisation, no quarter-pel. An MP4 or a
/// Matroska file keeps the recording's VOL in its codec record only, so the
/// copy after a seam was decoded by the seam's VOL instead: an Xvid recording
/// cut in two places lost 8 of 205 pictures and decoded at 19 dB, one written
/// with MPEG quantisation at 43 dB. Restated in front of the copy's first
/// picture, as the H.264 sets are (see [`Reframe`]), the copy is read by its
/// own again.
pub(crate) fn mpeg4_config(params: &ff::codec::Parameters) -> Option<Vec<u8>> {
    let record = unsafe {
        let p = params.as_ptr();
        if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
            return None;
        }
        std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize)
    };
    mpeg4_has_vol(record).then(|| record.to_vec())
}

/// Whether a stream is an Xvid recording written with MPEG quantisation,
/// which libavcodec decodes wrongly unless it is told the IDCT up front.
///
/// **libavcodec reads the codec record's VOL before it knows the encoder.**
/// It loads the quantisation matrices in the order of the IDCT it opened
/// with, then meets the "XviD" user data and switches to Xvid's IDCT without
/// putting the matrices back in that IDCT's order. H.263 quantisation has no
/// matrices, so only an MPEG-quantised Xvid ("HQ", custom matrices) in an
/// .mp4 or .mkv is touched: decoded so, the recording came out about 38.8 dB
/// from what libxvidcore decodes, every seam was re-encoded from those
/// pictures, and `--verify` compared copies decoded after a restated VOL
/// (which are right) with source pictures that were not, and called a good
/// cut a mismatch. Told `FF_IDCT_XVID` before it opens, libavcodec never
/// switches and decodes the recording as Xvid does. Xvid's own rule for
/// telling it is an Xvid stream is libavcodec's: the user data, or one of the
/// fourccs it treats as Xvid.
pub(crate) fn xvid_mpeg_quant(params: &ff::codec::Parameters) -> bool {
    if params.id() != ff::codec::Id::MPEG4 {
        return false;
    }
    let (record, tag) = unsafe {
        let p = params.as_ptr();
        let tag = (*p).codec_tag;
        if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
            return false;
        }
        (std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize), tag)
    };
    xvid_mpeg_quant_record(record, tag)
}

/// [`xvid_mpeg_quant`] on a codec record and its fourcc.
///
/// **The fourcc counts only where no user data names the encoder.** That is
/// libavcodec's order: an "XviD" string makes the stream Xvid's whatever its
/// fourcc, and a "DivX", "Lavc" or "FFmpeg" one keeps the fourcc from being
/// asked at all. `ffmpeg -c:v mpeg4 -mpeg_quant 1 -vtag XVID` -- the usual
/// way to make an .avi "Xvid" -- says "Lavc" in its record, libavcodec
/// decodes it with its own IDCT, and taken for Xvid by the fourcc every
/// decoder here used Xvid's: 64.8 dB from libavcodec's own pictures.
fn xvid_mpeg_quant_record(record: &[u8], tag: u32) -> bool {
    // In upper case, as libavcodec compares it: ffmpeg's own .avi writes "xvid".
    let tag = u32::from_le_bytes(tag.to_le_bytes().map(|c| c.to_ascii_uppercase()));
    let fourcc = [b"XVID", b"XVIX", b"RMP4", b"ZMP4", b"SIPP"]
        .iter()
        .any(|t| tag == u32::from_le_bytes(**t));
    // Each user data string, up to the next start code.
    let strings: Vec<&[u8]> = record
        .windows(4)
        .enumerate()
        .filter(|(_, w)| *w == [0, 0, 1, 0xB2])
        .map(|(i, _)| {
            let body = &record[i + 4..];
            let end = body.windows(3).position(|w| w == [0, 0, 1]).unwrap_or(body.len());
            &body[..end]
        })
        .collect();
    let named = |name: &[u8]| {
        strings.iter().any(|s| {
            s.starts_with(name) && s.get(name.len()).is_some_and(|c| c.is_ascii_digit())
        })
    };
    let xvid = named(b"XviD");
    let other = named(b"DivX")
        || named(b"Lavc")
        || strings.iter().any(|s| s.starts_with(b"FFmpe") || *s == b"ffmpeg");
    (xvid || (fourcc && !other)) && mpeg4_vol(record).is_some_and(|v| v.mpeg_quant)
}

/// Whether an MPEG-4 Part 2 stream's record states an interlaced VOL whose
/// pictures may come out of order (B-VOPs). See [`crate::video_context`].
pub(crate) fn mpeg4_interlaced_with_b(params: &ff::codec::Parameters) -> bool {
    params.id() == ff::codec::Id::MPEG4
        && mpeg4_config(params)
            .and_then(|record| mpeg4_vol(&record))
            .is_some_and(|vol| vol.interlaced && vol.low_delay != Some(true))
}

/// **The B-VOPs that lead an interlaced MPEG-4 Part 2 decode off are not
/// decoded.** A decoder opened on an open-GOP key picture meets B-VOPs
/// before it has their earlier reference, and libavcodec takes the frame
/// time of a field-direct B from the first B-VOP it ever decodes: from one of
/// those, the time is the key's distance from nothing, and every B-VOP after
/// it is dropped as out of order -- read from a seek to such a key, `--verify`
/// found 24 of a range's 70 pictures in the recording, and every B-VOP was
/// missing from the pictures shown. They are shown before the key and their
/// earlier reference is not there, so nothing that could be right is lost;
/// the cut never copies them either. Only where
/// [`mpeg4_interlaced_with_b`]; every other stream is fed as it was.
pub(crate) struct Mpeg4LeadingB {
    /// Off; or whether the first key picture has gone in, and whether a
    /// reference has followed it.
    on: bool,
    keyed: bool,
    done: bool,
}

impl Mpeg4LeadingB {
    pub(crate) fn new(params: &ff::codec::Parameters) -> Self {
        Mpeg4LeadingB { on: mpeg4_interlaced_with_b(params), keyed: false, done: false }
    }

    /// Whether `packet`, about to be decoded, is to be left out.
    pub(crate) fn skip(&mut self, packet: &ff::Packet) -> bool {
        if !self.on || self.done {
            return false;
        }
        let data = packet.data().unwrap_or(&[]);
        let mut types = Vec::new();
        let mut i = 0;
        while i + 4 < data.len() {
            if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 && data[i + 3] == 0xB6 {
                types.push(data[i + 4] >> 6);
                i += 4;
            } else {
                i += 1;
            }
        }
        if !self.keyed {
            self.keyed = packet.is_key() || types.first() == Some(&0);
            return false;
        }
        if !types.is_empty() && types.iter().all(|&t| t == 2) {
            return true;
        }
        self.done = !types.is_empty();
        false
    }
}

/// Whether an MPEG-4 Part 2 packet states a video object layer before its
/// first picture.
pub(crate) fn mpeg4_has_vol(data: &[u8]) -> bool {
    let mut i = 0;
    while i + 4 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            match data[i + 3] {
                0x20..=0x2F => return true,
                0xB6 => return false,
                _ => {}
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    false
}

/// Where a VOL's `low_delay` flag is, for a VOL whose start code's last byte
/// is at `code` in `data`: its byte, its bit's mask, and what it says. `None`
/// where the VOL has no `vol_control_parameters`, and so states none.
fn mpeg4_low_delay_at(data: &[u8], code: usize) -> Option<(usize, u8, bool)> {
    let base = (code + 1) * 8;
    let bit = |pos: usize| -> Option<bool> {
        let byte = *data.get(pos >> 3)?;
        Some((byte >> (7 - (pos & 7))) & 1 == 1)
    };
    // random_accessible_vol (1), video_object_type_indication (8)
    let mut pos = base + 9;
    if bit(pos)? {
        pos += 1 + 4 + 3; // is_object_layer_identifier, verid, priority
    } else {
        pos += 1;
    }
    let mut ar = 0u8;
    for _ in 0..4 {
        ar = (ar << 1) | u8::from(bit(pos)?);
        pos += 1;
    }
    if ar == 15 {
        pos += 16; // extended PAR
    }
    if !bit(pos)? {
        return None; // no vol_control_parameters
    }
    pos += 1 + 2; // the flag, then chroma_format
    Some((pos >> 3, 0x80 >> (pos & 7), bit(pos)?))
}

/// What the first VOL in `headers` says of `low_delay`, where it says.
pub(crate) fn mpeg4_low_delay(headers: &[u8]) -> Option<bool> {
    let at = (0..headers.len().saturating_sub(3)).find(|&i| {
        headers[i] == 0 && headers[i + 1] == 0 && headers[i + 2] == 1 && (0x20..=0x2F).contains(&headers[i + 3])
    })?;
    mpeg4_low_delay_at(headers, at + 3).map(|(_, _, low)| low)
}

/// **An MPEG-4 Part 2 picture with no time, in a stretch of no B-VOPs, is
/// shown when it is decoded.** libavformat times an I or P picture of a
/// stream it takes to reorder only once it knows better, and it knows from
/// the VOLs it has read: an `.avi` of two encodes joined, the first with
/// B-VOPs, read from a seek inside the second -- past the one VOL that says
/// it has none -- had every picture handed over untimed. `--verify` found
/// none of a right cut's pictures in the source ("0.000s in the source").
/// The VOL in force is read as the cut reads it ([`mpeg4_vol_in_force`]),
/// then from the pictures' own; only where it says low delay is a picture
/// with no time given its decode time. Every picture that has a time keeps
/// it, and nothing but MPEG-4 Part 2 is looked at.
#[derive(Default)]
pub(crate) struct Mpeg4Untimed {
    /// What the VOL in force says of `low_delay`, once asked.
    low: Option<Option<bool>>,
}

impl Mpeg4Untimed {
    /// The time of `packet`, of `src`'s pictures, in its stream's ticks (`tb`
    /// seconds each): its own, or its decode time as above. Every packet read
    /// goes through this in file order. `record` is the stream record's
    /// headers ([`mpeg4_config`]), asked for only where a picture has no time
    /// and no VOL has been read.
    pub(crate) fn pts_of(
        &mut self,
        src: &Source,
        packet: &ff::Packet,
        tb: f64,
        record: impl FnOnce() -> Option<Vec<u8>>,
    ) -> Option<i64> {
        if src.video.codec != "mpeg4" {
            return packet.pts();
        }
        let data = packet.data().unwrap_or(&[]);
        if mpeg4_has_vol(data) {
            if let Some(low) = mpeg4_low_delay(data) {
                self.low = Some(Some(low));
            }
        }
        if packet.pts().is_some() {
            return packet.pts();
        }
        let dts = packet.dts()?;
        let low = *self.low.get_or_insert_with(|| {
            let record = record()?;
            let at = dts as f64 * tb - src.start_time;
            mpeg4_low_delay(&mpeg4_vol_in_force(src, at, &record).unwrap_or(record))
        });
        (low == Some(true)).then_some(dts)
    }
}

/// **An MPEG-4 Part 2 output delayed where two segments meet stays delayed.**
/// A VOL's `low_delay` says whether its pictures come in the order they are
/// shown; where it says not, libavcodec holds each I or P picture back until
/// the next one arrives. A VOL that says low delay after that is obeyed at
/// once, and the picture held back is never shown: a cut keeping a range in
/// each of two encodes joined in one file, the first with B-VOPs and the
/// second without, lost the last picture of the first range's re-encoded
/// tail where the second range's head stated its low-delay VOL (73 pictures
/// of 74). Stated delayed instead, the pictures after it are decoded as they
/// were, one later -- a low-delay stream may always be read as a delayed
/// one -- and every one is shown. Only the one bit is rewritten: in a VOL
/// that opens a segment after a picture went out under a delayed one, and
/// in every low-delay VOL after it until the stream is delayed of its own
/// accord. A switch the recording makes inside one copied stretch is left as
/// it is, to be decoded as the recording's own is; an output whose VOLs all
/// say the same is written as it was.
#[derive(Default)]
struct Mpeg4Delay {
    /// What the decoder of the output takes the delay to be, where it has
    /// been told; `None` until then.
    delayed: Option<bool>,
    /// Whether a picture has gone out.
    pictures: bool,
    /// No picture of the segment being written has gone out yet. See
    /// [`Mpeg4Delay::next_segment`].
    opening: bool,
    /// The delay is there because a VOL was rewritten.
    kept: bool,
}

impl Mpeg4Delay {
    /// Read the output's record, before any packet.
    fn record(record: &[u8]) -> Self {
        let mut delay = Self::default();
        delay.pass(record);
        delay
    }

    /// A segment of the plan begins: the next packets do not carry on from
    /// the last ones in the recording.
    fn next_segment(&mut self) {
        self.opening = true;
    }

    /// Read one packet of the output, in the order written; the packet
    /// rewritten where it has to be (see [`Mpeg4Delay`]), `None` where it
    /// goes as it is.
    fn pass(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        let mut out: Option<Vec<u8>> = None;
        let mut i = 0;
        while i + 4 <= data.len() {
            if data[i] != 0 || data[i + 1] != 0 || data[i + 2] != 1 {
                i += 1;
                continue;
            }
            match data[i + 3] {
                0x20..=0x2F => {
                    if let Some((byte, mask, low)) = mpeg4_low_delay_at(data, i + 3) {
                        if low && self.delayed == Some(true) && self.pictures && (self.opening || self.kept) {
                            out.get_or_insert_with(|| data.to_vec())[byte] &= !mask;
                            self.kept = true;
                        } else {
                            self.delayed = Some(!low);
                            self.kept = false;
                        }
                    }
                }
                0xB6 => {
                    // A B-VOP is taken as delayed whatever the VOL said:
                    // libavcodec clears a low delay its VOL did not state,
                    // and where one stated it wrongly, restating the next
                    // segment's VOL delayed only costs a picture's wait.
                    if data.get(i + 4).is_some_and(|b| b >> 6 == 2) {
                        self.delayed = Some(true);
                        self.kept = false;
                    }
                    self.pictures = true;
                    self.opening = false;
                }
                _ => {}
            }
            i += 3;
        }
        out
    }
}

/// The headers in front of an MPEG-4 Part 2 packet's first picture, up to
/// its group of VOPs or the picture itself, where they state a VOL: what
/// [`mpeg4_config`] is for a record, said in band.
fn mpeg4_header_of(data: &[u8]) -> Option<&[u8]> {
    let mut vol = false;
    let mut i = 0;
    while i + 4 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            match data[i + 3] {
                0x20..=0x2F => vol = true,
                0xB3 | 0xB6 => return vol.then(|| &data[..i]),
                _ => {}
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    vol.then_some(data)
}

/// The VOL unit of MPEG-4 Part 2 headers, from its start code to the next,
/// without the zero bytes that may stand in front of that one: what two
/// headers are compared by, the encoder's user data and the rest aside.
fn mpeg4_vol_unit(data: &[u8]) -> Option<&[u8]> {
    let at = (0..data.len().saturating_sub(3)).find(|&i| {
        data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 && (0x20..=0x2F).contains(&data[i + 3])
    })?;
    let body = &data[at + 4..];
    let mut end = body.windows(3).position(|w| w == [0, 0, 1]).map_or(data.len(), |e| at + 4 + e);
    while end > at + 4 && data[end - 1] == 0 {
        end -= 1;
    }
    Some(&data[at..end])
}

/// What the key pictures of a recording read so far say of its VOLs. See
/// [`mpeg4_vol_in_force`].
struct VolsMet {
    url: String,
    /// The file's length and time of writing, so that a file written again
    /// is read again.
    length: u64,
    modified: Option<std::time::SystemTime>,
    /// The record's VOL unit.
    record: Vec<u8>,
    /// How far the recording has been read, in seconds.
    to: f64,
    /// Where a key picture states a VOL other than the one before it: its
    /// time and the headers it states.
    changes: Vec<(f64, Vec<u8>)>,
}

/// One [`VolsMet`] per recording, the few most recent.
static VOLS_MET: std::sync::Mutex<Vec<VolsMet>> = std::sync::Mutex::new(Vec::new());

/// The length and time of writing a [`VolsMet`] is kept by.
fn vols_met_of(src: &Source) -> (u64, Option<std::time::SystemTime>) {
    let meta = std::fs::metadata(&src.input.url).ok();
    (meta.as_ref().map_or(0, |m| m.len()), meta.and_then(|m| m.modified().ok()))
}

/// The MPEG-4 Part 2 headers in force at `at` seconds into a recording whose
/// picture there states none, where their VOL is not the record's; `None`
/// where it is (every recording of one encode), or nothing can be read.
///
/// **A VOL stated in band configures every picture after it, and the record
/// holds only the first.** Two encodes put one after the other in an `.avi`
/// or `.mkv`, each stating its VOL in its first picture only -- Xvid's habit
/// -- keep the first encode's as their record, and a copy or a re-encoded
/// head opening inside the second was read by it: a progressive encode
/// joined to an interlaced one, `--keep 8-10`, 50 pictures copied and none
/// decoded right; `--keep 8.5-10`, the head re-encoded from 24 broken
/// pictures. Neither container can be read back from a byte, so the key
/// key pictures are read by time, demuxed only (see [`read_vols`]), once
/// for each recording, and remembered for every later range. A recording
/// whose first copied picture states its own VOL -- libavcodec's and
/// libxvid's habit, a VOL at every key -- never asks.
pub(crate) fn mpeg4_vol_in_force(src: &Source, at: f64, record: &[u8]) -> Option<Vec<u8>> {
    let own = mpeg4_vol_unit(record)?.to_vec();
    let (length, modified) = vols_met_of(src);
    let mut all = VOLS_MET.lock().unwrap_or_else(|e| e.into_inner());
    let k = match all.iter().position(|m| {
        m.url == src.input.url && m.length == length && m.modified == modified && m.record == own
    }) {
        Some(k) => k,
        None => {
            if all.len() >= 8 {
                all.remove(0);
            }
            all.push(VolsMet {
                url: src.input.url.clone(),
                length,
                modified,
                record: own.clone(),
                to: f64::NEG_INFINITY,
                changes: Vec::new(),
            });
            all.len() - 1
        }
    };
    let met = &mut all[k];
    let reach = at + src.video.frame_duration() / 2.0;
    if met.to < reach {
        met.to = read_vols(src, reach, met);
    }
    let (_, header) = met.changes.iter().rev().find(|(t, _)| *t < reach)?;
    (mpeg4_vol_unit(header)? != own.as_slice()).then(|| header.clone())
}

/// Read the key pictures of `src` from where `met` stopped up to `to`
/// seconds, or further, for the VOLs they state; how far they were read.
/// See [`mpeg4_vol_in_force`].
///
/// **One key picture at a time, where the container lists them.** An Xvid
/// `.avi` states its VOL in its first picture only, so every range of one
/// asks; read through, the way to the last range was every byte of the
/// file -- 1.5 to 2.3 s more on a 20-range cut of an hour that took 12 s.
/// Its index, and an `.mkv`'s cues, say where each key picture is, and
/// read by them only those are read. All of them, to the end, at once:
/// opening the file is what a range's look then costs, about 80 ms for an
/// hour's index, and three looks a range had made it 2 s again. Where
/// nothing is listed, or the keys come closer than half a second apart, the
/// read goes through, to the end as well, asking the demuxer to pass over
/// the pictures between the keys (Matroska does; an `.avi` with no index
/// reads every byte).
fn read_vols(src: &Source, to: f64, met: &mut VolsMet) -> f64 {
    let Ok((mut ictx, ist_index)) = open_input(&src.input.url) else {
        return to;
    };
    crate::input::keep_only(&mut ictx, &[ist_index]);
    let from = met.to;
    let in_tb = f64::from(ictx.stream(ist_index).unwrap().time_base());
    let start = src.start_time;
    let mut current = met
        .changes
        .last()
        .and_then(|(_, h)| mpeg4_vol_unit(h).map(<[u8]>::to_vec))
        .unwrap_or_else(|| met.record.clone());
    let mut note = |t: f64, data: &[u8]| {
        let Some(header) = mpeg4_header_of(data) else { return };
        let Some(unit) = mpeg4_vol_unit(header) else { return };
        if unit != current.as_slice() {
            current = unit.to_vec();
            met.changes.push((t, header.to_vec()));
        }
    };
    let keys: Vec<i64> = unsafe {
        let st = *(*ictx.as_mut_ptr()).streams.add(ist_index);
        // Matroska reads its cues only when first asked to seek, and lists
        // the one picture it has read until then.
        if ff::ffi::avformat_index_get_entries_count(st) < 2 {
            ff::ffi::av_seek_frame(ictx.as_mut_ptr(), ist_index as i32, 0, ff::ffi::AVSEEK_FLAG_BACKWARD);
        }
        (0..ff::ffi::avformat_index_get_entries_count(st))
            .filter_map(|i| {
                let e = ff::ffi::avformat_index_get_entry(st, i);
                (!e.is_null() && (*e).flags() & ff::ffi::AVINDEX_KEYFRAME != 0).then(|| (*e).timestamp)
            })
            .filter(|&ts| ts as f64 * in_tb - start > from)
            .collect()
    };
    let last = keys.last().map_or(from, |&ts| ts as f64 * in_tb - start);
    if !keys.is_empty() && keys.len() as f64 <= (last - from.max(0.0)) / 0.5 {
        for ts in keys {
            let placed = unsafe {
                ff::ffi::av_seek_frame(ictx.as_mut_ptr(), ist_index as i32, ts, ff::ffi::AVSEEK_FLAG_BACKWARD)
                    >= 0
            };
            if !placed {
                return to;
            }
            for (stream, packet) in ictx.read_packets() {
                if stream.index() != ist_index {
                    continue;
                }
                let t = packet.pts().or(packet.dts()).map(|p| p as f64 * in_tb - start);
                if let Some(t) = t.filter(|&t| packet.is_key() && t > from) {
                    note(t, packet.data().unwrap_or(&[]));
                }
                break;
            }
        }
        return f64::INFINITY;
    }
    // The pictures between the keys are not looked at, and a demuxer that
    // can is told not to hand them over.
    unsafe {
        let st = *(*ictx.as_mut_ptr()).streams.add(ist_index);
        (*st).discard = ff::Discard::NonKey.into();
    }
    if from.is_finite() {
        let ts = ((from + start) * f64::from(ff::ffi::AV_TIME_BASE)) as i64;
        if ictx.seek(ts, ..ts + 1).is_err() {
            return to;
        }
    }
    for (stream, packet) in ictx.read_packets() {
        if stream.index() != ist_index || !packet.is_key() {
            continue;
        }
        let Some(t) = packet.pts().or(packet.dts()).map(|p| p as f64 * in_tb - start) else {
            continue;
        };
        if t > from {
            note(t, packet.data().unwrap_or(&[]));
        }
    }
    f64::INFINITY
}

/// `params` with `config` for its record: the parameters an MPEG-4 Part 2
/// encoder is opened by where another VOL than the record's is in force.
/// See [`mpeg4_vol_in_force`].
fn with_mpeg4_config(params: &ff::codec::Parameters, config: &[u8]) -> ff::codec::Parameters {
    let mut own = params.clone();
    unsafe {
        let p = own.as_mut_ptr();
        ff::ffi::av_freep(std::ptr::addr_of_mut!((*p).extradata).cast());
        (*p).extradata_size = 0;
        let buf =
            ff::ffi::av_mallocz(config.len() + ff::ffi::AV_INPUT_BUFFER_PADDING_SIZE as usize) as *mut u8;
        if !buf.is_null() {
            std::ptr::copy_nonoverlapping(config.as_ptr(), buf, config.len());
            (*p).extradata = buf;
            (*p).extradata_size = config.len() as i32;
        }
    }
    own
}

/// What the first video object layer of an MPEG-4 Part 2 record says about
/// how its pictures are coded, as far as a seam encoder can be told it.
/// See [`mpeg4_vol`].
struct Mpeg4Vol {
    interlaced: bool,
    /// Whether the VOL says its pictures come in the order they are shown
    /// (no B-VOPs), where it says at all.
    low_delay: Option<bool>,
    /// MPEG quantisation (`quant_type`), with the matrices the VOL loads.
    /// A matrix not loaded is MPEG-4's default, which the encoder also
    /// writes when given none.
    mpeg_quant: bool,
    intra: Option<[u16; 64]>,
    inter: Option<[u16; 64]>,
}

/// Read the first rectangular video object layer of an MPEG-4 Part 2
/// record. `None` where there is none, or where it cannot be followed as
/// far as its quantisation.
///
/// **A seam is written by libavcodec's own MPEG-4 encoder with its own
/// defaults, and two of them the recording can say otherwise.**
/// libavformat states no field order for MPEG-4 Part 2, so an interlaced
/// capture's seams were coded progressive. And a recording written with MPEG
/// quantisation (`-mpeg_quant 1`, Xvid's "HQ" and custom-matrix encodes) met
/// seams with H.263 quantisation: with the recording's VOL restated after
/// each seam (see [`mpeg4_config`]) a decoder on one thread reads it right,
/// but libavcodec's frame-threaded decoder -- the default in ffmpeg, mpv and
/// VLC -- does not follow a quantisation type changing mid-stream, and 104
/// of 157 pictures of a two-seam cut came out wrong, 35-49 dB.
fn mpeg4_vol(record: &[u8]) -> Option<Mpeg4Vol> {
    let at = (0..record.len().saturating_sub(4)).find(|&i| {
        record[i] == 0 && record[i + 1] == 0 && record[i + 2] == 1
            && (0x20..=0x2F).contains(&record[i + 3])
    })?;
    let body = &record[at + 4..];
    let mut pos = 0usize;
    let mut bits = |n: usize| -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let byte = *body.get(pos >> 3)?;
            v = (v << 1) | u32::from((byte >> (7 - (pos & 7))) & 1);
            pos += 1;
        }
        Some(v)
    };
    bits(1)?; // random_accessible_vol
    bits(8)?; // video_object_type_indication
    let verid = if bits(1)? == 1 {
        let v = bits(4)?;
        bits(3)?; // priority
        v
    } else {
        1
    };
    if bits(4)? == 15 {
        bits(16)?; // extended PAR
    }
    let mut low_delay = None;
    if bits(1)? == 1 {
        // vol_control_parameters: chroma format, low delay, and the VBV
        bits(2)?;
        low_delay = Some(bits(1)? == 1);
        if bits(1)? == 1 {
            bits(79)?;
        }
    }
    if bits(2)? != 0 {
        return None; // not rectangular
    }
    bits(1)?; // marker
    let resolution = bits(16)?;
    bits(1)?; // marker
    if bits(1)? == 1 {
        let width = (32 - resolution.saturating_sub(1).leading_zeros()).max(1) as usize;
        bits(width)?;
    }
    bits(1)?;
    bits(13)?; // width
    bits(1)?;
    bits(13)?; // height
    bits(1)?;
    let interlaced = bits(1)? == 1;
    bits(1)?; // obmc_disable
    let sprite = bits(if verid == 1 { 1 } else { 2 })?;
    if sprite == 1 || sprite == 2 {
        if sprite == 1 {
            bits(56)?; // static sprite size and place, with markers
        }
        bits(8)?; // warping points (6) and accuracy (2)
        bits(1)?; // brightness change
        if sprite == 1 {
            bits(1)?; // low latency
        }
    } else if sprite != 0 {
        return None;
    }
    if bits(1)? == 1 {
        bits(8)?; // not_8_bit: quant precision, bits per pixel
    }
    let mpeg_quant = bits(1)? == 1;
    let matrix = |bits: &mut dyn FnMut(usize) -> Option<u32>| -> Option<Option<[u16; 64]>> {
        if bits(1)? == 0 {
            return Some(None);
        }
        // In zigzag order, ending early at a zero: the rest repeat the last.
        let mut m = [0u16; 64];
        let mut last = 0u16;
        let mut i = 0;
        while i < 64 {
            let v = bits(8)? as u16;
            if v == 0 {
                break;
            }
            last = v;
            m[ZIGZAG[i]] = v;
            i += 1;
        }
        if last == 0 {
            return None;
        }
        for &k in &ZIGZAG[i..] {
            m[k] = last;
        }
        Some(Some(m))
    };
    let (intra, inter) = if mpeg_quant {
        (matrix(&mut bits)?, matrix(&mut bits)?)
    } else {
        (None, None)
    };
    Some(Mpeg4Vol { interlaced, low_delay, mpeg_quant, intra, inter })
}

/// Zigzag scan position to raster position, as MPEG-4 loads its matrices.
const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27,
    20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

#[cfg(test)]
mod mpeg4_vol_tests {
    use super::{mpeg4_vol, xvid_mpeg_quant_record};

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn reads_quantisation_and_interlacing() {
        // ffmpeg -c:v mpeg4 -mpeg_quant 1 with intra 8..22 and inter 16..30
        // (rows counting up by one, columns too).
        let cm = hex(
            "000001b0f1000001b5a913000001000000012008d48d0800cd14043c1461012121414141616161618181\
             818181a1a1a1a1a1a1c1c1c1c1c1c1c1e1e1e1e1e1e1e1e202020202020202222222222222424242424\
             262626262828282a2a2d101111121212131313131414141414151515151515161616161616161717171\
             717171717181818181818181919191919191a1a1a1a1a1b1b1b1b1c1c1c1d1d1e40f000001b24c617663\
             36312e31392e313031"
        );
        let vol = mpeg4_vol(&cm).unwrap();
        assert!(vol.mpeg_quant && !vol.interlaced);
        let (intra, inter) = (vol.intra.unwrap(), vol.inter.unwrap());
        assert_eq!((intra[0], intra[1], intra[8], intra[63]), (8, 9, 9, 22));
        assert_eq!((inter[0], inter[7], inter[56], inter[63]), (16, 23, 23, 30));
        // ffmpeg -c:v mpeg4 -flags +ildct+ilme
        let il = hex("000001b001000001b58913000001000000012000c48d8800cd14043c1c43000001b24c61766336312e31392e313031");
        let vol = mpeg4_vol(&il).unwrap();
        assert!(vol.interlaced && !vol.mpeg_quant && vol.intra.is_none());
        // Simple profile, no B-VOPs: the VOL says so.
        assert_eq!(vol.low_delay, Some(true));
        assert_eq!(mpeg4_vol(&cm).unwrap().low_delay, Some(false));
        // Xvid with quarter-pel (a VOL of version 2)
        let xv = hex("000001b0f5000001b509000001000000012008ca78080d8800ce18a021e0a1c1000001b25876694430303639");
        let vol = mpeg4_vol(&xv).unwrap();
        assert!(!vol.interlaced && !vol.mpeg_quant);
        assert!(mpeg4_vol(&xv[..20]).is_none());
        assert!(mpeg4_vol(&[]).is_none());
    }

    #[test]
    fn reads_the_headers_a_picture_states() {
        use super::{mpeg4_header_of, mpeg4_vol_unit};
        let il = hex("000001b001000001b58913000001000000012000c48d8800cd14043c1c43000001b24c61766336312e31392e313031");
        // A key picture with its headers, a group of VOPs and the VOP.
        let mut key = il.clone();
        key.extend_from_slice(&hex("000001b3000010000001b610"));
        assert_eq!(mpeg4_header_of(&key), Some(&il[..]));
        // A picture without a VOL states none, whatever comes first.
        assert_eq!(mpeg4_header_of(&hex("000001b3000010000001b610")), None);
        assert_eq!(mpeg4_header_of(&hex("000001b610")), None);
        // The VOL alone, without the user data after it or zero stuffing.
        let unit = mpeg4_vol_unit(&il).unwrap();
        assert_eq!(unit, &hex("0000012000c48d8800cd14043c1c43")[..]);
        let mut stuffed = il[..31].to_vec();
        stuffed.extend_from_slice(&hex("0000000001b2"));
        assert_eq!(mpeg4_vol_unit(&stuffed), Some(unit));
        assert_eq!(mpeg4_vol_unit(&hex("000001b001")), None);
    }

    #[test]
    fn tells_an_mpeg_quantised_xvid() {
        // libxvid -mpeg_quant 1, as an .mp4 keeps it: VOL and "XviD0069".
        let xm = hex("000001b0f5000001b509000001000000012008bc0406c400670c5010f05263000001b25876694430303639");
        assert!(mpeg4_vol(&xm).unwrap().mpeg_quant);
        assert!(xvid_mpeg_quant_record(&xm, 0));
        // Xvid with H.263 quantisation has no matrices to put out of order.
        let xv = hex("000001b0f5000001b509000001000000012008ca78080d8800ce18a021e0a1c1000001b25876694430303639");
        assert!(!xvid_mpeg_quant_record(&xv, 0));
        // libavcodec's own MPEG quantisation is not Xvid unless its fourcc says so.
        let cm = hex(
            "000001b0f1000001b5a913000001000000012008d48d0800cd14043c1461012121414141616161618181\
             818181a1a1a1a1a1a1c1c1c1c1c1c1c1e1e1e1e1e1e1e1e202020202020202222222222222424242424\
             262626262828282a2a2d101111121212131313131414141414151515151515161616161616161717171\
             717171717181818181818181919191919191a1a1a1a1a1b1b1b1b1c1c1c1d1d1e40f000001b24c617663\
             36312e31392e313031"
        );
        assert!(!xvid_mpeg_quant_record(&cm, 0));
        // ... and not even then: its record says "Lavc", and libavcodec asks
        // the fourcc only where no user data has named the encoder.
        assert!(!xvid_mpeg_quant_record(&cm, u32::from_le_bytes(*b"XVID")));
        // The same VOL with no user data at all is Xvid's by its fourcc.
        let ud = cm.windows(4).position(|w| w == [0, 0, 1, 0xB2]).unwrap();
        let bare = &cm[..ud];
        assert!(xvid_mpeg_quant_record(bare, u32::from_le_bytes(*b"XVID")));
        assert!(!xvid_mpeg_quant_record(bare, 0));
        assert!(xvid_mpeg_quant_record(bare, u32::from_le_bytes(*b"xvid")));
        assert!(!xvid_mpeg_quant_record(&[], u32::from_le_bytes(*b"XVID")));
    }

    /// A low-delay VOL after a delayed picture is stated delayed; the first
    /// one, and every one of an output that never was, go as they are.
    #[test]
    fn an_output_once_delayed_stays_delayed() {
        use super::{mpeg4_low_delay, mpeg4_vol, Mpeg4Delay};
        // libavcodec's VOLs: with B-VOPs (low_delay 0), and without (1).
        let cm = hex(
            "000001b0f1000001b5a913000001000000012008d48d0800cd14043c1461012121414141616161618181\
             818181a1a1a1a1a1a1c1c1c1c1c1c1c1e1e1e1e1e1e1e1e202020202020202222222222222424242424\
             262626262828282a2a2d101111121212131313131414141414151515151515161616161616161717171\
             717171717181818181818181919191919191a1a1a1a1a1b1b1b1b1c1c1c1d1d1e40f000001b24c617663\
             36312e31392e313031"
        );
        let ud = cm.windows(4).position(|w| w == [0, 0, 1, 0xb2]).unwrap();
        let delayed = cm[..ud].to_vec();
        let low = hex("000001b001000001b58913000001000000012000c48d8800cd14043c1c43");
        assert_eq!((mpeg4_low_delay(&delayed), mpeg4_low_delay(&low)), (Some(false), Some(true)));
        let with = |head: &[u8], vop: &str| [head, &hex(vop)[..]].concat();
        let (i, p, b) = ("000001b610", "000001b650", "000001b690");

        // Delayed, then a range of the low-delay encode: its VOL is restated.
        let mut d = Mpeg4Delay::record(&delayed);
        assert_eq!(d.pass(&with(&delayed, i)), None);
        assert_eq!(d.pass(&hex(b)), None);
        d.next_segment();
        let out = d.pass(&with(&low, i)).expect("rewritten");
        assert_eq!(out.len(), low.len() + 5);
        assert_eq!(mpeg4_low_delay(&out), Some(false));
        assert!(mpeg4_vol(&out).unwrap().interlaced);
        // Only that one bit.
        let differ: Vec<usize> = (0..low.len()).filter(|&k| out[k] != low[k]).collect();
        assert_eq!(differ.len(), 1);
        assert_eq!((low[differ[0]] ^ out[differ[0]]).count_ones(), 1);
        assert!(d.pass(&with(&low, p)).is_some());
        // And every low-delay VOL after it, in the same segment or not.
        assert_eq!(d.pass(&hex(p)), None);
        assert!(d.pass(&with(&low, i)).is_some());
        d.next_segment();
        assert!(d.pass(&with(&low, i)).is_some());

        // The recording's own switch, inside one copied stretch: as it is.
        let mut d = Mpeg4Delay::record(&delayed);
        d.next_segment();
        assert_eq!(d.pass(&with(&delayed, i)), None);
        assert_eq!(d.pass(&hex(b)), None);
        assert_eq!(d.pass(&with(&low, i)), None);
        assert_eq!(d.pass(&with(&low, i)), None);

        // A record that says delayed, but no picture yet: the first VOL rules.
        let mut d = Mpeg4Delay::record(&delayed);
        assert_eq!(d.pass(&with(&low, i)), None);
        assert_eq!(d.pass(&hex(p)), None);
        assert_eq!(d.pass(&with(&low, i)), None);
        // An output of the low-delay encode alone.
        let mut d = Mpeg4Delay::record(&low);
        for _ in 0..3 {
            assert_eq!(d.pass(&with(&low, i)), None);
            assert_eq!(d.pass(&hex(p)), None);
        }
        // A B-VOP makes it delayed whatever the VOL said.
        assert_eq!(d.pass(&hex(b)), None);
        d.next_segment();
        assert!(d.pass(&with(&low, i)).is_some());
    }
}

/// **The same answers with the Dolby Vision left out**, for pictures that
/// carry no RPU of their own: a transition's (made here, out of one picture
/// or two), a reel written afresh into a Dolby Vision master's shape, and the
/// seams of a joined reel whose stream declares none. libx265 opened to write
/// Dolby Vision wants each picture's metadata and stopped the cut at the first
/// picture without it ("Invalid data found when processing input"); every
/// join of an iPhone's HDR clip with a transition, or with a clip of another
/// shape, ended there. Those pictures are the base layer under the Dolby
/// Vision instead, as at a seam where the encoder refuses it.
fn without_dovi(s: &Signalling) -> Signalling {
    let mut plain = s.clone();
    plain.dovi = false;
    // And not handed over either: left there, libx265's own default turns
    // Dolby Vision on from it. See [`signalling_of`].
    plain
        .side
        .retain(|(kind, _)| *kind != ff::ffi::AVFrameSideDataType::AV_FRAME_DATA_DOVI_METADATA);
    plain
}

/// Said where [`without_dovi`] is used, once for each recording: the same
/// thing the notes of [`signalling_of`] say where the encoder refuses Dolby
/// Vision, which these pictures lose as quietly otherwise.
fn say_without_dovi(path: &str) {
    crate::note_once(format!(
        "note: {path}: the pictures written afresh from it here (a transition, a recording of \
         another shape or colour than the master, or one without Dolby Vision of its own) carry \
         no Dolby Vision RPU, so the Dolby Vision stops for those pictures and a player shows \
         their base layer; copied pictures keep whatever RPUs they have."
    ));
}

/// Build an encoder whose output splices onto the copied pictures.
///
/// Each candidate from [`encoders_for`] is tried in turn, because an encoder
/// being present is not the same as its being able to write *this* recording:
/// SVT-AV1 has no 4:2:2 and refuses one when it is opened, not when it is
/// looked up. The last complaint is kept so that a build where none of them
/// will open says why rather than naming the codec.
fn open_encoder(
    video: &crate::VideoInfo,
    bit_rate: usize,
    params: &ff::codec::Parameters,
    opts: &CutOptions,
    signalling: &Signalling,
) -> Result<SeamEncoder> {
    // **An MPEG-2 recording libav calls MPEG-1 is written as MPEG-2.** The
    // name comes from the last sequence header the open met: one with no
    // sequence extension after it -- a damaged packet that reads as a
    // sequence header -- turns a broadcast into `mpeg1video`, while the
    // header the open kept says MPEG-2. Opened by the name, the seams were
    // MPEG-1 pictures among MPEG-2 ones (no picture coding extension, "slice
    // below image" in a decoder) and the cut ended well. A sequence extension
    // is MPEG-2's alone; a real MPEG-1 recording has none.
    let id = match params.id() {
        ff::codec::Id::MPEG1VIDEO if stated_sequence(params).is_some() => ff::codec::Id::MPEG2VIDEO,
        id => id,
    };
    // **Nor at a rate the damage made up.** The same packet can carry the
    // frame rate code as well: a 29.97 broadcast read as a 12 fps MPEG-1
    // opened as MPEG-2 and wrote seams whose sequence headers said 12 fps,
    // and the cut ended well where it used to stop at "cannot open encoder".
    // The header the open kept states the recording's own rate; where the
    // rate the cut runs on is not it, the seams cannot be written right.
    if id != params.id() {
        if let Some((num, den)) = stated_frame_rate(params) {
            let stated = f64::from(num) / f64::from(den);
            if (stated - video.frame_rate).abs() > stated * 0.005 {
                bail!(
                    "the recording's picture rate was misread: a damaged packet reads as an \
                     MPEG-1 sequence header saying {:.3} fps, where the recording's own header \
                     says {stated:.3} fps, so the pictures at the ends of a range cannot be \
                     re-encoded. A cut that copies every picture -- ranges whose ends fall on \
                     the recording's own key pictures -- still works",
                    video.frame_rate
                );
            }
        }
    }
    let format = unsafe { (*params.as_ptr()).format };
    // **No pixel format is a format no encoder opens with.** libav leaves it
    // unread where the pictures begin past what the open looks at: a
    // Matroska whose pictures start minutes after its sound, beyond even the
    // longer look [`crate::input`] takes for one. Every re-encode stopped at
    // a bare "cannot open encoder: Invalid argument".
    if format < 0 {
        bail!(
            "the pictures' format could not be read: they start long after the sound, past \
             what is read of the file to learn it, so the pictures at the ends of a range \
             cannot be re-encoded. A cut that copies every picture -- ranges whose ends fall \
             on the recording's own key pictures -- still works"
        );
    }
    let mut refused: Option<anyhow::Error> = None;
    for name in encoders_for(id, format) {
        let Some(codec) = ff::encoder::find_by_name(name) else {
            continue;
        };
        // rav1e is told the recording's level (see
        // [`crate::av1_mp4::seam_level`]), and checks it against the picture
        // size and rate when it opens. A recording that understates its own
        // level is refused there; it is then opened as it always was, at 31.
        let level = (*name == "librav1e")
            .then(|| crate::av1_mp4::seam_level(params))
            .flatten();
        if level.is_some() {
            if let Ok(enc) =
                open_encoder_as(codec, video, bit_rate, params, opts, signalling, level.as_deref())
            {
                return Ok(enc);
            }
        }
        match open_encoder_as(codec, video, bit_rate, params, opts, signalling, None) {
            Ok(enc) => return Ok(enc),
            Err(e) => refused = Some(anyhow!("{name}: {e}")),
        }
    }
    if let Some(e) = refused {
        return Err(e);
    }
    let codec = ff::encoder::find(id).ok_or_else(|| anyhow!("no encoder for {id:?}"))?;
    open_encoder_as(codec, video, bit_rate, params, opts, signalling, None)
}

/// Theora written into Ogg, where a picture has no time of its own.
///
/// **Ogg files a Theora picture under how many pictures came before it**
/// (its granule), and a reader counts: libav gives each packet the granule
/// of the one before it, the specification the packet's own. The two agree
/// only where no frame is missing, and a cut left frames missing two ways.
/// libtheora writes a picture that repeats the one before as an empty
/// packet, which the muxer drops: `--keep 3-7 -o x.ogv` of a 22.05 kHz
/// `.ogv` whose seam re-encode repeated a picture put the picture of 0.270 s
/// at 0.033 s, a quarter of a second ahead of its sound to the end of the
/// range, and a near-still kept for 6.5 s came out as 4.0 s of pictures.
/// And a picture held over several frames -- a recording's own gaps, copied
/// -- was filed where its hold ended, so libav showed the picture after it
/// up to a hold early, in every `.ogv` of such a recording.
///
/// So every frame of the output's timeline gets a packet: each picture is
/// written one frame long, and each frame it was held for over that, as
/// well as each empty repeat, is a [`theora_still`].
#[derive(Clone)]
struct OggTheora {
    /// Superblocks in a picture. See [`theora_still`].
    superblocks: usize,
    /// The quantisers of the last picture written, which a still repeats.
    /// See [`theora_still`].
    qis: Vec<u8>,
    /// Output ticks per frame, where a frame is a whole number of them.
    tick: Option<i64>,
    /// The tick after the last picture written.
    next: Option<i64>,
    /// Where the last picture written was to be up until.
    until: Option<i64>,
    /// The stream it was written to.
    like: Option<usize>,
    /// The width of the granule's count of frames since a key (KFGSHIFT).
    shift: u32,
    /// The bitstream's revision: from 1 on, a packet is filed where it ends.
    vrev: u8,
    /// Where the muxer counts the frames since the last key from: its
    /// `last_kf_pts`, followed packet by packet. See [`Writer::ogg_stills`].
    key: i64,
}

impl OggTheora {
    fn of(octx: &ff::format::context::Output) -> Option<Self> {
        if !matches!(octx.format().name(), "ogg" | "ogv" | "oga") {
            return None;
        }
        let stream = octx.stream(0)?;
        let par = stream.parameters();
        if par.id() != ff::codec::Id::THEORA {
            return None;
        }
        let extradata = unsafe {
            let p = par.as_ptr();
            let (data, size) = ((*p).extradata, (*p).extradata_size);
            if data.is_null() || size <= 0 {
                return None;
            }
            std::slice::from_raw_parts(data, size as usize).to_vec()
        };
        let superblocks = theora_superblocks(&extradata)?;
        let at = extradata.windows(7).position(|w| w == b"\x80theora")?;
        let h = extradata.get(at..at + 42)?;
        let frn = i64::from(u32::from_be_bytes([h[22], h[23], h[24], h[25]]));
        let frd = i64::from(u32::from_be_bytes([h[26], h[27], h[28], h[29]]));
        let tb = stream.time_base();
        let (num, den) = (i64::from(tb.numerator()), i64::from(tb.denominator()));
        // One frame is frd/frn seconds, and a tick num/den. (In 128 bits: a
        // header's two 32-bit numbers times the time base's overflow 64.)
        let (frame, unit) = (i128::from(frd) * i128::from(den), i128::from(frn) * i128::from(num));
        let tick = (unit > 0 && frame % unit == 0)
            .then(|| i64::try_from(frame / unit).ok())
            .flatten()
            .filter(|&t| t > 0);
        let shift = u32::from((h[40] & 3) << 3 | h[41] >> 5);
        Some(OggTheora { superblocks, qis: vec![0], tick, next: None, until: None, like: None, shift, vrev: h[9], key: 0 })
    }

    /// Where libavformat's Ogg muxer files a Theora packet: its end from
    /// revision 1 on, its start before.
    fn filed_at(&self, pts: i64, duration: i64) -> i64 {
        if self.vrev < 1 { pts } else { pts + duration }
    }

    /// Whether a packet that is not a key, at `pts` for `duration`, would be
    /// filed under a granule that says it is one: the frames since the last
    /// key no longer fit their bits. Never said where a still a frame long
    /// cannot be filed otherwise anyway (no bits, or the first revision).
    fn files_as_key(&self, pts: i64, duration: i64) -> bool {
        (1..31).contains(&self.shift) && self.vrev >= 1 && self.filed_at(pts, duration) - self.key >= 1 << self.shift
    }

    /// Follow the muxer's count of frames since a key past one packet.
    fn filed(&mut self, pts: i64, duration: i64, key: bool) {
        let at = self.filed_at(pts, duration);
        if key {
            self.key = at;
        }
        if self.shift < 31 && at - self.key >= 1 << self.shift {
            self.key = at;
        }
    }
}

/// The width of a Theora record's count of frames since a key (KFGSHIFT),
/// from its identification header; `None` where there is none to read.
fn theora_key_shift(extradata: &[u8]) -> Option<u32> {
    let at = extradata.windows(7).position(|w| w == b"\x80theora")?;
    let h = extradata.get(at..at + 42)?;
    Some(u32::from((h[40] & 3) << 3 | h[41] >> 5))
}

/// Write `shift` into a Theora record's identification header as its
/// KFGSHIFT, leaving every other bit as it was.
fn set_theora_key_shift(extradata: &mut [u8], shift: u32) {
    let Some(at) = extradata.windows(7).position(|w| w == b"\x80theora") else { return };
    if let Some(h) = extradata.get_mut(at..at + 42) {
        let shift = shift.min(31) as u8;
        h[40] = (h[40] & !3) | shift >> 3;
        h[41] = (h[41] & 0x1f) | (shift & 7) << 5;
    }
}

/// **An Ogg Theora join's granules, wide enough for every reel's keys.**
/// The output keeps the master's record, and with it the width of the
/// granule's count of frames since a key -- which says how far apart the
/// master's keys may be, and nothing of the other reels'. Where the count
/// ran out on a picture that is not a key, the muxer filed it as one (see
/// [`OggTheora`]), and a player that seeks by granule began decoding there
/// and had nothing to show until a real key: `.ogv` recordings made with
/// keys 300 frames apart (`-g 300`) joined after one made with ffmpeg's
/// default 12, every 64th picture of the second filed as a key, and a
/// GStreamer seek anywhere into it past the first two seconds showed no
/// picture; so did one into a crossing longer than about two seconds,
/// which this program's encoder keys up to 600 frames apart (see
/// [`open_encoder_as`]). The widest any reel's record says, and ten bits
/// where there is a crossing to encode; `None` where the master's is wide
/// enough already -- every single recording, and every join of records
/// alike without a crossing, keeps its own.
///
/// **And as wide as a reel written whole in the master's shape is keyed.**
/// That reel's pictures are the encoder's, keyed as far apart as the
/// master's own keys are (see [`master_gop`]) -- or 600 pictures apart
/// where the master has too few keys to say: a three-second `.ogv` title
/// joined before a recording of another size filed every 64th picture of
/// that recording as a key, and a GStreamer seek anywhere into its first 20
/// seconds showed the picture at 20 seconds. `fits` says which reels are
/// written whole; see [`cut_into`].
fn ogg_key_shift(
    params: &ff::codec::Parameters,
    reels: &[Reel],
    master: usize,
    fits: &[crate::conform::Fit],
) -> Option<u32> {
    if params.id() != ff::codec::Id::THEORA || reels.len() < 2 {
        return None;
    }
    // SAFETY: the master's record, read while its parameters are held.
    let ours = unsafe {
        let p = params.as_ptr();
        if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
            return None;
        }
        theora_key_shift(std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize))?
    };
    let mut wanted = ours;
    for reel in reels.iter().filter(|r| r.src.video.codec == "theora") {
        let Ok((ictx, index)) = open_input(&reel.src.input.url) else { continue };
        let Some(stream) = ictx.stream(index) else { continue };
        let params = stream.parameters();
        // SAFETY: the reel's own record, read while its demuxer is open.
        let theirs = unsafe {
            let p = params.as_ptr();
            if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
                None
            } else {
                theora_key_shift(std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize))
            }
        };
        wanted = wanted.max(theirs.unwrap_or(0));
    }
    if reels.iter().any(|r| r.after.happens()) {
        wanted = wanted.max(10);
    }
    // The bits that count up to one short of the reel's key spacing.
    if fits.iter().enumerate().any(|(n, f)| n != master && f.video) {
        let gop = reels.get(master).and_then(|r| master_gop(r.src)).unwrap_or(600).max(1);
        wanted = wanted.max(u32::BITS - (gop as u32 - 1).leading_zeros());
    }
    (wanted > ours && wanted < 31).then_some(wanted)
}

/// Superblocks in a Theora picture, from the identification header in
/// `extradata`; `None` where there is none to read.
pub(crate) fn theora_superblocks(extradata: &[u8]) -> Option<usize> {
    let at = extradata.windows(7).position(|w| w == b"\x80theora")?;
    let h = extradata.get(at..at + 42)?;
    let fmbw = usize::from(u16::from_be_bytes([h[10], h[11]]));
    let fmbh = usize::from(u16::from_be_bytes([h[12], h[13]]));
    let (lw, lh) = (fmbw * 16, fmbh * 16);
    let (cw, ch) = match (h[41] >> 3) & 3 {
        0 => (lw / 2, lh / 2),
        2 => (lw / 2, lh),
        3 => (lw, lh),
        _ => return None,
    };
    let superblocks = |w: usize, h: usize| w.div_ceil(32) * h.div_ceil(32);
    Some(superblocks(lw, lh) + 2 * superblocks(cw, ch)).filter(|&n| n > 0)
}

/// The quantiser indices a Theora picture's header names (one to three);
/// `None` where `data` is not a picture.
pub(crate) fn theora_qis(data: &[u8]) -> Option<Vec<u8>> {
    let bit = |i: usize| data.get(i / 8).map(|b| b >> (7 - i % 8) & 1);
    let six = |i: usize| (0..6).try_fold(0u8, |v, k| bit(i + k).map(|b| v << 1 | b));
    if bit(0)? != 0 {
        return None;
    }
    let mut qis = vec![six(2)?];
    let mut at = 8;
    while qis.len() < 3 && bit(at)? == 1 {
        qis.push(six(at + 1)?);
        at += 7;
    }
    Some(qis)
}

/// A Theora picture that codes nothing: an inter frame whose every
/// superblock is uncoded, which a decoder shows as the picture before it
/// again -- what libtheora's empty packet means, with bytes in it.
///
/// The bits, per the Theora specification (7.1-7.7): a data packet, inter,
/// the quantisers; the partially coded superblocks and then the fully coded
/// ones, each a long-run bit string of zeros; a mode scheme (read whatever
/// follows); the vector mode; the DC and AC Huffman table choices. Nothing
/// is coded, so nothing else is read.
///
/// **The quantisers are the picture before's** (`qis`), so that nothing a
/// decoder keeps from one picture to the next changes at a still. Nothing
/// is dequantised in one, but libavcodec's frame-threaded Theora decoder
/// hands its tables on between threads only where it sees the quantiser
/// change, and a still is no reason to make it.
///
/// A packet is one of these where it equals the one built from its own
/// quantisers (see [`theora_qis`]), which is how a reader of the output
/// tells the frames that only repeat from the pictures.
pub(crate) fn theora_still(superblocks: usize, qis: &[u8]) -> Vec<u8> {
    let nsbs = superblocks;
    let mut bits: Vec<bool> = Vec::new();
    let put = |value: u32, n: u32, bits: &mut Vec<bool>| {
        for i in (0..n).rev() {
            bits.push(value >> i & 1 == 1);
        }
    };
    // data packet, inter frame, the quantisers
    put(0, 1, &mut bits);
    put(1, 1, &mut bits);
    let qis = if qis.is_empty() { &[0][..] } else { &qis[..qis.len().min(3)] };
    for (k, &qi) in qis.iter().enumerate() {
        if k > 0 {
            put(1, 1, &mut bits);
        }
        put(u32::from(qi & 63), 6, &mut bits);
    }
    if qis.len() < 3 {
        put(0, 1, &mut bits);
    }
    // A long-run bit string of `nsbs` zeros, twice (7.2.1, Table 7.7).
    for _ in 0..2 {
        put(0, 1, &mut bits);
        let mut left = nsbs;
        loop {
            let run = left.min(4129) as u32;
            match run {
                1 => put(0b0, 1, &mut bits),
                2..=3 => put(0b10 << 1 | (run - 2), 3, &mut bits),
                4..=5 => put(0b110 << 1 | (run - 4), 4, &mut bits),
                6..=9 => put(0b1110 << 2 | (run - 6), 6, &mut bits),
                10..=17 => put(0b11110 << 3 | (run - 10), 8, &mut bits),
                18..=33 => put(0b111110 << 4 | (run - 18), 10, &mut bits),
                _ => put(0b111111 << 12 | (run - 34), 18, &mut bits),
            }
            left -= run as usize;
            if left == 0 {
                break;
            }
            // after a run of 4129 the next bit is read, not flipped
            put(0, 1, &mut bits);
        }
    }
    put(1, 3, &mut bits); // mode scheme 1, no alphabet to read
    put(0, 1, &mut bits); // vector mode
    put(0, 8, &mut bits); // DC tables, luma and chroma
    put(0, 8, &mut bits); // AC tables
    bits.chunks(8)
        .map(|byte| byte.iter().enumerate().fold(0u8, |b, (i, &on)| b | u8::from(on) << (7 - i)))
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn open_encoder_as(
    codec: ff::codec::codec::Codec,
    video: &crate::VideoInfo,
    plain_bit_rate: usize,
    params: &ff::codec::Parameters,
    opts: &CutOptions,
    signalling: &Signalling,
    av1_level: Option<&str>,
) -> Result<SeamEncoder> {
    let mut enc = ff::codec::context::Context::new_with_codec(codec)
        .encoder()
        .video()?;
    // The format the pictures are converted to on their way in, where the
    // encoder cannot take the recording's. See [`taken_as`].
    let into = taken_as(&codec, unsafe { (*params.as_ptr()).format });

    let v = video;
    // What an MPEG-4 Part 2 recording's own VOL says. See [`mpeg4_vol`].
    let mpeg4_vol = (params.id() == ff::codec::Id::MPEG4 && codec.name() == "mpeg4")
        .then(|| mpeg4_config(params))
        .flatten()
        .and_then(|record| mpeg4_vol(&record));
    enc.set_width(v.width);
    enc.set_height(v.height);
    // One tick per picture. MPEG-2 writes a frame rate code into its sequence
    // header, and the encoder reads that off the time base -- so a
    // field-granularity time base here made the re-encoded opening announce
    // 59.94 for a 29.97 recording. An indexer believes the first sequence
    // header it meets, which is exactly that one.
    //
    // The output timeline is still counted in fields; the pictures handed to
    // the encoder simply carry their own index, and where each belongs is
    // remembered alongside.
    let (num, den) = frame_rate_parts(v.frame_rate);
    enc.set_time_base(ff::Rational::new(den as i32, num as i32));
    enc.set_frame_rate(Some(ff::Rational::new(num as i32, den as i32)));

    unsafe {
        let p = params.as_ptr();
        let e = enc.as_mut_ptr();
        // codecpar carries the pixel format as a plain int
        crate::set_raw_enum(
            std::ptr::addr_of_mut!((*e).pix_fmt),
            into.map_or((*p).format, |f| ff::ffi::AVPixelFormat::from(f) as i32),
        );
        // The aspect the copied pictures are rewritten to state, where the
        // output can state it nowhere else. See [`restated_sar`].
        (*e).sample_aspect_ratio = match restated_sar(
            signalling,
            &v.codec,
            (*p).sample_aspect_ratio,
            v.width,
            v.height,
        ) {
            Some((num, den)) => ff::ffi::AVRational { num, den },
            None => (*p).sample_aspect_ratio,
        };
        crate::set_raw_enum(
            std::ptr::addr_of_mut!((*e).color_primaries),
            crate::raw_enum(std::ptr::addr_of!((*p).color_primaries)),
        );
        // What the recording writes, not what a decoder worked out from it.
        // A broadcast carrying HLG the backward-compatible way writes 14 and
        // says 18 in an SEI beside it; write 18 here and the pictures
        // spliced in describe themselves differently from the copied ones on
        // either side. See [`crate::bitstream::coded_transfer`].
        crate::set_raw_enum(
            std::ptr::addr_of_mut!((*e).color_trc),
            match signalling.coded_transfer {
                Some(coded) => i32::from(coded),
                None => crate::raw_enum(std::ptr::addr_of!((*p).color_trc)),
            },
        );
        crate::set_raw_enum(
            std::ptr::addr_of_mut!((*e).colorspace),
            crate::raw_enum(std::ptr::addr_of!((*p).color_space)),
        );
        (*e).color_range = (*p).color_range;
        // Where the chroma samples sit, as the recording states it. AV1 puts
        // this in the sequence header itself, so a libaom recording written
        // with `chroma-sample-position` 1 or 2 met seams that said 0, the
        // two could not share one MP4 sample description, and the guard sent
        // the whole selection back to be re-encoded. SVT-AV1, rav1e, x264
        // and x265 read it from here and write it; libaom does not, and a
        // libaom seam that differs is caught by the AV1 guard.
        //
        // Left is passed on for AV1 only. There it is position 1, not the
        // default; for H.264 and HEVC it is the default, and the decoders
        // report it whether or not the stream says so. Told it, x265 writes
        // a `chroma_loc_info` the copied pictures do not carry.
        let chroma = crate::raw_enum(std::ptr::addr_of!((*p).chroma_location));
        if chroma != ff::ffi::AVChromaLocation::AVCHROMA_LOC_LEFT as i32
            || params.id() == ff::codec::Id::AV1
        {
            crate::set_raw_enum(std::ptr::addr_of_mut!((*e).chroma_sample_location), chroma);
        }
        (*e).profile = (*p).profile;
        // **A level is not one number across codecs, and two of these count
        // it differently at each end.** What a decoder puts in `level` for
        // AV1 is the stream's own `seq_level_idx`, 0 for 2.0 and counting
        // up; what SVT-AV1 wants there is 20 for the same level, and handed
        // an 8 it says `Level must be in the range of [2.0-7.3]` at every
        // seam. VP9 numbers its own the third way again. Nothing is lost by
        // leaving it: a level describes what a decoder must be able to keep
        // up with, the pictures written here are the size and rate of the
        // ones they sit among, and an encoder left to work it out writes a
        // level those pictures actually need. The codecs whose two ends
        // agree are still told, because there the recording's own answer is
        // better than a fresh one. rav1e works nothing out -- it writes 31
        // -- and is told in its own spelling below.
        //
        // Nor an MPEG-1/2 level without its profile: libavcodec's encoder
        // refuses a level it is told with no profile beside it, and a damaged
        // sequence extension leaves the profile unread while the level is
        // read -- a plain cut of such a recording ended "cannot open
        // encoder". Left to itself it works both out.
        let profile_unread = matches!(params.id(), ff::codec::Id::MPEG1VIDEO | ff::codec::Id::MPEG2VIDEO)
            && (*p).profile < 0;
        if !matches!(params.id(), ff::codec::Id::AV1 | ff::codec::Id::VP9) && !profile_unread {
            (*e).level = (*p).level;
        }
        (*e).max_b_frames = v.has_b_frames.max(0);
        // **No B-VOPs where the VOL in force says there are none.** A
        // stream's reordering is the record's, and the record is the first
        // encode's: a head re-encoded inside a P-only encode joined after
        // one with B-VOPs was written with them, and its last picture, held
        // back for reordering, was dropped by the decoder when the copy's
        // low-delay VOL came -- every such head one picture short.
        if mpeg4_vol.as_ref().is_some_and(|vol| vol.low_delay == Some(true)) {
            (*e).max_b_frames = 0;
        }
        // Fewer reference frames than x264's own three (its preset's), and
        // only where the copy after the seam is to be decoded on from it.
        // See [`refs_before`].
        if matches!(codec.name(), "libx264" | "libx264rgb") {
            if let Some(refs) = capped_refs(signalling) {
                (*e).refs = refs as i32;
            }
        }
        if v.interlaced() {
            // Encode fields, not frames. Without this the partial GOPs come
            // out progressive and comb against the copied pictures.
            (*e).flags |= (ff::ffi::AV_CODEC_FLAG_INTERLACED_DCT
                | ff::ffi::AV_CODEC_FLAG_INTERLACED_ME) as i32;
            (*e).field_order = (*p).field_order;
        } else if mpeg4_vol.as_ref().is_some_and(|vol| vol.interlaced) {
            // An interlaced MPEG-4 Part 2 recording states no field order
            // (see [`mpeg4_vol`]); its VOL says it instead. Each picture's
            // own top-field-first comes with the decoded frame.
            (*e).flags |= (ff::ffi::AV_CODEC_FLAG_INTERLACED_DCT
                | ff::ffi::AV_CODEC_FLAG_INTERLACED_ME) as i32;
        }
        // A partial GOP is re-encoded whole and spliced, so it must not
        // depend on anything outside itself.
        (*e).flags |= ff::ffi::AV_CODEC_FLAG_CLOSED_GOP as i32;
        // A seam writes one key picture, at its head; a whole reel in the
        // master's shape writes them as the master does. See [`master_gop`].
        (*e).gop_size = signalling.gop.unwrap_or(600);
        // **Every core, the same as the decoder feeding it.** What
        // `avcodec_alloc_context3` leaves here is 1, not 0, and an encoder
        // reads it literally: the seams were written on one core while the
        // decode in front of them ran on four. It never showed on the codecs
        // this program started with, because a seam of H.264 is a second of
        // work either way -- but libvpx spent 6.56 s on two seconds of
        // 1080p24 held to one core and 2.45 s given the machine. Zero is how
        // libav is told to take what there is. See
        // [`crate::video_decoder_with`], which says the same thing at the
        // other end.
        (*e).thread_count = 0;
        // **UtVideo's slices are the stream's, not each picture's.** The
        // decoder takes how many slices a picture is cut into from the
        // record (its flags, the last four bytes), and the record that goes
        // out is the recording's: pictures written in libavcodec's own count
        // in front of a recording made with another (UtVideo's codec slices
        // by thread) were "Incorrect slice size", every one of a crossing.
        if params.id() == ff::codec::Id::UTVIDEO
            && !(*p).extradata.is_null()
            && (*p).extradata_size >= 16
        {
            let flags = std::slice::from_raw_parts((*p).extradata.add(12), 4);
            let flags = u32::from_le_bytes([flags[0], flags[1], flags[2], flags[3]]);
            (*e).slices = ((flags >> 24) + 1) as i32;
        }
        // What the recording says about its own mastering, handed over the
        // way an encoder expects to be told: libx265 reads these and writes
        // the SEI back, so the pictures spliced in describe themselves the
        // same way the ones around them do. See [`signalling_of`].
        for (kind, bytes) in &signalling.side {
            let sd = ff::ffi::av_frame_side_data_new(
                &mut (*e).decoded_side_data,
                &mut (*e).nb_decoded_side_data,
                *kind,
                bytes.len(),
                0,
            );
            if !sd.is_null() && !(*sd).data.is_null() {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), (*sd).data, bytes.len());
            }
        }
    }
    // A re-encoded seam is written at what the pictures around it are worth,
    // and where the run is being made smaller those pictures are worth less.
    // Otherwise the few frames this program writes at a seam would be the
    // only fine ones on the disc, and paid for by the rest.
    //
    // **Only where the pictures around it are being made smaller,** which is
    // MPEG-2 alone (see [`shrink_for`]). Anything else is copied at its full
    // size and said to be, and its seams written at the share were the only
    // pictures in the cut that were worse: an H.264 seam of a run asked to
    // fit came out at 39 dB beside copied pictures at 48.
    let share = if v.codec == "mpeg2video" {
        opts.video_share.unwrap_or(1.0).clamp(0.05, 1.0)
    } else {
        1.0
    };
    let bit_rate = opts.bit_rate.unwrap_or((plain_bit_rate as f64 * share) as usize);
    enc.set_bit_rate(bit_rate);
    // And what the re-encoded pictures are to *say* about the rate, which is
    // not the same question as what to spend.
    //
    // **A sequence header that disagrees with the one beside it is a file a
    // tool refuses.** libavcodec writes the rate and the decoder buffer of an
    // MPEG-2 sequence header out of the rate control it was given, and given
    // none it writes the value that means unspecified -- eighteen bits of
    // ones, which reads back as 104.857 Mbit/s. Every cut this program made
    // of a broadcast carried one of those at the head of each kept range,
    // beside four hundred of the recording's own saying 20. A smart renderer
    // handed such a file says `ビットレート（サポートしていません）` and will
    // not touch it; what a recorder does with it was never going to be
    // better. So the recording's own two numbers go back in, and the header
    // the encoder writes says what the copied pictures around it say.
    //
    // The rate control is told, rather than the header patched afterwards,
    // because the encoder is entitled to believe what it was told: a buffer
    // it has been given is a buffer it may fill.
    if let Some((rate, vbv)) = signalling.mpeg2_rate {
        let ceiling = i64::from(rate) * 400;
        let buffer = i64::from(vbv) * 16 * 1024;
        // libavcodec refuses two things here, and both have to be answered
        // before it will open: a target above the ceiling it was handed, and
        // a buffer that cannot hold one frame at that target. The target is
        // what this *spends*, and a fifth over the measured average is
        // routinely more than the recording's own ceiling -- so it comes
        // down to the ceiling, which is the most the pictures around it were
        // allowed either. A recording whose stated buffer will not hold one
        // of its own frames is describing something that cannot happen, and
        // there the numbers are left alone rather than argued with.
        let spend = (bit_rate as i64).min(ceiling);
        if buffer * i64::from(num) >= spend * i64::from(den) {
            enc.set_bit_rate(spend as usize);
            unsafe {
                let e = enc.as_mut_ptr();
                (*e).rc_max_rate = ceiling;
                (*e).rc_buffer_size = buffer as i32;
            }
        }
    }

    let mut eopts = ff::Dictionary::new();
    // libavcodec's own MPEG-family encoders (MPEG-1/2/4, H.263 and its
    // Flash, DivX 3 and WMV 7/8 cousins) refuse a closed GOP while
    // scene-change detection is live; a partial GOP is short enough that
    // losing it costs nothing. (Left out, every cut with a seam of one of
    // them stopped at "cannot open encoder: Not yet implemented in FFmpeg".)
    if matches!(
        v.codec.as_str(),
        "mpeg1video"
            | "mpeg2video"
            | "mpeg4"
            | "h263"
            | "h263p"
            | "flv1"
            | "msmpeg4v2"
            | "msmpeg4v3"
            | "wmv1"
            | "wmv2"
    ) {
        eopts.set("sc_threshold", "1000000000");
    }
    // The recording's quantisation, matrices and all. See [`mpeg4_vol`].
    if let Some(vol) = mpeg4_vol.as_ref().filter(|vol| vol.mpeg_quant) {
        eopts.set("mpeg_quant", "1");
        unsafe {
            let e = enc.as_mut_ptr();
            for (matrix, field) in [
                (vol.intra, std::ptr::addr_of_mut!((*e).intra_matrix)),
                (vol.inter, std::ptr::addr_of_mut!((*e).inter_matrix)),
            ] {
                let Some(matrix) = matrix else { continue };
                // Freed with the context, by libavcodec.
                let m = ff::ffi::av_mallocz(64 * std::mem::size_of::<u16>()) as *mut u16;
                if !m.is_null() {
                    std::ptr::copy_nonoverlapping(matrix.as_ptr(), m, 64);
                    *field = m;
                }
            }
        }
    }
    // What the three open encoders are worth being asked to spend.
    //
    // **Their defaults are set for encoding a film, and this is writing a
    // second of one.** Measured on two seconds of 1080p24, against the
    // pictures being replaced: libaom-av1 spends 348 s at its default and
    // 13.3 s at `cpu-used 8`, for 0.0015 dB; SVT-AV1 spends 9.5 s at preset
    // 6 and 3.97 s at preset 8, for 0.0014 dB; libvpx-vp9 spends 6.52 s at
    // `cpu-used 0` and 2.54 s at 2, for 0.001 dB. Nothing in a seam is worth
    // the difference, and what a person notices is an export that sits
    // still. The figures chosen put a seam at roughly what libx264 costs for
    // the same seconds, which is the speed the rest of this program is
    // already judged at.
    match codec.name() {
        "libvpx-vp9" => {
            eopts.set("deadline", "good");
            eopts.set("cpu-used", "2");
            eopts.set("row-mt", "1");
        }
        "libsvtav1" => eopts.set("preset", "8"),
        "librav1e" => {
            eopts.set("speed", "8");
            if let Some(level) = av1_level {
                eopts.set("rav1e-params", &format!("level={level}"));
            }
        }
        "libaom-av1" => {
            eopts.set("cpu-used", "8");
            eopts.set("row-mt", "1");
        }
        _ => {}
    }
    // **A lossless x264 recording takes a lossless seam.** libavcodec cannot
    // decode lossless pictures that follow lossy ones in the same stream,
    // parameter sets restated and all, so a seam written at a bit rate in
    // front of a `-qp 0` / `-crf 0` capture (OBS's lossless setting among
    // them) turned every copied picture after it to noise, about 10 dB. A
    // seam at qp 0 is lossless too, and the copies after it decode right.
    // See [`crate::bitstream::h264_transform_bypass`].
    // **A Baseline recording takes a Baseline seam.** libx264 is told the
    // profile through `profile` above, but its wrapper knows Baseline only
    // by its bare number, and what a decoder reports for nearly every
    // Baseline stream -- phones, screen and video-call recorders -- is
    // Constrained Baseline. Left to itself x264 wrote the seam as High, with
    // CABAC and 8x8 transforms, inside a file whose codec record says
    // Baseline: a player that sets its decoder up from the record cannot
    // read those pictures.
    if codec.name() == "libx264"
        && params.id() == ff::codec::Id::H264
        // Baseline, and Constrained Baseline (the same with its constraint bit)
        && matches!(unsafe { (*params.as_ptr()).profile }, 66 | 578)
    {
        eopts.set("profile", "baseline");
    }
    if matches!(codec.name(), "libx264" | "libx264rgb") && params.id() == ff::codec::Id::H264 {
        let record = unsafe {
            let p = params.as_ptr();
            if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
                &[][..]
            } else {
                std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize)
            }
        };
        if crate::bitstream::h264_record_lossless(record) {
            eopts.set("qp", "0");
        }
        // Its own parameter set number. See [`seam_set_id`].
        let mut x264 = format!("sps-id={}", seam_set_id(signalling.h264_ids));
        // **And as many slices as the recording's pictures.** x264 writes
        // one; a pressed Blu-ray's and many cameras' H.264 is coded in four
        // or more, which is what the disc formats ask of a 1080 picture so
        // that a player's decoder can share it out. A seam of one slice
        // among them is a picture such a player need not take.
        if let Some(n) = signalling.h264_slices.filter(|&n| n > 1) {
            x264.push_str(&format!(":slices={}", n.min(32)));
        }
        eopts.set("x264-params", &x264);
        // **A cap on the reference frames binds only without a B pyramid.**
        // x264 keeps at least four frames whenever it builds one, which it
        // does by default at two B frames or more: a seam capped to a copy's
        // two or three still said four, and the decoder's memory changed size
        // at the copy's I picture all the same (libav: "mmco: unref short
        // failure"). Without the pyramid it keeps the larger of the cap and
        // two. Only where the cap is asked for. See [`refs_before`].
        if capped_refs(signalling).is_some() && v.has_b_frames >= 2 {
            eopts.set("b-pyramid", "none");
        }
    }
    if codec.name() == "libx265" {
        let mut x265: Vec<String> = Vec::new();
        // x265 writes its banner and its statistics to the terminal itself,
        // rather than through libav's logging, so quietening libav does not
        // quieten it -- forty-odd lines about an encoder the person running
        // this never asked for. Told here instead, and told nothing when the
        // logging was asked for, so the two stay in step. See [`crate::init`].
        // Read from libav's own level rather than the environment: the GUI
        // sets it from 環境設定 with no variable behind it.
        if unsafe { ff::ffi::av_log_get_level() } <= ff::ffi::AV_LOG_QUIET {
            x265.push("log-level=none".into());
        }
        // The sequence header now says what the recording's says, so the SEI
        // that says what the pictures really are has to go back beside it --
        // otherwise the transfer is written twice and neither says HLG.
        if let Some(coded) = signalling.coded_transfer {
            let resolved =
                unsafe { crate::raw_enum(std::ptr::addr_of!((*params.as_ptr()).color_trc)) };
            if i32::from(coded) != resolved {
                x265.push(format!("atc-sei={resolved}"));
            }
        }
        if signalling.dovi {
            // x265 will not write Dolby Vision without an HRD to hang it on,
            // and an HRD needs the buffer described. The rate is the one this
            // encoder was just given; the buffer is a second of it, which is
            // longer than any partial GOP a cut re-encodes.
            let kbit = (bit_rate / 1000).max(1);
            x265.push(format!("vbv-maxrate={kbit}"));
            x265.push(format!("vbv-bufsize={kbit}"));
            eopts.set("dolbyvision", "1");
        }
        if !x265.is_empty() {
            eopts.set("x265-params", &x265.join(":"));
        }
    }
    // FFV1 from version 2 on keeps its slices, coder and quantisation tables
    // in the stream's extradata, and every picture is decoded against that
    // one record: a seam written to a record of its own decodes as
    // "slice count 0 is invalid" beside the copies. The common shape
    // (`-level 3`, the rest left alone) is asked for, and anything that still
    // comes out differently is refused rather than written broken.
    let ffv1_record = (params.id() == ff::codec::Id::FFV1)
        .then(|| unsafe {
            let p = params.as_ptr();
            if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize).to_vec()
            }
        })
        .filter(|record| !record.is_empty());
    if ffv1_record.is_some() {
        eopts.set("level", "3");
    } else if params.id() == ff::codec::Id::FFV1
        && unsafe { (*params.as_ptr()).bits_per_raw_sample } > 0
    {
        // Versions 0 and 1 keep their configuration in each key picture
        // instead, and differ in one thing a decoder holds against them:
        // version 1 states its sample depth and version 0 leaves it to the
        // container, which a Matroska or AVI file does not state. So a seam
        // written as 0 -- the encoder's own choice at 8 bits -- in front of
        // a version-1 recording's copies read as a depth of none, and every
        // copied picture after it was "Invalid change of global parameters"
        // (55 of 105 pictures left). Only version 1 states a depth for the
        // probe to read back; version 0 recordings are left as they were.
        eopts.set("level", "1");
    }
    // QuickTime Animation in 256 colours or greys decodes to a palette,
    // which its encoder does not write: said as such, rather than as the
    // bare "Invalid argument" the open gives.
    if params.id() == ff::codec::Id::QTRLE
        && unsafe { (*params.as_ptr()).format } == ff::ffi::AVPixelFormat::AV_PIX_FMT_PAL8 as i32
    {
        bail!(
            "these pictures are QuickTime Animation in 256 colours or greys, which can be read \
             but not written, so the pictures at the ends of a range cannot be re-encoded. A range \
             whose ends fall on the recording's own key pictures can still be cut"
        );
    }
    let enc = enc
        .open_as_with(codec, eopts)
        .map_err(|e| anyhow!("cannot open encoder: {e}"))?;
    if let Some(record) = ffv1_record {
        let written = unsafe {
            let e = enc.as_ptr();
            if (*e).extradata.is_null() || (*e).extradata_size <= 0 {
                &[][..]
            } else {
                std::slice::from_raw_parts((*e).extradata, (*e).extradata_size as usize)
            }
        };
        if written != record.as_slice() {
            bail!(
                "this FFV1 recording's pictures are written against a configuration (its slices, \
                 coder and tables) the encoder here does not reproduce, so the partial GOPs at the \
                 ends of a range cannot be re-encoded. A range whose ends fall on the recording's \
                 own entry points can still be cut"
            );
        }
    }
    Ok(SeamEncoder {
        encoder: enc,
        into,
        scaler: None,
        hevc_ids: (params.id() == ff::codec::Id::HEVC)
            .then(|| hevc_ids::Renumber::new(signalling.hevc_ids)),
    })
}

/// How finely the output timeline is divided where a recording needs it.
///
/// **32 sub-fields, which at 24 fps is two thirds of a millisecond.** The
/// recordings this was measured on state their times in milliseconds, so
/// nothing they can say lands more than a third of one away from a place the
/// timeline has. It is only ever spent on a variable-rate recording; see
/// [`Grid`].
const FINE: i64 = 32;

fn needs_source_clock(variable: bool, frame: f64, tick: f64) -> bool {
    variable && frame.is_finite() && frame > 0.0 && tick.is_finite() && tick > 0.0
}

/// The units the output timeline is counted in.
///
/// **A field of the rate the recording is built on**, which for everything
/// constant is the recording's own rate and one unit per field.
///
/// A variable-rate recording has no such rate to take. Its average is not a
/// rate anything in it was ever coded at -- a 23.976 recording with a second
/// of 59.94 in it averages 24.93 -- and a timeline built on that puts every
/// picture in the recording on a grid nothing was authored to. Measured on a
/// 50-second range of one: **1093 pictures of 1251 more than 5 ms from where
/// the recording had them, a median of 12.4 ms**, which is a third of a
/// frame. Worse, a field of it is 20 ms and the pictures of the fast stretch
/// are 16.7 ms apart, so two of them land on the same place and the second
/// has nowhere to go: **8 were dropped outright**, and the note about it
/// blamed a damaged recording.
///
/// So there the timeline is built on the rate the container says the
/// material was authored at -- `r_frame_rate`, the commonest duration in the
/// sample table -- and each field of it is divided into [`FINE`]. Both
/// numbers are then round: the base rate is what the pictures actually come
/// at nearly all of the time, and a fine division holds whatever the rest of
/// them do.
#[derive(Debug, Clone, Copy)]
struct Grid {
    /// Numerator and denominator of the rate the fields are counted at.
    num: i64,
    den: i64,
    /// Units per field.
    sub: i64,
    /// Reduce only a newly aligned clock. Existing grids retain their exact
    /// timescale and sample tables, even where the fraction could be reduced.
    divisor: Option<i64>,
}

impl Grid {
    fn of(src: &Source) -> Grid {
        let v = &src.video;
        let grid = Grid::from_rates(v.frame_rate, v.base_rate, v.variable_rate).held_within(src.duration);
        // CFR keeps the nominal grid even when the source tick rounds each
        // timestamp (e.g. 29.97 fps written as 33/34 ms in Matroska).
        // Only pictures classified as varying need the source clock.
        if !src.on_a_ts && !v.interlaced()
            && needs_source_clock(v.variable_rate, v.frame_duration(), v.time_base)
        {
            grid.on_clock(v.time_base, src.duration)
        } else {
            grid
        }
    }

    /// Keep a variable recording's container ticks representable.
    /// A rounded average is not its clock.
    fn on_clock(self, seconds_per_tick: f64, duration: f64) -> Grid {
        if !(seconds_per_tick.is_finite() && seconds_per_tick > 0.0) {
            return self;
        }
        let clock = ff::Rational::from(seconds_per_tick).reduce();
        let (n, d) = (i64::from(clock.numerator()), i64::from(clock.denominator()));
        if n <= 0 || d <= 0 { return self; }
        let Some(needed) = d.checked_mul(self.den) else { return self };
        let Some(available) = n.checked_mul(2 * self.num) else { return self };
        let step = needed / unsafe { ff::ffi::av_gcd(needed, available) };
        if self.sub % step == 0 {
            return self;
        }
        // Any multiple of `step` represents both the field and source clock.
        // Keep at least the existing precision, without taking the LCM with
        // FINE: that can needlessly multiply the clock and exhaust the bound
        // on a long recording whose GOP-sized timestamps fit comfortably.
        let Some(groups) = self.sub.checked_add(step - 1).map(|s| s / step) else { return self };
        let Some(sub) = groups.checked_mul(step) else { return self };
        if self.num.checked_mul(sub).and_then(|v| v.checked_mul(2)).is_none() {
            return self;
        }
        let divisor = unsafe { ff::ffi::av_gcd(2 * self.num * sub, self.den) };
        let aligned = Grid { sub, divisor: Some(divisor), ..self };
        let scale = aligned.timescale();
        if scale > i64::from(i32::MAX)
            || (duration.is_finite() && duration > 0.0 && scale as f64 * duration > f64::from(i32::MAX))
        {
            return self;
        }
        aligned
    }

    /// The grid, with ticks coarse enough that the longest gap the recording
    /// can have between two pictures -- all of it -- is a gap an MP4 can
    /// state.
    ///
    /// **An MP4 states each picture's decode time as a step from the one
    /// before, in 32 bits**, and libavformat's muxer, handed a longer step,
    /// says so in the log and writes the picture one tick after the last
    /// with no presentation time at all -- and so every picture after it.
    /// The average of a recording that holds its pictures is a fraction
    /// with nothing round in it, and [`Grid::of_rate`] keeps as much of it
    /// as 31 bits of timescale hold: an Android screen capture averaging
    /// 24300000/1349377 came to 1.55 GHz, where a step of 1.4 s is already
    /// too long. Its first hold, of six seconds, put the 85 pictures after
    /// it within a microsecond of the first; the video track of the cut was
    /// 55 ms long beside 8 s of sound. One made the way Game Bar makes its
    /// captures (a 10 MHz clock, a jittered 60) did the same.
    ///
    /// So where a rate that is not one a recording is authored at (a
    /// denominator past 1001) would let the recording's own length overflow
    /// a step, it is approximated until it does not. The rate is an average
    /// nothing was coded at, and the pictures are placed by their own times
    /// on a unit that moves by a few parts in ten thousand at most, for a
    /// recording ten hours long; see
    /// [`Grid::of_rate`]. A round rate is left exactly as it was.
    fn held_within(self, seconds: f64) -> Grid {
        let fits = |g: Grid| g.timescale() as f64 * seconds <= f64::from(i32::MAX);
        if !(seconds.is_finite() && seconds > 0.0) || self.den <= 1001 || fits(self) {
            return self;
        }
        let most = ((f64::from(i32::MAX) / seconds) as i64 / (2 * self.sub)).max(1);
        let (mut n, mut d) = (0i32, 0i32);
        unsafe { ff::ffi::av_reduce(&mut n, &mut d, self.num, self.den, most) };
        Grid {
            num: i64::from(n).max(1),
            den: i64::from(d).max(1),
            sub: self.sub,
            divisor: None,
        }
    }

    /// The grid a recording's two rates and the walk's answer come to.
    fn from_rates(frame_rate: f64, base_rate: f64, variable: bool) -> Grid {
        if !variable {
            let (num, den) = frame_rate_parts(frame_rate);
            return Grid::of_rate(num, den, 1);
        }
        // **A declared rate above the average is not a frame rate.** For an
        // interlaced recording `r_frame_rate` is the rate of its *fields*,
        // so a Blu-ray averaging 29.97 declares 59.94 -- and a timeline
        // counting fields of 59.94 makes every picture half as long as it
        // is. The container's own answer calls a recording variable with
        // the declared rate above the average only past twice it (a screen
        // recording that holds a picture for seconds; see `variable_rate`
        // in `lib.rs`), and the walk has an answer of its own, so the two
        // can meet here. Where the declared rate is not usable the average
        // stands, which is what a recording that varies by holding a
        // picture wanted anyway: there the two agree, and all that is
        // needed is the finer division -- and a segment's end taken from
        // where it ends rather than from its last picture's coded length,
        // which on this grid is the average's (see [`held_to_the_end`]).
        let usable = base_rate > 0.0 && base_rate <= frame_rate * 1.01;
        let (num, den) = frame_rate_parts(if usable { base_rate } else { frame_rate });
        Grid::of_rate(num, den, FINE)
    }

    /// A grid of that rate, counted in units a container can state.
    ///
    /// **An MP4 counts its ticks in a 32-bit number**, and the timescale of
    /// `2 * num * sub` a round rate comes to is nowhere near it: 60000 for
    /// 29.97, and 1,536,000 for the finest grid this builds. A rate that is
    /// not round is another matter. The average of a recording that holds a
    /// picture whenever the light drops is a fraction with nothing round in
    /// it -- one phone recording here averages 2033620773/34906711 -- and
    /// twice that numerator is past what the muxer will take. What the
    /// caller was told is `Numerical result out of range`, with no output
    /// written and nothing naming the rate or the container.
    ///
    /// So the rate is approximated until the timescale fits, which costs
    /// nothing worth counting: the nearest rational under the bound is
    /// 158226409/2715926, which differs from the average in the thirteenth
    /// figure. The rate being approximated is itself an average over a
    /// recording that never ran at it, and the pictures are placed by their
    /// own timestamps rather than by counting this rate off, so what the
    /// approximation moves is the size of a tick and not where anything
    /// lands.
    fn of_rate(num: i64, den: i64, sub: i64) -> Grid {
        let most = i64::from(i32::MAX) / (2 * sub);
        if num <= most {
            return Grid { num, den, sub, divisor: None };
        }
        let (mut n, mut d) = (0i32, 0i32);
        // Bounds both terms, which is what is wanted: a frame rate is over
        // 1, so holding the numerator down holds the denominator down too.
        unsafe { ff::ffi::av_reduce(&mut n, &mut d, num, den, most) };
        Grid {
            num: i64::from(n).max(1),
            den: i64::from(d).max(1),
            sub,
            divisor: None,
        }
    }

    /// Ticks per second in the output's own time base.
    fn timescale(self) -> i64 {
        2 * self.num * self.sub / self.divisor.unwrap_or(1)
    }

    fn ticks_per_unit(self) -> i64 {
        self.den / self.divisor.unwrap_or(1)
    }

    fn time_base(self) -> ff::Rational {
        ff::Rational::new(1, self.timescale() as i32)
    }

    /// How long one unit lasts, in seconds.
    fn unit(self) -> f64 {
        self.ticks_per_unit() as f64 / self.timescale() as f64
    }

    /// What a picture shown for `fields` fields occupies.
    fn fields(self, fields: i64) -> i64 {
        fields * self.sub
    }
}

/// The frame rate a Matroska or WebM output states for its pictures, where it
/// has one to state.
///
/// **Matroska keeps milliseconds, and a file that states no rate is averaged
/// from them.** libavformat's muxer writes a track's `DefaultDuration` from
/// the stream's average rate and from nothing else, and the cut never set
/// one: read back, a 23.976 disc title cut to .mkv averaged 293/12, which is
/// 24.417 a second, above the rate it declared, and so was called variable
/// -- "the pictures vary", a frame count ten out in a 20 s range, and an
/// editor that planned it on the variable-rate path and showed no frame
/// numbers. Stated, it reads back at the rate it was cut at.
///
/// Only where every recording going into the file comes at one rate that the
/// container's two figures agree on: the average and the declared rate, or
/// the declared rate being the fields of an interlaced one; MPEG-1 and
/// MPEG-2 state theirs outright (see `frame_rate` in `lib.rs`). A
/// phone's recording that holds a picture whenever the light drops averages
/// a rate nothing in it was coded at, and stated, that would have read back
/// as a constant rate it never had.
fn rate_to_state(reels: &[Reel], grid: Grid) -> Option<(i32, i32)> {
    let steady = |v: &crate::VideoInfo| {
        let (f, b) = (v.frame_rate, v.base_rate);
        let near = |a: f64, b: f64| b > 0.0 && (a / b - 1.0).abs() <= 1e-4;
        !v.variable_rate
            && f.is_finite()
            && f > 0.0
            && (matches!(v.codec.as_str(), "mpeg1video" | "mpeg2video")
                || near(f, b)
                || near(2.0 * f, b))
    };
    let first = &reels.first()?.src.video;
    let rate = grid.num as f64 / grid.den as f64;
    let all = reels.iter().all(|r| {
        let v = &r.src.video;
        steady(v) && (v.frame_rate / first.frame_rate - 1.0).abs() <= 1e-4
    });
    // The grid of a constant rate counts one unit a field, and its rate is
    // the recording's own.
    (all && grid.sub == 1 && (rate / first.frame_rate - 1.0).abs() <= 1e-4)
        .then(|| (i32::try_from(grid.num).ok(), i32::try_from(grid.den).ok()))
        .and_then(|(n, d)| Some((n?, d?)))
}

/// Recover the exact rational frame rate, so 29.97 comes back as 30000/1001
/// rather than something that rounds.
fn frame_rate_parts(fps: f64) -> (i64, i64) {
    let r = ff::Rational::from(fps).reduce();
    (r.numerator().max(1) as i64, r.denominator().max(1) as i64)
}

/// Bits per second for the pictures written across a splice.
///
/// **What the recording came in at, and a fifth again.** The pictures being
/// replaced were coded by whatever encoder made the disc or the broadcast,
/// with as long as it liked to spend; these are coded once, quickly, and at
/// the same rate they would come out visibly softer than the copied pictures
/// beside them. The headroom is what buys the splice back.
///
/// Falling back to the frame size is only for a source nobody counted -- an
/// index taken from a container's seek table, or one held from before the
/// count existed. It was what every re-encode used to get, and on this
/// material it was wrong by a factor of five or six: a 27 Mbit/s Blu-ray was
/// re-encoded at 4.5, and 70 Mbit/s of UHD at 15.9. Where the count is there,
/// it is the answer.
///
/// Never under a fiftieth of a bit a pixel, though. A recording whose pictures
/// hardly move -- a black card, a still -- weighs a few kilobits a second, and
/// a clip joined onto one as its master was written at that and came out a
/// flat grey. Nothing broadcast is anywhere near the floor: a 1080i channel
/// runs at thirty times it.
fn default_bit_rate(src: &Source) -> usize {
    let v = &src.video;
    let px = v.width as f64 * v.height as f64 * v.frame_rate.max(1.0);
    let floor = (px * 0.02) as usize;
    if let Some(measured) = v.bit_rate.filter(|r| r.is_finite() && *r > 0.0) {
        return ((measured * 1.2) as usize).max(floor);
    }
    if let Some(rest) = pictures_less_the_sound(src) {
        return ((rest * 1.2) as usize).max(floor);
    }
    (px * 0.08) as usize
}

/// Bits per second for a re-encoded segment of a variable recording whose
/// pictures come, around the segment, well under the rate the encoder counts
/// them at; `None` everywhere else, where [`default_bit_rate`] is the answer.
///
/// **The encoder is told a rate per second and counts a picture as a tick of
/// the recording's rate** ([`open_encoder_as`]), so what it spends on a
/// picture is the rate over the ticks. [`default_bit_rate`] is the
/// recording's bits over its length, which on a recording that holds its
/// pictures for seconds is spread over the holds as well: a 30 fps capture
/// holding 5.5, 11, 33 and 59 s, re-encoded where it moves, was written at
/// 34.5 kbit/s beside its own 315 there (an eighth of the bits a picture,
/// 23 dB). So the GOPs being replaced are weighed -- their pictures' bytes
/// over how many there are -- and a picture written is given what one of
/// theirs took, and a fifth again, at the encoder's rate.
///
/// Only where those GOPs show their pictures at under two thirds of the
/// rate the encoder ticks at: a recording whose pictures come at that rate
/// (any constant one, a phone's, a capture while it moves) keeps the answer
/// it always had, to the byte. Never under [`default_bit_rate`]. At most a
/// minute of the recording is read.
fn held_bit_rate(src: &Source, seg: &Segment) -> Option<usize> {
    let v = &src.video;
    let fr = v.frame_rate;
    if !v.variable_rate || !(fr.is_finite() && fr > 0.0) {
        return None;
    }
    let tol = v.frame_duration() * 1e-3;
    let from = src.points.iter().rev().find(|p| p.time <= seg.start + tol)?.time;
    let to = src
        .points
        .iter()
        .find(|p| p.time >= seg.end - tol)
        .map_or(src.duration, |p| p.time)
        .min(from + 60.0);
    if !(to - from > 0.0) {
        return None;
    }
    let (mut ictx, index) = open_input(&src.input.url).ok()?;
    let in_tb = f64::from(ictx.stream(index)?.time_base());
    crate::input::keep_only(&mut ictx, &[index]);
    seek_into(&mut ictx, src, from, None).ok()?;
    let (mut bytes, mut pictures) = (0u64, 0u64);
    let mut reading = ictx.read_packets();
    for (stream, packet) in reading.by_ref() {
        if stream.index() != index {
            continue;
        }
        let at = |p: Option<i64>| p.map(|p| p as f64 * in_tb - src.start_time);
        // In decode order: nothing shown before `to` is stored after a
        // picture decoded past it.
        if at(packet.dts()).or(at(packet.pts()).map(|t| t - TRAIL)).is_some_and(|t| t > to + tol) {
            break;
        }
        if at(packet.pts()).is_some_and(|t| t >= from - tol && t < to - tol) {
            bytes += packet.size() as u64;
            pictures += 1;
        }
    }
    if pictures == 0 || bytes == 0 || pictures as f64 / (to - from) * 1.5 >= fr {
        return None;
    }
    let rate = bytes as f64 * 8.0 / pictures as f64 * fr * 1.2;
    rate.is_finite().then(|| (rate as usize).max(default_bit_rate(src)))
}

/// Whether this run writes its pictures back smaller, and what with.
///
/// Only MPEG-2, and only where a share was asked for. A recording in
/// anything else says so rather than quietly coming out the size it always
/// was: the caller worked out that share because something has to fit, and a
/// cut that ignores it leaves them to find out from the disc.
/// Whether this recording's pictures can be written back smaller without
/// decoding them: MPEG-2's can. **So can an MPEG-2 recording libav calls
/// MPEG-1**, which a damaged packet reading as a sequence header makes of a
/// broadcast (see [`open_encoder`]): cut since the seams are written as
/// MPEG-2, it was copied at its full size by `--fit` and the GUI's fitting
/// to a disc, "only MPEG-2 can be written back smaller". The header the open
/// kept says what it is. Asked by [`crate::fit`] as well, so the disc is
/// priced as it is written.
pub(crate) fn shrinkable(src: &Source) -> bool {
    match src.video.codec.as_str() {
        "mpeg2video" => true,
        "mpeg1video" => open_input(&src.input.url).ok().is_some_and(|(ictx, index)| {
            ictx.stream(index).and_then(|s| stated_sequence(&s.parameters())).is_some()
        }),
        _ => false,
    }
}

fn shrink_for(src: &Source, opts: &CutOptions) -> Option<Shrink> {
    let share = opts.video_share.filter(|s| *s > 0.0 && *s < 1.0)?;
    if !shrinkable(src) {
        crate::note_once(format!(
            "note: this recording's pictures are {} and only MPEG-2 can be written back smaller \
             without decoding it, so they are copied as they are. The cut will be its full size.",
            src.video.codec
        ));
        return None;
    }
    Some(Shrink {
        rater: smartcut_mpeg2::Transrater::default(),
        share,
        declined: None,
    })
}

/// What is left of the file's own bit rate once the sound is taken off it.
///
/// For an index that did not read the pictures -- a disc's entry-point map,
/// a container's seek table -- there is no count of what they weigh, and the
/// file is still the best witness there is: its bytes over its length, less
/// the tracks whose rate is known. On a Blu-ray that is most of the
/// difference, since uncompressed sound is the loudest thing in the file
/// after the pictures.
///
/// `None` where the file's size or length is not known, or where the sound
/// would account for nearly all of it -- an answer that says the pictures
/// weigh nothing is not an answer.
fn pictures_less_the_sound(src: &Source) -> Option<f64> {
    if src.duration <= 0.0 {
        return None;
    }
    let bytes = match &src.input.range {
        Some(r) => r.len,
        None => std::fs::metadata(&src.input.file).ok()?.len(),
    };
    let whole = bytes as f64 * 8.0 / src.duration;
    let sound: f64 = src
        .audios
        .iter()
        .filter_map(|a| a.bit_rate)
        .map(|b| b as f64)
        .sum();
    let left = whole - sound;
    (left > whole * 0.2).then_some(left)
}

/// Restate the source's field order on a decoded frame.
///
/// The decoder sets these, but they are cheap to reassert and a frame that
/// reaches an interlaced encoder without them is coded as progressive.
fn mark_interlacing(frame: &mut ff::frame::Video, video: &crate::VideoInfo) {
    if !video.interlaced() {
        return;
    }
    unsafe {
        let f = frame.as_mut_ptr();
        (*f).flags |= ff::ffi::AV_FRAME_FLAG_INTERLACED;
        if video.top_field_first() {
            (*f).flags |= ff::ffi::AV_FRAME_FLAG_TOP_FIELD_FIRST;
        } else {
            (*f).flags &= !ff::ffi::AV_FRAME_FLAG_TOP_FIELD_FIRST;
        }
    }
}

/// How the MPEG-2 pictures a segment writes are to be told to show
/// themselves, where libavcodec cannot be told.
///
/// **libavcodec never writes `repeat_first_field`.** A recording carrying
/// film at 29.97 shows every other picture for three fields, and a stretch
/// of it re-encoded came out two fields a picture: the length was still in
/// the timestamps, so a player that goes by those showed the right thing,
/// but the stream itself said the re-encoded second was a fifth shorter
/// than it is, and anything that counts fields -- a set-top decoder, a
/// disc player -- was given the wrong picture sequence at every seam.
///
/// A picture may only repeat a field if it is coded as a whole frame
/// (`progressive_frame`), and libavcodec codes those only in a progressive
/// sequence. So a segment with a repeated field in it is encoded as one, and
/// each picture is put back into the recording's own sequence on the way
/// out, with the field order and the repeat its source picture had. See
/// [`crate::bitstream::mpeg2_set_display`].
///
/// The same goes for a sequence the recording calls interlaced and
/// libavcodec was opened progressive for anyway, because the container
/// reported the field order of a first picture that happened to be film:
/// the sequence extension it wrote said progressive among pictures that say
/// otherwise.
struct Mpeg2Display {
    /// The recording's own `progressive_sequence`, inverted.
    interlaced_sequence: bool,
    /// Each picture's `top_field_first` and `repeat_first_field` as they
    /// are to be written, by the index it went into the encoder with. Kept
    /// here rather than read back off `placed`, which counts in the
    /// timeline's units and not in fields.
    ///
    /// In a progressive sequence the pair means something else: not which
    /// field leads, but how many times the frame is shown -- once with
    /// neither, twice with the repeat alone, three times with both. A
    /// 59.94p recording carrying film says it that way.
    top_first: std::collections::HashMap<i64, (bool, bool)>,
}

/// What an MPEG-2 segment has to be encoded as: whether any picture it
/// writes repeats a field, and whether the recording's sequence is
/// interlaced, where it says.
///
/// Read off the packets rather than the pictures, because the encoder has to
/// be opened before the first picture is decoded and its mode cannot change
/// after. A GOP or two of packets, not decoded: the flags sit in plain bytes
/// at the head of each picture.
fn mpeg2_segment_shape(src: &Source, seg: &Segment, tol: f64) -> Result<(bool, Option<bool>)> {
    let (mut ictx, idx) = open_input(&src.input.url)?;
    let in_tb = f64::from(ictx.stream(idx).ok_or_else(|| anyhow!("no video"))?.time_base());
    let mut sequence = ictx.stream(idx).and_then(|s| stated_sequence(&s.parameters()));
    let (floor, wall) = stretch_bytes(src, seg, tol);
    seek_into(&mut ictx, src, seg.seek_from, floor)?;
    crate::input::keep_only(&mut ictx, &[idx]);
    let mut repeats = false;
    let mut read_at: Option<u64> = None;
    for (stream, packet) in ictx.read_packets() {
        if packet.position() >= 0 {
            read_at = Some(packet.position() as u64);
        }
        if stream.index() != idx {
            continue;
        }
        // Only the stretch the segment is read from, as `reencode_segment`
        // reads it: the pictures either side of a seam can carry times inside
        // this window, and the clock past one need not climb out of it.
        if read_at.zip(floor).is_some_and(|(at, f)| at < f.at) {
            continue;
        }
        if read_at.zip(wall).is_some_and(|(at, w)| at >= w) {
            break;
        }
        let Some(data) = packet.data() else { continue };
        if sequence.is_none() {
            sequence = crate::bitstream::mpeg2_interlaced_sequence(data);
        }
        let Some(pts) = packet.pts() else { continue };
        let t = pts as f64 * in_tb - src.start_time;
        // In decode order, so the pictures of the window can arrive up to a
        // reorder's depth after its end has gone by.
        let dts = packet.dts().map_or(t, |d| d as f64 * in_tb - src.start_time);
        if dts > seg.end + 1.0 {
            break;
        }
        if t >= seg.start - tol && t < seg.end - tol && crate::bitstream::mpeg2_any_repeat(data) {
            repeats = true;
        }
        if repeats && sequence.is_some() {
            break;
        }
    }
    Ok((repeats, sequence))
}

/// The picture rate the header an open kept states. See [`open_encoder`].
fn stated_frame_rate(params: &ff::codec::Parameters) -> Option<(u32, u32)> {
    let extradata = unsafe {
        let p = params.as_ptr();
        if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
            return None;
        }
        std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize)
    };
    crate::bitstream::mpeg2_frame_rate(extradata)
}

/// Whether the sequence extension a stream's parameters carry calls the
/// sequence interlaced, where they carry one.
fn stated_sequence(params: &ff::codec::Parameters) -> Option<bool> {
    let extradata = unsafe {
        let p = params.as_ptr();
        if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
            return None;
        }
        std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize)
    };
    crate::bitstream::mpeg2_interlaced_sequence(extradata)
}

/// Pull everything the encoder is ready to hand over, saying how each MPEG-2
/// picture is shown where the encoder could not; see [`Mpeg2Display`].
///
/// This has to happen between sends, not just at the end: an encoder that
/// has filled its output queue refuses further frames with EAGAIN.
fn drain_encoder_shown(
    encoder: &mut SeamEncoder,
    reframe: Option<&Reframe>,
    placed: &std::collections::HashMap<i64, (i64, i64)>,
    shown: Option<&Mpeg2Display>,
    writer: &mut Writer,
) -> Result<()> {
    loop {
        let mut packet = ff::Packet::empty();
        if encoder.receive_packet(&mut packet).is_err() {
            return Ok(());
        }
        // The frame went in labelled with its own index, so the packet comes
        // back saying which picture it is; where that picture sits on the
        // output timeline, and how long it lasts, were noted at the time.
        let index = packet.pts().unwrap_or(0);
        let (display, fields) = placed.get(&index).copied().unwrap_or((index, 2));
        // HEVC's parameter sets, and the slices that name them, under
        // numbers of the seam's own. See [`hevc_ids`].
        let packet = match encoder.hevc_ids.as_mut() {
            Some(ids) => match ids.rewrite(packet.data().unwrap_or(&[]))? {
                Some(data) => {
                    let mut out = ff::Packet::copy(&data);
                    out.set_flags(packet.flags());
                    out.set_pts(packet.pts());
                    out.set_dts(packet.dts());
                    out
                }
                None => packet,
            },
            None => packet,
        };
        let packet = match reframe {
            // The encoder writes start codes; the container wants lengths.
            Some(r) if packet.data().map(is_annexb).unwrap_or(false) => {
                let data = annexb_to_length(packet.data().unwrap_or(&[]), r.nal_length)?;
                let mut out = ff::Packet::copy(&data);
                if packet.is_key() {
                    out.set_flags(ff::packet::Flags::KEY);
                }
                out
            }
            _ => packet,
        };
        let packet = match shown {
            Some(m) => {
                let mut data = packet.data().unwrap_or(&[]).to_vec();
                // Top first and shown once where nothing was noted. A
                // progressive sequence may not lead with the top field
                // unless it repeats.
                let (tff, rff) = m
                    .top_first
                    .get(&index)
                    .copied()
                    .unwrap_or((m.interlaced_sequence, false));
                crate::bitstream::mpeg2_set_display(&mut data, m.interlaced_sequence, tff, rff);
                let mut out = ff::Packet::copy(&data);
                out.set_flags(packet.flags());
                out.set_pts(packet.pts());
                out.set_dts(packet.dts());
                out
            }
            None => packet,
        };
        writer.push(SegmentKind::Reencode, Emitted {
            packet,
            display,
            fields,
        })?;
    }
}

/// Decode the pictures this segment covers and encode them afresh.
fn reencode_segment(
    src: &Source,
    seg: &Segment,
    ctx: &SegmentCtx,
    opts: &CutOptions,
    writer: &mut Writer,
) -> Result<Span> {
    writer.next_segment();
    let (display_base, reframe, first_segment) = (ctx.display_base, ctx.reframe, ctx.first);
    let (mut ictx, ist_index) = open_input(&src.input.url)?;
    writer.lengths_from(&src.input.url, &ictx);
    let stream = ictx.stream(ist_index).unwrap();
    let in_tb = f64::from(stream.time_base());
    let params = stream.parameters();
    // A joined reel whose stream declares no Dolby Vision, under a master
    // that does: its pictures bring no RPU to write. See [`without_dovi`].
    // The master itself declares it wherever `dovi` is set (see
    // [`signalling_of`]), and is told what it always was.
    let plain_seams;
    let signalling = if ctx.signalling.dovi && !declares_dovi(&params) {
        plain_seams = without_dovi(ctx.signalling);
        say_without_dovi(&src.path);
        &plain_seams
    } else {
        ctx.signalling
    };
    let fd = src.video.frame_duration();
    let field = ctx.grid.unit();
    // A range bound often lands exactly on a picture's timestamp. Compare
    // with a hair of slack so float representation alone cannot decide
    // whether that picture is in or out.
    let tol = fd * 1e-3;

    let mut decoder = crate::video_context(params.clone())?.decoder().video()?;
    // See [`Mpeg4LeadingB`].
    let mut leading_b = Mpeg4LeadingB::new(&params);
    // MPEG-2 is told how its pictures are shown after it has written them;
    // see [`Mpeg2Display`]. A segment that repeats a field is written as
    // whole frames, which is the only way a picture may repeat one.
    //
    // Not asked where the answer is already known to be no: an interlaced
    // recording the walk read through and found no repeated field in. That
    // is most broadcast, and its seams are written exactly as they were.
    let unknown = src.video.pulldown || !src.video.interlaced() || src.index_name != "packet scan";
    let (repeats, interlaced_sequence) = if src.video.codec == "mpeg2video" && unknown {
        mpeg2_segment_shape(src, seg, tol)?
    } else {
        (false, None)
    };
    // **And only where frames come to as many macroblock rows as an
    // interlaced sequence counts.** libavcodec codes a progressive frame in
    // (h+15)/16 rows; a decoder told the sequence is interlaced reads
    // 2*((h+31)/32). Where the first is odd (a 352x240 picture: 15 against
    // 16) the sequence cannot be written back interlaced over those frames,
    // and the segment is encoded as it was before repeats were written --
    // interlaced, its repeats left to the timestamps. 480, 576, 1080 and 1088
    // lines are all even; 720 is not (45 rows against 46), which matters only
    // for a progressive 720-line stream whose sequence says interlaced.
    let rows_fit = src.video.height.div_ceil(16).is_multiple_of(2);
    // Frames only when the sequence type can be written back afterwards;
    // without it the segment would claim a progressive sequence.
    // See [`held_bit_rate`].
    let bit_rate = held_bit_rate(src, seg).unwrap_or_else(|| default_bit_rate(src));
    // `video` is the recording's own shape, or the one its pictures have
    // where they are another size (see `reshaped` below).
    let open_pictures = |params: &ff::codec::Parameters, video: &crate::VideoInfo, signalling: &Signalling| {
        if repeats && interlaced_sequence.is_some() && src.video.interlaced() && rows_fit {
            let mut frames = video.clone();
            frames.field_order = 1; // AV_FIELD_PROGRESSIVE
            Pictures::open_into(&frames, bit_rate, params, opts, signalling)
        } else {
            Pictures::open_into(video, bit_rate, params, opts, signalling)
        }
    };
    let mut encoder = open_pictures(&params, &src.video, signalling)?;
    // **The pictures' own shape, where it is not the record's.** Two encodes
    // spliced into one transport stream (`ffmpeg -f concat -c copy`) can
    // differ in chroma format or depth, and the record is the first one's:
    // a range re-encoded inside a 4:2:0 second part of a 4:4:4 first was
    // handed to an encoder opened for 4:4:4, and the cut stopped at "Generic
    // error in an external library". The first picture decoded says what
    // the segment's are; where that is not what the encoder was opened for,
    // it is opened again for it, before anything has gone in. Everywhere
    // else the encoder is the one opened above.
    let mut reshaped = false;
    // The MPEG-2 sequence the pictures read last were coded in, interlaced
    // or not; and the shape the encoder was opened again for, where the
    // pictures are not the record's size (see `reshaped`).
    let mut sequence_read: Option<bool> = None;
    let mut resized: Option<crate::VideoInfo> = None;
    // As the encoder was opened just above, and not merely where a field
    // repeats: with the sequence type unread the encoder is interlaced, and
    // its pictures have to be told so.
    let as_frames =
        (repeats && interlaced_sequence.is_some() && rows_fit) || !src.video.interlaced();
    // A progressive sequence only where a frame repeats: without one there
    // is nothing libavcodec wrote wrong, and the seam stays as it was.
    let mut shown = match interlaced_sequence {
        // Not over frames whose rows an interlaced sequence counts otherwise
        // (see `rows_fit`): left progressive, as libavcodec wrote them.
        Some(true) if as_frames && rows_fit => Some(true),
        Some(false) if as_frames && repeats => Some(false),
        _ => None,
    }
    .filter(|_| src.video.codec == "mpeg2video")
    .map(|interlaced_sequence| Mpeg2Display {
        interlaced_sequence,
        top_first: Default::default(),
    });

    let (floor, wall) = stretch_bytes(src, seg, tol);
    let mut read_at: Option<u64> = None;
    seek_into(&mut ictx, src, seg.seek_from, floor)?;
    // After the seek, for the reason [`crate::input::keep_only`] gives.
    let keep = segment_streams(&ictx, ctx, ist_index);
    crate::input::keep_only(&mut ictx, &keep);

    let mut frame = ff::frame::Video::empty();
    let mut audio_done = vec![false; ctx.audio.len()];
    // See [`SoundRead`].
    let mut heard = SoundRead::new(ctx.audio.len());
    let mut caption_done = vec![false; ctx.captions.len()];
    let mut graphics_done = graphics_read(ctx);
    // A recording with no subtitles of this kind is done with them before it
    // begins, which is what keeps the read from waiting on packets that are
    // never coming.
    // Per stream: see [`SubsOwed`].
    let mut subs_owed = SubsOwed::new(ctx.subpictures, src, writer);
    let mut sub_done = subs_owed.done();
    let mut anchor: Option<f64> = None;
    let mut span = Span::default();
    // The encoder hands packets back in decode order, labelled only with the
    // PTS they went in with; this remembers how long each of those pictures
    // is meant to be shown.
    let mut placed: std::collections::HashMap<i64, (i64, i64)> = Default::default();
    let mut fed = 0i64;
    let mut past_end = false;
    // The first picture shown at or past the segment's end: where the
    // picture on screen at its start stops, for a window with none of its
    // own (see the end of this function).
    let mut next_shown: Option<f64> = None;
    // Whether the decoder has handed back any picture at all, the run-up's
    // included. See [`NOTHING_SHOWN`].
    let mut shown_any = false;
    // Packets libavcodec would not take. See where they are counted.
    let mut damaged = 0usize;
    // Whether the decoder has taken a key picture of this read yet.
    let mut keyed = false;
    // Whether the decoder reads H.264 in start codes, whose key pictures
    // may lean on parameter sets stated before them. See below, where the
    // first one is fed.
    let opens_by_record = src.video.codec == "h264" && src.video.framing == NalFraming::AnnexB;
    // Where a picture whose packet carries no time is shown, as the copy
    // reads it, knowing the record's sets and the rate as the copy does: see
    // where a packet's time is read in [`copy_segment`]. Knowing none, every
    // picture with no time decoded in a re-encoded stretch of an H.264 `.mpg`
    // that states its sets at its head alone was dropped (17 of 20 kept).
    let mut order = opens_by_record.then(|| {
        poc_seam::Order::knowing(&record_sets_of(&params)).paced(src.video.frame_duration() / in_tb)
    });
    let mut run_up = RunUp::new(seg.seek_from);
    // The MPEG-4 Part 2 record, until the decoder's first key picture has
    // said which VOL is in force. See below, where that one is fed.
    let vol_record = (src.video.codec == "mpeg4").then(|| mpeg4_config(&params)).flatten();
    // From then on, where the pictures fed state a VOL: from when, and the
    // headers where they are not the record's. The encoder is opened for the
    // one in force at the first picture it is given; see `place!`.
    let mut vol_fed: Vec<(f64, Option<Vec<u8>>)> = Vec::new();
    let mut vol_placed = false;
    // The record with that VOL in place of its own, where the encoder was
    // opened for one: what a later reopen for the decoded layout starts from.
    let mut vol_params: Option<ff::codec::Parameters> = None;
    // **The decoder is shown one stretch of a joined clip and no more.**
    //
    // A seam is where the recorder stopped and started again, and the
    // pictures on either side of one were made minutes apart. Handed both,
    // libavcodec throws the first lot away: the stretch after a seam opens on
    // an IDR that says the pictures still waiting to be reordered are not to
    // be shown, and the last second of the stretch before it -- pictures that
    // are complete and only waiting their turn -- goes unshown with them.
    // That second is exactly what a range ending at a seam asks to be
    // re-encoded, so a cut of a recorder's clip lost it quietly, and where
    // nothing else fell in the window it stopped with nothing decoded.
    //
    // So the far side is never fed: reaching it drains the decoder instead,
    // which is what hands back the pictures it was holding. See
    // [`stretch_bytes`] for why this is asked of the position rather than the
    // time, and [`crate::plan::plan_on`], which cuts at seams for the same
    // reason this stops at them.
    let mut drained = false;

    // **What is on screen when a range opens need not have arrived in it.**
    //
    // A picture stays up until the next one replaces it. Where pictures come
    // at a constant rate the next one is always a frame away, so a range
    // begins within a frame of a picture of its own and the one before it is
    // of no interest. A variable-rate recording holds a picture for as long
    // as nothing changed -- seconds, on a screen capture -- and a range
    // opening inside such a hold has no picture of its own at all: measured
    // on a WebM whose pictures sit up to 2.4 s apart, a range inside one of
    // the holds stopped the whole run with `no pictures decoded`, and a
    // range that merely began inside one opened on whatever came next.
    //
    // So the last picture before the range is kept, and put in at the
    // range's own start where nothing arrives within a frame of it. That
    // test is what keeps this from touching constant-rate material, where
    // the gap to the previous picture is a frame by construction and the
    // range is answered by the picture it already had.
    let mut still_on_screen: Option<ff::frame::Video> = None;
    let least = src.video.least_gap();
    let stills = comes_as_stills(&src.video);
    // Where the last picture placed begins, in fields from the segment's
    // start: see the end of this function.
    let mut last_begins: i64 = 0;

    macro_rules! place {
        ($f:expr, $t:expr) => {{
            let t = $t;
            let a = *anchor.get_or_insert(t);
            // Held to [`FAR`], as the copy's are: a range asked for to the
            // end of a file whose container claims years ends where the
            // pictures do, and a picture stamped out there came to a
            // position no tick count holds.
            let display = display_base + ((t - a).min(FAR) / field).round() as i64;
            // In fields, and then in the timeline's units, which are finer
            // than a field on a variable-rate recording: see [`Grid`]. The
            // copy counts its pictures the same way.
            let shown_for = 2 + unsafe { (*$f.as_ptr()).repeat_pict.max(0) as i64 };
            let fields = ctx.grid.fields(shown_for);
            placed.insert(fed, (display, fields));
            if let Some(m) = shown.as_mut() {
                // Before `mark_interlacing`, which states the stream's order
                // over the picture's own -- and under pulldown the two
                // alternate.
                let flags = if m.interlaced_sequence {
                    let tff = unsafe {
                        (*$f.as_ptr()).flags & ff::ffi::AV_FRAME_FLAG_TOP_FIELD_FIRST != 0
                    };
                    (tff, shown_for == 3)
                } else {
                    // Shown for two frames or three, which libavcodec reads
                    // back as four fields or six.
                    (shown_for >= 6, shown_for >= 4)
                };
                m.top_first.insert(fed, flags);
            }
            span.fields = span.fields.max(display - display_base + fields);
            span.pictures += 1;
            last_begins = last_begins.max(display - display_base);
            $f.set_pts(Some(fed));
            fed += 1;
            $f.set_kind(ff::picture::Type::None);
            if !as_frames {
                mark_interlacing(&mut $f, resized.as_ref().unwrap_or(&src.video));
            }
            // The VOL in force where the first picture given to the encoder
            // is, where it is not the record's (see [`mpeg4_vol_in_force`]):
            // the encoder is opened again for it, before anything has gone in.
            if !std::mem::replace(&mut vol_placed, true) {
                let config = vol_fed.iter().rev().find(|(at, _)| *at <= t + tol).and_then(|(_, c)| c.as_ref());
                if let Some(config) = config {
                    let own = with_mpeg4_config(&params, config);
                    encoder = open_pictures(&own, &src.video, signalling)?;
                    vol_params = Some(own);
                }
            }
            if !std::mem::replace(&mut reshaped, true) {
                let decoded = unsafe { (*$f.as_ptr()).format };
                let new_format = decoded >= 0 && decoded != unsafe { (*params.as_ptr()).format };
                // **And their own size.** A broadcast whose main service
                // goes from 1440x1080 to 720x480 at a multi-channel switch,
                // or two recordings of different sizes joined end to end,
                // has the first part's size in its record: a range ending in
                // the other part was written at that size -- an MPEG-2 SD
                // picture's top-left corner of an HD one, an HD encoder fed
                // SD pictures (read past their planes), x264 stopping at
                // "Generic error in an external library". Opened again at the
                // pictures' size and aspect, before anything has gone in.
                let (w, h) = ($f.width(), $f.height());
                let new_size = w > 0 && h > 0 && (w, h) != (src.video.width, src.video.height);
                // **And, on MPEG-2, their own display shape.** An SD
                // broadcast or a DVD whose programme goes from 4:3 to 16:9,
                // or a 4:3 recording and a 16:9 one joined end to end, is the
                // same size throughout and has the first part's aspect in its
                // record: the seams of a range in the other part said 4:3
                // over 16:9 pictures, and as an aspect is part of the
                // sequence libavcodec starts again at, the copy's first
                // header after each seam dropped the picture it was holding
                // (310 of 312 written, every picture of the head and tail
                // squeezed). The picture's own aspect, where it names
                // another of MPEG-2's shapes than the record's, and so is
                // what the copy around it says; not where the copy's
                // pictures are rewritten to one aspect for the whole output
                // (see [`restated_sar`], asked as `copy_segment` asks it),
                // and every recording of one shape throughout is opened as it
                // always was.
                //
                // **On H.264 and HEVC too**, where the seam's own sequence
                // parameter set states the aspect: no picture is lost there
                // (the seam's set has its own id), but a range in the 16:9
                // part of a `cat` of a 4:3 and a 16:9 anamorphic recording
                // came out of a `.ts` with its first 24 and last 18
                // pictures stated 8:9 between copied ones stated 32:27 --
                // shown squeezed at each seam. Compared as [`restated_sar`]
                // compares them: more than a pixel of width apart.
                let own_sar = unsafe { (*$f.as_ptr()).sample_aspect_ratio };
                let record_sar = unsafe { (*params.as_ptr()).sample_aspect_ratio };
                let new_aspect = !new_size
                    && matches!(src.video.codec.as_str(), "mpeg2video" | "h264" | "hevc")
                    && restated_sar(signalling, &src.video.codec, record_sar, src.video.width, src.video.height)
                        .is_none()
                    && own_sar.num > 0
                    && own_sar.den > 0
                    && {
                        let record = record_sar;
                        let ratio = |r: ff::ffi::AVRational| f64::from(r.num) / f64::from(r.den);
                        record.num > 0
                            && record.den > 0
                            && src.video.width > 0
                            && src.video.height > 0
                            && if src.video.codec == "mpeg2video" {
                                mpeg2_aspect_code(ratio(own_sar), src.video.width, src.video.height)
                                    != mpeg2_aspect_code(ratio(record), src.video.width, src.video.height)
                            } else {
                                (ratio(own_sar) - ratio(record)).abs() * f64::from(src.video.width) > 1.0
                            }
                    };
                if matches!(encoder, Pictures::Libav(_)) && (new_format || new_size || new_aspect) {
                    // From the VOL in force where it was opened for one
                    // just above, which a reopen from the record undid.
                    let mut own = vol_params.clone().unwrap_or_else(|| params.clone());
                    let mut sized = src.video.clone();
                    unsafe {
                        let p = own.as_mut_ptr();
                        if new_format {
                            (*p).format = decoded;
                            // The record's profile names the record's shape
                            // (High 4:4:4 for a 4:4:4 part); the encoder picks
                            // the one these pictures need.
                            (*p).profile = -99; // AV_PROFILE_UNKNOWN
                        }
                        if new_aspect {
                            (*p).sample_aspect_ratio = own_sar;
                        }
                        if new_size {
                            (*p).width = w as i32;
                            (*p).height = h as i32;
                            // As the decoder reads the part these pictures
                            // are in, which is what its sequence headers say:
                            // stated otherwise -- the record's aspect, its
                            // interlacing -- libavcodec starts again at the
                            // copy's first header and drops the picture it
                            // was holding, one at each seam of the range.
                            let d = decoder.as_ptr();
                            let sar = (*d).sample_aspect_ratio;
                            let sar = if sar.num > 0 && sar.den > 0 { sar } else { (*$f.as_ptr()).sample_aspect_ratio };
                            if sar.num > 0 && sar.den > 0 {
                                (*p).sample_aspect_ratio = sar;
                            }
                            if (*d).profile >= 0 && (*d).level >= 0 {
                                (*p).profile = (*d).profile;
                                (*p).level = (*d).level;
                            }
                            sized.width = w;
                            sized.height = h;
                            match sequence_read {
                                Some(false) => sized.field_order = 1, // AV_FIELD_PROGRESSIVE
                                Some(true) if !sized.interlaced() => sized.field_order = 2, // AV_FIELD_TT
                                _ => {}
                            }
                        }
                    }
                    if new_size {
                        if !as_frames && !sized.interlaced() {
                            unsafe { (*$f.as_mut_ptr()).flags &= !ff::ffi::AV_FRAME_FLAG_INTERLACED };
                        }
                        if !as_frames {
                            mark_interlacing(&mut $f, &sized);
                        }
                        resized = Some(sized.clone());
                    }
                    // Nor the record's aspect to restate, nor its MPEG-2 rate
                    // and buffer: those are the other part's.
                    let mut told = signalling.clone();
                    if new_aspect {
                        // The copy keeps its own aspect, and so does this.
                        told.restate_sar = None;
                    }
                    if new_size {
                        told.restate_sar = None;
                        told.mpeg2_rate = None;
                    }
                    encoder = open_pictures(&own, &sized, &told)?;
                }
            }
            match &mut encoder {
                Pictures::Libav(enc) => {
                    enc.send_frame(&$f)?;
                    drain_encoder_shown(enc, reframe, &placed, shown.as_ref(), writer)?;
                }
                // Nothing is held back: a picture that references
                // nothing is finished the moment it is written, so it
                // goes straight out with the timing worked out above.
                Pictures::Vc1(enc) => {
                    let packet = encode_vc1(enc, &$f, shown_for)?;
                    writer.push(SegmentKind::Reencode, Emitted {
                        packet,
                        display,
                        fields,
                    })?;
                }
            }
        }};
    }

    macro_rules! feed {
        () => {
            while decoder.receive_frame(&mut frame).is_ok() {
                shown_any = true;
                let Some(pts) = frame.pts() else { continue };
                let t = pts as f64 * in_tb - src.start_time;
                if t >= seg.end - tol {
                    past_end = true;
                    next_shown = Some(next_shown.map_or(t, |n: f64| n.min(t)));
                    continue;
                }
                if t < seg.start - tol {
                    // Taken rather than cloned: a clone of a frame is a
                    // fresh buffer and a copy of every pixel, and this is
                    // every picture of the run-up to every seam.
                    if anchor.is_none() {
                        still_on_screen =
                            Some(std::mem::replace(&mut frame, ff::frame::Video::empty()));
                    }
                    continue;
                }
                // Nothing arrived within a frame of the range's start, so
                // what belongs there is the picture that was already up --
                // shown from the range's own start rather than from its own,
                // which is before the range.
                //
                // Only a picture held past its own coded length, though. One
                // that repeats a field -- film at 29.97 -- or a frame -- film
                // in a 59.94p sequence -- is up until the next by its own
                // coding, and the next can arrive more than a frame after a
                // range opening inside it. Placed at the range's start, it
                // kept the repeat it no longer had room for: three fields
                // written where two fit, and a stream that counts one field
                // more than its timestamps. There the range opens on the
                // next picture, as it did before holds were kept.
                //
                // A frame of the rate the pictures come at, which on a
                // recording whose average is no such rate is not the
                // average's: a 2:3 pulldown MP4 averaging 23 a second opened
                // a range 12 ms into a picture on the next one, 38 ms on, and
                // every picture of the range sat 38 ms ahead of its sound.
                // See [`crate::VideoInfo::least_gap`].
                //
                // **On a recording of stills, any picture still up**, however
                // long it was coded for: there a frame is seconds, and the
                // range opening inside one is what was asked for. See
                // [`comes_as_stills`].
                // See [`still_up_from`].
                let stills_anchor = still_up_from(src, seg.start, t);
                if anchor.is_none() && (t - seg.start >= least || stills_anchor.is_some()) {
                    if let Some(mut held) = still_on_screen.take() {
                        let own_end = held.pts().map(|p| {
                            let shown_for = 2 + unsafe { (*held.as_ptr()).repeat_pict.max(0) };
                            p as f64 * in_tb - src.start_time + f64::from(shown_for) * least / 2.0
                        });
                        if stills || own_end.is_none_or(|end| end < t - least / 4.0) {
                            // Up from the range's start until `t`, which is
                            // at least a frame on: a frame is what it is
                            // written as. A repeat it was coded with ran out
                            // before the range opened, and kept, it could
                            // reach past `t` by a field -- a picture of
                            // film followed by a gap in a damaged stretch.
                            unsafe { (*held.as_mut_ptr()).repeat_pict = 0 };
                            place!(held, stills_anchor.unwrap_or(seg.start));
                        }
                    }
                }
                still_on_screen = None;
                place!(frame, t);
            }
        };
    }

    // See [`crate::input::LateFrames`].
    let mut late = crate::input::LateFrames::new(&ictx, ctx.audio.len());
    // One picture behind the read: see [`poc_seam::Pairs`].
    let mut packets = poc_seam::Paired::new(ictx.read_packets(), ist_index, order.is_some());
    // See [`stray_place`], and where the copy asks it.
    let mut ahead = std::collections::VecDeque::new();
    let mut recent: std::collections::VecDeque<f64> = std::collections::VecDeque::new();
    let mut last_dts: Option<f64> = None;
    while let Some((stream, packet, doubted)) = ahead.pop_front().or_else(|| packets.read()) {
        let index = stream.index();
        // Where the pictures have got to, in bytes into the clip. Not every
        // packet says -- the second field of a pair does not -- so the last
        // one that did stands in for those that do not.
        //
        // The pictures' own, as in [`copy_segment`]: the sound read between
        // a picture's two fields is already the next stretch's at a seam,
        // and placed by it, the second field of the last picture before the
        // seam met the wall. The decoder was drained without it and the
        // picture never came out -- a recorder BD-RE PAFF title re-encoded
        // up to a seam was a picture short (191 of 193).
        // And how far, in their decode time; see [`SoundRead`].
        if index == ist_index {
            if let Some(p) = packet.dts().or(packet.pts()) {
                heard.seen(p as f64 * in_tb - src.start_time);
            }
        }
        if index == ist_index && packet.position() >= 0 {
            read_at = Some(packet.position() as u64);
        }
        // The MPEG-2 sequence in force, for pictures of another size than
        // the record's: see `reshaped`.
        if index == ist_index && src.video.codec == "mpeg2video" {
            if let Some(interlaced) = packet.data().and_then(crate::bitstream::mpeg2_interlaced_sequence) {
                sequence_read = Some(interlaced);
            }
        }
        if index != ist_index {
            if let Some(k) = ctx.audio.iter().position(|a| a.in_index == index) {
                if let Some(p) = packet.pts().or(packet.dts()) {
                    heard.heard(k, p as f64 * ctx.audio[k].in_tb - src.start_time);
                }
                if !audio_done[k] {
                    let mut done = false;
                    take_sound(
                        &ctx.audio[k],
                        src,
                        seg,
                        first_segment,
                        k,
                        packet,
                        &mut late,
                        &mut ahead,
                        &mut packets,
                        writer,
                        &mut done,
                    )?;
                    audio_done[k] = done;
                }
            } else if let Some(k) = ctx.captions.iter().position(|c| c.in_index == index) {
                if !caption_done[k] {
                    caption_done[k] =
                        take_caption(&ctx.captions[k], src, seg, first_segment, packet, writer)?;
                }
            } else if let Some(k) = ctx.graphics.iter().position(|g| g.in_index == index) {
                if !graphics_done[k] {
                    graphics_done[k] = take_graphics(&ctx.graphics[k], src, seg, packet, writer)?;
                }
            } else if !sub_done && stream.parameters().id() == ff::codec::Id::DVD_SUBTITLE {
                // Matched on what the stream *is* rather than on an index
                // settled in advance: a DVD's subtitles may not exist as
                // streams until the demuxer has read a long way into the
                // recording. See [`crate::SubpictureInfo`].
                let id = stream.id();
                let tb = f64::from(stream.time_base());
                sub_done = subs_owed
                    .take(id, || take_subpicture(seg, ctx.offset, id, tb, src, &packet, writer));
            }
            continue;
        }
        // See [`TRAIL`]: past the end and still decoding only to wait for a
        // stream that is not coming.
        if past_end {
            if audio_done.iter().all(|&d| d)
                && caption_done.iter().all(|&d| d)
                && graphics_done.iter().all(|&d| d)
                && sub_done
            {
                break;
            }
            // By decode time first, as the copy's; see [`copy_segment`].
            if packet
                .dts()
                .or(packet.pts())
                .map(|p| p as f64 * in_tb - src.start_time)
                .is_some_and(|at| at > seg.end + TRAIL && !heard.lags(&audio_done, at, seg.end))
            {
                break;
            }
        }
        // The stretch this segment belongs to, and nothing either side of it.
        // See `stretch_bytes`.
        if read_at.zip(floor).is_some_and(|(at, f)| at < f.at) {
            continue;
        }
        if drained || read_at.zip(wall).is_some_and(|(at, w)| at >= w) {
            if !drained {
                drained = true;
                // Past the end in the only sense that matters here: there are
                // no more pictures this segment can be given.
                past_end = true;
                decoder.send_eof()?;
                feed!();
            }
            continue;
        }
        // See [`NOTHING_SHOWN`].
        // By decode time only: Matroska gives the first packets after a seek
        // no dts, and the pts of a P shown after a long hold is far past a
        // window whose B pictures are still to come.
        if !shown_any
            && packet
                .dts()
                .is_some_and(|p| p as f64 * in_tb - src.start_time > seg.end + NOTHING_SHOWN)
        {
            // There are pictures past the end -- this packet is one -- even
            // though none was decoded: the window is not past the last
            // picture, and what is held over it stays (see
            // `past_the_pictures` below).
            past_end = true;
            break;
        }
        // A packet the decoder will not take is not a reason to stop.
        //
        // A recording of a broadcast has holes in it -- a burst of noise, a
        // dish that lost the satellite for a moment -- and libavcodec refuses
        // the packets those fall inside. Refusing the cut with them meant a
        // fault a few frames wide made a whole recording uncuttable, while
        // ffmpeg reading the same file drops the packet and carries on
        // decoding from the next one. So does this: what is lost is the
        // pictures inside the damage, which were never going to decode, and
        // how many were lost is said at the end.
        //
        // Counted only where it costs this segment a picture: once the
        // decoder has taken a key picture, or for a packet of the segment's
        // own. Before either, the read is in the run-up the seek lands in,
        // whose packets can name parameter sets that only arrive with the
        // key picture after them -- a recorder's own, in a cut whose head
        // SmartCut re-encoded -- and are refused for that alone. Counted,
        // a correct re-cut of such a cut said two dozen packets in each
        // re-encoded stretch were damaged and their pictures missing.
        // As in [`copy_segment`]: a converted subtitle's stop is written as
        // the pictures pass it. See [`Writer::converted_due`].
        if !writer.converted.is_empty() {
            if let Some(t) = packet.pts().map(|p| p as f64 * in_tb - src.start_time) {
                if t >= seg.start && t < seg.end {
                    writer.converted_due(t + ctx.offset)?;
                }
            }
        }
        // **A picture whose packet carries no time is given the one its
        // order says**, as the copy places it ([`copy_segment`]). An H.264
        // `.mpg` puts a time on a PES, not on each picture in it, and the
        // decoder hands such a picture back with none: it was passed over
        // in `feed!` -- a range re-encoded across one wrote 16 of its 17
        // head pictures. Every packet with a time goes in as it was.
        let mut packet = packet;
        // The time the packet came with, before its order placed one: see
        // where its decode time is read below.
        let own_pts = packet.pts();
        if let Some(order) = order.as_mut() {
            match packet.pts() {
                // One whose time is the next picture's: see [`poc_seam::Pairs`].
                Some(pts) if doubted => {
                    let placed = order.doubted(packet.data().unwrap_or(&[]), pts);
                    if placed != pts {
                        packet.set_pts(Some(placed));
                    }
                }
                Some(pts) => order.timed(packet.data().unwrap_or(&[]), pts),
                None => {
                    if let Some(pts) = order.untimed(packet.data().unwrap_or(&[])) {
                        packet.set_pts(Some(pts));
                    }
                }
            }
        }
        // A picture whose time alone is damaged goes in at its place among
        // the pictures around it, as the copy places it: decoded with the
        // damaged time, it came out past the segment's end and was left out.
        if let Some(pts) = packet.pts() {
            let mut t = pts as f64 * in_tb - src.start_time;
            // Only a decode time the demuxer stated, and only for a picture
            // whose shown time is its own, as the copy and the walk take it
            // ([`copy_segment`]): a Matroska states none on its first
            // pictures and after a seek, and a shown time put in for one made
            // a slide show's P picture (70 s holds, B pictures) read as
            // damage and moved 12 s early.
            let dts = packet
                .dts()
                .filter(|_| own_pts == Some(pts))
                .map(|d| d as f64 * in_tb - src.start_time);
            // The first read too, which only the index can answer for: a
            // range opening on such a key picture lost it.
            if recent.front().is_none_or(|&before| crate::index::far_from(t, before)) {
                let walked = walked_place(src, &packet, t);
                if let Some(at) = stray_place(t, dts, last_dts, walked, fd, &recent, &mut ahead, &mut packets, |p| {
                    (p.0.index() == ist_index)
                        .then(|| p.1.pts().map(|q| q as f64 * in_tb - src.start_time))
                        .flatten()
                        .map(|q| (q, p.1.dts().map_or(q, |d| d as f64 * in_tb - src.start_time)))
                }) {
                    packet.set_pts(Some(((at + src.start_time) / in_tb).round() as i64));
                    t = at;
                }
            }
            recent.push_front(t);
            recent.truncate(crate::index::REORDERED);
            last_dts = dts;
        }
        if !run_up.passes(&packet, in_tb, src.start_time) {
            continue;
        }
        // The decoder's first MPEG-4 Part 2 key picture, where it states no
        // VOL, gets the one in force there -- or a head re-encoded inside the
        // second of two encodes joined was decoded by the first one's VOL,
        // the record. Every key picture's VOL is noted for the encoder (see
        // `vol_fed`). See [`mpeg4_vol_in_force`].
        let key_at = packet.pts().or(packet.dts()).map(|p| p as f64 * in_tb - src.start_time);
        let first_key = !keyed && packet.is_key();
        let packet = match vol_record.as_deref() {
            Some(record) if packet.is_key() && (first_key || !vol_fed.is_empty()) => {
                let data = packet.data().unwrap_or(&[]);
                let stated = mpeg4_header_of(data);
                let in_force = match stated {
                    Some(stated) => Some(
                        (mpeg4_vol_unit(stated) != mpeg4_vol_unit(record)).then(|| stated.to_vec()),
                    ),
                    None if first_key => Some(key_at.and_then(|t| mpeg4_vol_in_force(src, t, record))),
                    None => None,
                };
                match (in_force, key_at) {
                    (Some(config), Some(t)) => {
                        vol_fed.push((t, config.clone()));
                        match config.filter(|_| stated.is_none()) {
                            Some(mut data) => {
                                data.extend_from_slice(packet.data().unwrap_or(&[]));
                                let mut out = ff::Packet::copy(&data);
                                unsafe {
                                    use ff::codec::packet::{Mut, Ref};
                                    ff::ffi::av_packet_copy_props(out.as_mut_ptr(), packet.as_ptr());
                                }
                                out
                            }
                            None => packet,
                        }
                    }
                    _ => packet,
                }
            }
            _ => packet,
        };
        // The decoder's first key picture, where it carries no parameter
        // sets, gets the ones in force there, as a copy's does: see
        // [`sets_in_force`]. Read by the record's alone, the head of a range
        // in the second of two encodes spliced together was decoded by the
        // first one's sets and written so.
        let restated = if !keyed && packet.is_key() && opens_by_record {
            // A key picture that does not begin its PES has no byte of its
            // own (an H.264 `.mpg` packs small pictures several to a PES);
            // the last picture's that did stands in for it, as `read_at`
            // does for the stretch. Taken for none, the head of a range in
            // the second of two spliced encodes was decoded by the first
            // one's sets: 149 packets refused, 2 of 10 pictures written.
            u64::try_from(packet.position()).ok().or(read_at).and_then(|at| {
                let data = packet.data().unwrap_or(&[]);
                if crate::bitstream::nal_payloads(data, NalFraming::AnnexB)
                    .iter()
                    .any(|n| n.first().is_some_and(|b| matches!(b & 0x1F, 7 | 8)))
                {
                    return None;
                }
                let sets = sets_at_key(src, writer, at, &record_sets_of(&params));
                // And the pictures after it are placed by them, as the copy's
                // are: known by the record's alone, the pictures with no time
                // after a key in the second of two encodes spliced into one
                // `.mpg`, each stating its sets at its head only, were read
                // by the first one's.
                if let Some(order) = order.as_mut() {
                    order.learn(&sets);
                }
                let data = with_record_sets(data, &sets)?;
                let mut out = ff::Packet::copy(&data);
                unsafe {
                    use ff::codec::packet::{Mut, Ref};
                    ff::ffi::av_packet_copy_props(out.as_mut_ptr(), packet.as_ptr());
                }
                Some(out)
            })
        } else if !keyed && packet.is_key() && src.video.codec == "h264" {
            // In lengths, the same: the decoder is opened by the `avcC`, and
            // the head of a range in a splice remuxed into `.mp4`/`.mkv` was
            // decoded by the first encode's sets. See [`length_sets_at`].
            match src.video.framing {
                NalFraming::Length(n) => packet.pts().and_then(|pts| {
                    let data = packet.data().unwrap_or(&[]);
                    if crate::bitstream::nal_payloads(data, NalFraming::Length(n))
                        .iter()
                        .any(|nal| nal.first().is_some_and(|b| matches!(b & 0x1F, 7 | 8)))
                    {
                        return None;
                    }
                    let extradata = unsafe {
                        let p = params.as_ptr();
                        if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
                            &[][..]
                        } else {
                            std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize)
                        }
                    };
                    let record = parameter_sets("h264", extradata);
                    let t = pts as f64 * in_tb - src.start_time;
                    let (sets, _) = length_sets_known(src, t, Some(&record))?;
                    let data = prepend_parameter_sets(data, &sets, n).ok()?;
                    let mut out = ff::Packet::copy(&data);
                    unsafe {
                        use ff::codec::packet::{Mut, Ref};
                        ff::ffi::av_packet_copy_props(out.as_mut_ptr(), packet.as_ptr());
                    }
                    Some(out)
                }),
                NalFraming::AnnexB => None,
            }
        } else {
            None
        };
        let packet = restated.unwrap_or(packet);
        // **An AVCHD disc's map enters on I pictures that are not IDR and
        // carry no recovery point**, which libavformat does not flag as key
        // and libavcodec's H.264 decoder never starts showing from: every
        // segment there ended "no pictures decoded" (see [`NOTHING_SHOWN`]),
        // and such a disc could not be cut at all. The map's entries are
        // places to start from by the format's own rule, so where the
        // decoder is given one before any key picture and before it has
        // shown anything, it is told to show what it decodes. Pictures shown
        // before that I picture -- leading ones that lean on the GOP before
        // -- are before the entry and so before the segment, and are left
        // out by the window as any picture there is. Nothing else is told:
        // a key picture, an IDR, one with a recovery point, or a read that
        // has shown a picture already.
        if !keyed
            && !shown_any
            && !packet.is_key()
            && src.video.codec == "h264"
            && crate::bitstream::h264_unmarked_intra(packet.data().unwrap_or(&[]), src.video.framing)
        {
            unsafe {
                (*decoder.as_mut_ptr()).flags2 |= ff::ffi::AV_CODEC_FLAG2_SHOW_ALL;
            }
        }
        if leading_b.skip(&packet) {
            continue;
        }
        if decoder.send_packet(&packet).is_err() {
            let at = packet.pts().or(packet.dts()).map(|p| p as f64 * in_tb - src.start_time);
            if keyed || at.is_none_or(|t| t >= seg.start - tol) {
                damaged += 1;
            }
            continue;
        }
        keyed |= packet.is_key();
        // Decoded frames arrive in display order, so a simple window test
        // picks out exactly the pictures this segment owns.
        feed!();
    }
    for (k, packet) in late.rest() {
        if !audio_done[k] {
            audio_done[k] = take_audio(&ctx.audio[k], src, seg, first_segment, packet, None, writer)?;
        }
    }
    packets.inner().finished()?;
    if !drained {
        decoder.send_eof()?;
        feed!();
    }
    // Nothing arrived in the window at all: the whole of it lies inside one
    // picture's hold, and that picture is the whole of what it has to show.
    //
    // **Unless that picture had gone before the window opened and nothing
    // came after it.** Then the window lies past the recording's last
    // picture, where only its sound runs on: a recording whose sound is a
    // frame longer than its pictures, cut from inside to that frame, ended
    // on a picture of the removed stretch written over the sound's last
    // 40 ms. How long the picture was up is what it says itself (an MP4's
    // sample duration), or on a recording that comes at a rate its coded
    // length; a variable one that says nothing keeps its hold. Such a
    // window writes no picture, and its sound is what the range keeps.
    let mut past_the_pictures = false;
    if anchor.is_none() {
        if let Some(mut held) = still_on_screen.take() {
            let until = held.pts().and_then(|pts| {
                let stated = unsafe { (*held.as_ptr()).duration };
                if stated > 0 {
                    Some(pts.saturating_add(stated) as f64 * in_tb - src.start_time)
                } else if !src.video.variable_rate {
                    let shown_for = 2 + unsafe { (*held.as_ptr()).repeat_pict.max(0) };
                    Some(pts as f64 * in_tb - src.start_time + f64::from(shown_for) * fd / 2.0)
                } else {
                    None
                }
            });
            // Not where packets of the window were refused: pictures were
            // there, and the hold stands for them as it always did.
            //
            // **And only over the sound's last frame or so.** Sound that
            // outlasts the pictures by less than a picture is the muxer's
            // rounding, and what is held there belongs to the removed
            // stretch. Sound that runs on for longer is a recording whose
            // pictures stopped -- a screen capture whose screen stood still
            // to the end, its last sample a frame long -- where every player
            // holds the last picture over the rest: a range kept in that
            // tail kept it as well (a picture held over 46-47 s of one whose
            // pictures end at 45.5 s), and written with none, its output
            // had no picture at all. See `pictures_in` in [`crate::preview`],
            // which counts as this does.
            //
            // **Nor, on a constant-rate recording of stills, where the window
            // is the head of a range before its entry point and under half a
            // field long** ([`still_up_from`] has no place for the picture
            // there): the range's sound opens on the entry point
            // ([`sound_span`]), and the picture written for the one field a
            // picture is at the least put every picture after it that much
            // behind its sound -- a 1 fps `.mkv` keyed every 5 s cut
            // `--keep 10-30`, its pictures 21 ms after each second, opened on
            // the picture before for half a second and ran half a second
            // late to the end.
            let unplaced = stills
                && !src.video.variable_rate
                && damaged == 0
                && next_shown.is_some_and(|n| n <= seg.end + tol && still_up_from(src, seg.start, n).is_none());
            if unplaced
                || (!past_end
                    && damaged == 0
                    && until.is_some_and(|end| end <= seg.start + tol && seg.end <= end + fd + tol))
            {
                past_the_pictures = true;
            } else {
                place!(held, seg.start);
            }
        }
    }
    let _ = (past_end, shown_any, &resized); // only the loops above act on them
    let _ = fed; // the count only matters while pictures are still going in
    if let Pictures::Libav(enc) = &mut encoder {
        enc.send_eof()?;
        drain_encoder_shown(enc, reframe, &placed, shown.as_ref(), writer)?;
    }

    if span.pictures == 0 && past_the_pictures {
        return Ok(span);
    }
    if span.pictures == 0 {
        if damaged > 0 {
            bail!(
                "segment {:.3}-{:.3}: no pictures decoded -- {damaged} packet(s) here are \
                 damaged and none of what is left is a picture this can re-encode",
                seg.start,
                seg.end
            );
        }
        bail!(
            "segment {:.3}-{:.3}: no pictures decoded",
            seg.start,
            seg.end
        );
    }
    if damaged > 0 {
        crate::say!(
            "note: {damaged} packet(s) between {:.3}s and {:.3}s are damaged and could not be \
             decoded, so the pictures they carried are missing from the {} written there. \
             What the cut copies is untouched by this.",
            seg.start, seg.end, span.pictures,
        );
    }
    let span = held_to_the_end(span, anchor, seg, src, ctx);
    // **And on a recording of stills the last picture stops where the
    // segment does**, not a coded frame of seconds later: the range's sound
    // stops there ([`sound_span`]), and the range after it began that much
    // late -- 5 s behind its sound on a slide show changing every 10 s. Never
    // before the last picture's own first unit. See [`comes_as_stills`].
    if let Some(a) = anchor.filter(|_| stills) {
        let until = if src.duration > 0.0 { seg.end.min(src.duration) } else { seg.end };
        let held = ((until - a).min(FAR) / field).round() as i64;
        return Ok(Span {
            fields: span.fields.min(held.max(last_begins + 1)),
            ..span
        });
    }
    Ok(span)
}

/// Where the streams go on the way out.
///
/// A cut of a broadcast puts every stream back on the PID it arrived on. The
/// tools downstream of a recording look for the sound and the captions where
/// the broadcast put them, and a fresh numbering makes the output look like
/// something else entirely.
///
/// A cut written in Blu-ray's own framing cannot do that. The map of a
/// `.m2ts` is on PID 0x0100 whatever else is on it, and a Japanese broadcast
/// puts its pictures there often enough for the two to meet -- at which
/// point the muxer stops the cut outright:
///
/// ```text
/// [mpegts] PID 256 cannot be both elementary and PMT PID
/// ```
///
/// So a `.m2ts` is numbered the way a Blu-ray is numbered: the clock on
/// 0x1001, the pictures on 0x1011, the sound from 0x1100, a broadcast's own
/// captions from 0x1110, and the subtitles a disc draws from 0x1200. That is
/// where a disc player looks, it is what the disc's index will say the clip
/// carries ([`crate::bdav`]), and the recording's own tables still describe
/// each stream -- they are written over the muxer's with the streams named
/// by where they went rather than where they came from. The clock is the one
/// of those the muxer will not do; see [`crate::si::graft`].
///
/// **The two kinds of subtitle do not share a run.** 0x1200 upwards is the
/// range Blu-ray keeps for the graphics it draws itself, and that is what
/// goes there: a presentation graphics stream, declared as one. A
/// broadcast's own captions are not that -- they are a data stream in a
/// private format, and numbering them into the graphics range had them
/// announced as something nothing can read them as. A recorder's own disc
/// puts its captions at 0x1110, inside the range the sound is numbered from,
/// and this does the same. Written into one run, as this did before, a
/// recording carrying both had the second kind numbered after the first.
/// **A stream is asked about by what it is and which one it is, not by the
/// number it arrived on.** This was a map from the recording's own PID to
/// the one it was written on, which is exactly right for a recording that
/// has PIDs and answers nothing for one that has not. A Matroska file has
/// none -- libavformat leaves every stream's id at nought -- so the
/// pictures and the sound both asked the map about stream 0, both were
/// given 0x1011, and the muxer refused two streams on one PID with
/// `Invalid argument` and nothing else. Every `.m2ts` and every disc
/// written out of a `.mkv` failed that way, while a `.ts` out of the same
/// file was fine, because a `.ts` keeps what the recording had and a
/// recording with nothing has nothing to keep.
///
/// **And only a recording with PIDs has any to keep.** An MP4 hands over
/// its track numbers in the same field, and kept as PIDs they met the ones
/// the muxer gives the streams that name none: track 1 numbered 0x100 by
/// the muxer and track 256 kept as 0x100, and the cut stopped with
/// `Invalid argument`. So outside a transport stream and a program stream
/// -- whose ids a DVD's own tools number its streams by -- the muxer
/// numbers everything, in the order it is written.
struct Pids {
    /// Whether the streams are being numbered the way a disc numbers them.
    bluray: bool,
    /// Whether the recording's ids are left aside for the muxer to number
    /// over. See above.
    afresh: bool,
}

impl Pids {
    /// The recording's own numbering, which is what a `.ts` keeps.
    fn kept() -> Pids {
        Pids {
            bluray: false,
            afresh: false,
        }
    }

    /// The muxer's own numbering, for a recording that has no PIDs.
    fn afresh() -> Pids {
        Pids {
            bluray: false,
            afresh: true,
        }
    }

    /// Blu-ray's numbering, by the order the streams are written in.
    fn bluray() -> Pids {
        Pids {
            bluray: true,
            afresh: false,
        }
    }

    /// Where the pictures go. Nought is no opinion: see [`set_pid`].
    fn video(&self, was: i32) -> i32 {
        if self.bluray {
            0x1011
        } else if self.afresh {
            0
        } else {
            was
        }
    }

    /// Where the `nth` sound track goes, counting from nought in the order
    /// the tracks are written.
    fn audio(&self, nth: usize, was: i32) -> i32 {
        self.nth(0x1100, nth, was)
    }

    /// And the `nth` of a broadcast's own captions.
    fn caption(&self, nth: usize, was: i32) -> i32 {
        self.nth(0x1110, nth, was)
    }

    /// And the `nth` stream of subtitles a disc draws, which the converted
    /// ones are numbered on after the carried ones.
    fn graphics(&self, nth: usize, was: i32) -> i32 {
        self.nth(0x1200, nth, was)
    }

    fn nth(&self, first: i32, nth: usize, was: i32) -> i32 {
        if self.bluray {
            first + nth as i32
        } else if self.afresh {
            0
        } else {
            was
        }
    }
}

/// Ask the muxer to put a stream on a particular PID.
///
/// The MPEG-TS muxer reads a stream's id as the PID to write it on, and only
/// numbers from `mpegts_start_pid` the streams that do not name one. Which
/// is what lets a recording come back out on its own PIDs -- the sound where
/// the tools downstream expect sound, the captions where a caption decoder
/// looks -- and what lets a cut written for a disc be numbered the way a
/// disc is numbered instead; see [`Pids`]. Anything below 16 is not a PID a
/// stream can sit on and is how libav says it has no opinion.
///
/// **Nor is anything below 0x20, here.** 0x0010-0x001F are the PIDs the
/// network's own tables go out on, and the muxer writes its service
/// description on 0x11 whatever else is there. No broadcast puts a stream
/// on one; an MP4 whose track is numbered 17 does, since libavformat hands
/// the track's number over in the same field -- and its pictures went out
/// on 0x11 with the muxer's service description sections among them.
/// Numbered by the muxer instead, as a track of 1 is.
unsafe fn set_pid(ost: &mut ff::format::stream::StreamMut, to_ts: bool, pid: i32) {
    if to_ts && STREAM_PIDS.contains(&pid) {
        (*ost.as_mut_ptr()).id = pid;
    }
}

/// The PIDs a stream is put on as it arrived. See [`set_pid`].
const STREAM_PIDS: std::ops::RangeInclusive<i32> = 0x0020..=0x1FFA;

/// What is to become of one sound track, settled before anything is written.
///
/// `pub(crate)` for [`crate::sound`], which writes a cut's sound on its own
/// and has to arrive at the same answers this does. One place decides what a
/// track becomes; the two writers differ in what they do with it.
pub(crate) struct AudioSetup {
    pub(crate) info: crate::AudioInfo,
    /// How the track is produced, which is not always how it was asked for:
    /// a downmix is a whole-track re-encode however it was requested.
    pub(crate) mode: AudioMode,
    /// The codec the track is written as. The recording's own, except where
    /// one was asked for by name or the container has no box for it -- see
    /// [`carriage`].
    pub(crate) target: ff::codec::Id,
    /// Whether that is a different codec from the one that arrived. What
    /// the output says about the track then has to be said afresh: the
    /// recording's own map describes a stream this file does not contain.
    pub(crate) recoded: bool,
    /// What to ask the encoder to take, where the recording's own answer is
    /// not the one meant. `None` follows the recording -- see `like` in
    /// [`crate::audio`].
    pub(crate) like: Option<ff::format::Sample>,
    /// Channels out.
    pub(crate) channels: u16,
    /// The rate out, which is the encoder's last word rather than the
    /// caller's: the stream is declared at it and its packets are timed
    /// against it.
    pub(crate) sample_rate: u32,
    /// The fold, when there is one: what it was, and what it became.
    pub(crate) downmix: Option<(u16, u16)>,
    /// How the frames this cut encodes for the track are framed, where they
    /// are framed at all. Only an answer for AAC -- ADTS from an HD
    /// broadcast, LATM from a 4K one; anything else leaves the frames this
    /// tool encodes unframed, exactly as the packets they sit among are.
    pub(crate) frame_as: Option<crate::aac::Framing>,
    /// How the recording's own frames of this track are framed, which is
    /// what every copied frame of the track has to be. See
    /// [`AudioTrack::adts`].
    pub(crate) source_framing: Option<crate::aac::Framing>,
    pub(crate) bit_rate: usize,
    /// What one of the recording's own frames of this track is worth in
    /// time, where its packets do not carry a duration. See
    /// [`assumed_frame`].
    pub(crate) frame_secs: Option<f64>,
}

/// What a track is written as, given where it is going.
///
/// A cut copies the recording's own frames, so the codec on the way out is
/// the codec on the way in -- with one exception, and it comes off a Blu-ray.
/// **Blu-ray LPCM** (`pcm_bluray`, and DVD's `pcm_dvd` beside it) is carried
/// in a private stream that only a transport stream describes: an MP4 asked
/// to declare one stops the whole cut with *"could not find tag for codec
/// pcm_bluray"*, and an MKV does no better.
///
/// What it holds, though, is plain PCM samples, and every container has a box
/// for those. So the track is written as big-endian PCM -- `ipcm` in an MP4,
/// `twos` or `in24` in a QuickTime file -- at the width the recording's own
/// samples have. Nothing is lost on the way: the samples pass through a
/// 32 bit float, whose 24 bit mantissa holds every value a 24 bit recording
/// can carry, and Blu-ray LPCM goes no deeper than 24.
///
/// A transport stream is the exception only for the Blu-ray kind. DVD LPCM
/// is a different private stream with a different header, and no transport
/// stream declares it: the muxer takes the frames, writes them under the
/// stream type that means "some private data", and a player finds a track it
/// cannot name. A cut of a DVD title written as `.ts` came out with its
/// sound reading as `bin_data` -- carried, declared, and silent -- and onto a
/// BDAV disc the same way. So it becomes Blu-ray LPCM, which is the shape a
/// transport stream has for exactly these samples.
///
/// Everything else a Blu-ray carries goes out as it came in. DTS and TrueHD
/// have boxes of their own in MP4; TrueHD's is one libavformat will write
/// only when asked to write outside the standard, which is done -- and said
/// -- where the muxer is opened.
///
/// A codec asked for by name answers before any of that: it is the whole
/// point of the setting, and the only question left is which box the
/// container has for it. Only LPCM has two -- see [`AudioCodec::Lpcm`].
/// `bits` is how wide the recording's own samples are -- 24 or 16, as
/// [`crate::audio::pcm_bits`] settles it -- which is the width an LPCM track
/// is written at whether the recording's own or a caller's choice put it
/// there.
fn carriage(source: ff::codec::Id, to_ts: bool, bits: u8, want: AudioCodec) -> ff::codec::Id {
    let pcm = || {
        if to_ts {
            // The one shape a transport stream can declare, and the reason
            // the note above exists in the first place.
            ff::codec::Id::PCM_BLURAY
        } else if bits > 16 {
            ff::codec::Id::PCM_S24BE
        } else {
            ff::codec::Id::PCM_S16BE
        }
    };
    match want {
        AudioCodec::Aac => ff::codec::Id::AAC,
        AudioCodec::Ac3 => ff::codec::Id::AC3,
        AudioCodec::Dts => ff::codec::Id::DTS,
        AudioCodec::Lpcm => pcm(),
        // Into a transport stream `pcm()` is Blu-ray LPCM, which is what a
        // Blu-ray track already was and what a DVD's becomes; everywhere
        // else it is the plain big-endian samples.
        AudioCodec::Source => match source {
            ff::codec::Id::PCM_BLURAY | ff::codec::Id::PCM_DVD => pcm(),
            // Plain PCM at the width asked for, in its own byte order: the
            // 16 and 24 bit encoders write only their own width, so a .mkv
            // of 24 bit PCM asked for as 16 was re-encoded, said to be
            // 16 bit, and came out 24 bit again. At the recording's own
            // width -- `pcm_bits` calls 32 bit samples 24 -- this is the
            // codec it came in. Float samples are counted wide by `pcm_bits`
            // too, and the float encoders take nothing but a float: asked
            // for as 16 they were said to be requantised and came out
            // 32 bit float again.
            // Eight bit samples have no byte order, and their encoders take
            // only eight bits: asked for as 24 they came out eight again.
            ff::codec::Id::PCM_S16LE | ff::codec::Id::PCM_U8 | ff::codec::Id::PCM_S8
                if !to_ts && bits > 16 =>
            {
                ff::codec::Id::PCM_S24LE
            }
            ff::codec::Id::PCM_S16BE if !to_ts && bits > 16 => ff::codec::Id::PCM_S24BE,
            ff::codec::Id::PCM_S24LE | ff::codec::Id::PCM_S32LE | ff::codec::Id::PCM_F32LE
                if !to_ts && bits <= 16 =>
            {
                ff::codec::Id::PCM_S16LE
            }
            ff::codec::Id::PCM_S24BE | ff::codec::Id::PCM_S32BE | ff::codec::Id::PCM_F32BE
                if !to_ts && bits <= 16 =>
            {
                ff::codec::Id::PCM_S16BE
            }
            _ => source,
        },
    }
}

/// What a codec is worth at this many channels, in bits per second.
///
/// Only consulted where the recording's own rate says nothing about the
/// track being written -- a 192 kbit/s AAC broadcast asked for as DTS is not
/// a 192 kbit/s DTS track, it is a DTS track that would not decode. Each
/// figure is what the format is ordinarily carried at: AAC as a broadcast
/// sends it, AC-3 as a disc holds it, DTS at its own two rates.
///
/// LPCM has no rate to choose. Its size is the samples' own -- channels
/// times bits times the sample rate -- and the encoder ignores what it is
/// handed, which is why the window greys the control out.
pub(crate) fn derived_bit_rate(target: ff::codec::Id, channels: u16) -> usize {
    use ff::codec::Id::*;
    match target {
        AC3 => match channels {
            0 | 1 => 96_000,
            2 => 192_000,
            _ => 448_000,
        },
        DTS => {
            if channels > 2 {
                1_536_000
            } else {
                768_000
            }
        }
        MP2 | MP3 => match channels {
            0 | 1 => 128_000,
            _ => 256_000,
        },
        _ if crate::audio::uncompressed(target) => 0,
        // AAC and anything else that reaches here.
        _ => match channels {
            0 | 1 => 96_000,
            2 => 192_000,
            n => 64_000 * n as usize,
        },
    }
}

/// One sound track as it stands, for [`writable_sound`].
///
/// What a screen knows about a recording's sound before anything is asked of
/// it, which is everything the answer below turns on.
#[derive(Debug, Clone, Default)]
pub struct SoundAsIs {
    /// The codec the recording carries, by libav's own name for it -- `aac`,
    /// `ac3`, `truehd`. Empty, or a name libav does not know, leaves the
    /// track unjudged: what cannot be named cannot be answered for, and a
    /// silence is a better answer there than a list greyed out on a guess.
    pub codec: String,
    pub channels: u16,
    pub sample_rate: u32,
    /// How wide its samples are once they are written as linear PCM. See
    /// [`crate::audio::pcm_bits`].
    pub bits: u8,
    /// Whether this track's cut is going into a transport stream, which is
    /// the one thing about the container that decides a codec. See
    /// [`carriage`].
    pub to_ts: bool,
}

/// Answers about the sound: the ones a screen offers, and the ones it may.
///
/// A zero stands for the recording's own -- the `入力と同じ` at the top of
/// every one of these lists -- which is [`CutOptions`]'s `None` written as a
/// number, since these are lists rather than single answers.
#[derive(Debug, Clone, Default)]
pub struct SoundChoices {
    pub codecs: Vec<AudioCodec>,
    pub channels: Vec<u16>,
    pub sample_rates: Vec<u32>,
    pub bits: Vec<u8>,
    pub bit_rates: Vec<usize>,
}

/// Whether one set of answers is one every track could be written with.
///
/// The same reasoning [`plan_audio`] runs, with nothing opened and no file
/// read: what codec the track would come out as, at what rate, how many
/// channels, and how much to spend -- and then whether an encoder for that
/// exists and will open. Anything not asked for follows the recording, which
/// is what the cut does.
///
/// A track nobody can name, one whose count or rate the recording never
/// said, and lossless sound that is carried through rather than encoded are
/// all true here: none of them is a question about an encoder.
fn sound_writes(tracks: &[SoundAsIs], opts: &CutOptions) -> bool {
    tracks.iter().all(|t| {
        let Some(source_id) = ff::decoder::find_by_name(&t.codec).map(|c| c.id()) else {
            return true;
        };
        // See `plan_audio`: an encoder is only reached here where the codec
        // was named, because otherwise the recording's own frames go out as
        // they came in.
        if crate::audio::carried_whole(source_id) && opts.audio_codec == AudioCodec::Source {
            return true;
        }
        let bits = opts.audio_bits.unwrap_or(t.bits);
        let target = carriage(source_id, t.to_ts, bits, opts.audio_codec);
        let channels = opts.audio_channels.unwrap_or(t.channels);
        let asked_rate = opts.audio_sample_rate.unwrap_or(t.sample_rate);
        if channels == 0 || asked_rate == 0 {
            return true;
        }
        let rate = crate::audio::writable_rate(target, asked_rate);
        // The one thing here the cut does not refuse: a rate the codec does
        // not speak is written at the nearest it does, with a note. Asked
        // for outright it is still not an answer a screen should offer --
        // 44.1 kHz chosen and 48 written is the screen saying something
        // untrue -- while a recording's own rate that has to be moved is
        // nobody's choice to withdraw.
        if opts.audio_sample_rate.is_some_and(|_| rate != asked_rate) {
            return false;
        }
        let bit_rate = opts
            .audio_bit_rate
            .unwrap_or_else(|| derived_bit_rate(target, channels));
        crate::audio::opens_at(target, rate, channels, bit_rate)
    })
}

/// The answers to judge the lists against.
///
/// Ordinarily the ones being held. Where those cannot be written between
/// them -- a project written before a floor was known of, a recording added
/// to the list that the settings do not suit -- judging every list against
/// them would grey out every list at once and leave nothing to choose. So
/// they are let go of one at a time until what is left can be written, in
/// the order they are worth least: a bitrate before a width, a width before
/// a rate, and the codec last of all, since it is the choice the rest of
/// them hang off.
fn settled(tracks: &[SoundAsIs], opts: &CutOptions) -> CutOptions {
    let mut o = opts.clone();
    for give_up in 0..5 {
        if sound_writes(tracks, &o) {
            break;
        }
        match give_up {
            0 => o.audio_bit_rate = None,
            1 => o.audio_bits = None,
            2 => o.audio_sample_rate = None,
            3 => o.audio_channels = None,
            _ => o.audio_codec = AudioCodec::Source,
        }
    }
    o
}

/// Which of the answers a screen offers a cut could actually be given.
///
/// Some of them it could not. Blu-ray LPCM is written at 48, 96 and 192 kHz
/// and nowhere between, so 44.1 asked of it in a transport stream is a rate
/// that will not be written; DTS is written in five channel arrangements and
/// no others, and has a bitrate floor that moves with the channels and the
/// rate, so 384 kbit/s of 5.1 is a cut that would stop where the encoder is
/// opened. None of that is worth discovering at the end of an export, and
/// none of it is worth a table in the window either -- the answers are the
/// encoders' own, and the encoders are whatever FFmpeg this build was linked
/// against. So the window sends what it offers and is told what of it can be
/// written, one list at a time, each judged with the other answers as they
/// stand.
pub fn writable_sound(
    tracks: &[SoundAsIs],
    opts: &CutOptions,
    offered: &SoundChoices,
) -> SoundChoices {
    let base = settled(tracks, opts);
    let asked = |f: &dyn Fn(&mut CutOptions)| {
        let mut o = base.clone();
        f(&mut o);
        sound_writes(tracks, &o)
    };
    SoundChoices {
        codecs: offered
            .codecs
            .iter()
            .copied()
            .filter(|&c| asked(&|o| o.audio_codec = c))
            .collect(),
        channels: offered
            .channels
            .iter()
            .copied()
            .filter(|&n| asked(&|o| o.audio_channels = (n > 0).then_some(n)))
            .collect(),
        sample_rates: offered
            .sample_rates
            .iter()
            .copied()
            .filter(|&r| asked(&|o| o.audio_sample_rate = (r > 0).then_some(r)))
            .collect(),
        bits: offered
            .bits
            .iter()
            .copied()
            .filter(|&b| asked(&|o| o.audio_bits = (b > 0).then_some(b)))
            .collect(),
        bit_rates: offered
            .bit_rates
            .iter()
            .copied()
            .filter(|&b| asked(&|o| o.audio_bit_rate = (b > 0).then_some(b)))
            .collect(),
    }
}

/// How long one frame of a sound track lasts, where its own packets do not
/// say.
///
/// Most containers write a duration on every audio packet and there is
/// nothing to work out. Matroska does not always: a TrueHD track's access
/// units are 1/1200 of a second each, and it stores them with no length at
/// all, leaving a reader to take that from the spacing of the timestamps.
/// Which is what this does -- and it matters because a frame with no length
/// is a frame the writer has nowhere to put, so a track of them was written
/// as no sound at all while the cut said it was carrying one through byte
/// for byte.
///
/// **Across the whole run rather than gap by gap.** The timestamps are the
/// container's and are kept at the container's resolution: Matroska counts
/// in milliseconds, so the gaps between frames of 1/1200 of a second come
/// out as a ragged mixture of one millisecond and none at all. Every way of
/// picking one gap -- the middle one, the commonest -- answers 1 ms, which
/// is a fifth long. The first timestamp and the last, over the number of
/// frames between them, answer 0.8333 ms, and the longer the run the finer
/// the answer.
///
/// `None` where the packets carry their own durations, which wants nothing
/// assumed, where one arrives without a timestamp, where the run is too
/// short to measure over, and where the timestamps do not climb: a run read
/// across a discontinuity says nothing about the spacing of anything.
///
/// Reading stops at the first packet with a duration on it, so the ordinary
/// case costs one packet.
fn assumed_frame(probe: &mut ff::format::context::Input, info: &crate::AudioInfo) -> Option<f64> {
    const ENOUGH: usize = 256;
    let mut times: Vec<i64> = Vec::new();
    for (stream, packet) in probe.read_packets().take(8192) {
        if stream.index() != info.stream_index {
            continue;
        }
        if packet.duration() > 0 {
            return None;
        }
        times.push(packet.pts()?);
        if times.len() >= ENOUGH {
            break;
        }
    }
    if times.len() < 32 || times.windows(2).any(|pair| pair[1] < pair[0]) {
        return None;
    }
    // In floating point: the stamps are the container's, and two a file is
    // free to write at either end of an `i64` overflow a subtraction of it.
    let span = (times[times.len() - 1] as f64 - times[0] as f64) * info.time_base;
    let each = span / (times.len() - 1) as f64;
    (each > 0.0).then_some(each)
}

/// Why a join is refused whose master carries lossless sound through as it
/// is and one of whose other recordings has sound of another shape: that
/// recording's sound can neither be copied into the master's track nor
/// written afresh as it (an AAC one was silence). `reel` is the recording and
/// `nth` its place among the joined ones (from 0), `reel_codec` its sound's
/// codec as libav names it, `codec` the master track's and `why` what
/// differs. One sentence for the cut with pictures and for [`crate::sound`].
pub(crate) fn lossless_master_refusal(
    reel: &str,
    nth: usize,
    reel_codec: &str,
    master_path: &str,
    codec: ff::codec::Id,
    why: &str,
) -> anyhow::Error {
    // The reel as the master works only where its own sound is not carried
    // whole as well: two lossless tracks of two shapes are the same refusal
    // the other way round.
    let swap = if matches!(reel_codec, "truehd" | "mlp" | "dts") {
        String::new()
    } else {
        format!(
            "Take {reel} as the master instead (--master {}, or the master clip in the window), \
             and the {codec:?} is written afresh to fit it; or name",
            nth + 1
        )
    };
    let name = if swap.is_empty() { "Name" } else { "" };
    anyhow!(
        "{reel} cannot be joined onto {master_path} as it stands: its sound is not the shape of \
         the master's ({why}), and the master's {codec:?} is lossless sound that is carried \
         through as it is -- no encoder here writes it -- so {reel}'s sound could be neither \
         copied into that track nor written afresh to fit it. {swap}{name} a codec for the \
         whole track (--audio-codec)"
    )
}

/// What a file of sound alone ([`crate::sound`]) tells [`plan_audio`] about
/// itself, before it is created.
pub(crate) struct SoundFile<'a> {
    /// The linear PCM the file names for itself (a `.wav`'s little-endian,
    /// an `.aiff`'s big-endian), which [`crate::sound::pcm_in`] turns the
    /// PCM settled here into once the file is open. `None` where the
    /// container's own sound is not PCM (`.mka`, `.flac`, `.m4a`).
    pub pcm: Option<ff::codec::Id>,
    /// Whether the file can hold a track written as this codec: the
    /// questions the writer asks of the opened file before it refuses it.
    pub holds: &'a dyn Fn(ff::codec::Id) -> bool,
}

/// Decide what will be done to one sound track.
///
/// Every question here used to be asked once, of the one track there was.
/// Asked per track they are the same questions, and the answers may differ
/// inside one recording: a bilingual broadcast can carry stereo beside dual
/// mono, and folding one of them says nothing about the other.
///
/// `many` only decides whether the notes name which track they are about.
///
/// `file` is for [`crate::sound`] alone: the file of sound it writes. See
/// [`SoundFile`]. Only the notes read it; what is settled is the same.
///
/// `into` is the other way in: the [`crate::carry::family`] of the file with
/// pictures a cut writes, so that a note about the box the container has
/// for a track is not said of a container that has none and is about to be
/// refused for it (a disc's linear PCM into an `.avi`). Only the notes read
/// it either.
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_audio(
    path: &str,
    info: &crate::AudioInfo,
    opts: &CutOptions,
    to_ts: bool,
    on_a_ts: bool,
    many: bool,
    file: Option<&SoundFile>,
    into: Option<&str>,
) -> Result<AudioSetup> {
    let pcm_file = file.and_then(|f| f.pcm);
    // Which track these notes are about, said the way the recording names its
    // tracks. See [`crate::track_name`].
    let named = if many {
        format!(
            " on {}",
            crate::track_name(on_a_ts, info.pid, info.stream_index)
        )
    } else {
        String::new()
    };
    let mut probe = crate::input::demux(&path)?;
    // What the recording's own frames are, and how wide their samples come
    // out -- read off the probe that is opened here anyway.
    let (source_id, source_bits) = {
        let params = probe
            .stream(info.stream_index)
            .ok_or_else(|| anyhow!("audio stream {} vanished", info.stream_index))?
            .parameters();
        (params.id(), crate::audio::pcm_bits(&params))
    };
    // How wide the samples are written. The recording's own unless a width
    // was asked for -- and `carriage` is the only thing below that reads it
    // before the codec is settled, which is exactly where it means
    // something: an LPCM track is 16 bit or it is 24, and that is the choice.
    let bits = opts.audio_bits.unwrap_or(source_bits);
    // Asked before the framing below, and off the same probe: it answers on
    // the first packet of a track whose packets carry their own durations,
    // which is every ordinary one, and so reads nothing the framing was
    // going to read.
    let frame_secs = assumed_frame(&mut probe, info);
    let source_adts = crate::aac::framing(&mut probe, info.stream_index);
    drop(probe);
    // What the track is written as. Settled before the mode, because it can
    // decide it: there is no copying a frame into a codec it is not in.
    //
    // Except float samples into a file of sound alone whose container has
    // linear PCM of its own, with no width asked for: LPCM is what the
    // command line and the window ask a `.wav` for on its behalf, and
    // `carriage` takes a float track that way to 24 bit integers, which clip
    // whatever went over full scale. Those files hold floats as floats (see
    // [`crate::sound::pcm_in`]); the track is still written afresh, as every
    // PCM is into them.
    //
    // Thirty-two bit floats only: the file's own byte order is settled by
    // `pcm_in` for the PCM `crate::audio::uncompressed` knows, which has no
    // 64 bit floats, so a big-endian one kept as it was went into a `.wav`
    // that cannot hold it and was refused (and a `.aiff` of a little-endian
    // one). Those go the way they went before, by `carriage`.
    //
    // And 32 bit integers, which `pcm_bits` calls 24 and `carriage` took to
    // 24 bit LPCM: a `.wav` of them lost their bottom eight bits where an
    // `.aiff`, `.mka` or `.mkv` of the same track kept all 32.
    let floats = pcm_file.is_some()
        && opts.audio_codec == AudioCodec::Lpcm
        && opts.audio_bits.is_none()
        && matches!(
            source_id,
            ff::codec::Id::PCM_F32LE
                | ff::codec::Id::PCM_F32BE
                | ff::codec::Id::PCM_S32LE
                | ff::codec::Id::PCM_S32BE
        );
    let target = if floats {
        source_id
    } else {
        carriage(source_id, to_ts, bits, opts.audio_codec)
    };
    // Whether the codec on the way out is one the caller named rather than
    // the one that came in. `carriage` can arrive at the same answer either
    // way -- AAC asked of an AAC recording is the recording's own codec --
    // and where it does there is nothing here to explain or force. Plain PCM
    // at another width is the same samples, not another codec: the width
    // asked for is answered, and said, as a requantisation below.
    let recoded = carriage(source_id, to_ts, source_bits, opts.audio_codec) != source_id;
    let asked_for = recoded && opts.audio_codec != AudioCodec::Source;
    // Lossless sound is never re-encoded here -- see `carried_whole` in
    // [`crate::audio`]. A whole-track re-encode of one, or a downmix, which
    // is a re-encode by another name, is not something to fail the cut over
    // ("no encoder for TRUEHD"): it is something to decline out loud and
    // carry the recording's own frames instead.
    //
    // Naming a codec is the one thing that overrules it. Declining to take
    // a recording's last bit away is a kindness only while nobody has asked
    // for AAC by name; asked, it is a program refusing to do what it was
    // told, and the encoder it would have refused to open is not the
    // recording's own but the one that was named.
    let lossless = crate::audio::carried_whole(source_id) && !asked_for;
    let asked_channels = opts.channels_for(info.stream_index).unwrap_or(info.channels);
    // Everything about the samples themselves that was asked for and cannot
    // be given, said in one breath: a lossless track is carried through as
    // it is, and each of these is a way of asking for it not to be.
    let declined: Vec<String> = if lossless {
        [
            (asked_channels != info.channels).then(|| {
                format!(
                    "{} channels, not the {asked_channels} asked for",
                    info.channels
                )
            }),
            opts.audio_sample_rate
                .filter(|&r| r != info.sample_rate)
                .map(|r| format!("{} Hz, not the {r} asked for", info.sample_rate)),
            opts.audio_bits
                .filter(|&b| b != source_bits)
                .map(|b| format!("{source_bits} bit samples, not the {b} bit asked for")),
            // A rate is what an encoder is told to spend, and there is no
            // encoder here. Said with the rest rather than left to the
            // encoder-rate check below, which no longer looks at a track
            // that is carried through.
            opts.audio_bit_rate
                .map(|r| format!("its own frames, not the {r} bit/s asked for")),
        ]
        .into_iter()
        .flatten()
        .collect()
    } else {
        Vec::new()
    };
    if lossless && (!declined.is_empty() || opts.audio_mode == AudioMode::Reencode) {
        crate::say!(
            "note: {source_id:?}{named} is lossless sound and every encoder here would take \
             that away from it, so it is carried through as it is{}. Its boundaries land on \
             whole frames.",
            if declined.is_empty() {
                String::new()
            } else {
                format!(" -- {}", declined.join(", "))
            },
        );
    }
    // Channels out, and whether that is a downmix. A downmix is the one audio
    // setting that decides the mode rather than living under it: there is no
    // copying a 5.1 frame into a stereo track, so it is a whole-track
    // re-encode or it is nothing.
    let channels = if lossless {
        info.channels
    } else {
        asked_channels
    };
    let downmix = (channels != info.channels).then_some((info.channels, channels));
    // The rate the track is written at. What was asked for, taken to the
    // nearest the codec being written can actually speak -- AC-3 has three
    // and MP2 six, and an encoder handed a rate it does not list refuses to
    // open at all.
    let asked_rate = if lossless {
        info.sample_rate
    } else {
        opts.audio_sample_rate.unwrap_or(info.sample_rate)
    };
    // Not a lossless track's, which no encoder is opened for: its own rate
    // is the one it is written at, whatever the encoder of its codec lists.
    // Asked of libavcodec's DTS encoder, which goes no higher than 48 kHz, a
    // Blu-ray's 96 kHz DTS-HD Master Audio came out "96000 Hz asked for as
    // 48000 Hz" and was re-encoded whole into a 48 kHz DTS core.
    let sample_rate = if lossless {
        asked_rate
    } else {
        crate::audio::writable_rate(target, asked_rate)
    };
    if sample_rate != asked_rate {
        crate::say!(
            "note: {asked_rate} Hz was asked for{named} and {target:?} is not written at that \
             rate, so the track is written at {sample_rate} Hz, which is the nearest it can be."
        );
    }
    let resampled = (sample_rate != info.sample_rate).then_some((info.sample_rate, sample_rate));
    // A width asked for only reaches a codec that carries samples. Every
    // lossy encoder here takes a float and writes a description of the
    // sound; how many bits the sound had before it is not a number one of
    // them has anywhere to put.
    let requantised = if crate::audio::uncompressed(target) {
        // Only where the recording carries samples of its own for the new
        // width to be a change *from*, and only where the codec was not
        // named: a codec asked for by name is already a whole-track
        // re-encode and already says so below, and the width it is written
        // at is part of that one answer rather than a second one.
        (!lossless && !asked_for && bits != source_bits).then_some((source_bits, bits))
    } else {
        // Sixty-four bit floats are samples too, which `uncompressed` does
        // not list, and with no codec named they are copied as they are:
        // told they were a description, the note sent a QuickTime `fl64`
        // track's owner to --audio-bitrate.
        let wide_floats = matches!(target, ff::codec::Id::PCM_F64LE | ff::codec::Id::PCM_F64BE);
        if let Some(b) = opts.audio_bits.filter(|_| !lossless && wide_floats) {
            crate::say!(
                "note: {b} bit samples were asked for{named} and {target:?} is carried as the \
                 recording's own 64 bit floats. --audio-codec lpcm --audio-bits {b} writes it \
                 at {b} bits."
            );
        } else if let Some(b) = opts.audio_bits.filter(|_| !lossless) {
            crate::say!(
                "note: {b} bit samples were asked for{named} and {target:?} does not carry \
                 samples but a description of them, so there is nowhere in it to put a width. \
                 The setting is left aside; --audio-bitrate is what decides the size of a \
                 lossy track."
            );
        }
        None
    };
    // The three ways of asking for a sample that is not the recording's
    // sample. Each one leaves nothing to copy -- there is no putting a
    // stereo frame among 5.1 ones, and no more putting a 44.1 kHz frame
    // among 48 kHz ones -- so any of them is a whole-track re-encode or it
    // is nothing.
    let rebuild = downmix
        .map(|(from, to)| format!("{from} channels were asked for as {to}"))
        .or_else(|| resampled.map(|(from, to)| format!("{from} Hz was asked for as {to} Hz")))
        .or_else(|| {
            requantised.map(|(from, to)| format!("{from} bit samples were asked for as {to} bit"))
        });
    let mode = match rebuild {
        Some(what) if opts.audio_mode != AudioMode::Reencode => {
            crate::say!(
                "note: {what}{named}, which no frame of the recording's own can be copied \
                 through, so the whole track is re-encoded rather than {}.",
                opts.audio_mode.as_str(),
            );
            AudioMode::Reencode
        }
        Some(_) => AudioMode::Reencode,
        // The one mode a lossless track cannot be given. The other two copy
        // its frames already, and smart mode says for itself why it did.
        _ if lossless && opts.audio_mode == AudioMode::Reencode => AudioMode::Copy,
        _ => opts.audio_mode,
    };
    // Where the codec on the way out is not the codec on the way in there is
    // nothing to copy: every frame is written afresh, whatever was asked for.
    // What the file really holds. A file of sound alone into a container
    // with PCM of its own writes that, in its byte order: a `.wav` is
    // PCM_S16LE, not the big-endian PCM settled above.
    let written = match pcm_file {
        Some(file) if crate::audio::uncompressed(target) && crate::audio::uncompressed(file) => {
            crate::sound::pcm_in(file, target)
        }
        _ => target,
    };
    let mode = match (recoded, asked_for) {
        (false, _) => mode,
        // Asked for by name. Worth a note only where it overrules something
        // the caller also said -- a mode that copies frames cannot be run
        // on frames that have to be built.
        (true, true) => {
            // And a `.wav` of sound alone is PCM whether or not a codec was
            // named: the command line asks for it on the file's behalf, so
            // "was asked for" said of a broadcast's AAC was not true.
            let file_decides = pcm_file.is_some() && opts.audio_codec == AudioCodec::Lpcm;
            if opts.audio_mode != AudioMode::Reencode && written != source_id {
                if file_decides {
                    crate::say!(
                        "note: the track is written as {written:?}{named} and the recording \
                         carries {source_id:?}, which no frame of can be copied through, so \
                         the whole track is re-encoded rather than {}.",
                        opts.audio_mode.as_str(),
                    );
                } else {
                    crate::say!(
                        "note: {written:?} was asked for{named} and the recording carries \
                         {source_id:?}, which no frame of can be copied through, so the whole \
                         track is re-encoded rather than {}.",
                        opts.audio_mode.as_str(),
                    );
                }
            }
            AudioMode::Reencode
        }
        // Not asked for: the container has no box for what the recording
        // carries, which is a thing to say out loud.
        (true, false) => {
            // Two ways in and one sentence for both. A Blu-ray's LPCM sits
            // in a private stream only a transport stream declares, so an
            // MP4 takes the samples as plain PCM instead -- and there a
            // transport stream really would keep the track as it was. A
            // DVD's sits in a private stream nothing declares, so it becomes
            // the Blu-ray's on the way into a transport stream and plain PCM
            // anywhere else; there is no container that keeps that one, and
            // saying otherwise would send someone to write a `.ts` for it.
            // Nor to a file of sound alone, which no `.ts` would be -- one
            // named `.mka` or `.flac` no more than a `.wav`.
            let keep = if source_id == ff::codec::Id::PCM_BLURAY && file.is_none() {
                " Write a .ts to keep it as it was."
            } else {
                ""
            };
            // And not of a file of sound alone that has no box for it at
            // all (a `.flac`, an `.m4a`): [`crate::sound`] refuses that one,
            // and "the box this container has" said just before the refusal
            // was the one thing the two messages disagreed on.
            if file.is_none_or(|f| (f.holds)(written))
                && into.is_none_or(|family| {
                    crate::carry::holds(family, &crate::carry::name_of(written))
                })
            {
                crate::say!(
                    "note: {source_id:?}{named} is written as {written:?}, which is the box \
                     this container has for linear PCM. The samples are the recording's own; \
                     what changes is what is written around them.{keep}"
                );
            }
            AudioMode::Reencode
        }
    };
    // Asking for the AAC the recording does not carry only reaches the frames
    // written here -- the copied ones keep the headers they came with -- so
    // honouring it would leave the output two kinds of AAC at once, which is
    // the very thing this framing exists to prevent. A whole-track re-encode
    // is the exception: nothing is copied there, so there is nothing to
    // disagree with.
    let aac = match (opts.aac.forced(), source_adts) {
        (Some(want), Some(crate::aac::Framing::Adts(f)))
            if f.mpeg2 != want && mode != AudioMode::Reencode =>
        {
            crate::say!(
                "note: --aac {} was asked for, but this recording carries MPEG-{} AAC{} and \
                 its own frames are copied unchanged. Writing the few frames this cut \
                 encodes as MPEG-{} would leave the audio two kinds of AAC at once, so the \
                 recording's own is followed instead. --audio-mode reencode writes every \
                 frame, and can be asked for either.",
                opts.aac.as_str(),
                if f.mpeg2 { 2 } else { 4 },
                named,
                if want { 2 } else { 4 },
            );
            AacVersion::Auto
        }
        _ => opts.aac,
    };
    // Whether the frames this cut encodes are written framed.
    //
    // In smart mode they must be: they are spliced in among the recording's
    // own frames, which are framed, and a track has to be one thing or the
    // other for a muxer to handle it -- MPEG-TS passes a framed packet
    // through untouched, MP4 runs the whole track through `aac_adtstoasc`.
    // A whole-track re-encode has no copied frames to match, so it keeps to
    // raw AAC and the encoder's own parameters, except into a transport
    // stream, where framing them here is the only way to say MPEG-2.
    //
    // A downmixed frame is also a frame with a different channel count, and
    // a resampled one a frame at a different rate; the header is where a
    // transport stream says both, so both have to be said again there.
    //
    // And only where AAC is what is being written. ADTS is AAC's framing and
    // nothing else's: a header in front of an AC-3 frame is six bytes of
    // nonsense that a decoder will try to read as a frame.
    let frame_as = match (mode, source_adts) {
        // Either AAC: `aac` is what an HD recording's frames are declared as
        // and `aac_latm` what a 4K recording's are, and a frame written for
        // one of those tracks is framed the way the track's own frames are.
        _ if !matches!(target, ff::codec::Id::AAC | ff::codec::Id::AAC_LATM) => None,
        (AudioMode::Smart, Some(f)) | (AudioMode::Reencode, Some(f))
            if mode == AudioMode::Smart || to_ts =>
        {
            // The header says what the frame behind it is, and the frames
            // behind these are the ones written here rather than the ones
            // the recording opened with. Both numbers are restated whether
            // or not anything asked them to change: a fold and a resample
            // are the two ways a caller moves them, and a recording that
            // opens on the programme before it can have had either wrong
            // from the start -- see [`crate::audio::settled_shape`]. Where
            // nothing has moved, restating them writes the same header.
            //
            // Except the channels of a track that names them in a program
            // config element (`channel_config` 0): kept at their own count,
            // its frames are still described that way, and the count's
            // configuration called FFmpeg's 2.1 3.0 -- a centre and a pair
            // where the frames hold a pair and an LFE. See
            // [`crate::adts::pce_of`].
            let names_its_own = matches!(f, crate::aac::Framing::Adts(a) if a.channel_config == 0);
            let f = if names_its_own && channels == info.channels {
                f
            } else {
                f.with_channels(channels)
            };
            Some(f.as_version(aac).with_rate(sample_rate))
        }
        _ => None,
    };
    // Following the recording's own rate is right until the channels stop
    // being the recording's: 384 kbit/s is what 5.1 cost, not what the stereo
    // it was folded into is worth, so the derived rate comes down with the
    // channel count. An explicit rate is taken as given.
    //
    // Following it says nothing at all once the codec is not the recording's:
    // what a broadcast spent on AAC is not what the same programme is worth
    // as AC-3, and as DTS it is a rate the format does not have. There the
    // codec's own figure for the channel count is the derived one.
    let bit_rate = opts.audio_bit_rate.unwrap_or_else(|| {
        if recoded {
            return derived_bit_rate(target, channels);
        }
        // What the recording spent, where it said. Where it did not -- a
        // transport stream states a bitrate for almost nothing it carries --
        // a figure has to stand in, and the 192 kbit/s that stood in is a
        // stereo figure. On 5.1 it is half what the recording itself spent,
        // and the frames written at a seam come back at half the size of the
        // ones they are spliced between. So the stand-in follows the channel
        // count upward. Never downward: writing a mono track's few
        // re-encoded frames at the stereo figure costs a few bytes and loses
        // nothing, and quietly halving what a track is written at on a guess
        // is not the same kind of act.
        let src_rate = info
            .bit_rate
            .unwrap_or_else(|| derived_bit_rate(target, channels).max(192_000));
        match downmix {
            // Saturating: the rate is the container's word, and a file is
            // free to state any number there.
            Some((from, to)) if from > 0 => {
                (src_rate.saturating_mul(to as usize) / from as usize).max(128_000)
            }
            _ => src_rate,
        }
    });
    // A figure the encoder will not open at is not a cut to stop over. DTS
    // has a floor -- its frame carries a fixed number of samples and has to
    // be long enough to describe every channel in it -- and the floor moves
    // with the channels and the rate, so a rate that was right for the
    // recording can be under it once the channels are the output's: 5.1 at
    // 48 kHz is not written under about 670 kbit/s. What the codec is
    // ordinarily carried at is above every such floor, and is a figure the
    // format actually has, so that is written instead and said. The window
    // does not reach this -- it is told what will open before anyone
    // chooses, by [`writable_sound`] -- but a command line and a project
    // written before any of this both can.
    //
    // And none of it is a question about a track no encoder is opened for.
    // A lossless track is carried through frame by frame, so the rate above
    // is a number nothing reads -- and where the recording never said what
    // its own rate was, that number is whatever stood in for it, which the
    // encoder named beside it need never have accepted. A cut of a Blu-ray
    // said so twice per track, in the same breath as saying the track was
    // being carried through untouched.
    let ordinary = derived_bit_rate(target, channels);
    let refused = bit_rate > 0
        && !lossless
        && !crate::audio::opens_at(target, sample_rate, channels, bit_rate);
    let bit_rate = if refused && crate::audio::opens_at(target, sample_rate, channels, ordinary) {
        crate::say!(
            "note: {bit_rate} bit/s was asked for{named} and {target:?} is not written at that \
             rate with {channels} channels at {sample_rate} Hz, so the track is written at \
             {ordinary} bit/s, which is what it is ordinarily carried at."
        );
        ordinary
    } else {
        bit_rate
    };
    // What the encoder is asked to take. Ordinarily the recording's own
    // samples, which is what keeps a Blu-ray's frames the length they were.
    // Two things are the exception, and a width asked for outright is the
    // plainer of them. The other is a codec asked for by name: a lossy
    // recording decodes to a float, which says nothing about how many bits
    // it had, and the LPCM encoder handed one reaches for the widest width
    // it has -- 24 bits of a recording that never had 16, half again the
    // size and not one sample better. The width settled on above is the one
    // meant in both cases.
    let width = if bits > 16 {
        ff::format::Sample::I32(ff::format::sample::Type::Packed)
    } else {
        ff::format::Sample::I16(ff::format::sample::Type::Packed)
    };
    let chose_width = asked_for || opts.audio_bits.is_some();
    let like = (chose_width && crate::audio::uncompressed(target)).then_some(width);
    Ok(AudioSetup {
        info: info.clone(),
        mode,
        target,
        recoded,
        like,
        channels,
        sample_rate,
        downmix,
        frame_as,
        source_framing: source_adts,
        bit_rate,
        frame_secs,
    })
}

/// How a transport stream declares a codec, for the map the graft writes.
///
/// The same answers the muxer gives -- these are read off what it wrote,
/// codec by codec -- except for LPCM, where the muxer has two answers and
/// only one of them can be read back. See [`crate::si::Declared`].
///
/// `None` for a codec that is not written into a transport stream at all,
/// which is most of them: the big-endian PCM a cut writes into an MP4 has no
/// business in this table, because nothing that reaches this function is
/// going anywhere but a transport stream.
fn declared_as(target: ff::codec::Id) -> Option<crate::si::Declared> {
    let plain = |stream_type| {
        Some(crate::si::Declared {
            stream_type,
            descriptors: Vec::new(),
            program_info: Vec::new(),
        })
    };
    match target {
        // ADTS AAC, which is what everything here frames it as -- except a
        // track written in the framing of a 4K recording's own, LATM, which
        // the map has to call that (see `graft_tables`).
        ff::codec::Id::AAC => plain(0x0F),
        ff::codec::Id::AAC_LATM => plain(0x11),
        // 0x81 and a registration descriptor saying AC-3, which is what a
        // receiver looks for.
        ff::codec::Id::AC3 => Some(crate::si::Declared {
            stream_type: 0x81,
            descriptors: vec![0x05, 0x04, b'A', b'C', b'-', b'3'],
            program_info: Vec::new(),
        }),
        ff::codec::Id::EAC3 => plain(0x87),
        ff::codec::Id::DTS => plain(0x82),
        // 0x80 is HDMV LPCM only in a stream that has registered itself as
        // HDMV, and means other things in one that has not -- so the
        // registration goes in with it or neither does.
        ff::codec::Id::PCM_BLURAY => Some(crate::si::Declared {
            stream_type: 0x80,
            descriptors: Vec::new(),
            program_info: vec![0x05, 0x04, b'H', b'D', b'M', b'V'],
        }),
        ff::codec::Id::MP2 => plain(0x04),
        _ => None,
    }
}

/// Put the recording's own tables into the finished cut.
///
/// Reading what was on the air is done per kept range rather than once,
/// because a recording can span a programme boundary and a cut across one
/// should describe both sides of it. The read is a windowed one at the byte
/// the range's opening picture arrives at -- the access-point index knows
/// that byte, which is what makes this cheap on a file of several gigabytes.
#[allow(clippy::too_many_arguments)]
fn graft_tables(
    src: &Source,
    service: &crate::si::Service,
    setups: &[AudioSetup],
    captions: &[crate::CaptionInfo],
    graphics: &[crate::GraphicsInfo],
    converted: &[crate::SubpictureInfo],
    unwritten: &[i32],
    data: &[u16],
    video_pid: i32,
    pids: &Pids,
    range_starts: &[f64],
    plans: &[RangePlan],
    spans: &[(f64, f64)],
    output: &str,
    on: Option<&(dyn Fn(f64) + Sync)>,
    tables: crate::si::Tables,
    strip_dovi: bool,
    numbered_from: i32,
    announced: &[u16],
    feeds: Vec<crate::si::Feed>,
) -> Result<crate::si::Stats> {
    // Pictures written without their Dolby Vision are not described as
    // having it, in the map any more than in the stream. See
    // [`dovi_fallback`].
    let stripped;
    let service = if strip_dovi {
        stripped = service.without_stream_descriptor(video_pid as u16, 0xB0);
        &stripped
    } else {
        service
    };
    // A recorder's disc names its recording in its own index and not in the
    // stream; where the stream said nothing, the index is what the tables
    // written here say instead. Not where only the map is being corrected.
    let listed = (tables != crate::si::Tables::Muxer)
        .then(|| crate::disc::listing_of(&src.path))
        .flatten();
    let renamed;
    let service = match &listed {
        Some(l) if service.sdt.is_none() => {
            let mut s = service.clone();
            s.name_from_listing(l);
            renamed = s;
            &renamed
        }
        _ => service,
    };
    // A disc's own stream says once, on the pictures, that the stream types
    // in its map are Blu-ray's. A recorder writes it; a broadcast has no
    // reason to, so where the cut is a disc's it is added here. The same two
    // bytes the clip index will carry about the same stream go in with it,
    // which is what a recorder's own disc puts there.
    let registration = if !pids.bluray {
        Vec::new()
    } else {
        // Interlaced as the sequence says, not as its first picture: the
        // clip index reads it that way (see `bdav::read_clip`), and the two
        // describe the same stream. An MPEG-2 cut opening on a film picture
        // otherwise said 1080p here and 1080i there.
        let mut shown = src.video.clone();
        if shown.codec == "mpeg2video"
            && !shown.interlaced()
            && open_input(&src.input.url)
                .ok()
                .and_then(|(ictx, i)| ictx.stream(i).and_then(|s| stated_sequence(&s.parameters())))
                == Some(true)
        {
            shown.field_order = 2; // AV_FIELD_TT
        }
        crate::si::hdmv_registration(
            service
                .stream(pids.video(video_pid) as u16)
                .or_else(|| service.stream(video_pid as u16))
                .map_or_else(
                    || crate::bdav::video_coding(&src.video.codec),
                    |es| es.stream_type,
                ),
            &crate::bdav::video_attributes(&shown),
        )
    };
    // Where each stream really went, and what the map being corrected calls
    // it. The muxer takes the PID a stream was given (see [`set_pid`]) and
    // numbers the rest from `numbered_from` by their place in the file,
    // which is the order they are listed in here. A recording that never
    // had PIDs -- a Matroska file, an MP4 -- has every stream numbered that
    // way. Named by their ids of nought instead, a `.ts` cut of one carrying
    // a disc's subtitles had a map that left the pictures and the sound out
    // and put the subtitles on the PID of the list of programmes.
    let placed = |k: usize, given: i32, was: i32| -> (u16, u16) {
        let pid = if STREAM_PIDS.contains(&given) {
            given as u16
        } else {
            (numbered_from + k as i32) as u16
        };
        // A recording the muxer numbered afresh has nothing to call a
        // stream by but where it went: its own ids are track numbers, and
        // one of them can be the PID another stream was given.
        let was = if pids.afresh {
            pid
        } else if STREAM_PIDS.contains(&was) || service.stream(was as u16).is_some() {
            was as u16
        } else {
            pid
        };
        (pid, was)
    };
    let (pid, was) = placed(0, pids.video(video_pid), video_pid);
    let pictures_on = pid;
    let mut streams = vec![crate::si::GraftStream {
        pid,
        was,
        faithful: true,
        declared: None,
        language: None,
        extra: registration,
    }];
    for (nth, setup) in setups.iter().enumerate() {
        let (pid, was) = placed(streams.len(), pids.audio(nth, setup.info.pid), setup.info.pid);
        streams.push(crate::si::GraftStream {
            pid,
            was,
            // A folded track no longer has the channels the recording's own
            // audio component descriptor names, and saying it does is worse
            // than saying nothing. A track in another codec is further from
            // the description again. So is a resampled one: the same
            // descriptor states the sampling rate, and a track asked for at
            // 44.1 kHz was still announced at the broadcast's 48.
            faithful: setup.downmix.is_none()
                && !setup.recoded
                && (setup.sample_rate == setup.info.sample_rate || setup.info.sample_rate == 0),
            // And Blu-ray LPCM carried as it was, where the map being
            // corrected is the muxer's own: a plain `.ts` muxer calls it
            // private data, and a recording's own map that would have said
            // otherwise is not being written. See `unnamed` in [`cut_into`].
            //
            // Declared as the framing the frames really go out in: AAC asked
            // of a 4K recording's LATM track is re-encoded and framed as LATM
            // again (`frame_as`), and declared as ADTS (0x0F) it was a track
            // a player looking for ADTS sync words found nothing in.
            declared: (setup.recoded
                || (tables == crate::si::Tables::Muxer
                    && setup.target == ff::codec::Id::PCM_BLURAY))
                .then(|| {
                    declared_as(match setup.frame_as {
                        Some(crate::aac::Framing::Latm(_)) => ff::codec::Id::AAC_LATM,
                        _ => setup.target,
                    })
                })
                .flatten(),
            language: setup.info.language.as_deref().and_then(crate::dvd::three_letters),
            extra: Vec::new(),
        });
    }
    for (nth, c) in captions.iter().enumerate() {
        let (pid, was) = placed(streams.len(), pids.caption(nth, c.pid), c.pid);
        streams.push(crate::si::GraftStream {
            pid,
            was,
            faithful: true,
            declared: None,
            language: c.language.as_deref().and_then(crate::dvd::three_letters),
            extra: Vec::new(),
        });
    }
    // The disc's own subtitles are declared here rather than left to
    // whatever the map said, because there are two answers and only one of
    // them can be read back. Asked for Blu-ray's own framing the muxer says
    // 0x90 and everything understands it; asked for a plain `.ts` it says
    // private data of no stated kind, and everything reads that back as
    // `bin_data` -- carried, declared, and invisible. The bytes do not
    // differ, so the first declaration is the true one either way. It means
    // 0x90 only in a stream that has registered itself as HDMV, so the
    // registration goes in with it; where the recording's own map already
    // carried one, this adds nothing. See [`crate::si::Declared`].
    for (nth, g) in graphics.iter().enumerate() {
        let (pid, was) = placed(streams.len(), pids.graphics(nth, g.pid), g.pid);
        streams.push(crate::si::GraftStream {
            pid,
            was,
            faithful: true,
            declared: Some(crate::si::Declared {
                stream_type: 0x90,
                descriptors: Vec::new(),
                program_info: vec![0x05, 0x04, b'H', b'D', b'M', b'V'],
            }),
            language: g.language.as_deref().and_then(crate::dvd::three_letters),
            extra: Vec::new(),
        });
    }
    // A DVD's subtitles converted into that same kind, which the map has to
    // name the same way -- and here there is no recording's own entry to
    // fall back on, since the stream is this program's own. See
    // [`Subtitles`].
    //
    // Except one the kept ranges hold no subtitle of (`unwritten`, by the
    // disc's number): nothing is on its PID, and declared all the same it
    // was an empty subtitle track. Its place still counts for the streams
    // after it, which the muxer numbered with it there.
    let first_converted = streams.len();
    for (nth, c) in converted.iter().enumerate() {
        let (pid, was) = placed(
            first_converted + nth,
            pids.graphics(graphics.len() + nth, c.id),
            c.id,
        );
        if unwritten.contains(&c.id) {
            continue;
        }
        streams.push(crate::si::GraftStream {
            pid,
            was,
            faithful: true,
            declared: Some(crate::si::Declared {
                stream_type: 0x90,
                descriptors: Vec::new(),
                program_info: vec![0x05, 0x04, b'H', b'D', b'M', b'V'],
            }),
            language: c.language.as_deref().and_then(crate::dvd::three_letters),
            extra: Vec::new(),
        });
    }

    // The data broadcast is announced the way the recording announced it:
    // the map's own entry, with the data component descriptor beside it that
    // says which kind of carousel this is. There is nothing to correct --
    // what goes into the file is the packets that came out of the recording,
    // byte for byte -- and a stream named as faithful is one whose
    // description in the programme and the event still stands.
    for pid in data {
        streams.push(crate::si::GraftStream {
            pid: *pid,
            was: *pid,
            faithful: true,
            declared: None,
            language: None,
            extra: Vec::new(),
        });
    }
    // And another recording's, joined on, whose component the master's map
    // has no entry for: announced on the PID it came on, with that
    // recording's own description of it. See [`reel_carousels`].
    for pid in announced {
        streams.push(crate::si::GraftStream {
            pid: *pid,
            was: *pid,
            faithful: true,
            declared: None,
            language: None,
            extra: Vec::new(),
        });
    }

    let ranges: Vec<crate::si::GraftRange> = plans
        .iter()
        .zip(range_starts)
        .zip(spans)
        .map(|((plan, &start), &(from, to))| {
            let anchor = src
                .points
                .iter()
                .rfind(|p| p.time <= plan.t_in + 1e-6 && p.pos >= 0);
            let pos = anchor.map_or(0, |p| p.pos);
            let mut snapshot =
                crate::si::snapshot_at(&src.input, pos, service.service_id).unwrap_or_default();
            snapshot.from_partial(service, listed.as_ref());
            // Where this range sits in the recording, for the streams read
            // out of it directly. Only where the index knows the byte: the
            // alternative is reading from the head of the file to find a
            // range forty minutes in, which is gigabytes to carry a stream
            // that is a hundredth of them. See [`crate::carousel::Span`].
            // From the range's first picture to where its last one ends, as
            // the sound: see [`sound_span`].
            let source = anchor.map(|p| crate::carousel::Span {
                pos: p.pos,
                skip: from - p.time,
                length: to - from,
            });
            crate::si::GraftRange {
                start,
                snapshot,
                source,
            }
        })
        .collect();
    // The guide is read the same way, wherever the broadcast's own tables go
    // in and there is present/following to say it is a broadcast at all; see
    // `crate::si::graft`.
    let guide = tables == crate::si::Tables::Broadcast
        && !writing_m2ts(output)
        && ranges.iter().any(|r| r.snapshot.heard_events());
    let fed_blind = feeds.iter().any(|f| f.source.is_none());
    if ((!data.is_empty() || guide) && ranges.iter().any(|r| r.source.is_none())) || fed_blind {
        let what = match (data.is_empty() && !fed_blind, guide) {
            (false, true) => "the data broadcast and the programme guide are",
            (false, false) => "the data broadcast is",
            _ => "the programme guide is",
        };
        crate::say!(
            "note: the index does not know which byte every kept range opens on, so {what} \
             carried only for those it does know."
        );
    }

    crate::si::graft(
        output,
        on,
        &crate::si::Graft {
            service,
            streams,
            pcr_pid: pictures_on,
            ranges,
            tables,
            // Always: the programme guide is read out of it as well as the
            // data broadcast, and whether there is a guide to read is the
            // graft's to say. See [`crate::si::Graft::input`].
            input: Some(&src.input),
            carry: data.to_vec(),
            // The recording's own clock, which is not always on its
            // pictures: a satellite service in the sample keeps it on a PID
            // of its own, and the cut puts it back in the pictures.
            source_pcr_pid: if service.pcr_pid > 0 {
                service.pcr_pid
            } else {
                video_pid as u16
            },
            feeds,
        },
    )
}

/// Name the languages of a DVD's converted subtitles in the map of a `.m2ts`
/// just written, as `(PID, three letters)`: an ISO 639 descriptor, the one
/// the graft writes into a `.ts`, added to each of those entries that has
/// none.
///
/// In place, a packet of the map at a time, and only where the longer
/// section still fits in the packet it was in: no packet is added, moved or
/// taken away, so the arrival times, the clock references and every byte an
/// entry point map counts by stay where they were. A map that does not fit,
/// or is not a whole section in one packet, is left as it was. Returns how
/// many packets were rewritten.
///
/// And the entries on `unwritten` taken out, in the same place: a converted
/// stream the kept ranges hold no subtitle of has nothing on its PID, and
/// declared all the same it was an empty subtitle track every player and the
/// disc's clip index listed. The shorter section is padded where it was.
fn name_converted(output: &str, named: &[(u16, [u8; 3])], unwritten: &[u16]) -> Result<usize> {
    use std::io::{Read, Seek, SeekFrom, Write};
    const FRAME: usize = 192;
    const PACKET: usize = 188;
    fn crc32(data: &[u8]) -> u32 {
        data.iter().fold(0xFFFF_FFFFu32, |mut crc, &b| {
            crc ^= u32::from(b) << 24;
            for _ in 0..8 {
                crc = if crc & 0x8000_0000 != 0 { (crc << 1) ^ 0x04C1_1DB7 } else { crc << 1 };
            }
            crc
        })
    }
    // Where the one section of a packet with no adaptation field begins, and
    // how long it is, where it is whole within the packet.
    fn section(p: &[u8]) -> Option<(usize, usize)> {
        if p[1] & 0x40 == 0 || (p[3] >> 4) & 3 != 1 {
            return None;
        }
        let at = 5 + p[4] as usize;
        let whole = 3 + ((usize::from(p.get(at + 1)? & 0x0F) << 8) | usize::from(*p.get(at + 2)?));
        (at + whole <= PACKET && whole >= 16 && crc32(&p[at..at + whole]) == 0)
            .then_some((at, whole))
    }
    let with_languages = |p: &[u8]| -> Option<Vec<u8>> {
        let (at, whole) = section(p)?;
        let sec = &p[at..at + whole];
        if sec[0] != 0x02 {
            return None;
        }
        let first = 12 + ((usize::from(sec[10] & 0x0F) << 8) | usize::from(sec[11]));
        let mut out = sec.get(..first)?.to_vec();
        let mut n = first;
        let mut added = false;
        while n + 5 <= whole - 4 {
            let pid = (u16::from(sec[n + 1] & 0x1F) << 8) | u16::from(sec[n + 2]);
            let len = (usize::from(sec[n + 3] & 0x0F) << 8) | usize::from(sec[n + 4]);
            let loop_bytes = sec.get(n + 5..n + 5 + len)?;
            if unwritten.contains(&pid) {
                added = true;
                n += 5 + len;
                continue;
            }
            let mut descriptors = loop_bytes.to_vec();
            if let Some((_, three)) = named.iter().find(|(on, _)| *on == pid) {
                if crate::si::descriptor(loop_bytes, 0x0A).is_none() {
                    descriptors.extend_from_slice(&[0x0A, 4, three[0], three[1], three[2], 0]);
                    added = true;
                }
            }
            out.extend_from_slice(&sec[n..n + 3]);
            out.push(0xF0 | ((descriptors.len() >> 8) as u8 & 0x0F));
            out.push(descriptors.len() as u8);
            out.extend_from_slice(&descriptors);
            n += 5 + len;
        }
        if !added || n != whole - 4 || at + out.len() + 4 > PACKET {
            return None;
        }
        let length = out.len() + 4 - 3;
        out[1] = (out[1] & 0xF0) | ((length >> 8) as u8 & 0x0F);
        out[2] = length as u8;
        let crc = crc32(&out);
        out.extend_from_slice(&crc.to_be_bytes());
        let mut packet = p.to_vec();
        packet[at..at + out.len()].copy_from_slice(&out);
        packet[at + out.len()..].fill(0xFF);
        Some(packet)
    };

    let mut f = std::fs::OpenOptions::new().read(true).write(true).open(output)?;
    let size = f.metadata()?.len();
    if size % FRAME as u64 != 0 {
        bail!("it is not a whole number of 192-byte packets");
    }
    let mut chunk = vec![0u8; FRAME * 4096];
    let mut pmt_pid: Option<u16> = None;
    // The muxer writes the same map every time: the last one seen and what
    // it became, counter aside.
    let mut last: Option<(Vec<u8>, Option<Vec<u8>>)> = None;
    let mut rewritten = 0usize;
    let mut pos = 0u64;
    while pos < size {
        let n = chunk.len().min((size - pos) as usize);
        f.seek(SeekFrom::Start(pos))?;
        f.read_exact(&mut chunk[..n])?;
        let mut dirty = false;
        for frame in chunk[..n].chunks_mut(FRAME) {
            let p = &frame[4..];
            if p[0] != 0x47 {
                bail!("a packet at byte {pos} is out of sync");
            }
            let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
            if pid == 0 && pmt_pid.is_none() {
                // The list of programmes: the first that is not the network's.
                if let Some((at, whole)) = section(p) {
                    pmt_pid = (at + 8..at + whole - 7)
                        .step_by(4)
                        .map(|i| &p[i..i + 4])
                        .find(|e| e[0] != 0 || e[1] != 0)
                        .map(|e| (u16::from(e[2] & 0x1F) << 8) | u16::from(e[3]));
                }
                continue;
            }
            if Some(pid) != pmt_pid || pid == 0 {
                continue;
            }
            let fresh = match &last {
                Some((was, became)) if was[4..] == p[4..] => became.clone(),
                _ => {
                    let became = with_languages(p);
                    last = Some((p.to_vec(), became.clone()));
                    became
                }
            };
            if let Some(mut packet) = fresh {
                packet[3] = p[3]; // its own continuity count
                frame[4..].copy_from_slice(&packet);
                dirty = true;
                rewritten += 1;
            }
        }
        if dirty {
            f.seek(SeekFrom::Start(pos))?;
            f.write_all(&chunk[..n])?;
        }
        pos += n as u64;
    }
    f.flush()?;
    Ok(rewritten)
}

#[cfg(test)]
mod name_converted_tests {
    use super::name_converted;

    fn crc(data: &[u8]) -> u32 {
        data.iter().fold(0xFFFF_FFFFu32, |mut c, &b| {
            c ^= u32::from(b) << 24;
            for _ in 0..8 {
                c = if c & 0x8000_0000 != 0 { (c << 1) ^ 0x04C1_1DB7 } else { c << 1 };
            }
            c
        })
    }

    fn frame(pid: u16, cc: u8, section: &[u8]) -> Vec<u8> {
        let mut f = vec![0x12, 0x34, 0x56, 0x78, 0x47, 0x40 | (pid >> 8) as u8, pid as u8, 0x10 | cc, 0];
        f.extend_from_slice(section);
        f.resize(192, 0xFF);
        f
    }

    fn sealed(mut sec: Vec<u8>) -> Vec<u8> {
        let length = sec.len() + 4 - 3;
        sec[1] = 0xB0 | (length >> 8) as u8;
        sec[2] = length as u8;
        let c = crc(&sec);
        sec.extend_from_slice(&c.to_be_bytes());
        sec
    }

    #[test]
    fn the_converted_subtitles_are_named_in_place_and_nothing_else_moves() {
        let pat = sealed(vec![0, 0, 0, 0, 1, 0xC1, 0, 0, 0, 1, 0xE1, 0x00]);
        let pmt = sealed(vec![
            2, 0, 0, 0, 1, 0xC1, 0, 0, 0xF0, 0x11, 0xF0, 0, // pcr 0x1011, no programme info
            0x02, 0xF0, 0x11, 0xF0, 0, // pictures
            0x90, 0xF2, 0x00, 0xF0, 0, // subtitles 0x1200
            0x90, 0xF2, 0x01, 0xF0, 6, 0x0A, 4, b'e', b'n', b'g', 0, // 0x1201, named already
        ]);
        let other = frame(0x1011, 0, &[0xAA; 20]);
        let file: Vec<u8> = [frame(0, 0, &pat), frame(0x100, 0, &pmt), other.clone(), frame(0x100, 1, &pmt)]
            .concat();
        let dir = std::env::temp_dir().join(format!("sc_name_converted_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("x.m2ts");
        std::fs::write(&path, &file).unwrap();
        let p = path.to_str().unwrap();
        let named = [(0x1200, *b"jpn"), (0x1201, *b"jpn")];
        assert_eq!(name_converted(p, &named, &[]).unwrap(), 2);
        let out = std::fs::read(&path).unwrap();
        assert_eq!(out.len(), file.len());
        assert_eq!(out[..192], file[..192]);
        assert_eq!(out[384..576], other[..]);
        for (k, at) in [(0u8, 192usize), (1, 576)] {
            let f = &out[at..at + 192];
            assert_eq!(f[..4], file[at..at + 4], "arrival time kept");
            assert_eq!(f[7] & 0x0F, k, "continuity kept");
            let sec = &f[9..];
            let whole = 3 + ((usize::from(sec[1] & 0x0F) << 8) | usize::from(sec[2]));
            assert_eq!(whole, pmt.len() + 6);
            assert_eq!(crc(&sec[..whole]), 0);
            assert_eq!(sec[17..28], [0x90, 0xF2, 0x00, 0xF0, 6, 0x0A, 4, b'j', b'p', b'n', 0]);
            // The one already named keeps its own.
            assert_eq!(sec[28..39], [0x90, 0xF2, 0x01, 0xF0, 6, 0x0A, 4, b'e', b'n', b'g', 0]);
            assert!(sec[whole..183].iter().all(|&b| b == 0xFF));
        }
        // Nothing to add the second time.
        assert_eq!(name_converted(p, &named, &[]).unwrap(), 0);
        // A stream with nothing on it taken out, the rest as it was.
        assert_eq!(name_converted(p, &[], &[0x1201]).unwrap(), 2);
        let out = std::fs::read(&path).unwrap();
        assert_eq!(out.len(), file.len());
        for at in [192usize, 576] {
            let sec = &out[at + 9..at + 192];
            let whole = 3 + ((usize::from(sec[1] & 0x0F) << 8) | usize::from(sec[2]));
            assert_eq!(whole, pmt.len() + 6 - 11);
            assert_eq!(crc(&sec[..whole]), 0);
            assert_eq!(sec[17..28], [0x90, 0xF2, 0x00, 0xF0, 6, 0x0A, 4, b'j', b'p', b'n', 0]);
            assert!(sec[whole..].iter().all(|&b| b == 0xFF));
        }
        assert_eq!(name_converted(p, &[], &[0x1201]).unwrap(), 0, "nothing left to take out");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Where one kept range sits in its recording, for the data broadcast read
/// out of it as bytes: the byte the index says its opening picture arrives
/// at, and how far past that picture the range begins. The same reckoning
/// [`graft_tables`] makes for the master's own ranges, from the range's
/// first picture to where its last one ends (`span`, see [`sound_span`]).
fn carousel_span(
    src: &Source,
    plan: &RangePlan,
    (from, to): (f64, f64),
) -> Option<crate::carousel::Span> {
    src.points
        .iter()
        .rfind(|p| p.time <= plan.t_in + 1e-6 && p.pos >= 0)
        .map(|p| crate::carousel::Span {
            pos: p.pos,
            skip: from - p.time,
            length: to - from,
        })
}

/// The carousels of a join's output map so far, by component: the master's
/// own, then whatever was announced for an earlier recording. Kept as each
/// one's tag, output PID and [`crate::si::ElementaryStream::data_coding`].
///
/// One recording's carousel goes out on the PID of the same component only
/// where the two describe their coding alike. The map is the master's, and
/// so is the descriptor beside that PID: a carousel of another network's
/// profile, another document version or a component that is no entry went
/// out under a description that was not its own, and a receiver that goes
/// by it may not start the pages, or start them as the wrong kind. Such a
/// recording's data broadcast is left out whole -- its other components are
/// reached only through that entry, and the entry cannot also be announced
/// on a PID of its own, a map naming one component twice. The command line
/// asks the same question before the cut (see [`DataComponents::join`]).
///
/// Beside them, the PIDs the master's map gives a stream of its own, and the
/// map's own PID: no component is announced on one of those
/// ([`reel_carousels`]), so the command line does not count one there.
#[derive(Default, Clone)]
pub struct DataComponents(Vec<DataComponent>, Vec<u16>);

/// One carousel of [`DataComponents`]: its component tag, the PID it goes
/// out on, and its coding.
type DataComponent = (Option<u8>, u16, Option<Vec<u8>>);

/// A carousel [`DataComponents::clash`] finds: its PID, its coding, and the
/// coding the output already gives the same component.
type Clash = (u16, Option<Vec<u8>>, Option<Vec<u8>>);

impl DataComponents {
    /// A master's: the carousels of `data` as `service` describes them.
    pub fn of(service: &crate::si::Service, data: &[u16]) -> Self {
        DataComponents(
            data.iter()
                .map(|&pid| {
                    let es = service.stream(pid);
                    (
                        es.and_then(|es| es.component_tag()),
                        pid,
                        es.and_then(|es| es.data_coding()).map(<[u8]>::to_vec),
                    )
                })
                .collect(),
            Self::in_use(service),
        )
    }

    /// The PIDs `service`'s map is on and names a stream on.
    fn in_use(service: &crate::si::Service) -> Vec<u16> {
        std::iter::once(service.pmt_pid)
            .chain(service.streams.iter().map(|es| es.pid))
            .collect()
    }

    /// The output PID that carries the same component: by tag, and with no
    /// tags on either side, the same PID.
    fn find(&self, tag: Option<u8>, pid: u16) -> Option<&DataComponent> {
        self.0.iter().find(|(t, out_pid, _)| match (tag, t) {
            (Some(a), Some(b)) => a == *b,
            (None, None) => *out_pid == pid,
            _ => false,
        })
    }

    /// The first of a recording's carousels (`pids`, as its own map `own`
    /// names them) whose component is already in the output under another
    /// description of its coding, as (that PID, its coding, the output's).
    pub fn clash(
        &self,
        own: &crate::si::Service,
        pids: &[u16],
    ) -> Option<Clash> {
        pids.iter().find_map(|&pid| {
            let es = own
                .stream(pid)
                .filter(|es| es.stream_type == crate::carousel::DSMCC_SECTIONS)?;
            let (_, _, theirs) = self.find(es.component_tag(), pid)?;
            let ours = es.data_coding();
            (ours != theirs.as_deref()).then(|| (pid, ours.map(<[u8]>::to_vec), theirs.clone()))
        })
    }

    fn add(&mut self, es: &crate::si::ElementaryStream) {
        self.0.push((
            es.component_tag(),
            es.pid,
            es.data_coding().map(<[u8]>::to_vec),
        ));
    }

    /// What of a recording's carousels (`pids`, as its own map `own` names
    /// them) goes out, and on which PIDs: the one answer [`reel_carousels`]
    /// and the command line's listing ([`DataComponents::join`]) both go by.
    /// `free` says whether a component the output has no entry for yet may
    /// be announced on the PID it came on (besides the PIDs no stream is
    /// ever announced on and those already announced). The components it
    /// announces are taken into the account only where the recording's
    /// data broadcast goes out at all.
    ///
    /// Where the recording's ENTRY cannot go out -- its component already
    /// described otherwise ([`DataComponents::clash`]), or the PID it would
    /// go out on taken -- none of it does: its other components are
    /// reached only through that entry, and announced without it they are
    /// a broadcast nothing can start, beside which a later recording's
    /// entry of another coding was then announced as well.
    fn carry(
        &mut self,
        own: &crate::si::Service,
        pids: &[u16],
        free: &dyn Fn(u16) -> bool,
    ) -> Carriage {
        if let Some(clash) = self.clash(own, pids) {
            return Carriage::Clash(clash);
        }
        let mut known = self.clone();
        let mut out = Carried::default();
        for &pid in pids {
            let Some(es) = own
                .stream(pid)
                .filter(|es| es.stream_type == crate::carousel::DSMCC_SECTIONS)
            else {
                out.unnamed = true;
                continue;
            };
            let tag = es.component_tag();
            // The same component the master's map names, on whatever PID it
            // names it on; with no tags on either side, the same PID.
            let onto = match known.find(tag, pid).map(|k| k.1) {
                Some(o) => Some(o),
                // A component of its own, announced on its own PID where
                // nothing else in the output is on it.
                None if pid > 0x1F
                    && pid != 0x1FFF
                    && free(pid)
                    && !known.0.iter().any(|k| k.1 == pid) =>
                {
                    let mut entry = es.clone();
                    entry.pid = pid;
                    known.add(&entry);
                    out.announced.push(entry);
                    Some(pid)
                }
                None => None,
            };
            match onto {
                Some(o) if !out.pairs.iter().any(|p| p.1 == o) => out.pairs.push((pid, o)),
                _ if is_entry(es) => return Carriage::EntryTaken(pid),
                _ => out.taken.push(pid),
            }
        }
        *self = known;
        Carriage::Carried(out)
    }

    /// Which of a recording's carousels go out, in its own numbering --
    /// none where its data broadcast is left out -- taking the components
    /// the output does not have yet into the account as [`reel_carousels`]
    /// announces them: only on a PID the master's map leaves free, as the
    /// cut has it. For the command line's listing, which is said before the
    /// cut; the cut also keeps off the PIDs its own streams are given, which
    /// are the master's but for a recording numbered afresh.
    pub fn join(&mut self, own: &crate::si::Service, pids: &[u16]) -> Vec<u16> {
        let in_use = std::mem::take(&mut self.1);
        let carriage = self.carry(own, pids, &|pid| !in_use.contains(&pid));
        self.1 = in_use;
        match carriage {
            Carriage::Carried(c) => c.pairs.iter().map(|p| p.0).collect(),
            _ => Vec::new(),
        }
    }
}

/// What [`DataComponents::carry`] answers for one recording.
enum Carriage {
    /// Left out: a component of it is described otherwise in the output.
    Clash(Clash),
    /// Left out: its entry, on this PID, has nowhere to go out.
    EntryTaken(u16),
    /// Carried, as far as it goes.
    Carried(Carried),
}

#[derive(Default)]
struct Carried {
    /// Each PID carried, as (in that recording, in the output).
    pairs: Vec<(u16, u16)>,
    /// The entries the output's map gains for it.
    announced: Vec<crate::si::ElementaryStream>,
    /// Components that are no entry and have nowhere to go out.
    taken: Vec<u16>,
    /// Whether one of its data PIDs is not named a carousel by its map.
    unnamed: bool,
}

/// Whether a carousel is the entry into its data broadcast: as its data
/// component descriptor says (ARIB STD-B24's entry_point_flag) for the
/// codings whose layout is known, else by the component tag every entry
/// sampled is on (0x40).
fn is_entry(es: &crate::si::ElementaryStream) -> bool {
    match es.data_coding() {
        Some(d)
            if d.len() >= 3
                && matches!(u16::from_be_bytes([d[0], d[1]]), 0x0007 | 0x000B | 0x000C) =>
        {
            d[2] & 0x20 != 0
        }
        _ => es.component_tag() == Some(0x40),
    }
}

/// A recording's own map and the PIDs its demuxer called data, read as
/// [`reel_carousels`] reads them; with the PID its pictures are on. `None`
/// for a recording that is not a transport stream or has no data, an `Err`
/// where its map could not be read.
fn data_map_of(src: &Source) -> Option<Result<(crate::si::Service, Vec<u16>, u16)>> {
    let maybe: Vec<u16> = if src.on_a_ts {
        src.dropped
            .iter()
            .filter(|d| d.what == "data" && d.pid > 0)
            .map(|d| d.pid as u16)
            .collect()
    } else {
        Vec::new()
    };
    if maybe.is_empty() {
        return None;
    }
    let video_pid = crate::input::demux(&src.input.url)
        .ok()
        .and_then(|d| d.stream(src.video.stream_index).map(|s| s.id()))
        .and_then(|id| u16::try_from(id).ok())
        .unwrap_or(0);
    Some(crate::si::read_service(&src.input, video_pid, &maybe).map(|s| (s, maybe, video_pid)))
}

/// A recording's carousels for [`DataComponents`]: its map and its data
/// PIDs. `None` where it has none or its map cannot be read -- as the cut
/// has it, nothing of its data broadcast then goes out.
pub fn data_map(src: &Source) -> Option<(crate::si::Service, Vec<u16>)> {
    data_map_of(src)?.ok().map(|(s, pids, _)| (s, pids))
}

/// The master's [`DataComponents`], off the recording opened: its carousels
/// as its own map names them. A master with no data broadcast has none, but
/// its map still holds the PIDs its own streams are on.
pub fn data_components(src: &Source) -> DataComponents {
    match data_map(src) {
        Some((service, pids)) => {
            let data: Vec<u16> = pids
                .into_iter()
                .filter(|pid| {
                    service
                        .stream(*pid)
                        .is_some_and(|es| es.stream_type == crate::carousel::DSMCC_SECTIONS)
                })
                .collect();
            DataComponents::of(&service, &data)
        }
        None if src.on_a_ts => {
            let video_pid = crate::input::demux(&src.input.url)
                .ok()
                .and_then(|d| d.stream(src.video.stream_index).map(|s| s.id()))
                .and_then(|id| u16::try_from(id).ok())
                .unwrap_or(0);
            crate::si::read_service(&src.input, video_pid, &[])
                .map(|service| DataComponents::of(&service, &[]))
                .unwrap_or_default()
        }
        None => DataComponents::default(),
    }
}

/// The master's [`DataComponents`], read off a recording that has not been
/// opened yet (the command line's `--master N`): the first map of the file
/// and every carousel it names.
pub fn data_components_at(path: &str) -> DataComponents {
    let Ok(input) = crate::input::Input::parse(path) else {
        return DataComponents::default();
    };
    match crate::si::read_service(&input, 0, &[]) {
        Ok(service) => {
            let data: Vec<u16> = service
                .streams
                .iter()
                .filter(|es| es.stream_type == crate::carousel::DSMCC_SECTIONS)
                .map(|es| es.pid)
                .collect();
            DataComponents::of(&service, &data)
        }
        Err(_) => DataComponents::default(),
    }
}

/// How a data coding is said in a note: the data_component_id, or "none".
fn coding_named(coding: &Option<Vec<u8>>) -> String {
    match coding.as_deref() {
        Some([a, b, rest @ ..]) => {
            let more: String = rest.iter().map(|b| format!("{b:02x}")).collect();
            format!("0x{a:02x}{b:02x} {more}").trim_end().to_string()
        }
        Some(_) => "a malformed one".to_string(),
        None => "none".to_string(),
    }
}

/// What a join's other recordings carry of their own data broadcast.
///
/// **Each recording's own carousel goes out over its own stretch of the
/// output.** Before, only the master's did, and a join of two halves of one
/// programme had pages behind the d button for the first half and none for
/// the second.
///
/// The rest of the account stays the master's: the file is one service, its
/// map, its name and its event are said once, and a receiver reads one map.
/// So a carousel off another recording goes out on the PID the master's map
/// names for **the same component** (ARIB finds a carousel by its component
/// tag, not its PID: 0x40 is the entry into it on every station sampled). A
/// component the master's map has no entry for is announced on the PID it
/// came on, with that recording's own description of it -- where that PID is
/// free in the output. Where it is not, it is left out and said so.
/// One reel's carried PIDs, as (in that recording, in the output), and the
/// PID that recording's clock is on.
type ReelCarry = (Vec<(u16, u16)>, u16);

#[derive(Default)]
struct ReelCarousels {
    /// Per reel: each PID carried, as (on in that recording, in the output),
    /// and the PID that recording's clock is on. `None` for the master and
    /// for a reel with nothing to carry.
    reels: Vec<Option<ReelCarry>>,
    /// The entries the output's map gains for components the master's has
    /// none for.
    announced: Vec<crate::si::ElementaryStream>,
}

fn reel_carousels(
    reels: &[Reel],
    master: usize,
    service: &crate::si::Service,
    data: &[u16],
    master_video_pid: u16,
    taken: &[u16],
    asked_outright: bool,
) -> ReelCarousels {
    let src = reels[master].src;
    // What each output PID is the carousel of, by component: the master's
    // own first, then whatever is announced for another recording.
    let mut known = DataComponents::of(service, data);
    let mut out = ReelCarousels::default();
    for (n, reel) in reels.iter().enumerate() {
        let rsrc = reel.src;
        if n == master {
            out.reels.push(None);
            continue;
        }
        // The very recording the master is -- the window joins a row onto
        // itself -- carries what the master does, on the same PIDs.
        if std::ptr::eq(rsrc, src) {
            out.reels.push((!data.is_empty()).then(|| {
                (
                    data.iter().map(|&p| (p, p)).collect(),
                    if service.pcr_pid > 0 {
                        service.pcr_pid
                    } else {
                        master_video_pid
                    },
                )
            }));
            continue;
        }
        let (own, maybe, video_pid) = match data_map_of(rsrc) {
            None => {
                out.reels.push(None);
                continue;
            }
            Some(Ok(m)) => m,
            Some(Err(e)) => {
                crate::say!(
                    "note: the data broadcast of {} is not carried: its own map could not be \
                     read ({e})",
                    rsrc.path
                );
                out.reels.push(None);
                continue;
            }
        };
        // Not under another recording's description of the same component,
        // and not without its entry. See [`DataComponents`] and
        // [`DataComponents::carry`]. A component of its own is announced
        // only on a PID nothing else in the output is on: not a stream of
        // the master's map (carried or not -- its entry would be read for
        // this one), not a stream the cut writes, not a table.
        let free = |pid: u16| {
            pid != service.pmt_pid && service.stream(pid).is_none() && !taken.contains(&pid)
        };
        let Carried { pairs, announced, taken: left, unnamed } =
            match known.carry(&own, &maybe, &free) {
                Carriage::Carried(c) => c,
                Carriage::Clash((pid, ours, theirs)) => {
                    crate::say!(
                        "note: the data broadcast of {} is not carried: its pid 0x{pid:04x} is \
                         coded otherwise ({}) than the same component already in the output \
                         ({}), whose description the output's map gives",
                        rsrc.path,
                        coding_named(&ours),
                        coding_named(&theirs)
                    );
                    out.reels.push(None);
                    continue;
                }
                Carriage::EntryTaken(pid) => {
                    crate::say!(
                        "note: the data broadcast of {} is not carried: the PID its entry \
                         (pid 0x{pid:04x}) would go out on is taken by another stream of the \
                         output, and its other components are reached only through it",
                        rsrc.path
                    );
                    out.reels.push(None);
                    continue;
                }
            };
        out.announced.extend(announced);
        for pid in left {
            crate::say!(
                "note: the data broadcast of {} on pid 0x{pid:04x} is not carried: the \
                 PID it would go out on is taken by another stream of the output",
                rsrc.path
            );
        }
        // As the master's own: said only where it was asked for outright.
        if unnamed && asked_outright && pairs.is_empty() {
            crate::say!(
                "note: the map {} opens on does not name its data broadcast as one -- a \
                 station takes it out of the map between programmes, and a recording that \
                 begins before one starts can open on a map without it. Nothing of it is \
                 carried.",
                rsrc.path
            );
        }
        let clock = if own.pcr_pid > 0 { own.pcr_pid } else { video_pid };
        out.reels.push((!pairs.is_empty()).then_some((pairs, clock)));
    }
    out
}

pub fn cut(src: &Source, plans: &[RangePlan], output: &str, opts: &CutOptions) -> Result<()> {
    cut_with_progress(src, plans, output, opts, None)
}

/// How long the sound takes to leave and to come back at each of a job's
/// range boundaries: one pair per range, in the order they are written.
///
/// A seam inside one recording gets [`CutOptions::audio_fade`] at both its
/// ends, which is one answer for the whole run and always was. A join
/// between two recordings gets that join's own two numbers -- the sound
/// leaving at the end of the clip before it, and coming back at the start of
/// the clip after -- because a join is two questions rather than one. A
/// programme that ends on its own theme wants a long way down and no way up
/// at all; two halves of a film want neither. See
/// [`crate::transition::Transition::fade_out`].
///
/// The two ends of the *output* are not seams and get nothing, which
/// [`crate::audio::fades_for`] settles from the range's place in the job
/// rather than from this table.
fn fade_lengths(
    reels: &[Reel],
    reel_plans: &[Vec<RangePlan>],
    opts: &CutOptions,
) -> Vec<(f64, f64)> {
    let mut out = Vec::with_capacity(reel_plans.iter().map(Vec::len).sum());
    for (n, plans) in reel_plans.iter().enumerate() {
        for k in 0..plans.len() {
            // The head of a reel's first range is the *previous* join's
            // answer: a transition belongs to the clip that gives way, so
            // what comes back at the start of this reel was asked for on the
            // one before it.
            let head = if k == 0 && n > 0 {
                reels[n - 1].after.fade_in
            } else {
                opts.audio_fade
            };
            let tail = if k + 1 == plans.len() && n + 1 < reel_plans.len() {
                reels[n].after.fade_out
            } else {
                opts.audio_fade
            };
            out.push((head, tail));
        }
    }
    out
}

/// What each reel gives way with, as written.
///
/// A reel's own setting, except on the reel written last: there is nothing
/// to give way to, so a crossing there becomes a fade to black. The
/// reference tool answers this the same way, and there is no other honest
/// answer: two pictures cannot be shown together where there is only one.
fn crossings_of(afters: &[crate::transition::Transition]) -> Vec<crate::transition::Transition> {
    use crate::transition::{Crossing, Shade};
    let last = afters.len().saturating_sub(1);
    afters
        .iter()
        .enumerate()
        .map(|(n, after)| {
            let mut t = after.clone();
            if n == last && t.kind.overlaps() {
                t.kind = Crossing::Fade(Shade::Black);
            }
            t
        })
        .collect()
}

/// What each junction really takes from the clip before it and from the clip
/// after it: `(before, after)` for the junction that follows reel `n`.
///
/// **At most half a range**, which is the most either of its ends may give
/// a transition: a transition longer than the clip it is joining is a
/// transition with nothing left to join. A range the planner found no
/// picture in -- a sliver left at the end of a recording -- has none to
/// give, and is not written at all; see [`ranges_with_transitions`].
///
/// **An overlapping crossing takes the same seconds from both**, because
/// they are the same seconds: the two clips are on screen together, and
/// what the clip before spends on the crossing is what the clip after gives
/// up at its head. Capped separately -- each end against half of its own
/// range -- the two come out different lengths as soon as one of the ranges
/// is short, and then the clip after either loses material the crossing
/// never showed or shows its first seconds twice. So the pair is held to
/// whichever end allows less, which is the answer the window previewing the
/// seam gives; see [`crate::crossview::Seam::takes`].
///
/// A fade is not a pair. Its two halves are written in place, each inside
/// its own range, and neither costs the other anything, so each is capped
/// on its own.
fn takes_at(
    plans: &[&[RangePlan]],
    crossings: &[crate::transition::Transition],
) -> Vec<(f64, f64)> {
    let room = |plan: Option<&RangePlan>| {
        plan.filter(|p| !p.segments.is_empty())
            .map_or(0.0, |p| ((p.t_out - p.t_in) / 2.0).max(0.0))
    };
    (0..plans.len())
        .map(|n| {
            let t = &crossings[n];
            let (want_before, want_after) = t.takes();
            let before = want_before.min(room(plans[n].last()));
            let after = want_after.min(room(plans.get(n + 1).and_then(|p| p.first())));
            let (taken, asked, given) = if t.kind.overlaps() {
                let both = before.min(after);
                ((both, both), want_before, both)
            } else {
                ((before, after), want_before + want_after, before + after)
            };
            // Said, not done silently: an 8 s wipe onto an 11.5 s clip came
            // out 5.77 s long and nothing told the person who asked for 8.
            // Not after the last reel, where there is no clip to join.
            if n + 1 < plans.len() && asked - given > 1e-3 {
                crate::note_once(if given > 1e-3 {
                    format!(
                        "note: the transition at join {} runs {given:.2} s, not the {asked:.2} s \
                         asked for: a transition takes at most half of the range on either side \
                         of it.",
                        n + 1
                    )
                } else {
                    format!(
                        "note: the transition at join {} is left out: the range beside it has no \
                         picture to give it.",
                        n + 1
                    )
                });
            }
            taken
        })
        .collect()
}

/// The instants inside each reel's ranges where a transition moves an end:
/// where the copy before a crossing now stops (`t_out` less what the crossing
/// takes) and where the copy after one now starts (`t_in` plus what it
/// takes). One list per reel, in the order of `plans`; `afters` is each
/// reel's [`Reel::after`].
///
/// **Measure these before the join is written** when the index did not
/// say where its points' leading pictures are ([`crate::Source::leading_known`]
/// false -- a disc's map, a container's table): hand each as `(t, t)` to
/// [`crate::index::refine_leading`]. The ends the caller asked for were
/// measured; these are seconds inside the range that nothing else reads,
/// and [`ranges_with_transitions`] plans a copy to end or begin on them.
/// Planned on a guess at a point's leading pictures, the copy before a 15 s
/// dissolve on a disc's clip ended a picture early and the one after a 20 s
/// one a picture late: a picture lost or shown twice, and the rest of the
/// join a frame out against its sound. This is the one place the instants
/// are worked out, so that what is measured is what is planned on.
pub fn transition_bounds(
    plans: &[&[RangePlan]],
    afters: &[crate::transition::Transition],
) -> Vec<Vec<f64>> {
    let crossings = crossings_of(afters);
    let takes = takes_at(plans, &crossings);
    (0..plans.len())
        .map(|n| {
            let mut at = Vec::new();
            if n > 0 && takes[n - 1].1 > 0.0 {
                if let Some(first) = plans[n].first() {
                    at.push(first.t_in + takes[n - 1].1);
                }
            }
            if takes[n].0 > 0.0 {
                if let Some(last) = plans[n].last() {
                    at.push(last.t_out - takes[n].0);
                }
            }
            at
        })
        .collect()
}

/// The ranges of every reel, with the transitions cut into them.
///
/// **A transition is a stretch of a range, not a range of its own.** The
/// sound is cut against the range -- one boundary decision per end, one
/// anchor per range -- and a range split in two to make room for a fade
/// would put a seam in the sound where the picture has none. So the range
/// keeps its bounds and gains a segment: what is left of it is planned as
/// usual and the transition's own seconds are written afresh after it, or
/// before it.
///
/// The two exceptions are the two ends of an overlapping crossing, where the
/// range really does lose those seconds. The clip after a dissolve gives up
/// its first `seconds` -- they are on screen during the crossing, written by
/// the crossing -- so its range starts that much later, sound and all. The
/// clip before gives up nothing: its pictures are consumed by the crossing
/// but its sound plays through it, which is what keeps the sound in step
/// with the pictures on either side. See [`crate::transition`].
fn ranges_with_transitions(
    reels: &[Reel],
    master: usize,
    fits: &[crate::conform::Fit],
    opts: &CutOptions,
) -> Vec<Vec<RangePlan>> {
    use crate::transition::Crossing;
    let afters: Vec<crate::transition::Transition> =
        reels.iter().map(|r| r.after.clone()).collect();
    let crossings = crossings_of(&afters);
    let crossing = |n: usize| crossings[n].clone();
    let plans: Vec<&[RangePlan]> = reels.iter().map(|r| r.plans).collect();
    let takes_at = takes_at(&plans, &crossings);
    // The output's frame, which a stretch written afresh -- a crossing -- is
    // laid out on.
    let step = reels
        .get(master)
        .map_or(0.0, |r| conformed::crossing_step(&r.src.video));
    // Whether a reel written afresh keeps its own instants; see
    // `cut_conform::pictures_afresh`.
    let own_instants = reels
        .get(master)
        .is_some_and(|r| conformed::own_instants(&r.src.video));
    // A constant-rate master of stills, whose crossings stop where they do
    // rather than at a frame of seconds past it: see `stills_master` in
    // `cut_conform::pictures_afresh`.
    let stills_master = !own_instants
        && reels.get(master).is_some_and(|r| comes_as_stills(&r.src.video));
    // How much of the clip after each overlapping crossing the crossing
    // really showed: the clip before's last pictures from where its body
    // ended, which is on a picture and so up to a frame more than was asked
    // for -- in its seconds, and in the frames it was written as, the last
    // of which shows the picture this clip had on screen that far in. Set by
    // each reel for the one after it.
    let mut given: Option<(f64, i64)> = None;
    reels
        .iter()
        .enumerate()
        .map(|(n, reel)| {
            let head_given = given.take();
            // What the reel before this one gives way with, which is what
            // takes from this reel's head. The first reel has nothing in
            // front of it.
            let head = if n > 0 {
                crossing(n - 1)
            } else {
                Default::default()
            };
            let tail = crossing(n);
            let mut out = Vec::with_capacity(reel.plans.len());
            for (k, plan) in reel.plans.iter().enumerate() {
                let first = k == 0;
                let last_range = k + 1 == reel.plans.len();
                // How much of this range each end gives up, worked out
                // once per junction above so that the two sides of one
                // crossing agree. A range in the middle of a reel has a
                // transition at neither end.
                let take_head = if first && n > 0 { takes_at[n - 1].1 } else { 0.0 };
                let take_tail = if last_range { takes_at[n].0 } else { 0.0 };
                // **A range no transition touches is the range the caller
                // planned.** Re-planning it here would answer with this
                // file's idea of the planner's settings rather than the
                // caller's -- the open-GOP rule, the clean joins, the
                // shortest copy worth making -- and a run with no
                // transition in it would come out planned differently from
                // the plan it was shown.
                //
                // Nor is one the planner found empty -- shorter than a
                // picture, as a sliver a cut leaves at a recording's end is.
                // Written afresh as a range of its own, the picture before it
                // was put in again for it, or, where the sliver was thinner
                // than a coarse clock's slack, the whole run stopped with
                // `no pictures decoded`; the same recording as the master
                // writes nothing there. See [`crate::plan::reencode_range`].
                if take_head <= 0.0 && take_tail <= 0.0 {
                    out.push(if fits[n].video && !plan.segments.is_empty() {
                        crate::plan::reencode_range(&reel.src.points, plan.t_in, plan.t_out)
                    } else {
                        plan.clone()
                    });
                    continue;
                }
                // Where the pictures of this range begin. An overlapping
                // crossing has already shown its first seconds, so the range
                // itself starts later -- sound with it.
                let overlapped_head = take_head > 0.0 && head.kind.overlaps();
                let t_in = if overlapped_head {
                    match head_given {
                        // On the first picture of this clip that the
                        // crossing did not show: the first to begin after the
                        // one on screen at its last frame, read off the
                        // pictures, as a bound. Worked out from the seconds
                        // the crossing took, it was a picture out wherever
                        // this clip's own pictures were not where those
                        // seconds said: on a field point in the middle of a
                        // picture under pulldown (shown twice), or past one
                        // where the range opened part-way into a picture (the
                        // crossing opens on the picture on screen there, and
                        // one picture was lost).
                        Some((given, shown)) if !fits[n].video => {
                            let read = (shown > 0).then(|| {
                                crate::plan::picture_after(
                                    reel.src,
                                    plan.t_in + (shown - 1) as f64 * step,
                                    conformed::far_slack(reel.src.video.time_base, step),
                                )
                            })
                            .flatten();
                            // Where the pictures could not be read (a DVD's
                            // reference pictures carry no time), on the
                            // frames the crossing read this clip on, as the
                            // arm below: `given` is the clip before's seconds,
                            // on its pictures, up to a coarse clock's slack
                            // more than those frames, and from it the clip
                            // resumed a picture late (a remuxed .mkv whose
                            // head read failed, after a half-second slide:
                            // its picture 15 never shown).
                            read.unwrap_or_else(|| {
                                let resume = if shown > 0 {
                                    plan.t_in + shown as f64 * step
                                } else {
                                    plan.t_in + given
                                };
                                crate::plan::on_a_picture(
                                    &reel.src.video,
                                    reel.src.duration,
                                    &reel.src.points,
                                    resume,
                                )
                            })
                        }
                        // Written afresh on the output's frames, on the one
                        // after the crossing's last: the clip resumes on the
                        // instant it would have reached with no crossing.
                        // On a master of stills, after the stretch the crossing
                        // really took, which its last frame stops at.
                        Some((given, shown)) if shown > 0 && stills_master => {
                            plan.t_in + (shown as f64 * step).min(given)
                        }
                        Some((_, shown)) if shown > 0 => plan.t_in + shown as f64 * step,
                        Some((given, _)) => plan.t_in + given,
                        None => plan.t_in + take_head,
                    }
                } else {
                    plan.t_in
                };
                // And where they end. A crossing shows this range's last
                // seconds as part of itself; a fade writes them afresh in
                // place. Either way the range keeps its own `t_out`, which
                // is what the sound is cut against.
                let mut body_end = plan.t_out - take_tail;
                // On the picture there, so that the body and the transition
                // after it do not both write it; see
                // [`crate::plan::on_screen_at`]; a reel written afresh, on
                // the output's frames (below). Where the
                // pictures are off any grid -- pulldown, a variable rate --
                // the picture is read off them; see
                // [`crate::plan::pictures_off_the_grid`]. And the same for the
                // end of a fade's tinted head, where the body after it opens.
                //
                // **Not further back than two seconds.** The picture on screen
                // is looked for within two frames of the average, and a slide
                // show's average is a minute: a one-second dissolve after a
                // range ending 49 s into a picture began where that picture
                // did and ran for 50 s, and the phone clip joined after it
                // was seen only inside that crossing: 49 of its 875 pictures.
                // The crossing now begins where it was asked to, inside the
                // picture, which stands until then. A recording
                // averaging a picture a second or more is looked at as it
                // always was: two of its frames are two seconds or less.
                let reach = 2.0 * reel.src.video.frame_duration().min(1.0);
                let on_screen = |t: f64| {
                    crate::plan::pictures_off_the_grid(&reel.src.video)
                        .then(|| crate::plan::picture_on_screen(reel.src, t))
                        .flatten()
                        .map(|p| if t - p > reach { t } else { p })
                        .unwrap_or_else(|| {
                            crate::plan::on_screen_at(&reel.src.video, &reel.src.points, t)
                        })
                };
                // How near the end of a stretch written afresh an instant
                // can come and still have a frame laid there; see
                // `cut_conform::pictures_afresh`.
                let slack = conformed::far_slack(reel.src.video.time_base, step);
                // A reel written afresh is laid out on the output's frames,
                // counted off from each segment's own start (see
                // `cut_conform::pictures_afresh`), so its segments meet only
                // where each one ends on a frame of the one before: an end
                // between two of them had the segment before lay a frame
                // short of it and the one after open a frame at it, and the
                // picture on screen there was written by both (an x264 clip
                // written into an HEVC master, a 2.2 s slide: its picture
                // 161 twice where the body met the crossing). So its bounds
                // go to the first frame at or after them -- unless that
                // leaves nothing of the range for the transition.
                let on_the_frames = |from: f64, t: f64| -> f64 {
                    // Counted off from where the segment's pictures begin,
                    // which is never before the recording's first: see
                    // [`crate::plan::reencode_range`].
                    let from = from.max(reel.src.points.first().map_or(from, |p| p.time));
                    if !(step.is_finite() && step > 0.0 && from.is_finite() && t.is_finite()) {
                        return t;
                    }
                    let mut k = 0i64;
                    while from + k as f64 * step < t - slack {
                        k += 1;
                    }
                    let at = from + k as f64 * step;
                    if at < plan.t_out - slack { at } else { t }
                };
                let tinted_head = take_head > 0.0 && !head.kind.overlaps();
                let body_start = if tinted_head {
                    let moved = if fits[n].video {
                        on_the_frames(t_in, t_in + take_head)
                    } else {
                        on_screen(t_in + take_head)
                    };
                    // Not onto the range's own first picture: a head that
                    // ends where it begins lays no frame, and the whole run
                    // stopped on it with `no pictures decoded` (one picture
                    // kept between two fades -- its fade-in ends inside it).
                    // Left where it was asked to end, the head is that
                    // picture, as it was before bounds were put on pictures.
                    //
                    // On a master of stills, a whole number of its fields
                    // and one at the least: a head shorter than that was laid
                    // as one field all the same, and the body after it opened
                    // on the picture's start again, every slide of the reel
                    // half a picture behind its sound (a slide show of 5 s a
                    // picture faded into itself: 2.5 s). See `stills_master`
                    // in `cut_conform::pictures_afresh`.
                    let fields = |take: f64| {
                        let unit = Grid::of(reel.src).unit();
                        let at = t_in + (take / unit).round().max(1.0) * unit;
                        if unit > 0.0 && at < plan.t_out - slack { at } else { t_in + take }
                    };
                    if moved > t_in + slack {
                        moved
                    } else if stills_master {
                        fields(take_head)
                    } else {
                        t_in + take_head
                    }
                } else {
                    t_in
                };
                if take_tail > 0.0 {
                    // Not into a master whose pictures vary, where a reel
                    // written afresh keeps its pictures at their own
                    // instants (see `cut_conform::pictures_afresh`) as a
                    // reel of the master's shape does: there a body ended
                    // on the output's frames stopped part-way into a
                    // picture, which stood for a sliver and opened the
                    // crossing again.
                    body_end = if fits[n].video && !own_instants {
                        on_the_frames(body_start, body_end)
                    } else {
                        on_screen(body_end)
                    };
                    // Never before where the body opens. A range given whole
                    // to the transitions at its two ends -- a short clip
                    // between two crossings, each taking half of it -- has
                    // its head shown up to the picture this range resumes
                    // after, which can be a picture past the one on screen
                    // where the tail's transition was asked to begin, and the
                    // tail opened on that picture again (a 2 s clip between
                    // two 1.5 s dissolves: its picture 30 twice). Unless
                    // that leaves the tail no frame to lay: a crossing of
                    // nothing stops the whole run (`no pictures decoded`,
                    // a two-picture clip between two dissolves, both shown
                    // by the first), where a picture shown again does not.
                    if body_end < body_start && body_start < plan.t_out - slack {
                        body_end = body_start;
                    }
                }
                let mut segments = Vec::new();
                if tinted_head {
                    segments.push(Segment {
                        kind: SegmentKind::Reencode,
                        start: t_in,
                        end: body_start,
                        frames: 0,
                        copy_until: None,
                        seek_from: seek_back(&reel.src.points, t_in),
                        retouch: match head.kind {
                            Crossing::Fade(shade) => Some(crate::plan::Retouch::Tint {
                                shade,
                                going_in: false,
                                easing: head.easing,
                            }),
                            _ => None,
                        },
                    });
                }
                if body_end > body_start {
                    let body = if fits[n].video {
                        crate::plan::reencode_range(&reel.src.points, body_start, body_end)
                    } else {
                        let mut body = crate::plan::plan_range(
                            &reel.src.video,
                            reel.src.duration,
                            &reel.src.points,
                            body_start,
                            body_end,
                            &opts.plan,
                        );
                        // What [`crate::plan::plan_on`] does to every range
                        // it plans, done here too: without it the clean
                        // joins asked for held everywhere but at the ranges
                        // a transition touches.
                        crate::plan::clean_the_join(reel.src, &mut body, &opts.plan);
                        body
                    };
                    // The body is planned against its own bounds and can open
                    // or close up to half a frame either side of them -- on
                    // the entry point it found rather than the instant it was
                    // asked for. The fade before it and the transition after
                    // it are fitted to where it really begins and ends: left
                    // at the instants asked for, the picture and the frame of
                    // sound in between were written by both, or by neither.
                    let fd = reel.src.video.frame_duration();
                    if tinted_head {
                        if let (Some(head), Some(first)) =
                            (segments.last_mut(), body.segments.first())
                        {
                            if (first.start - head.end).abs() < fd && first.start > head.start {
                                head.end = first.start;
                            }
                        }
                    }
                    segments.extend(body.segments);
                    if take_tail > 0.0 {
                        if let Some(last) = segments.last() {
                            if (last.end - body_end).abs() < fd && last.end < plan.t_out {
                                body_end = last.end;
                            }
                        }
                    }
                }
                if take_tail > 0.0 && tail.kind.overlaps() {
                    given = Some((
                        plan.t_out - body_end,
                        conformed::instants(reel.src, step, body_end, plan.t_out),
                    ));
                }
                // Where the range's pictures really begin, for the sound to be
                // anchored on, as [`crate::plan::plan_range`] reports it.
                let t_in = if tinted_head {
                    t_in
                } else {
                    segments.first().map_or(t_in, |s| s.start)
                };
                if take_tail > 0.0 {
                    segments.push(Segment {
                        kind: SegmentKind::Reencode,
                        start: body_end,
                        end: plan.t_out,
                        frames: 0,
                        copy_until: None,
                        seek_from: seek_back(&reel.src.points, body_end),
                        retouch: Some(match tail.kind {
                            Crossing::Fade(shade) => crate::plan::Retouch::Tint {
                                shade,
                                going_in: true,
                                easing: tail.easing,
                            },
                            kind => crate::plan::Retouch::Cross {
                                kind,
                                easing: tail.easing,
                                // Where the next reel's own pictures start,
                                // which is the beginning of its first range.
                                theirs: reels
                                    .get(n + 1)
                                    .and_then(|r| r.plans.first())
                                    .map_or(0.0, |p| p.t_in),
                            },
                        }),
                    });
                }
                out.push(RangePlan {
                    t_in,
                    t_out: plan.t_out,
                    segments,
                });
            }
            if !fits[n].video {
                open_the_reel(reel.src, &mut out, &opts.plan, n > 0);
            }
            out
        })
        .collect()
}

/// Re-encode the head of a joined H.264 recording that opens its copy on a
/// picture that restarts nothing.
///
/// **A copy can only open on a recovery point where what comes before it is
/// its own recording.** An H.264 picture states only the low bits of where
/// it is shown, read against the reference picture decoded before it, and a
/// recorder's own disc has no IDR anywhere to reset that: every entry point
/// is an I picture with a recovery point. Inside one recording the bits
/// carry on from the picture before, and a re-encoded head in front of a copy
/// is moved along to meet them (see [`poc_seam`]). The second recording of a
/// join, copied from its first picture, follows the *first* recording's last
/// pictures instead -- another count, often another width of the field -- and
/// where its low bits read as a step back the decoder took the copy's first
/// second for pictures already shown and dropped them: 32 of 182 frames of a
/// recorder's clip joined onto itself, and the same after a dissolve, whose
/// re-encoded stretch belongs to the reel before and hands this one nothing.
///
/// So the reel opens the way a cut opens part-way into a recording: on a head
/// re-encoded up to its next entry point, which starts with an IDR of its own,
/// and from there on the copy, which [`poc_seam`] joins to the head. A reel
/// that opens on an IDR -- any x264 file, and most of what a camera or a
/// phone writes -- restarts the count itself and is left exactly as planned.
///
/// **And so does every range of one recording whose copy follows a copy.**
/// A range that opens on an entry point and comes after a range that ended
/// on one has nothing re-encoded between the two copies, and its first
/// picture is read against the last of the range before -- seconds earlier
/// in the same recording, which is the same mismatch: a recorder's clip cut
/// on two of its entry points kept 56 of 108 pictures, and an x264 file whose
/// entry points are not IDRs had 58 of 88 come out in the wrong place. Where
/// the copy before stopped on the very picture this one opens on, the two are
/// one stretch of the recording, the count carries on, and nothing changes.
/// A range that opens on a re-encode is joined to whatever came before by
/// that re-encode's own IDR, and a copy after a re-encoded stretch of its own
/// recording is [`poc_seam`]'s.
///
/// `joined` is whether the reel follows another in the output -- every reel
/// of a join but the first. Every caller that plans a cut or a join again
/// (the check after it) asks this of the plans the same way, so that the
/// pictures re-encoded here are not held to coming back as copies.
///
/// HEVC is answered in the copy itself: its clean random access is rewritten
/// as a broken link, which restarts the count and is what the format provides
/// for a splice (see [`broken_link`] and [`after_a_copy`]). Other codecs
/// carry no such count.
pub fn open_the_reel(
    src: &Source,
    plans: &mut [RangePlan],
    opts: &crate::plan::PlanOptions,
    joined: bool,
) {
    if src.video.codec != "h264" {
        return;
    }
    // The segment written last before each range, in this reel; `None`
    // before its first range that writes anything.
    let mut before: Option<(SegmentKind, Option<f64>)> = None;
    for plan in plans.iter_mut() {
        let Some(first) = plan.segments.first() else { continue };
        let opens = match before {
            None => joined,
            Some(last) => after_a_copy(src, last, first),
        };
        if opens {
            open_on_entry(src, plan, opts);
        }
        before = plan.segments.last().map(|s| (s.kind, s.copy_until));
    }
}

/// Whether a range's first segment is a copy that does not carry on from the
/// copy written just before it -- `last` being that one's kind and where it
/// stopped. See [`open_the_reel`].
fn after_a_copy(src: &Source, last: (SegmentKind, Option<f64>), next: &Segment) -> bool {
    let eps = src.video.frame_duration() / 2.0;
    // **A recorder's seam is not the same stretch, however the two copies
    // meet.** The copy before it stops at the seam's byte, and the one after
    // opens on the next stretch's first entry point -- the very picture the
    // one before was planned to stop on, so the two looked like one stretch
    // read on. They are not: the decoder was handed the end of one recording
    // and the leading pictures of another, and where the stretch before ended
    // on a damaged picture (a lone field, which a recorder writes where the
    // broadcast broke up) it kept the wrong references for the next GOPs --
    // 41 and 58 pictures of two recorder titles came out missing or wrong
    // after a seam a range ran across.
    let at_a_seam = || {
        src.joins.iter().any(|j| {
            src.points
                .iter()
                .find(|p| p.time >= j.time - eps)
                .is_some_and(|p| (p.time - next.start).abs() < eps)
        })
    };
    last.0 == SegmentKind::Copy
        && next.kind == SegmentKind::Copy
        && (!last.1.is_some_and(|until| (until - next.start).abs() < eps) || at_a_seam())
}

/// A range's opening copy, re-encoded up to the next entry point a copy can
/// open on, where it does not open on an IDR. See [`open_the_reel`].
fn open_on_entry(src: &Source, plan: &mut RangePlan, opts: &crate::plan::PlanOptions) {
    let first = &plan.segments[0];
    if first.kind != SegmentKind::Copy {
        return;
    }
    let start = first.start;
    // Read rather than assumed, and only an answer of "it is clean" leaves
    // the copy as it was: a picture that could not be read is re-encoded, as
    // `clean_start` judges a misread unclean.
    if crate::plan::clean_start(src, start, start).is_some() {
        return;
    }
    let fd = src.video.frame_duration();
    let eps = fd / 2.0;
    let end = first.end;
    let min_copy = opts.min_copy.unwrap_or_else(|| (2.0 * fd).max(0.5));
    // The next entry point a copy may open on, as [`crate::plan::plan_range`]
    // chooses one, with what the copy is worth left after it.
    let next = src
        .points
        .iter()
        .filter(|p| opts.allow_open_gop || !p.open_gop())
        .find(|p| p.time > start + eps && (!p.open_gop() || p.droppable))
        .map(|p| p.time)
        .filter(|&t| end - t >= min_copy);
    let total = first.frames;
    match next {
        Some(at) => {
            let frames = (((at - start) / fd).round().max(0.0) as usize).min(total);
            let head = Segment {
                kind: SegmentKind::Reencode,
                start,
                end: at,
                frames,
                copy_until: None,
                seek_from: seek_back(&src.points, start),
                retouch: None,
            };
            let copy = &mut plan.segments[0];
            copy.start = at;
            copy.seek_from = at;
            copy.frames = total - frames;
            plan.segments.insert(0, head);
        }
        // No entry point a copy is worth opening on: the stretch is written
        // afresh whole, as the planner writes one too short to copy.
        None => {
            let copy = &mut plan.segments[0];
            copy.kind = SegmentKind::Reencode;
            copy.copy_until = None;
            copy.seek_from = seek_back(&src.points, start);
        }
    }
}

/// An entry point far enough before `target` to decode into it cleanly. The
/// planner's own answer, for the segments built above it.
fn seek_back(points: &[crate::AccessPoint], target: f64) -> f64 {
    let earlier: Vec<f64> = points
        .iter()
        .filter(|p| p.time <= target + 1e-6)
        .map(|p| p.time)
        .collect();
    match earlier.len() {
        0 => 0.0,
        n => earlier[n.saturating_sub(3)],
    }
}

/// How many reference frames x264 keeps when it is not told: its `medium`
/// preset's, which is the one a seam is written at.
const X264_REFS: i64 = 3;

/// The most reference frames an H.264 seam may keep in front of the copy
/// that opens at `at`, if that copy is to be read on from the seam.
///
/// A copy that opens on an IDR starts the decoder's memory afresh, and the
/// seam in front of it may be whatever the encoder likes. One that opens on
/// any other picture -- an x264 file with no IDR entry points, a recorder's
/// recovery point -- is decoded on from the seam, and its sequence header,
/// restated at that picture, says how many frames it keeps. A head written
/// with x264's three in front of a copy whose header says two changed the
/// size of the decoder's memory in the middle of a sequence: libav carried
/// on, `ffmpeg` warned about it, and a stricter decoder need not do either.
///
/// Read off the copy's first picture, as [`crate::plan::clean_start`] reads
/// it, or -- where the picture restates none -- off the header in force
/// there: the sets in force in a transport stream, the track's record in an
/// `.mp4`. `None` -- what x264 likes, as before -- for an IDR, for anything
/// but H.264, and wherever the picture or its header could not be read.
fn refs_before(src: &Source, at: f64) -> Option<i64> {
    if src.video.codec != "h264" {
        return None;
    }
    let eps = src.video.frame_duration() / 2.0;
    let mut ictx = crate::input::demux(&src.input.url).ok()?;
    let idx = src.video.stream_index;
    crate::input::keep_only(&mut ictx, &[idx]);
    if crate::index::seek_to_entry(&mut ictx, src, at).is_none() {
        let target = ((at + src.start_time) * ff::ffi::AV_TIME_BASE as f64) as i64;
        ictx.seek(target, ..target).ok()?;
    }
    let tb = src.video.time_base;
    // The track's record: the sets an `.mp4` keeps there, or those a
    // transport stream opened with.
    let params = ictx.stream(idx)?.parameters();
    let record = match src.video.framing {
        NalFraming::AnnexB => record_sets_of(&params),
        NalFraming::Length(_) => {
            let extradata = unsafe {
                let p = params.as_ptr();
                if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
                    Vec::new()
                } else {
                    std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize)
                        .to_vec()
                }
            };
            crate::bitstream::parameter_sets("h264", &extradata)
        }
    };
    for (stream, packet) in ictx.read_packets() {
        if stream.index() != idx {
            continue;
        }
        let Some(pts) = packet.pts() else { continue };
        let t = pts as f64 * tb - src.start_time;
        if t > at + eps {
            return None;
        }
        if (t - at).abs() <= eps && packet.is_key() {
            let data = packet.data()?;
            let framing = src.video.framing;
            let nals = crate::bitstream::nal_payloads(data, framing);
            if nals.iter().any(|n| n.first().is_some_and(|b| b & 0x1F == 7)) {
                return poc_seam::restated_refs(data, framing);
            }
            // **A key picture with no header of its own is decoded by the
            // one in force there**, and that is what the copy restates in
            // front of it (see [`with_record_sets`]; an `.mp4`'s record goes
            // in front of every copied key). Read as "no header", an x264
            // `ref=1` open-GOP file remuxed into a `.ts` had its seam written
            // with x264's three in front of a copy whose header says two:
            // "number of reference frames (0+3) exceeds max (2)".
            let sets = match framing {
                NalFraming::AnnexB => match u64::try_from(packet.position()) {
                    Ok(byte) => sets_in_force(src, byte, 0, &record),
                    Err(_) => record.clone(),
                },
                NalFraming::Length(_) => record.clone(),
            };
            // The sets, then the picture's own units, in start codes.
            let mut unit = Vec::new();
            let sequence = sets.iter().filter(|s| s.first().is_some_and(|b| b & 0x1F == 7));
            for nal in sequence.map(Vec::as_slice).chain(nals.iter().copied()) {
                unit.extend_from_slice(&[0, 0, 0, 1]);
                unit.extend_from_slice(nal);
            }
            return poc_seam::restated_refs(&unit, NalFraming::AnnexB);
        }
    }
    None
}

/// Whether a sound track has anything in the ranges being kept.
///
/// Looked for at three places in each range -- its start, its middle and
/// near its end -- a few seconds at each, with the pictures kept to say when
/// the few seconds are up. A track that is sounding is found at the first
/// of them within a frame; one that is not there costs three short reads a
/// range. Any error is taken as "heard": this only ever leaves a track out
/// on positive evidence that it is empty.
fn heard_in(src: &Source, stream_index: usize, plans: &[RangePlan]) -> bool {
    const LOOK: f64 = 4.0;
    let Ok(mut ictx) = crate::input::demux(&src.input.url) else {
        return true;
    };
    for plan in plans {
        let (a, b) = (plan.t_in, plan.t_out);
        if b <= a {
            continue;
        }
        for at in [a, (a + b) / 2.0, (b - LOOK).max(a)] {
            crate::input::keep_everything(&mut ictx);
            let landing = ((at - 1.0).max(0.0) + src.start_time) * ff::ffi::AV_TIME_BASE as f64;
            let target = landing as i64;
            if ictx.seek(target, ..target).is_err() {
                return true;
            }
            crate::input::keep_with_pictures(&mut ictx, &[stream_index]);
            let mut packets = ictx.read_packets();
            for (stream, packet) in packets.by_ref() {
                let Some(t) = crate::input::packet_time(&stream, &packet, src.start_time) else {
                    continue;
                };
                if stream.index() == stream_index {
                    // Inside the range itself, by the middle of the frame:
                    // what a cut writes of a frame across either end. Taken
                    // from a second either side, a track that stopped with
                    // the programme before was "heard" in a range opening
                    // within a second of where it stopped, nothing of it was
                    // written, and the check at the end refused the whole
                    // cut for it after writing all of it.
                    //
                    // And by its start, not its middle: a track with nothing
                    // written yet opens only on a frame that starts inside the
                    // range (`min_start` in [`take_audio`]; the copy and the
                    // smart path alike). A track that stopped with its last
                    // frame across the range's start -- begun before it, its
                    // middle after -- was "heard" by the middle, not one frame
                    // of it was written, and the check at the end refused the
                    // cut all the same. A re-encoded track writes from any
                    // frame overlapping the range, so this is never more than
                    // what it writes either.
                    if t >= a && t < b {
                        return true;
                    }
                    continue;
                }
                if t > at + LOOK {
                    break;
                }
            }
            // A read that failed is not evidence of an empty track.
            if packets.finished().is_err() {
                return true;
            }
        }
    }
    false
}

/// An HEVC access unit that opens on a clean random access, rewritten to open
/// on a broken link: each CRA slice (type 21) becomes BLA_W_LP (16), with
/// `no_output_of_prior_pics_flag` cleared so that the pictures of the
/// recording before are still shown. `None` where there is no CRA to rewrite
/// -- an IDR, which restarts everything itself -- or the NALs cannot be told
/// apart.
///
/// Only the header's first byte and one bit of the byte after the header
/// change. Neither comes out zero -- the header byte holds the type, and the
/// slice byte keeps either its first-slice flag or the start of its picture
/// parameter set number (short of a set numbered 63) -- so the escaping of
/// the slice is untouched.
fn broken_link(data: &[u8], framing: NalFraming) -> Option<Vec<u8>> {
    if crate::bitstream::starts_a_sequence(data, "hevc", framing) {
        return None;
    }
    // Where each NAL's header begins.
    let mut heads = Vec::new();
    match framing {
        NalFraming::Length(n) => {
            if n == 0 || n > 4 {
                return None;
            }
            let mut i = 0usize;
            while i < data.len() {
                let len = data.get(i..i + n)?.iter().fold(0usize, |a, &b| (a << 8) | b as usize);
                i += n;
                let end = i.checked_add(len).filter(|&e| e <= data.len())?;
                heads.push(i);
                i = end;
            }
        }
        NalFraming::AnnexB => {
            let mut i = 0usize;
            while i + 3 <= data.len() {
                if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
                    heads.push(i + 3);
                    i += 3;
                } else {
                    i += 1;
                }
            }
        }
    }
    let mut out = data.to_vec();
    let mut any = false;
    for at in heads {
        let (Some(&b0), Some(_), Some(&b2)) = (out.get(at), out.get(at + 1), out.get(at + 2)) else {
            continue;
        };
        if (b0 >> 1) & 0x3F != 21 {
            continue;
        }
        out[at] = (b0 & 0x81) | (16 << 1);
        // first_slice_segment_in_pic_flag, then no_output_of_prior_pics_flag.
        out[at + 2] = b2 & !0x40;
        any = true;
    }
    any.then_some(out)
}

/// How a recording joined onto the master has its copied pictures framed
/// for the output, given how the master's are (see where `reframe` and
/// `unframe` are worked out in the writer).
///
/// Into a container that keeps lengths -- the master's `reframe` is set --
/// the reel is rewritten to the master's length size, whatever it arrived
/// in, with its own parameter sets in front of each key picture: the tag is
/// `avc3`/`hev1`, which lets them differ from the master's. Anywhere else
/// the output is start codes, and a reel that carries lengths is unframed
/// with its own sets, as the master would be.
fn framing_for(
    rsrc: &Source,
    master: Option<&Reframe>,
) -> Result<(Option<Reframe>, Option<Unframe>)> {
    if !matches!(rsrc.video.codec.as_str(), "h264" | "hevc") {
        return Ok((None, None));
    }
    let extradata = {
        let (ictx, index) = open_input(&rsrc.input.url)?;
        let params = ictx
            .stream(index)
            .ok_or_else(|| anyhow!("{}: the video stream went away", rsrc.path))?
            .parameters();
        unsafe {
            let p = params.as_ptr();
            if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize).to_vec()
            }
        }
    };
    let sets = parameter_sets(&rsrc.video.codec, &extradata);
    Ok(match (master, rsrc.video.framing) {
        (Some(m), from) => (
            Some(Reframe {
                nal_length: m.nal_length,
                // A transport stream's sets are in its pictures already.
                sets: if sets.is_empty() && from != NalFraming::AnnexB {
                    m.sets.clone()
                } else {
                    sets
                },
                from,
            }),
            None,
        ),
        (None, NalFraming::Length(n)) => (None, Some(Unframe { nal_length: n, sets })),
        (None, NalFraming::AnnexB) => (None, None),
    })
}

/// One recording's contribution to an output, and its own kept ranges.
///
/// **A cut of one recording is a join of one reel**, which is how this
/// arrived: the ranges of a single file were already being laid end to end
/// on one output timeline, each anchored to the instant its own pictures
/// start, so that an error at one seam cannot reach the next. Ranges from
/// *different* files ask nothing more of that machinery than ranges from the
/// same one -- every segment opens the file it reads for itself, and always
/// did.
///
/// What is new is everything the output has only one of. A stream is
/// declared before the first packet is written and cannot be taken back, so
/// one reel is the master and the file is its shape: its size, its rate, its
/// codec, its sound tracks, its tables. Every other reel either matches the
/// master and is copied, or does not and is written afresh. See
/// [`crate::conform`], which is where that is decided.
pub struct Reel<'a> {
    pub src: &'a Source,
    pub plans: &'a [RangePlan],
    /// What happens where this reel gives way to the next.
    ///
    /// On the reel written last there is nothing to give way to, so
    /// anything but a fade becomes one -- to black, at the end of the file.
    /// See [`crate::transition`].
    pub after: crate::transition::Transition,
}

/// Write several recordings into one file, one after another.
///
/// `master` indexes the reel whose shape the output takes. Out of range is
/// not an error worth failing a run over -- the first reel is the answer
/// nobody has to think about, and it is what a list with no master chosen
/// means.
pub fn join(reels: &[Reel], master: usize, output: &str, opts: &CutOptions) -> Result<()> {
    join_with_progress(reels, master, output, opts, None)
}

/// As [`join`], reporting how far along it is. See [`cut_with_progress`] for
/// what a failed run leaves behind.
pub fn join_with_progress(
    reels: &[Reel],
    master: usize,
    output: &str,
    opts: &CutOptions,
    progress: Option<Report>,
) -> Result<()> {
    // Before anything is created: see [`crate::input::Input::refuse_as_output`].
    crate::init()?;
    crate::input::refuse_url_output(output)?;
    for reel in reels {
        reel.src.input.refuse_as_output(output)?;
        // The still laid over a crossing is read only once that crossing is
        // written, by which time the output has been created over it.
        if let Some(image) = reel.after.overlay.as_deref() {
            if crate::input::same_file(std::path::Path::new(image), std::path::Path::new(output)) {
                bail!("{output} is the image laid over a crossing; writing there would destroy it");
            }
        }
    }
    // An empty file is ours as well: it is how a disc's number is held
    // before the cut is written into it (see `bdav::prepare`).
    let ours = std::fs::metadata(output).map_or(true, |m| m.len() == 0);
    // A panic on the way is a failed cut as much as an error is, and leaves
    // the same half-written file behind -- so it is let through only once
    // that file is gone. By then the output context has been dropped on the
    // way out, which is what lets Windows remove it.
    let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let master = master.min(reels.len().saturating_sub(1));
        let progress: Option<SharedReport> =
            progress.map(std::sync::Arc::from);
        let run = |reels: &[Reel], opts: &CutOptions| {
            let report = progress.clone().map(|f| {
                Box::new(move |p, job, pass| f(p, job, pass)) as Report
            });
            cut_into(reels, master, output, opts, report)
        };
        let first = run(reels, opts);
        if !first.as_ref().err().is_some_and(|e| e.is::<crate::av1_mp4::Changed>()) {
            return first;
        }
        // Only the MP4 writer can raise Changed. The failed context has
        // closed before this retry, including on Windows. Matroska/WebM
        // never enter the guard and retain their existing rendering policy.
        crate::say!(
            "note: an AV1 configuration change cannot share MP4's single sample description. \
             The entire selected video is re-encoded with one configuration."
        );
        crate::say!(
            "note: the copy figures above describe the discarded plan; \
             this retry copies no video (0%). Audio and subtitle modes are unchanged."
        );
        let full: Vec<Vec<RangePlan>> = reels.iter().map(|r| {
            r.plans.iter().map(|p| {
                // A range the planner found thinner than a picture writes
                // nothing; planned afresh it asks for a picture that is not
                // there (see `ranges_with_transitions`).
                if p.segments.is_empty() {
                    return p.clone();
                }
                let mut full = crate::plan::reencode_range(&r.src.points, p.t_in, p.t_out);
                if let Some(s) = full.segments.first_mut() {
                    s.frames = p.segments.iter().map(|s| s.frames).sum();
                }
                full
            }).collect()
        }).collect();
        let fallback: Vec<Reel> = reels.iter().zip(&full).map(|(r, plans)| Reel {
            src: r.src, plans, after: r.after.clone(),
        }).collect();
        // A transition re-plans the body of the range it touches (see
        // `ranges_with_transitions`), which would plan copies into the
        // retry again: a join with a dissolve failed outright. No copy is
        // worth making in it.
        let whole = CutOptions {
            plan: crate::plan::PlanOptions { min_copy: Some(f64::INFINITY), ..opts.plan.clone() },
            ..opts.clone()
        };
        // One retry only: another configuration change is an error, not a loop.
        let done = run(&fallback, &whole)
            .context("writing AV1 MP4 with one configuration after full-video fallback");
        if done.is_ok() {
            if let Some(told) = &opts.replanned {
                let _ = told.set(full.clone());
            }
        }
        done
    }));
    if !matches!(done, Ok(Ok(()))) && ours {
        let _ = std::fs::remove_file(output);
    }
    match done {
        Ok(done) => done,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

/// Which of a cut's two passes a report is about.
///
/// A transport stream is written twice: once by the muxer, and once again by
/// the pass that puts the recording's own tables back over what the muxer
/// wrote -- which is a read and a write of the whole finished file. See
/// [`crate::si::graft`]. Until this said so, the second pass reported nothing
/// at all: the bar reached the end of the first one and the window then sat
/// still for as long again.
///
/// A report carries two figures, because a caller has two things to show and
/// they are not the same number. **A bar is about the job** and runs once
/// from nought to one across both passes. **Anything that follows the
/// writing head is about the pass**, and the second pass has no writing head
/// to follow: it is copying a finished file and putting tables and the data
/// broadcast into it, with nothing left to encode. Given the job's figure,
/// the output screen's stage reached seven tenths of the way through the cut
/// while the pictures were being written and then walked the rest of it
/// during the pass that writes the data broadcast -- pictures moving under a
/// line that says the tables are going in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pass {
    /// Copying and re-encoding into the output.
    Writing,
    /// Putting the recording's own tables back over the muxer's.
    Tables,
    /// Writing a standalone `.m2ts`'s arrival times again, last of all: see
    /// [`crate::m2ts`]. Two reads and a write of the finished file, with no
    /// writing head to follow either.
    Arrivals,
}

/// How much of the whole the arrival times of a standalone `.m2ts` are,
/// taken off the end of the bar before the other passes share the rest.
/// Given none, a large `.m2ts` stood at the end of the bar for as long as
/// the pass took. Measured on a 1.4 GB `.m2ts` cut from a broadcast, the file
/// in the page cache: 1.3 s of a 12-15 s run; read off a disk it is two
/// reads and a write of the file against the tables' one of each, so a little
/// more than that is given to it.
const ARRIVALS_SHARE: f64 = 0.15;

/// How much of the whole the writing pass is, where the tables are going back
/// in as well.
///
/// Measured on a 700 MB broadcast recording copied whole: 3.16 s to write it
/// and 1.29 s to visit it again. It is only an estimate for other material --
/// a cut that re-encodes a great deal spends longer in the first pass than
/// this says -- but an estimate is what a bar is, and standing still at the
/// end of the first pass was not an estimate, it was wrong.
const WRITING_SHARE: f64 = 0.7;

/// How a cut says where it has got to: which pass it is in, how far through
/// the whole job that is, and how far through the pass itself.
pub type Report = Box<dyn Fn(Pass, f64, f64) + Send + Sync>;
type SharedReport = std::sync::Arc<dyn Fn(Pass, f64, f64) + Send + Sync>;

/// As [`cut`], reporting how far along it is.
///
/// A cut that fails takes its own output away again. What a refused stream
/// leaves behind is a file with the name of a cut and nothing in it that can
/// be played -- a nought-byte `.mov` the muxer would not write a header
/// into, a transport stream whose sound was declared and never arrived --
/// and the one thing a file like that says is that the cut is there. The
/// same reasoning as [`write_audio_es`], where it was learned.
///
/// Only a file this cut made. Where one of that name was already there, the
/// muxer has truncated it and whatever it holds now is all the caller has at
/// that name; deleting somebody's file on top of that is a second loss, not
/// a tidy-up.
pub fn cut_with_progress(
    src: &Source,
    plans: &[RangePlan],
    output: &str,
    opts: &CutOptions,
    progress: Option<Report>,
) -> Result<()> {
    join_with_progress(
        &[Reel {
            src,
            plans,
            after: Default::default(),
        }],
        0,
        output,
        opts,
        progress,
    )
}

fn cut_into(
    reels: &[Reel],
    master: usize,
    output: &str,
    opts: &CutOptions,
    progress: Option<Report>,
) -> Result<()> {
    crate::init()?;

    // Nothing kept is not a short cut, it is a job with no output in it.
    // Refused before the file is created rather than after: a plan of no
    // ranges used to run the whole way through and leave a nought-byte file
    // behind, reported as written. Every caller can reach this -- the window
    // by cutting a clip away entirely, the command line by `--cut` covering
    // the recording -- so it is answered here rather than in each of them.
    // And ranges shorter than a picture, which plan to no segments at all: a
    // `--cut` that leaves a sliver at the end wrote a file of headers and
    // called it done. And a `--keep` wholly inside a recorder's seam, where
    // the clock runs on with no picture on it: the planner has dropped that
    // range by now, so which of the three it was cannot be told here, and
    // the sentence names all three rather than say "cut away" of a range
    // nobody cut.
    if reels
        .iter()
        .all(|r| r.plans.iter().all(|p| p.segments.is_empty()))
    {
        anyhow::bail!(
            "nothing is kept: the ranges left hold no picture to write -- everything was cut \
             away, or what is left is shorter than a picture or lies where the recording has \
             none"
        );
    }
    // The reel whose shape the file takes, and its own ranges. Everything
    // below that describes the *output* reads these two and nothing else:
    // what the streams are, what the timeline is counted in, whose tables go
    // back in at the end. See [`Reel`].
    let src = reels[master].src;
    // What each reel has to have done to it to go in beside the master.
    // Settled here, before a stream is declared, because one of the answers
    // -- whether a sound track has to be written afresh -- decides what that
    // track is declared as.
    // And a reel whose pictures are decoded by a record that is not the
    // master's, which [`crate::conform`] does not read. See [`record_unlike`].
    let unlike_records: Vec<Option<&'static str>> = reels
        .iter()
        .enumerate()
        .map(|(n, r)| if n == master { None } else { record_unlike(src, r.src) })
        .collect();
    let fits: Vec<crate::conform::Fit> = reels
        .iter()
        .enumerate()
        .map(|(n, r)| {
            if n == master {
                crate::conform::Fit::as_is(src.audios.len())
            } else {
                let mut fit = crate::conform::fit(src, r.src);
                fit.video |= unlike_records[n].is_some();
                fit
            }
        })
        .collect();
    // What each reel is written as: its own ranges, planned afresh where it
    // does not match the master -- there is no picture in such a reel a copy
    // could carry -- and with the transitions cut into them. A run with
    // neither comes back out of this the plan it went in as.
    let reel_plans: Vec<Vec<RangePlan>> = ranges_with_transitions(reels, master, &fits, opts);
    // Where each range's sound starts and ends, which is where its pictures
    // do; see [`sound_span`]. The frames prepared for the boundaries, the
    // windows a track re-encoded whole is cut to and where every range's
    // sound is laid all come from here.
    let sound_spans: Vec<Vec<(f64, f64)>> = reels
        .iter()
        .zip(&reel_plans)
        .enumerate()
        .map(|(n, (r, plans))| plans.iter().map(|p| sound_span(r.src, p, fits[n].video)).collect())
        .collect();
    let plans = &reel_plans[master];
    // Every range of every reel, in the order they are written, so that
    // anything counted over the whole job is counted over the whole job.
    let all_plans = || reel_plans.iter().flat_map(|p| p.iter());
    let ranges_in_all: usize = reel_plans.iter().map(Vec::len).sum();
    // How long the sound takes to leave and to come back at each of those
    // ranges' two ends. See [`fade_lengths`].
    let fade_lengths = fade_lengths(reels, &reel_plans, opts);
    // Said once per reel, before a byte is written: a run that re-encodes an
    // hour because two recordings disagree about the frame rate is a run
    // somebody would want to have been told about at the start.
    for (n, fit) in fits.iter().enumerate() {
        let differs = crate::conform::compare(src, reels[n].src);
        // What was read differently and costs nothing to carry. The scan is
        // the whole of this list -- see [`crate::conform::What::costs_pictures`]
        // -- and it is said rather than passed over silently: two recordings
        // of one programme really were read as different shapes, and a person
        // holding a reading out of a tool that names them wants to know this
        // one was seen and decided about.
        //
        // Only where the pictures are being copied. On a reel that is written
        // afresh anyway the sentence below says everything that differed, and
        // this would be the same news twice.
        if !fit.video {
            let free: Vec<String> = differs
                .iter()
                .filter(|m| m.what.is_video() && !m.what.costs_pictures())
                .map(crate::conform::Mismatch::describe)
                .collect();
            if !free.is_empty() {
                crate::note_once(format!(
                    "note: {} and {} were read as different shapes -- {}. That is a reading \
                     rather than a difference: no stream states its scan, and every picture \
                     carries its own. The pictures are copied.",
                    reels[n].src.path,
                    src.path,
                    free.join("; "),
                ));
            }
        }
        if !fit.anything() {
            continue;
        }
        // A sound track that differs and is still not written afresh: one
        // the caller dropped, which is not written at all, and lossless sound
        // carried through as it is, which takes a reel of its own codec frame
        // for frame (see the refusal below and `carried_whole` in
        // [`crate::audio`]). Said to be "written afresh", a TrueHD 2.0 reel
        // joined onto a TrueHD 5.1 master was announced as a decode and an
        // encode of the whole of it while its frames were copied.
        let as_is = |k: usize| {
            let Some(m) = src.audios.get(k) else {
                return true;
            };
            let whole = ff::decoder::find_by_name(&m.codec).map(|c| c.id()).is_some_and(|id| {
                crate::audio::carried_whole(id)
                    && carriage(id, writing_ts(output), 16, opts.audio_codec) == id
            });
            opts.drop_streams.contains(&m.stream_index)
                || (whole && reels[n].src.audios.get(k).is_some_and(|r| r.codec == m.codec))
        };
        let sound = fit.audio.iter().enumerate().any(|(k, &a)| a && !as_is(k));
        if !fit.video && !sound {
            continue;
        }
        // And where only the sound is written afresh, neither the pictures'
        // free differences -- said in the note above already -- nor a word
        // about their quality: they are copied. Said of a join of two phone
        // clips whose sound alone differed, "the pictures are only as good
        // as one pass can make them" announced a loss nothing suffered.
        let found: Vec<String> = differs
            .iter()
            .filter(|m| !matches!(m.what, crate::conform::What::Sound(k, _) if as_is(k)))
            .filter(|m| fit.video || !m.what.is_video())
            .map(crate::conform::Mismatch::describe)
            .chain(unlike_records[n].map(str::to_string))
            .collect();
        crate::note_once(format!(
            "note: {} is not the shape of {}, so {} written afresh to fit it -- {}. That is \
             a decode and an encode of the whole of it{}",
            reels[n].src.path,
            src.path,
            match (fit.video, sound) {
                (true, true) => "its pictures and its sound are",
                (true, false) => "its pictures are",
                _ => "its sound is",
            },
            found.join("; "),
            if fit.video {
                ", and the pictures are only as good as one pass can make them."
            } else {
                "."
            },
        ));
    }
    // Which of the output's sound tracks has to be written afresh. **One
    // answer for the whole file, not one per reel.** A track is declared
    // once, as one thing, and what a stream says about itself has to
    // describe every frame on it: a track written from the master's own
    // packets for one stretch and from an encoder for the next would be a
    // track whose two halves are described by one header that fits one of
    // them. So a track any reel cannot match is a track the master's own
    // frames go through the encoder for as well.
    let recast: Vec<bool> = (0..src.audios.len())
        .map(|k| fits.iter().any(|f| f.audio.get(k) == Some(&true)))
        .collect();

    let (ictx, ist_index) = open_input(&src.input.url)?;
    let ist = ictx.stream(ist_index).unwrap();
    let params = ist.parameters();
    // A container may override the display aspect without rewriting the
    // pictures (for example, mkvmerge --aspect-ratio). Keep that display SAR
    // on the output stream, but leave codecpar alone: boundary encoders must
    // say the same SAR as the copied pictures, not alternate at every seam.
    // AV1's container-only SAR needs no corresponding encoder setting.
    let display_sar = unsafe {
        let sar = ff::ffi::av_guess_sample_aspect_ratio(
            ictx.as_ptr() as *mut _, ist.as_ptr() as *mut _, std::ptr::null_mut(),
        );
        if sar.num > 0 && sar.den > 0 { sar } else { (*params.as_ptr()).sample_aspect_ratio }
    };
    let extradata = unsafe {
        let p = params.as_ptr();
        if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize).to_vec()
        }
    };
    let grid = Grid::of(src);
    let den = grid.ticks_per_unit();

    // A unit is `den` output ticks, a field is `sub` units. A newly aligned
    // source clock reduces both together; untouched grids retain exactly
    // their old time base and sample tables. 30000/1001 remains 1001/60000 s
    // per field. See [`Grid`] for the finer units varying pictures need.
    let mut muxer_opts = ff::Dictionary::new();
    let timescale = grid.timescale().to_string();
    let to_ts = writing_ts(output);
    // Writing another transport stream means keeping the one the recording
    // already had. Its PIDs, its service number, the language on its audio --
    // the tools downstream of a broadcast recording are built around finding
    // those where broadcasts put them, and numbering a fresh set from 0x100
    // makes the output look like something else entirely.
    let layout = ts_layout(&ictx, src.video.stream_index);
    let video_pid = ictx.stream(src.video.stream_index).map_or(0, |s| s.id());
    // Which of the recording's streams are being written. Everything it
    // carries that a cut can carry, less whatever the caller named.
    let kept = |i: usize| !opts.drop_streams.contains(&i);
    let mut audios: Vec<crate::AudioInfo> = src
        .audios
        .iter()
        .filter(|a| kept(a.stream_index))
        .cloned()
        .collect();
    // A broadcast's second sound track can belong to the programme before
    // this one: there in the first minute of the recording and gone for the
    // rest. Cut to the programme, such a track has nothing in it, and the
    // check at the end refused the whole cut for it -- after writing all of
    // it. Found out first here instead and left out, and said. One recording
    // only: in a join the track may be another reel's.
    if reels.len() == 1 && src.on_a_ts && audios.len() > 1 {
        audios.retain(|a| {
            let heard = heard_in(src, a.stream_index, plans);
            if !heard {
                crate::note_once(format!(
                    "note: {} has no sound in the ranges kept -- it belongs to another part \
                     of the recording -- and is left out of the cut",
                    crate::track_name(src.on_a_ts, a.pid, a.stream_index),
                ));
            }
            heard
        });
        // Never all of them: a cut with no sound left is not what anybody
        // asked for, and the check at the end says so better than this can.
        if audios.is_empty() {
            audios = src
                .audios
                .iter()
                .filter(|a| kept(a.stream_index))
                .cloned()
                .collect();
        }
    }
    // Captions go into a transport stream and nowhere else. MP4 has no
    // sample entry for an ARIB caption stream -- there is nothing to declare
    // it as, and no format to turn it into that is still what it was.
    let captions: Vec<crate::CaptionInfo> = if to_ts {
        src.captions
            .iter()
            .filter(|c| kept(c.stream_index))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    if !to_ts && !src.captions.is_empty() {
        crate::say!(
            "note: this recording carries {} caption stream(s), which only a transport \
             stream can hold. Write a .ts to keep them.",
            src.captions.len(),
        );
    }
    // What a DVD draws, less whatever the caller named. Where these go is
    // [`Subtitles`]; that they are kept at all is decided here, with the
    // rest.
    let subpictures: Vec<crate::SubpictureInfo> = src
        .subpictures
        .iter()
        .filter(|s| !opts.drop_subpictures.contains(&s.id))
        .cloned()
        .collect();

    // A disc's own subtitles, on the same terms and for the same reason: MP4
    // has no box for a graphics stream either. Where they go is [`Subtitles`]:
    // carried inside the cut, which only a transport stream can do, or read
    // back and written beside it as the pair a DVD's subtitles travel in,
    // which any output can be given.
    //
    // Not beside a clip on a disc, though. Those files would land in
    // `BDAV/STREAM` among the clips, where no player looks for them, and go
    // into the image with the rest; they go into the stream instead.
    let subtitles = if opts.subtitles != Subtitles::Pgs && onto_a_disc(output) {
        if !src.subpictures.is_empty() || !src.graphics.is_empty() {
            crate::say!(
                "note: subtitles are not written beside a clip on a disc; they are \
                 carried inside it instead."
            );
        }
        Subtitles::Pgs
    } else {
        opts.subtitles
    };
    let inside = subtitles == Subtitles::Pgs;
    let beside = subtitles == Subtitles::Beside;
    let sup = subtitles == Subtitles::Sup;
    let graphics: Vec<crate::GraphicsInfo> = if to_ts && inside {
        src.graphics
            .iter()
            .filter(|g| kept(g.stream_index))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let aside: Vec<crate::GraphicsInfo> = if beside || sup {
        src.graphics
            .iter()
            .filter(|g| kept(g.stream_index))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    if inside && !to_ts && !src.subpictures.is_empty() {
        crate::say!(
            "note: the subtitles a DVD draws can only be converted into a transport \
             stream, which this output is not. They are written beside the cut instead."
        );
    }
    if !to_ts && inside && !src.graphics.is_empty() {
        crate::say!(
            "note: this recording carries {} subtitle stream(s) drawn the way a disc draws \
             them, which only a transport stream can hold. Write a .ts or a .m2ts to keep \
             them, or ask for them beside the cut -- as an .idx and .sub pair, or as a \
             .sup -- and they are written whatever this is.",
            src.graphics.len(),
        );
    }
    // And where each of them goes. The recording's own PIDs, unless what is
    // being written is a Blu-ray's own framing; see [`Pids`].
    // A converted subtitle stream is drawn the way a disc draws one, so it
    // is numbered with those, after the ones the recording carried. See
    // [`Subtitles`].
    let pids = if writing_m2ts(output) {
        Pids::bluray()
    } else if src.on_a_ts || ictx.format().name().split(',').any(|n| n.trim() == "mpeg") {
        Pids::kept()
    } else {
        Pids::afresh()
    };
    // What each sound track is and what will become of it. Settled before
    // anything is declared, because a stream has to be declared as the thing
    // it will contain and a downmixed track is not what the recording's own
    // parameters describe.
    let mut setups: Vec<AudioSetup> = audios
        .iter()
        .map(|a| {
            // A track that some reel cannot match is written through the
            // encoder whatever the caller asked for, because the other
            // arrangement is a stream whose header describes half of it.
            // See `recast`.
            let mine = src
                .audios
                .iter()
                .position(|x| x.stream_index == a.stream_index);
            let forced;
            let opts = if mine.is_some_and(|k| recast[k]) && opts.audio_mode != AudioMode::Reencode
            {
                forced = CutOptions {
                    audio_mode: AudioMode::Reencode,
                    ..opts.clone()
                };
                &forced
            } else {
                opts
            };
            plan_audio(
                &src.input.url,
                a,
                opts,
                to_ts,
                src.on_a_ts,
                audios.len() > 1,
                None,
                Some(crate::carry::family(output)),
            )
        })
        .collect::<Result<Vec<_>>>()?;
    // Matroska holds floats in one byte order only, the little-endian one
    // (`A_PCM/FLOAT/IEEE`), where it holds integers either way round. A
    // QuickTime file's big-endian floats (`fl32`) cut into a `.mkv` stopped
    // at "Invalid argument" when the header was written; they are put the
    // other way round, as [`crate::sound`] puts them into an `.mka`, which
    // loses nothing. An `.mka` with the pictures in it is the same muxer
    // under another name, and stopped the same way.
    if crate::carry::family(output) == "mkv" || crate::carry::extension(output) == "mka" {
        for setup in setups.iter_mut().filter(|s| s.target == ff::codec::Id::PCM_F32BE) {
            setup.target = ff::codec::Id::PCM_F32LE;
            setup.mode = AudioMode::Reencode;
            setup.frame_as = None;
        }
    }
    // A track some reel cannot match, which the master's own codec then
    // cannot be written as either: lossless sound carried through as it is
    // (see `carried_whole` in [`crate::audio`]). Its own frames go out and
    // the reel's have nowhere to go -- a TrueHD recording joined to one with
    // AAC wrote the AAC recording's whole length silent, said nothing of it
    // and ended well. Refused before anything is written, naming what does
    // work. [`crate::sound`] refuses the same join in the same words.
    for (setup, a) in setups.iter().zip(&audios) {
        let Some(k) = src.audios.iter().position(|x| x.stream_index == a.stream_index) else {
            continue;
        };
        if !recast[k] || setup.mode == AudioMode::Reencode {
            continue;
        }
        // A reel whose sound is the master's codec in another shape -- a
        // TrueHD 2.0 recording joined onto a TrueHD 5.1 one -- is carried
        // as it is, frame for frame, as it always was: those frames say
        // what they are, and a decoder follows them. What is refused is a
        // reel whose frames are another codec's, which went into the
        // master's track as bytes no decoder of it reads.
        let master_codec = src.audios[k].codec.as_str();
        let Some(n) = (0..reels.len()).find(|&n| {
            fits[n].audio.get(k) == Some(&true)
                && reels[n].src.audios.get(k).is_some_and(|a| a.codec != master_codec)
        }) else {
            continue;
        };
        let why: Vec<String> = crate::conform::compare(src, reels[n].src)
            .iter()
            .filter(|m| matches!(m.what, crate::conform::What::Sound(nth, _) if nth == k))
            .map(crate::conform::Mismatch::describe)
            .collect();
        return Err(lossless_master_refusal(
            &reels[n].src.path,
            n,
            reels[n].src.audios.get(k).map_or("", |a| a.codec.as_str()),
            &src.path,
            setup.target,
            &why.join("; "),
        ));
    }

    // Whether the container this is going into can hold what is going into
    // it. Answered before the output is created rather than at the end of
    // the cut, and answered here rather than left to the muxer, because one
    // of them does not answer: a transport stream handed a codec it has no
    // stream type for declares it as private data and writes it anyway, so
    // the cut finishes and the file plays as nothing at all. See
    // [`crate::carry`].
    {
        let family = crate::carry::family(output);
        let ext = Some(crate::carry::extension(output))
            .filter(|e| !e.is_empty())
            .unwrap_or_else(|| "file".to_string());
        let refuse = |codec: &str, what: &str| -> anyhow::Error {
            let how = if family == "ts" {
                "would be written as private data of no stated kind, which is a stream every \
                 player carries and none can read"
            } else if matches!(family, "avi" | "asf") && codec.starts_with("pcm_") && codec.ends_with("be") {
                // A DVD's or a Blu-ray's LPCM is written as big-endian PCM
                // outside a transport stream (see `carriage`), and that is
                // the name that reaches here, whatever the recording called it.
                "has no WAVE format tag for big-endian PCM, which is what linear PCM from a \
                 disc, or asked for with --audio-codec lpcm, is written as here"
            } else if family == "avi" {
                "has no WAVE format tag for it, which is how an AVI names its sound"
            } else if family == "asf" {
                "has no WAVE format tag for it, which is how an ASF file names its sound"
            } else if family == "ogg" {
                "has no Ogg mapping for it"
            } else {
                "has no box for it"
            };
            // Signed 8-bit PCM is the one sound a .mkv cannot hold either;
            // asked for at 24 bit, it is written wide into any of the three.
            // Into a transport stream, linear PCM of any kind -- eight bit
            // samples, or the 16, 24 or 32 bit or float ones a .mkv or a
            // .mov holds -- goes as Blu-ray LPCM when that is asked for.
            // A program stream takes AC-3 and 16 bit PCM, which are a DVD's.
            let instead = if family == "ps" && codec.starts_with("pcm_") {
                "--audio-codec lpcm --audio-bits 16 writes it as 16 bit PCM, which a program \
                 stream holds"
            } else if family == "ps" && what == "sound" {
                "--audio-codec ac3 writes it as AC-3, which a program stream holds"
            } else if family == "ts" && codec.starts_with("pcm_") {
                "--audio-codec lpcm writes it as Blu-ray LPCM, which a transport stream holds"
            } else if family == "avi" && what == "sound" {
                "--audio-codec ac3 or --audio-codec aac writes it as AC-3 or AAC, which an AVI \
                 holds; a .mkv holds it as it is"
            } else if family == "asf" && what == "sound" {
                "--audio-codec ac3 or --audio-codec aac writes it as AC-3 or AAC, which an ASF \
                 file holds; a .mkv holds it as it is"
            } else if family == "ogg" {
                "An Ogg file holds Theora and VP8 pictures and Vorbis, Opus, FLAC and Speex sound \
                 only; a .mkv holds it as it is"
            } else if codec == "pcm_s8" {
                "Into a .mkv, .mp4 or .mov, --audio-bits 24 writes it as 24 bit PCM, which \
                 each of them holds"
            } else if codec == "pcm_f64be" {
                "--audio-codec lpcm --audio-bits 24 writes it as 24 bit PCM, which a .mkv holds"
            } else if codec == "rawvideo" {
                "An .avi holds uncompressed pictures of most layouts, and a .mov those \
                 QuickTime has a layout for"
            } else if codec == "qtrle" {
                "A .mov holds QuickTime Animation"
            } else {
                "A .mkv holds everything this program writes"
            };
            anyhow!(
                "a .{ext} cannot carry {codec} {what}: it {how}. {instead}, and the output \
                 settings screen greys out the ones that cannot hold a given recording"
            )
        };
        if !crate::carry::holds(family, &src.video.codec) {
            return Err(refuse(&src.video.codec, "pictures"));
        }
        // And where the codec alone does not answer it: a fourcc the
        // container reads the pictures by. See [`crate::carry::pictures_refused`].
        let (format, tag) = unsafe { ((*params.as_ptr()).format, (*params.as_ptr()).codec_tag) };
        if let Some(why) = crate::carry::pictures_refused(family, params.id(), format, tag) {
            return Err(anyhow!(
                "a .{ext} cannot carry these {} pictures: {why}. The kind of file the \
                 recording came in holds them as they are",
                src.video.codec
            ));
        }
        for setup in &setups {
            // What the stream is declared as, which for a whole-track
            // re-encode written unframed is the encoder's codec rather than
            // the recording's: a 4K recording's LATM goes out as raw AAC,
            // which an MP4 holds and LATM it does not. See where the stream
            // is declared, below, and the same rule in [`crate::sound`].
            let declared = if setup.mode == AudioMode::Reencode && setup.frame_as.is_none() {
                crate::audio::encoder_for(setup.target)
            } else {
                setup.target
            };
            let codec = crate::carry::name_of(declared);
            if !crate::carry::holds(family, &codec) {
                return Err(refuse(&codec, "sound"));
            }
        }
    }

    // What the recording says about itself. Read here rather than after the
    // cut because the muxer's own idea of the transport stream has to agree
    // with it: an event information section names its service by transport
    // stream and by network, and a player that finds those disagreeing with
    // the tables around them is right to believe neither.
    // Which of the three shapes this cut is being written in, settled once
    // here so that what is read off the recording and what is written back
    // are answering the same question. See [`tables_for`].
    let want = tables_for(output, opts.tables);
    // Only of a recording that is a transport stream: anything else has no
    // tables to read, and asking an MP4 or a DVD's program stream for them
    // said "not a transport stream" and that the broadcast's own tables were
    // lost, on every cut of one into a `.ts`.
    let wants_tables = to_ts && src.on_a_ts && want != crate::si::Tables::Muxer;
    let ours = u16::try_from(video_pid).unwrap_or(0);
    // The data broadcast, which is carried by the table pass rather than by
    // the muxer and so is only possible in the shapes that pass writes; see
    // [`can_carry_data_broadcast`]. What is asked for here is what the
    // demuxer called data; which of those are really a carousel is settled
    // against the recording's own map below, where the map has been read.
    // See [`crate::carousel`].
    let wants_data = opts.data_broadcast.unwrap_or(true);
    let asked_for_data = wants_data && can_carry_data_broadcast(output, opts.tables);
    let maybe_data: Vec<u16> = if asked_for_data {
        src.dropped
            .iter()
            .filter(|d| d.what == "data" && d.pid > 0)
            .map(|d| d.pid as u16)
            .collect()
    } else {
        Vec::new()
    };
    // Only where it was asked for outright. The default is an answer about
    // what suits the output, and an output that cannot hold one is not a
    // disappointment to report.
    if opts.data_broadcast == Some(true)
        && !asked_for_data
        && src.dropped.iter().any(|d| d.what == "data")
    {
        crate::say!(
            "note: a data broadcast can only be carried into a plain .ts that keeps the \
             broadcast's own tables -- it is written by the pass that puts those back, and \
             nothing else can write it. It is left out of this one."
        );
    }
    // Every stream the cut is going to carry, so the map that comes back is
    // one that describes them all rather than whichever arrived first. See
    // [`crate::si::read_service`].
    //
    // And the recording's own sound and captions that are being left out.
    // The map read is also what says which programme descriptors belong to
    // which stream, and one the dropped stream is not in yet -- a station
    // that announces its second sound or its captions seconds after the
    // recording begins -- leaves that stream's descriptors looking like
    // the programme's own: the guide still promised a second language, or
    // captions, the file does not have. Only what is asked of the map: the
    // map the output is written from is built of what it carries.
    //
    // Asked second, and taken only where it describes everything the first
    // answer did. The map that names the most is the one chosen, and a
    // stream left out can tip that: where the programme before had captions
    // and this one has a second sound in their place, the earlier map names
    // as many once the captions are asked for, wins as the earlier, and the
    // second sound -- carried, but not in that map -- was written into no
    // map at all.
    let carried: Vec<u16> = std::iter::once(ours)
        .chain(audios.iter().map(|a| a.pid as u16))
        .chain(captions.iter().map(|c| c.pid as u16))
        .chain(graphics.iter().map(|g| g.pid as u16))
        .chain(maybe_data.iter().copied())
        .filter(|pid| *pid != 0)
        .collect();
    let mut left_out: Vec<u16> = Vec::new();
    for pid in src
        .audios
        .iter()
        .map(|a| a.pid as u16)
        .chain(src.captions.iter().map(|c| c.pid as u16))
    {
        if pid != 0 && !carried.contains(&pid) && !left_out.contains(&pid) {
            left_out.push(pid);
        }
    }
    let read_tables = || -> Result<crate::si::Service> {
        let first = crate::si::read_service(&src.input, ours, &carried)?;
        if left_out.iter().all(|pid| first.stream(*pid).is_some()) {
            return Ok(first);
        }
        let wider: Vec<u16> = carried.iter().chain(&left_out).copied().collect();
        Ok(match crate::si::read_service(&src.input, ours, &wider) {
            Ok(more)
                if carried
                    .iter()
                    .all(|pid| first.stream(*pid).is_none() || more.stream(*pid).is_some()) =>
            {
                more
            }
            _ => first,
        })
    };
    let tables = match wants_tables.then(read_tables) {
        Some(Ok(t)) => Some(t),
        Some(Err(e)) => {
            crate::say!("note: {e}. The streams are kept; the broadcast's own tables are not.");
            None
        }
        None => None,
    };
    // Which of those streams is really a data broadcast, as against the
    // other things a demuxer has no name for. The map is what says so, and
    // the map has now been read: a carousel is sent as DSM-CC sections and
    // announces itself as such. Anything else the demuxer could not place
    // stays where it was left.
    let data: Vec<u16> = tables.as_ref().map_or_else(Vec::new, |service| {
        maybe_data
            .iter()
            .copied()
            .filter(|pid| {
                service
                    .stream(*pid)
                    .is_some_and(|es| es.stream_type == crate::carousel::DSMCC_SECTIONS)
            })
            .collect()
    });
    // Said only where it was asked for outright and there was something to
    // carry that could not be placed. A recording with no data streams at
    // all raises no question, and a run taking the default is told what was
    // left behind by the listing, which says `not carried` beside it.
    if opts.data_broadcast == Some(true) && data.is_empty() && !maybe_data.is_empty() {
        crate::say!(
            "note: the map this recording opens on does not name its data broadcast as one -- \
             a station takes it out of the map between programmes, and a recording that \
             begins before one starts can open on a map without it. Nothing is carried."
        );
    }

    // The muxer's options are strings, and have to outlive the dictionary
    // they go into.
    // Where the muxer numbers a stream that names no PID of its own: from
    // the recording's first, where that is being kept, and from its own
    // default otherwise. See [`graft_tables`].
    let numbered_from = layout
        .as_ref()
        .filter(|l| !pids.bluray && l.first_pid > 0)
        .map_or(0x0100, |l| l.first_pid);
    let first_pid;
    let pmt;
    let service;
    let tsid;
    let onid;
    let service_type;
    if to_ts {
        if let Some(l) = layout {
            first_pid = l.first_pid.to_string();
            pmt = l.pmt_pid.to_string();
            // The service the tables put back are of, where they are: the
            // map read off the recording (`si::read_service`, the first that
            // names the pictures in arrival order) and not libav's first
            // programme in PAT order that holds them, which on a recording
            // carrying two maps for the pictures is another number.
            let service_id = tables
                .as_ref()
                .map(|t| i32::from(t.service_id))
                .filter(|&n| n > 0)
                .unwrap_or(l.service_id);
            service = service_id.to_string();
            // Which service this is, always: the table this program writes
            // over the muxer's names the recording's own service, and a
            // program number in the map that the list of programmes does not
            // have is a file a player cannot follow from one to the other.
            if service_id > 0 {
                muxer_opts.set("mpegts_service_id", &service);
            }
            // Where the streams go, only where the recording's own numbering
            // is being kept. Blu-ray's numbering is asked for stream by
            // stream, and its map has a PID of its own that the muxer
            // decides; see [`Pids`].
            if !pids.bluray {
                if l.first_pid > 0 {
                    muxer_opts.set("mpegts_start_pid", &first_pid);
                }
                if l.pmt_pid > 0 {
                    muxer_opts.set("mpegts_pmt_start_pid", &pmt);
                }
            }
        }
        // Where this service sits in its network, which only the recording's
        // own tables can say. Left at the muxer's defaults when they are not
        // being kept -- a made-up network number is no worse than the
        // default one, and nothing downstream will be looking for it.
        if let Some(t) = tables.as_ref() {
            tsid = t.transport_stream_id.to_string();
            onid = t.original_network_id.to_string();
            service_type = t.service_type.to_string();
            if t.transport_stream_id > 0 {
                muxer_opts.set("mpegts_transport_stream_id", &tsid);
            }
            if t.original_network_id > 0 {
                muxer_opts.set("mpegts_original_network_id", &onid);
            }
            if t.service_type > 0 {
                muxer_opts.set("mpegts_service_type", &service_type);
            }
        }
        // How often the list of programmes and the map go out, on a disc.
        //
        // **A tenth of a second is the ceiling, not the target.**
        // libavformat's default is the ceiling itself, and asking for the
        // ceiling is how it gets missed: the muxer writes the pair when the
        // next *frame* falls due after the interval, and the arrival times a
        // disc is written at stretch the wait further. Measured on two discs
        // written that way, the map came every 100 milliseconds on average
        // and as much as 147 apart, which is over. The recorder's own disc
        // runs at 36 and never reaches 100; the authoring tool's at 80 and
        // never reaches 81.
        //
        // Asking for a fiftieth is asking for "every frame", which on the
        // same material comes to 33 and never reaches 79 -- between the two
        // discs, and the recorder's own rate almost exactly. It costs the
        // pair twice over per frame, which is 0.4% of a disc.
        //
        // Only on a disc's own stream: a `.ts` cut is meant to be the
        // recording it came from, and a broadcast repeats its tables at the
        // rate a broadcast repeats them.
        if writing_m2ts(output) {
            muxer_opts.set("pat_period", "0.02");
        }
    }
    // Note: muxer options belong to `write_header`, not to opening the file --
    // `output_with` hands its dictionary to the *protocol*, so anything meant
    // for the muxer is quietly dropped there. This one goes below.
    // A `.m4v` is an MP4 by another name, and is written as one. Left to
    // the name, libavformat hands it to its `ipod` muxer, which takes H.264
    // and nothing newer and turns down the `avc3` tag a cut with rewritten
    // seams needs.
    //
    // Not created yet: see [`unopened`]. The file is opened right before the
    // header is written, once every stream has been declared.
    let mut octx = if output.to_ascii_lowercase().ends_with(".m4v") {
        unopened(output, Some("mp4"))?
    } else {
        unopened(output, None)?
    };
    // The lead a disc gives a decoder: how far the first picture is shown
    // after the clock that has to be running to show it arrives.
    //
    // The mpegts muxer adds this to every presentation time and takes it off
    // again for the clock reference it writes, so it is exactly that lead and
    // nothing else. Left at its default of none, a cut came out with its
    // first picture 0.05 seconds after its first clock -- which is the
    // reorder delay and nothing more, and is not time enough to fill the
    // buffer the picture comes out of. Both reference discs open 0.44 and
    // 0.46 seconds in. Only on a disc's own stream: a `.ts` cut is meant to
    // be the recording it came from, and this would be a shift the recording
    // does not have.
    if to_ts && output.to_ascii_lowercase().ends_with(".m2ts") {
        unsafe {
            (*octx.as_mut_ptr()).max_delay = (LEAD_IN * 1e6) as i32;
        }
    }
    let mp4ish = {
        let name = octx.format().name().to_string();
        name.contains("mp4") || name.contains("mov")
    };
    // And the rest of the family that muxer writes -- 3GP, the PSP's and the
    // iPod's, Smooth Streaming, F4V -- which keep lengths and count time the
    // same way. Only an MP4 or a QuickTime file takes the `avc3` tag below;
    // the others list `avc1` alone and refuse the header over anything else.
    // Taken for a container of start codes, a `.3gp` of an MP4 had every
    // copied picture written in start codes under the recording's `avcC`,
    // and decoded to nothing.
    let iso = mp4ish
        || matches!(octx.format().name(), "3gp" | "3g2" | "psp" | "ipod" | "ismv" | "f4v");
    // The timescale worked out above, which is the MP4 family's own option
    // and nobody else's: Matroska counts in milliseconds and has nothing to
    // set. Asked of the muxer rather than of the file name, and asked here
    // rather than with the rest, because an option the muxer does not
    // recognise is one that comes back out of `write_header_with` below --
    // where a `.mkv` was leaving this one behind on every cut.
    if iso {
        muxer_opts.set("video_track_timescale", &timescale);
    }
    // TrueHD in an MP4 is a box libavformat will write but will not vouch
    // for: it is outside the standard, and asked for one without being told
    // that is wanted the muxer stops the cut outright -- "truehd in MP4
    // support is experimental". A Blu-ray's lossless sound is worth more than
    // the refusal, so it is asked for, and said out loud.
    let outside = setups
        .iter()
        .any(|s| matches!(s.target, ff::codec::Id::TRUEHD | ff::codec::Id::MLP));
    if mp4ish && outside {
        unsafe {
            (*octx.as_mut_ptr()).strict_std_compliance = ff::ffi::FF_COMPLIANCE_EXPERIMENTAL;
        }
        crate::say!(
            "note: TrueHD in an MP4 is outside the standard, not every player will find it, \
             and the track has to open on one of the stream's own sync points -- so its \
             sound starts up to a sync interval after the pictures, which is about 13 ms in \
             the streams measured. It is written all the same; a .ts carries it as it was."
        );
    }
    // Which containers keep a NAL's length in front of it, as an MP4 does.
    //
    // **Matroska is one of them.** Its `CodecPrivate` is the same `avcC` or
    // `hvcC` an MP4 carries, and its muxer converts start codes to lengths
    // only where that record is written in start codes as well -- which it
    // is when the recording was a transport stream, and is not when it was an
    // MP4 or a Matroska file. Those went down the transport stream's road
    // below: every copied picture rewritten into start codes under a record
    // that says lengths, which a decoder reads as a NAL one byte long followed
    // by garbage. A cut of H.264 from one Matroska file into another decoded
    // to nothing but its re-encoded fringes.
    // FLV as well: its `AVCDecoderConfigurationRecord` is the same record,
    // and its muxer converts start codes only where that is written in them.
    let lengths = iso || {
        let format = octx.format();
        format.name().contains("matroska") || format.name().contains("webm") || format.name() == "flv"
    };
    // Only containers that keep lengths need the reframing dance; Annex-B
    // containers already carry parameter sets in-band, and their muxers
    // convert as needed.
    let reframe = match (lengths, src.video.framing, src.video.codec.as_str()) {
        (true, NalFraming::Length(n), "h264" | "hevc") => {
            let sets = parameter_sets(&src.video.codec, &extradata);
            if sets.is_empty() {
                None
            } else {
                Some(Reframe {
                    nal_length: n,
                    sets,
                    from: NalFraming::Length(n),
                })
            }
        }
        _ => None,
    };
    // And the reverse, for the copied pictures of an MP4 being written as a
    // transport stream. The sets ride in front of every key picture, because
    // the container this is going into has nowhere else to keep them.
    let unframe = match (lengths, src.video.framing, src.video.codec.as_str()) {
        (false, NalFraming::Length(n), "h264" | "hevc") => Some(Unframe {
            nal_length: n,
            sets: parameter_sets(&src.video.codec, &extradata),
        }),
        _ => None,
    };
    // What the re-encoded pictures have to be told to say. Read once, and
    // only where there is something to write: a cut that copies every
    // picture never opens a decoder for this. Read *here*, before the output
    // declares its streams, because one of the answers -- whether the Dolby
    // Vision can be carried -- decides what the video stream may claim, and
    // by the first seam the header has been written and cannot be taken back.
    let signalling = if all_plans()
        .flat_map(|p| &p.segments)
        .any(|s| s.kind == SegmentKind::Reencode)
    {
        signalling_of(src, opts)
    } else {
        Signalling::default()
    };
    // A transport or program stream keeps no aspect for its pictures; the
    // aspect the master shows is said in their sequence headers instead.
    // See [`restated_sar`].
    let signalling = Signalling {
        restate_sar: (matches!(
            octx.format().name(),
            "mpegts" | "mpeg" | "vob" | "dvd" | "svcd" | "vcd"
        )
            && display_sar.num > 0
            && display_sar.den > 0)
            .then_some((display_sar.num, display_sar.den)),
        ..signalling
    };
    // The rate a Matroska file states for its pictures. See
    // [`rate_to_state`].
    let stated_rate = matches!(octx.format().name(), "matroska" | "webm")
        .then(|| rate_to_state(reels, grid))
        .flatten();
    // MP4 only. Matroska/WebM keep their current sequence-header policy;
    // deciding that policy is separate work for the maintainer.
    let av1_mp4 = if src.video.codec == "av1" && octx.format().name() == "mp4" {
        let has_copy = all_plans().flat_map(|p| &p.segments).any(|s| s.kind == SegmentKind::Copy);
        Some(crate::av1_mp4::Guard::new(&params, has_copy)?)
    } else { None };
    // The containers that keep a ProRes or HAP fourcc. See `source_tag`.
    let keeps_fourcc = matches!(octx.format().name(), "mov" | "matroska");
    let into_avi = octx.format().name() == "avi";
    // See [`ogg_key_shift`].
    let key_shift = matches!(octx.format().name(), "ogg" | "ogv" | "oga")
        .then(|| ogg_key_shift(&params, reels, master, &fits))
        .flatten();
    {
        let mut ost = octx.add_stream(ff::encoder::find(ff::codec::Id::None))?;
        ost.set_parameters(params.clone());
        ost.set_time_base(grid.time_base());
        if let Some(shift) = key_shift {
            // SAFETY: the output stream's own record, copied from the
            // master's just above and not yet handed to the muxer.
            unsafe {
                let p = ost.parameters().as_mut_ptr();
                if !(*p).extradata.is_null() && (*p).extradata_size > 0 {
                    let record = std::slice::from_raw_parts_mut((*p).extradata, (*p).extradata_size as usize);
                    set_theora_key_shift(record, shift);
                }
            }
        }
        unsafe {
            (*ost.as_mut_ptr()).sample_aspect_ratio = display_sar;
            // libavformat requires these two output fields to agree. This is
            // the muxer's copy, not the input parameters used by encoders.
            (*ost.parameters().as_mut_ptr()).sample_aspect_ratio = display_sar;
        }
        if let Some((num, den)) = stated_rate {
            ost.set_avg_frame_rate(ff::Rational::new(num, den));
        }
        unsafe {
            // A stream that says Dolby Vision and hands a player no RPU to
            // drive it is worse off than one that never said so -- where
            // there is something under it to say instead. Where the pictures
            // rewritten at a seam cannot carry it, the claim comes off with
            // them, and the copied pictures' RPUs with it. See
            // [`dovi_fallback`].
            if signalling.strip_dovi {
                drop_dovi(ost.parameters().as_mut_ptr());
            }
            // An `hvcC` from a muxer older than the standard says version 0.
            // libavcodec reads it as the version-1 record it is laid out as,
            // but the MP4 muxer takes it for neither that nor start codes and
            // writes an empty box: a file that says "wrote" and that nothing
            // can open. The version said as 1, the layout being the same.
            let par = ost.parameters().as_mut_ptr();
            if av1_mp4.is_some() {
                // Let the first actual output sequence describe MP4's track,
                // even when the whole selection is written by the encoder.
                ff::ffi::av_freep(std::ptr::addr_of_mut!((*par).extradata).cast());
                (*par).extradata_size = 0;
            }
            if src.video.codec == "hevc"
                && !(*par).extradata.is_null()
                && (*par).extradata_size >= 23
                && *(*par).extradata == 0
                && matches!(src.video.framing, NalFraming::Length(_))
            {
                *(*par).extradata = 1;
            }
            // `avc3`/`hev1` say the parameter sets may live in the samples,
            // which is what lets copied and re-encoded pictures carry
            // different ones in the same track.
            //
            // An MP4's tags only. Matroska names its codecs by string and has
            // no such distinction to make: sets in the samples are simply
            // read there.
            // ProRes and HAP are the exception the other way: their fourcc is
            // part of what the pictures are. libavcodec decodes ProRes 4444
            // and 4444 XQ at 12 bits only when the tag says `ap4h`/`ap4x`,
            // and picks HAP's texture format from the tag alone. Left to the
            // muxer, every ProRes came out `apch` in a .mov and with no
            // fourcc in a .mkv -- a 4444 cut decoded at 10 bits and failed
            // its verify -- and every HAP `Hap1`. So the recording's own tag
            // goes on, where it is one QuickTime names for this codec and
            // the output is one of the two containers that keep it.
            //
            // UtVideo too, and in an AVI as well: its decoder takes the
            // picture format from the fourcc alone (`ULY0` 4:2:0, `ULY2`
            // 4:2:2, `ULRG` RGB ...). Left to the muxer every copy said
            // `ULRA`, the first tag listed for the codec, and a 4:2:0
            // recording cut into .mkv/.avi/.mov decoded as RGBA: "Insufficient
            // data for a plane" on every picture. An AVI keeps a fourcc by its
            // nature, and the recording's is looked for among the AVI tags as
            // well as QuickTime's.
            let source_tag = (*ost.parameters().as_mut_ptr()).codec_tag;
            let tag_is_the_codec = source_tag != 0
                && match src.video.codec.as_str() {
                    "prores" | "hap" => {
                        keeps_fourcc && {
                            let tables = [ff::ffi::avformat_get_mov_video_tags(), std::ptr::null()];
                            ff::ffi::av_codec_get_id(tables.as_ptr(), source_tag)
                                == (*ost.parameters().as_mut_ptr()).codec_id
                        }
                    }
                    "utvideo" => {
                        (keeps_fourcc || into_avi) && {
                            let tables = [
                                ff::ffi::avformat_get_mov_video_tags(),
                                ff::ffi::avformat_get_riff_video_tags(),
                                std::ptr::null(),
                            ];
                            ff::ffi::av_codec_get_id(tables.as_ptr(), source_tag)
                                == (*ost.parameters().as_mut_ptr()).codec_id
                        }
                    }
                    // Raw pictures are laid out as the fourcc says (`I420`,
                    // `YUY2`, `UYVY` ...): an uncompressed AVI cut into an AVI
                    // went out with none and read as 12-bit RGB.
                    "rawvideo" => {
                        into_avi && {
                            let tables = [ff::ffi::avformat_get_riff_video_tags(), std::ptr::null()];
                            ff::ffi::av_codec_get_id(tables.as_ptr(), source_tag)
                                == (*ost.parameters().as_mut_ptr()).codec_id
                        }
                    }
                    _ => false,
                };
            (*ost.parameters().as_mut_ptr()).codec_tag = match (&reframe, src.video.codec.as_str())
            {
                (Some(_), "h264") if mp4ish => u32::from_le_bytes(*b"avc3"),
                (Some(_), "hevc") if mp4ish => u32::from_le_bytes(*b"hev1"),
                _ if tag_is_the_codec => source_tag,
                _ => 0,
            };
            set_pid(&mut ost, to_ts, pids.video(video_pid));
            // Where the copied pictures go out in start codes -- see
            // `unframe` -- into a container that keeps the record it is
            // given, an AVI or a program stream, that record has to say start
            // codes too. The recording's own `avcC` says lengths, and a
            // decoder believing it read every copied picture of an MP4 cut
            // into an AVI as garbage. A transport stream keeps no record, so
            // is left as it was.
            if let (Some(u), false) = (&unframe, to_ts) {
                let annexb = prepend_parameter_sets_annexb(&[], &u.sets);
                let par = ost.parameters().as_mut_ptr();
                ff::ffi::av_freep(std::ptr::addr_of_mut!((*par).extradata).cast());
                (*par).extradata_size = 0;
                if !annexb.is_empty() {
                    let room = annexb.len() + ff::ffi::AV_INPUT_BUFFER_PADDING_SIZE as usize;
                    let buf = ff::ffi::av_mallocz(room) as *mut u8;
                    if !buf.is_null() {
                        std::ptr::copy_nonoverlapping(annexb.as_ptr(), buf, annexb.len());
                        (*par).extradata = buf;
                        (*par).extradata_size = annexb.len() as i32;
                    }
                }
            }
        }
    }
    // A fade needs sound this program is writing. A track copied through is
    // copied through -- that is what copying is -- and a fade asked for on
    // one is a fade that silently does not happen unless it is said.
    //
    // The longest one asked for anywhere in the job, which is the seams' own
    // and the joins' between the clips. Saying the longest rather than each
    // of them: what the sentence is for is that a fade was asked for and is
    // not happening, and a list of eleven joins is eleven ways of saying it.
    let longest_fade = fade_lengths
        .iter()
        .flat_map(|(a, b)| [*a, *b])
        .fold(0.0f64, f64::max);
    if longest_fade > 0.0 {
        for setup in &setups {
            if setup.mode == AudioMode::Copy {
                crate::note_once(format!(
                    "note: the {} audio is copied through as it is, so the {:.2}s fade asked \
                     for at the seams is not on it. Smart rendering or a whole re-encode is what \
                     writes the sound, and only sound this program writes can be faded.",
                    crate::track_name(src.on_a_ts, setup.info.pid, setup.info.stream_index),
                    longest_fade,
                ));
            }
        }
    }
    // Sound rides along beside the pictures: one output track for each the
    // recording carries, each copied packet for packet.
    let mut audio_pending: Vec<(usize, Option<crate::audio::Reencoder>)> = Vec::new();
    for (nth, setup) in setups.iter().enumerate() {
        let params = ictx
            .stream(setup.info.stream_index)
            .ok_or_else(|| anyhow!("audio stream {} vanished", setup.info.stream_index))?
            .parameters();
        // Built before the stream is declared, because when it exists the
        // stream must describe *it* rather than the source.
        let reencoder = match setup.mode {
            // Given the track's channels where its frames name them only
            // now and then. See [`crate::aac::decodable`].
            AudioMode::Reencode => Some(crate::audio::Reencoder::new(
                crate::aac::decodable(params.clone(), setup.source_framing, &src.input.url, setup.info.stream_index),
                setup.target,
                setup.like,
                &setup.info,
                setup.channels,
                setup.sample_rate,
                setup.bit_rate,
                setup.frame_as,
            )?),
            _ => None,
        };
        let mut ost = octx.add_stream(ff::encoder::find(ff::codec::Id::None))?;
        match reencoder.as_ref() {
            // Framed frames are the same shape the recording's were, so the
            // recording's parameters describe them and the extradata that
            // would otherwise reframe them is not wanted -- unless the
            // channels have changed underneath, in which case the recording's
            // parameters describe a track this file does not contain. A
            // packet that already begins with a sync word is passed through
            // whatever the extradata says, so the encoder's parameters cost
            // the framing nothing.
            Some(re) if setup.frame_as.is_none() || setup.downmix.is_some() => {
                ost.set_parameters(re.parameters())
            }
            _ => ost.set_parameters(params),
        }
        // The recording's parameters describe the frames at the head of the
        // file, and on a broadcast those are the end of the programme before
        // this one: a recording whose every frame is stereo can be described
        // mono by three seconds of the bulletin that ran ahead of it. What
        // the stream declares is what the frames are. See
        // [`crate::audio::settled_shape`]; where nothing was corrected the
        // two already agree and this does nothing.
        unsafe {
            let p = ost.parameters().as_mut_ptr();
            // And linear PCM whose recording never named its channels -- a
            // Matroska file does not -- is given the ordinary layout for the
            // count: an MP4 states the layout of its PCM and has no way to
            // say "unknown", so a copy of a .mkv's PCM into an .mp4 stopped
            // on the first packet with a bare "Invalid argument" ("unsupported
            // channel layout 2 channels"), where a re-encode, which the
            // encoder hands a layout, went through.
            let unnamed = (*p).ch_layout.order == ff::ffi::AVChannelOrder::AV_CHANNEL_ORDER_UNSPEC
                && crate::audio::uncompressed(setup.target);
            if (*p).ch_layout.nb_channels != i32::from(setup.channels) || unnamed {
                ff::ffi::av_channel_layout_uninit(&mut (*p).ch_layout);
                ff::ffi::av_channel_layout_default(&mut (*p).ch_layout, i32::from(setup.channels));
            }
            if (*p).sample_rate != setup.sample_rate as i32 {
                (*p).sample_rate = setup.sample_rate as i32;
            }
        }
        // The rate the track is written at, which is the recording's own
        // unless one was asked for.
        ost.set_time_base(ff::Rational::new(1, setup.sample_rate as i32));
        // Carried across so the muxer writes the language descriptor the
        // recording had; without it the audio arrives anonymous -- and on a
        // bilingual recording, anonymous twice over. In three letters, the
        // only form the transport stream muxer writes a descriptor for: a
        // DVD's index gives two. See [`crate::dvd::three_letters`].
        if let Some(lang) = setup.info.language.as_deref().and_then(crate::dvd::three_letters) {
            let mut meta = ff::Dictionary::new();
            meta.set("language", &lang);
            ost.set_metadata(meta);
        }
        let out_index = ost.index();
        unsafe {
            (*ost.parameters().as_mut_ptr()).codec_tag = 0;
            set_pid(&mut ost, to_ts, pids.audio(nth, setup.info.pid));
        }
        audio_pending.push((out_index, reencoder));
    }

    // Captions, likewise, and more simply: nothing about them is re-encoded
    // and nothing about them is spliced, so the stream is declared exactly
    // as it arrived. The muxer knows this codec and writes the descriptors
    // that say a Japanese player should look here for subtitles.
    let mut caption_pending: Vec<usize> = Vec::new();
    for (nth, info) in captions.iter().enumerate() {
        let params = ictx
            .stream(info.stream_index)
            .ok_or_else(|| anyhow!("caption stream {} vanished", info.stream_index))?
            .parameters();
        let mut ost = octx.add_stream(ff::encoder::find(ff::codec::Id::None))?;
        ost.set_parameters(params);
        ost.set_time_base(ff::Rational::new(1, 90_000));
        if let Some(lang) = info.language.as_deref().and_then(crate::dvd::three_letters) {
            let mut meta = ff::Dictionary::new();
            meta.set("language", &lang);
            ost.set_metadata(meta);
        }
        let out_index = ost.index();
        unsafe {
            (*ost.parameters().as_mut_ptr()).codec_tag = 0;
            set_pid(&mut ost, to_ts, pids.caption(nth, info.pid));
        }
        caption_pending.push(out_index);
    }

    // The disc's own subtitles. Declared exactly as they arrived, like the
    // captions -- but where the captions land in a container that has a name
    // for them, these land in one that has a name for them only in Blu-ray's
    // own framing. Asked for a plain `.ts` the muxer writes them as private
    // data of no stated kind, and everything reads that back as `bin_data`:
    // carried, declared, and invisible. The map written over the muxer's own
    // says what they are; see [`declared_as`] and [`crate::si::Declared`].
    let mut graphics_pending: Vec<usize> = Vec::new();
    for (nth, info) in graphics.iter().enumerate() {
        let params = ictx
            .stream(info.stream_index)
            .ok_or_else(|| anyhow!("graphics stream {} vanished", info.stream_index))?
            .parameters();
        let mut ost = octx.add_stream(ff::encoder::find(ff::codec::Id::None))?;
        ost.set_parameters(params);
        ost.set_time_base(ff::Rational::new(1, 90_000));
        if let Some(lang) = info.language.as_deref().and_then(crate::dvd::three_letters) {
            let mut meta = ff::Dictionary::new();
            meta.set("language", &lang);
            ost.set_metadata(meta);
        }
        let out_index = ost.index();
        unsafe {
            (*ost.parameters().as_mut_ptr()).codec_tag = 0;
            set_pid(&mut ost, to_ts, pids.graphics(nth, info.pid));
        }
        graphics_pending.push(out_index);
    }

    // A DVD's subtitles, converted into the kind a Blu-ray draws: into the
    // file where the caller asked for them inside it, and into a `.sup`
    // beside it where they asked for that -- which needs no stream at all,
    // and is why the index here is an option.
    //
    // The stream is this program's own -- the recording has nothing of the
    // kind in it -- so it is declared from nothing rather than copied from
    // an input stream, and it goes on the number the disc knew the subtitles
    // by (renumbered like everything else where a `.m2ts` is being written).
    let mut converting: Vec<(crate::SubpictureInfo, Option<usize>)> = Vec::new();
    if sup {
        converting.extend(subpictures.iter().map(|info| (info.clone(), None)));
    }
    if inside && to_ts {
        for (nth, info) in subpictures.iter().enumerate() {
            let mut ost = octx.add_stream(ff::encoder::find(ff::codec::Id::None))?;
            ost.set_time_base(ff::Rational::new(1, 90_000));
            if let Some(lang) = info.language.as_deref().and_then(crate::dvd::three_letters) {
                let mut meta = ff::Dictionary::new();
                meta.set("language", &lang);
                ost.set_metadata(meta);
            }
            let out_index = ost.index();
            unsafe {
                let p = ost.parameters().as_mut_ptr();
                (*p).codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_SUBTITLE;
                (*p).codec_id = ff::ffi::AVCodecID::AV_CODEC_ID_HDMV_PGS_SUBTITLE;
                (*p).width = src.video.width as i32;
                (*p).height = src.video.height as i32;
                (*p).codec_tag = 0;
                set_pid(&mut ost, to_ts, pids.graphics(graphics.len() + nth, info.id));
            }
            converting.push((info.clone(), Some(out_index)));
        }
    }

    // The cover, last of the streams so that none of the numbers above
    // moves. Matroska keeps it as a file attached to the file, which no
    // packet is written for; MP4 as a picture stream the muxer writes into
    // the header as `covr`, which has its one packet written straight after
    // the header. That stream still counts as interleaved and never has a
    // second packet, so from then on the muxer lets packets go only once it
    // holds `max_interleave_delta` (ten seconds) of them: the same order,
    // and ten seconds more of the recording in memory.
    let poster_stream = match &opts.poster {
        Some(poster) if carries_poster(octx.format().name()) => {
            let matroska = octx.format().name() == "matroska";
            let mut ost = octx.add_stream(ff::encoder::find(ff::codec::Id::None))?;
            ost.set_time_base(ff::Rational::new(1, 90_000));
            let index = ost.index();
            unsafe {
                let st = ost.as_mut_ptr();
                let p = (*st).codecpar;
                (*p).codec_id = ff::ffi::AVCodecID::AV_CODEC_ID_MJPEG;
                (*p).width = poster.width as i32;
                (*p).height = poster.height as i32;
                (*p).codec_tag = 0;
                if matroska {
                    (*p).codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_ATTACHMENT;
                    // The muxer writes the extradata as the attachment's bytes.
                    let n = poster.jpeg.len();
                    let buf = ff::ffi::av_mallocz(n + ff::ffi::AV_INPUT_BUFFER_PADDING_SIZE as usize)
                        as *mut u8;
                    if buf.is_null() {
                        return Err(anyhow!("out of memory for the cover picture"));
                    }
                    std::ptr::copy_nonoverlapping(poster.jpeg.as_ptr(), buf, n);
                    (*p).extradata = buf;
                    (*p).extradata_size = n as i32;
                } else {
                    (*p).codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_VIDEO;
                    (*st).disposition = ff::ffi::AV_DISPOSITION_ATTACHED_PIC as _;
                }
            }
            let mut meta = ff::Dictionary::new();
            if matroska {
                meta.set("filename", "cover.jpg");
                meta.set("mimetype", "image/jpeg");
            } else {
                meta.set("title", "Cover");
            }
            ost.set_metadata(meta);
            (!matroska).then_some(index)
        }
        _ => None,
    };

    // The chapter list, before the header: Matroska writes it into the
    // header, and the MP4 muxer counts the text track it keeps them in
    // among its tracks from the start. In milliseconds, which is what
    // Matroska counts in and finer than anybody skips to.
    //
    // How long the file runs is the kept ranges end to end, which a
    // crossing between two reels makes a little shorter than this -- a
    // last chapter that ends a moment past the last frame is a chapter that
    // ends with the file.
    if carries_chapters(octx.format().name()) && !opts.chapters.is_empty() {
        // No further than each recording goes: a range asked for past its
        // end is planned as asked.
        let length: f64 = reels
            .iter()
            .zip(&reel_plans)
            .flat_map(|(r, plans)| plans.iter().map(move |p| (r.src.duration, p)))
            .map(|(whole, p)| {
                let t_out = if whole > 0.0 { p.t_out.min(whole) } else { p.t_out };
                (t_out - p.t_in).max(0.0)
            })
            .sum();
        let points = chapter_points(&opts.chapters, length);
        let ms = |t: f64| (t * 1000.0).round() as i64;
        for (n, at) in points.iter().enumerate() {
            let end = points.get(n + 1).copied().unwrap_or(length.max(*at));
            octx.add_chapter(
                n as i64 + 1,
                ff::Rational::new(1, 1000),
                ms(*at),
                ms(end).max(ms(*at)),
                format!("Chapter {:02}", n + 1),
            )?;
        }
    }

    // Per reel as well as per track. The frames are the reel's own, cut
    // against the reel's own ranges, and where the seam falls inside a frame
    // is a fact about the recording that frame came off.
    let threads: Vec<Threads> = reels
        .iter()
        .enumerate()
        .map(|(n, reel)| {
            if n == master {
                Threads {
                    audio: audios.iter().cloned().map(Some).collect(),
                    captions: captions.iter().cloned().map(Some).collect(),
                    graphics: true,
                }
            } else {
                // By where the master's track sits among all of the master's
                // tracks, not among the ones kept: with the main sound dropped
                // to keep the second, the output's first track is the
                // master's second, and every other recording has to give its
                // second as well -- not its first. `recast` counts the same way.
                Threads {
                    audio: audios
                        .iter()
                        .map(|a| {
                            src.audios
                                .iter()
                                .position(|x| x.stream_index == a.stream_index)
                                .and_then(|p| reel.src.audios.get(p).cloned())
                        })
                        .collect(),
                    // Captions by place among their own kind and format, though:
                    // a broadcast lists its caption and its crawl in either
                    // order, and counted together the second recording's
                    // captions went onto the master's crawl, and an ARIB
                    // track could be handed to a TTML one.
                    captions: captions
                        .iter()
                        .map(|c| {
                            let same = |x: &&crate::CaptionInfo| {
                                x.kind == c.kind && x.format == c.format
                            };
                            src.captions
                                .iter()
                                .filter(same)
                                .position(|x| x.stream_index == c.stream_index)
                                .and_then(|p| reel.src.captions.iter().filter(same).nth(p).cloned())
                        })
                        .collect(),
                    graphics: false,
                }
            }
        })
        .collect();
    // Whether a track's frames of another channel count are written again by
    // the copy: an ADTS track, smart-rendered, into anything but a transport
    // stream. See [`crate::audio::Mender`].
    let one_shape = !octx.format().name().contains("mpegts");
    let mends = |setup: &AudioSetup| {
        one_shape
            && setup.mode == AudioMode::Smart
            && setup.target == ff::codec::Id::AAC
            && matches!(setup.source_framing, Some(crate::aac::Framing::Adts(_)))
    };
    // The kept stretches of each track of each reel, in the track's samples:
    // where the frames for the boundaries are prepared, and what the shapes
    // are counted over.
    let windows_by_reel: Vec<Vec<Vec<(i64, i64)>>> = (0..reels.len())
        .map(|n| {
            setups
                .iter()
                .enumerate()
                .map(|(k, setup)| {
                    let Some(a) =
                        threads[n].audio[k].as_ref().filter(|_| setup.mode == AudioMode::Smart)
                    else {
                        return Vec::new();
                    };
                    sound_spans[n]
                        .iter()
                        .map(|&(from, to)| {
                            (
                                (from * a.sample_rate as f64).round() as i64,
                                (to * a.sample_rate as f64).round() as i64,
                            )
                        })
                        .collect()
                })
                .collect()
        })
        .collect();
    // The shape most of what is kept is in, which is the one the file's
    // track is written in: read off every kept frame's header, as the edges
    // alone miss a film kept with stereo at both ends. Counted over every
    // reel, as `own_kept` is. See [`crate::audio::Mender::settle`].
    //
    // Before the header, which is where a Matroska file states its channel
    // count, and the count has to be the one the track is written in: told
    // the track's head shape while the frames were the film's 5.1, an .mkv
    // said Channels 2 over a CodecPrivate of 6, an .mp4 a channelcount of 2
    // over an esds of 6.
    //
    // Every such track of a reel in one read: counted track by track, a
    // broadcast with a commentary track read its kept part twice.
    let mut tallies: Vec<std::collections::HashMap<u8, u64>> = vec![Default::default(); setups.len()];
    for (n, reel) in reels.iter().enumerate() {
        let mut tracks: Vec<_> = setups
            .iter()
            .zip(tallies.iter_mut())
            .enumerate()
            .filter(|(_, (setup, _))| mends(setup))
            .filter_map(|(k, (_, tally))| {
                threads[n].audio[k].as_ref().map(|a| (a, windows_by_reel[n][k].as_slice(), tally))
            })
            .collect();
        crate::audio::kept_shapes_of(reel.src, &mut tracks)?;
    }
    let mut settled: Vec<Option<u8>> = vec![None; setups.len()];
    for (k, setup) in setups.iter().enumerate() {
        // Nothing read (no header at the track's rate): the edges' answer.
        if mends(setup) && !tallies[k].is_empty() {
            settled[k] = crate::audio::kept_majority(&tallies[k], &setup.info);
        }
    }
    // Copied by request, the file's track is the shape of the first frame
    // it keeps, which is what the muxer describes it by; and the stream
    // says that. See [`crate::audio::first_kept_shape`].
    for (k, setup) in setups.iter().enumerate() {
        let copied = one_shape
            && setup.mode == AudioMode::Copy
            && setup.target == ff::codec::Id::AAC
            && matches!(setup.source_framing, Some(crate::aac::Framing::Adts(_)));
        if !copied {
            continue;
        }
        let first = (0..reels.len()).find_map(|n| {
            let a = threads[n].audio[k].as_ref()?;
            let &(from, to) = sound_spans[n].first()?;
            let rate = a.sample_rate as f64;
            Some((n, a, ((from * rate).round() as i64, (to * rate).round() as i64)))
        });
        if let Some((n, a, window)) = first {
            settled[k] = crate::audio::first_kept_shape(reels[n].src, a, window)?;
        }
    }
    // And the stream says it. Only where the mender is moved off the track's
    // own shape (see [`crate::audio::Mender::settle`]): everywhere else the
    // count agrees with what was declared and the header is as it was.
    for ((setup, &(out_index, _)), shape) in setups.iter().zip(&audio_pending).zip(&settled) {
        let Some(config) = *shape else { continue };
        if Some(config) == crate::adts::channel_config(setup.info.channels) {
            continue;
        }
        // `channel_config`'s numbers: 7 is 7.1.
        let channels = match config {
            c @ 1..=6 => i32::from(c),
            7 => 8,
            _ => continue,
        };
        if let Some(ost) = octx.stream_mut(out_index) {
            unsafe {
                let p = ost.parameters().as_mut_ptr();
                if (*p).ch_layout.nb_channels != channels {
                    ff::ffi::av_channel_layout_uninit(&mut (*p).ch_layout);
                    ff::ffi::av_channel_layout_default(&mut (*p).ch_layout, channels);
                }
            }
        }
    }

    {
        // Scoped: the leftovers borrow the context, and everything below
        // needs it back. Anything still in here is an option this muxer did
        // not recognise -- worth tripping over while developing.
        open_file(&mut octx, output)?;
        let left = octx.write_header_with(muxer_opts)?;
        debug_assert!(
            left.iter().next().is_none(),
            "muxer ignored an option: {:?}",
            left.iter().map(|(k, _)| k.to_string()).collect::<Vec<_>>()
        );
    }

    if let (Some(index), Some(poster)) = (poster_stream, &opts.poster) {
        let mut packet = ff::Packet::copy(&poster.jpeg);
        packet.set_stream(index);
        packet.set_pts(Some(0));
        packet.set_dts(Some(0));
        packet.set_flags(ff::packet::Flags::KEY);
        packet.write_interleaved(&mut octx)?;
    }

    // write_header is free to replace the stream's time base with whatever the
    // container actually uses, so every packet has to be rescaled from the
    // tick scale we built timestamps in into the one that got written.
    let out_tb = octx
        .stream(0)
        .ok_or_else(|| anyhow!("no output stream"))?
        .time_base();

    // Said once, where a reel carries something the output has no second
    // place for. None of it stops a cut: what a joined file holds is the
    // master's streams, and a reel is being written into them.
    for (n, reel) in reels.iter().enumerate() {
        if n == master {
            continue;
        }
        // Against every track the master has, not the ones kept: with one of
        // the master's dropped, the reel's track in its place is dropped with
        // it rather than spare, and counted against the kept ones a join of
        // two one-track recordings with the master's dropped said the other
        // carried "1 more sound track than the master does".
        let spare = reel.src.audios.len().saturating_sub(src.audios.len());
        if spare > 0 {
            crate::note_once(format!(
                "note: {} carries {spare} more sound track(s) than the master does, and the \
                 file has only the master's. They are not written.",
                reel.src.path,
            ));
        }
        // And captions the same way, counted among their own kind and
        // format as `Threads::captions` places them: a reel with a caption
        // track joined onto a master with none had it left out unsaid.
        let spare: usize = [crate::TextKind::Caption, crate::TextKind::Superimpose]
            .into_iter()
            .flat_map(|kind| {
                [crate::TextFormat::Arib, crate::TextFormat::Ttml].map(|format| (kind, format))
            })
            .map(|(kind, format)| {
                let count = |of: &[crate::CaptionInfo]| {
                    of.iter().filter(|c| c.kind == kind && c.format == format).count()
                };
                count(&reel.src.captions).saturating_sub(count(&src.captions))
            })
            .sum();
        if spare > 0 {
            crate::note_once(format!(
                "note: {} carries {spare} more caption stream(s) than the master does, and the \
                 file has only the master's. They are not written.",
                reel.src.path,
            ));
        }
        if !reel.src.graphics.is_empty() || !reel.src.subpictures.is_empty() {
            crate::note_once(format!(
                "note: the subtitles a disc draws are carried from the master only, so {}'s \
                 own are not in the file. A display set puts something on screen and a later \
                 one takes it off, and two recordings cannot share one plane.",
                reel.src.path,
            ));
        }
    }
    // Smart mode re-encodes the frames the boundaries fall inside, before any
    // of them is written, so that the pass below can stay a copy with a
    // lookup in it. Two frames per range edge, in a file of tens of
    // thousands -- per track, since where a boundary falls inside a frame is
    // a fact about one track's framing and not about the recording.
    let mut nth_of_all = 0usize;
    // Whether the cut keeps any of each track's own shape, from the frames
    // at the ranges' edges. See `decided` in [`crate::audio::Mender`].
    let mut own_kept = vec![false; setups.len()];
    let mut patches_by_reel: Vec<Vec<std::collections::HashMap<i64, crate::audio::Patch>>> =
        Vec::with_capacity(reels.len());
    for (n, reel) in reels.iter().enumerate() {
        let base = nth_of_all;
        nth_of_all += reel_plans[n].len();
        let mut per_track = Vec::with_capacity(setups.len());
        for (k, setup) in setups.iter().enumerate() {
            let Some(a) = threads[n].audio[k].as_ref().filter(|_| setup.mode == AudioMode::Smart)
            else {
                per_track.push(Default::default());
                continue;
            };
            let windows = &windows_by_reel[n][k];
            // The rate the track is written at, settled once in
            // [`plan_audio`]: the frames at a seam are spliced in among
            // the recording's own and have to have been written at what
            // the rest of it was.
            per_track.push(crate::audio::boundary_patches(
                reel.src,
                a,
                windows,
                setup.bit_rate,
                setup.frame_as,
                &fade_lengths,
                base,
                ranges_in_all,
                mends(setup),
                &mut own_kept[k],
            )?);
        }
        patches_by_reel.push(per_track);
    }
    if std::env::var("SMARTCUT_DEBUG").is_ok() {
        for (n, per_track) in patches_by_reel.iter().enumerate() {
            for (setup, p) in setups.iter().zip(per_track) {
                if setup.mode == AudioMode::Smart {
                    crate::say!(
                        "  reel {n} audio 0x{:04x}: {} frame(s) prepared for the boundaries",
                        setup.info.pid,
                        p.len()
                    );
                }
            }
        }
    }

    // The muxer is free to replace the time base of every stream it was
    // given: MPEG-TS keeps 90 kHz whatever it is handed, and MP4 counts in
    // the sample rate.
    let audio_tracks: Vec<AudioTrack> = setups
        .iter()
        .zip(audio_pending)
        .map(|(setup, (out_index, reencoder))| AudioTrack {
            out_index,
            out_tb: octx
                .stream(out_index)
                .map_or(1.0 / 90_000.0, |s| f64::from(s.time_base())),
            info: setup.info.clone(),
            out_rate: setup.sample_rate,
            mode: setup.mode,
            written: 0,
            prev: None,
            end: None,
            head: None,
            // Before the re-encoder is moved in: its own element, where it
            // writes the frames. See [`opening_pce`].
            pce: opening_pce(setup, reencoder.as_ref(), &src.input.url),
            reencoder,
            // Filled in at the head of each reel, from the frames prepared
            // for that reel's own boundaries.
            patches: Default::default(),
            need_sync: mp4ish && matches!(setup.target, ff::codec::Id::TRUEHD | ff::codec::Id::MLP),
            joins_at_sync: matches!(setup.target, ff::codec::Id::TRUEHD | ff::codec::Id::MLP),
            last_out: None,
            dropped: 0,
            frame_secs: setup.frame_secs.unwrap_or(0.0),
            no_length: 0,
            refused: 0,
            end_doubted: false,
            fed_to: None,
            adts: (setup.mode != AudioMode::Reencode
                && setup.target == ff::codec::Id::AAC
                && !matches!(setup.source_framing, Some(crate::aac::Framing::Latm(_))))
            .then_some(match setup.source_framing {
                Some(crate::aac::Framing::Adts(f)) => Some(f),
                _ => None,
            }),
            // Copied by request, the frames are only counted, for the note.
            mender: (mends(setup)
                || (one_shape
                    && setup.mode == AudioMode::Copy
                    && setup.target == ff::codec::Id::AAC
                    && matches!(setup.source_framing, Some(crate::aac::Framing::Adts(_)))))
            .then(|| {
                crate::audio::Mender::new(
                    &setup.info,
                    setup.bit_rate,
                    setup.frame_as.or(setup.source_framing),
                    setup.mode == AudioMode::Smart,
                )
            })
            .flatten(),
        })
        .collect();
    // What the ranges' edges found, told to each track's mender.
    let audio_tracks: Vec<AudioTrack> = audio_tracks
        .into_iter()
        .zip(own_kept.iter().zip(&settled))
        .map(|(mut track, (&own, &shape))| {
            if let Some(m) = track.mender.as_mut() {
                if own {
                    m.keeps_own();
                }
                if let Some(config) = shape {
                    m.settle(config);
                }
            }
            track
        })
        .collect();
    let caption_tracks: Vec<CaptionTrack> = captions
        .iter()
        .zip(caption_pending)
        .map(|(info, out_index)| CaptionTrack {
            out_index,
            out_tb: octx
                .stream(out_index)
                .map_or(1.0 / 90_000.0, |s| f64::from(s.time_base())),
            ttml: info.format == crate::TextFormat::Ttml,
            written: 0,
            last_out: None,
            yielded: Vec::new(),
        })
        .collect();

    // Only the ones that went into the file: what this names is what the map
    // written over the muxer's own has to describe.
    let converted_streams: Vec<crate::SubpictureInfo> = converting
        .iter()
        .filter(|(_, out_index)| out_index.is_some())
        .map(|(info, _)| info.clone())
        .collect();

    let graphics_tracks: Vec<GraphicsTrack> = graphics
        .iter()
        .zip(graphics_pending)
        .map(|(info, out_index)| GraphicsTrack {
            out_index,
            out_tb: octx
                .stream(out_index)
                .map_or(1.0 / 90_000.0, |s| f64::from(s.time_base())),
            in_index: info.stream_index,
            in_tb: info.time_base,
            pid: info.pid,
            written: 0,
            mended: 0,
            plane: Default::default(),
            before_set: None,
            last_out: None,
            aside: None,
        })
        .collect();
    // The converted streams take a track each, at the end of the same list:
    // what is written on one is a display set either way.
    let mut graphics_tracks = graphics_tracks;
    let mut converted: Vec<Converted> = Vec::new();
    // What each `.sup` written beside the cut is called. Settled over all of
    // them at once because the answer for one depends on the others: the only
    // one takes the cut's own name and cannot where there is a second.
    let sup_tags = sup_tags(
        &converting
            .iter()
            .filter(|(_, out_index)| out_index.is_none())
            .map(|(info, _)| (info.language.clone(), info.id, None))
            .chain(
                aside
                    .iter()
                    .map(|info| (info.language.clone(), info.pid, Some(info.stream_index))),
            )
            .collect::<Vec<_>>(),
    );
    let mut sup_at = 0usize;
    for (info, out_index) in &converting {
        let palette = crate::dvd::subtitles_of(&src.path)
            .map(|s| s.palette)
            .unwrap_or_else(crate::vobsub::Palette::grey);
        let screen = (src.video.width as u16, src.video.height as u16);
        converted.push(Converted {
            track: graphics_tracks.len(),
            id: info.id,
            screen,
            reader: crate::vobsub::Reader::open(&palette, screen)?,
            composer: Default::default(),
        });
        // Where it has no stream of the output to be written to, it has a
        // file of its own beside it instead.
        let destination = out_index.is_none().then(|| {
            let tag = sup_tags.get(sup_at).cloned().flatten();
            sup_at += 1;
            Aside::Sup(crate::pgs::Sup::new(tag))
        });
        graphics_tracks.push(GraphicsTrack {
            out_index: out_index.unwrap_or(usize::MAX),
            out_tb: out_index
                .and_then(|at| octx.stream(at))
                .map_or(1.0 / 90_000.0, |s| f64::from(s.time_base())),
            // No stream to read it off: this one is written, not carried.
            in_index: usize::MAX,
            in_tb: 1.0 / 90_000.0,
            pid: info.id,
            written: 0,
            mended: 0,
            plane: Default::default(),
            before_set: None,
            last_out: None,
            aside: destination,
        });
    }

    // And the streams going the other way: a Blu-ray's graphics, read back
    // and written beside the cut. A track each, like the rest, and the only
    // ones with no stream in the file to be written to. See [`Aside`].
    //
    // Numbered from 0x20, which is where a DVD numbers its own subtitles and
    // the only convention there is to follow. A recording never has both
    // kinds, so nothing collides.
    let mut aside_streams: Vec<(crate::GraphicsInfo, i32)> = Vec::new();
    for (k, info) in aside.iter().enumerate() {
        let id = 0x20 + k as i32;
        let destination = if sup {
            let tag = sup_tags.get(sup_at).cloned().flatten();
            sup_at += 1;
            Aside::Sup(crate::pgs::Sup::new(tag))
        } else {
            aside_streams.push((info.clone(), id));
            Aside::Redrawn(Redrawn {
                id,
                reader: crate::pgs::read::Reader::open((
                    src.video.width as u16,
                    src.video.height as u16,
                ))?,
                building: Vec::new(),
                at: None,
                pending: None,
            })
        };
        graphics_tracks.push(GraphicsTrack {
            // No stream: this one is turned aside before it reaches the file.
            out_index: usize::MAX,
            out_tb: 1.0 / 90_000.0,
            in_index: info.stream_index,
            in_tb: info.time_base,
            pid: info.pid,
            written: 0,
            mended: 0,
            plane: Default::default(),
            before_set: None,
            last_out: None,
            aside: Some(destination),
        });
    }

    // The pair beside the cut, if anything is going into it: a DVD's own
    // subtitles, or a Blu-ray's read back into the same shape.
    //
    // A DVD's palette is not in the stream -- see [`crate::vobsub`] -- so the
    // disc is asked for it here, which is one small read of an index. A
    // Blu-ray's is not anywhere: every display set carries its own colours,
    // as many as 256 of them, so one of sixteen is built as the subtitles go
    // past and written over the top of this at the end. See
    // [`crate::vobsub::Ink`].
    // The one reporter, shared by the two passes that a transport stream is
    // written in, and throttled once for both of them: what a caller is shown
    // is a single bar over the whole job, so it has to be a single sequence.
    // See [`Pass`] and [`WRITING_SHARE`].
    // A standalone `.m2ts` keeps the last part of the bar for its arrival
    // times, and the passes before share what is left. See [`Pass::Arrivals`].
    let arrivals = crate::m2ts::standalone(output, opts.disc_clip);
    let rest = if arrivals { 1.0 - ARRIVALS_SHARE } else { 1.0 };
    let share = rest * if wants_tables { WRITING_SHARE } else { 1.0 };
    let progress = progress.map(std::sync::Arc::new);
    let told = std::sync::Arc::new(std::sync::Mutex::new(crate::Told::new()));
    let say = |pass: Pass, base: f64, span: f64| {
        let (p, told) = (progress.clone(), told.clone());
        p.map(move |p| {
            Box::new(move |f: f64| {
                let done = base + f * span;
                // The throttle is on the job's figure, since that is what a
                // bar is drawn from; the pass's own is worked back out of it
                // so that both describe the same moment. See [`Pass`].
                // A pass given none of the job -- the tables of a cut whose
                // writing is the whole of it, where only the map is corrected
                // -- is over as soon as it is anywhere: nought over nought is
                // not a figure a screen can draw.
                let within = |d: f64| {
                    if span > 0.0 {
                        ((d - base) / span).clamp(0.0, 1.0)
                    } else {
                        1.0
                    }
                };
                told.lock().unwrap().at(
                    Some(&|d: f64| p(pass, d, within(d))),
                    done,
                );
            }) as Box<dyn Fn(f64) + Send + Sync>
        })
    };
    let writing_report = say(Pass::Writing, 0.0, share);
    let tables_report = say(Pass::Tables, share, rest - share);
    let arrivals_report = say(Pass::Arrivals, rest, 1.0 - rest);

    let wanted = (!subpictures.is_empty() && converted.is_empty()) || !aside_streams.is_empty();
    let subpictures = wanted.then(|| {
        let from_disc = !subpictures.is_empty() && converted.is_empty();
        let palette = if from_disc {
            crate::dvd::subtitles_of(&src.path)
                .map(|s| s.palette)
                .unwrap_or_else(crate::vobsub::Palette::grey)
        } else {
            crate::vobsub::Palette::grey()
        };
        let mut side =
            crate::vobsub::Sidecar::new(src.video.width as u16, src.video.height as u16, palette);
        if from_disc {
            for s in &subpictures {
                side.declare(s.id as u8, s.language.clone());
            }
        }
        for (info, id) in &aside_streams {
            side.declare(*id as u8, info.language.clone());
        }
        Subpictures {
            side,
            ink: (!aside_streams.is_empty()).then(crate::vobsub::Ink::default),
            standing: Vec::new(),
            refused: 0,
            dropped: opts.drop_subpictures.clone(),
        }
    });

    let mut writer = Writer {
        av1_mp4,
        on_a_ts: src.on_a_ts,
        into_ts: octx.format().name().contains("mpegts"),
        octx,
        field_ticks: den,
        sub: grid.sub,
        our_tb: grid.time_base(),
        out_tb,
        // DTS trails PTS by the stream's reorder depth. Being generous costs
        // nothing: the muxer writes an edit list for the negative lead-in,
        // just as it would for any encoder's output.
        //
        // The deepest of every reel's, not the master's alone: a recording
        // copied in after a master that reorders less had its B pictures
        // arrive after pictures shown later than them, and each was dropped
        // as though the recording were damaged.
        depth: opts.reorder_depth.unwrap_or(
            reels
                .iter()
                .map(|r| r.src.video.has_b_frames.max(0) as i64)
                .chain(std::iter::once(src.video.has_b_frames.max(0) as i64))
                .max()
                .unwrap_or(0),
        ),
        pending: Default::default(),
        seen: Default::default(),
        shown: Default::default(),
        first_shown: None,
        last_dts: None,
        written: 0,
        skipped: 0,
        repeats: 0,
        ogg_theora: None,
        halves: 0,
        audio: audio_tracks,
        lengths: Default::default(),
        laid: Default::default(),
        captions: caption_tracks,
        graphics: graphics_tracks,
        subpictures,
        converted,
        progress: writing_report,
        expected: all_plans()
            .flat_map(|p| &p.segments)
            .map(|s| s.frames as i64)
            .sum(),
        shrink: shrink_for(src, opts),
        held: None,
        opening: false,
        keep_last: false,
        hold_latest: false,
        ends: None,
        top_written: None,
        h264_sets: None,
        mpeg4_delay: None,
    };
    writer.ogg_theora = OggTheora::of(&writer.octx);

    // What a reel that does not match is written into: the master's own
    // size, rate, codec and pixels, and what its pictures cost per second.
    let shaped = conformed::Shaped {
        video: &src.video,
        params: &params,
        bit_rate: default_bit_rate(src),
    };
    let mut display_base: i64 = 0;
    let mut pictures: i64 = 0;
    // Where each of the master's kept ranges began in the output, which is
    // what the tables grafted on afterwards are placed against. The master's
    // and no others: the broadcast being described is the one the master
    // came off, and a reel written after it is a stretch of the same file
    // that carries no account of itself. See [`graft_tables`].
    let mut range_starts: Vec<f64> = Vec::with_capacity(plans.len());
    // And where every other reel's ranges began, for that reel's own data
    // broadcast: which reel, which of its ranges, how many of the master's
    // came before it, and where in the output. See [`reel_carousels`].
    let mut other_starts: Vec<(usize, usize, usize, f64)> = Vec::new();
    // Which range of the whole job this is. A seam is a seam whether the
    // range before it came off this recording or off the one before it, so
    // everything that asks "is there something on the other side of this
    // edge" counts across the reels rather than within one.
    let mut nth = 0usize;
    // Where on the output the last dissolve or wipe began, for the captions
    // of the reel it opens. See [`take_caption`].
    let mut crossing_began: Option<f64> = None;
    // The master's measured frame lengths, for the reels that need their own.
    let master_frames: Vec<f64> = writer.audio.iter().map(|t| t.frame_secs).collect();
    for (reel_no, reel) in reels.iter().enumerate() {
        let rsrc = reel.src;
        let thread = &threads[reel_no];
        writer.opening = reel_no > 0;
        // A frame length measured off this reel's own timestamps, where the
        // master's packets carry theirs and so had none measured. A Blu-ray
        // title's TrueHD has a length on every frame and a Matroska file's
        // has none: joined after the title, every frame of the .mkv's sound
        // was a frame of no length, and the file had no sound for the whole
        // of it. Taken only where the master had nothing to go by, so a
        // join that wrote its sound before writes it as it did.
        if !std::ptr::eq(rsrc, src) {
            for (k, track) in writer.audio.iter_mut().enumerate() {
                track.frame_secs = master_frames[k];
                let Some(info) = thread.audio[k].as_ref().filter(|_| master_frames[k] <= 0.0)
                else {
                    continue;
                };
                if let Ok(mut probe) = crate::input::demux(&rsrc.input.url) {
                    track.frame_secs = assumed_frame(&mut probe, info).unwrap_or(0.0);
                }
            }
        } else {
            for (k, track) in writer.audio.iter_mut().enumerate() {
                track.frame_secs = master_frames[k];
            }
        }
        // The segment of this reel written last, for a copy that follows a
        // copy without carrying on from it. See [`after_a_copy`].
        let mut written_last: Option<(SegmentKind, Option<f64>)> = None;
        // How this reel's copied pictures are put into the output's framing.
        // The master's answer was worked out above; a recording joined on
        // brings its own framing and its own parameter sets, and copied
        // under the master's it came out as a transport stream's start codes
        // in an MP4, or an MP4's lengths in a transport stream -- or, from
        // one MP4 into another, decoded against the first one's sets.
        let own = std::ptr::eq(rsrc, src);
        let (reel_reframe, reel_unframe) = if own {
            (None, None)
        } else {
            framing_for(rsrc, reframe.as_ref())?
        };
        let (reframe_here, unframe_here) = if own {
            (reframe.as_ref(), unframe.as_ref())
        } else {
            (reel_reframe.as_ref(), reel_unframe.as_ref())
        };
        // The frames prepared for this reel's own boundaries, and a clean
        // sheet for the lookup that places them: what `prev` remembers is
        // the frame before, and at a reel's first range the frame before
        // came off another recording.
        //
        // A run of frames the mender holds is the recording before's: it is
        // finished here, onto that recording's part of the file.
        for k in 0..writer.audio.len() {
            let ready = writer.audio[k].mender.as_mut().map(|m| m.close()).unwrap_or_default();
            writer.push_mended(k, ready)?;
        }
        for (k, track) in writer.audio.iter_mut().enumerate() {
            track.patches = std::mem::take(&mut patches_by_reel[reel_no][k]);
            track.prev = None;
        }
        // And the decoder in front of each track's encoder, where the track
        // is one this file writes rather than copies. The encoder stays:
        // see [`crate::audio::Reencoder::retune`].
        if writer.audio.iter().any(|t| t.reencoder.is_some()) {
            let at = crate::input::demux(&rsrc.input.url)?;
            for k in 0..writer.audio.len() {
                let Some(info) = thread.audio[k].clone() else {
                    continue;
                };
                let params = at
                    .stream(info.stream_index)
                    .ok_or_else(|| {
                        anyhow!("audio stream {} vanished from {}", info.stream_index, rsrc.path)
                    })?
                    .parameters();
                // See [`crate::aac::decodable`].
                let framing = setups.get(k).and_then(|s| s.source_framing);
                let params = crate::aac::decodable(params, framing, &rsrc.input.url, info.stream_index);
                if let Some(re) = writer.audio[k].reencoder.as_mut() {
                    re.retune(params, &info)?;
                }
            }
        }
        // What this reel is written as: the plan it was given where it
        // matches the master, and one segment per range where it does not.
        for (plan_no, plan) in reel_plans[reel_no].iter().enumerate() {
        // A run of frames the mender still holds is the range before's, and
        // where its sound reaches (`end`) is what this range opens against:
        // written out first. See [`crate::audio::Mender`].
        for k in 0..writer.audio.len() {
            let ready = writer.audio[k].mender.as_mut().map(|m| m.close()).unwrap_or_default();
            writer.push_mended(k, ready)?;
            // And this range opens afresh. See `AudioTrack::head`.
            writer.audio[k].head = None;
        }
        // Every range after the first drops a decoder that is already reading
        // into a stream from somewhere else. A TrueHD frame is read against
        // the last major sync seen, so one joined anywhere else is read
        // against a header belonging to another part of the recording: the
        // restart header no longer matches, the matrix count runs past what
        // the format allows, and the frames come out as noise or are thrown
        // away. So the track waits for a sync at every seam, exactly as it
        // does when the file is opened. What that costs is up to a sync
        // interval of sound -- 16 access units, about 13 ms, on the discs
        // measured here.
        if nth > 0 {
            for track in writer.audio.iter_mut() {
                track.need_sync = track.joins_at_sync;
            }
        }
        // Anchor this range's audio to the output time its video starts at.
        // display_base counts fields, so two per frame.
        let target_start = display_base as f64 * grid.unit();
        if reel_no == master {
            range_starts.push(target_start);
        } else {
            other_starts.push((reel_no, plan_no, range_starts.len(), target_start));
        }
        // How far each track actually laid down runs ahead of or behind where
        // this range's video starts. Zero for the first range, which is
        // positioned by the track's own start offset instead. Kept per track:
        // two tracks of the same recording drift by different amounts,
        // because their frames fall at different instants.
        let audio_ctx: Vec<AudioCtx> = writer
            .audio
            .iter()
            .enumerate()
            .filter_map(|(track, t)| {
                // The reel's own track for this one, where it has one. A
                // reel that has not got it writes nothing there, and the
                // track carries a gap for the reel's length.
                let info = thread.audio[track].as_ref()?;
                // A track that stops seconds short of where this range starts
                // has not drifted: the reel before had no such track, and the
                // gap it left is the file's. Taken as drift, this range read
                // that many seconds of the sound it had cut away and laid it
                // in front of its own start. So the track starts over here,
                // as it does on the first range.
                let gap = t.end.is_some_and(|end| end - target_start < -0.5);
                let drift = if gap { 0.0 } else { t.end.map_or(0.0, |end| end - target_start) };
                let (sound_in, sound_out) = sound_spans[reel_no][plan_no];
                let window = (
                    (sound_in * info.sample_rate as f64).round() as i64,
                    (sound_out * info.sample_rate as f64).round() as i64,
                );
                if std::env::var("SMARTCUT_DEBUG").is_ok() {
                    crate::say!(
                        "  range t_in={:.4} t_out={:.4} sound={:.4}-{:.4} target_start={:.4} \
                         track=0x{:04x} end={:?} drift={:+.4}",
                        plan.t_in,
                        plan.t_out,
                        sound_in,
                        sound_out,
                        target_start,
                        info.pid,
                        t.end.map(|v| (v * 1e4).round() / 1e4),
                        drift
                    );
                }
                Some(AudioCtx {
                    track,
                    info,
                    in_index: info.stream_index,
                    in_tb: info.time_base,
                    offset: target_start - sound_in,
                    pick_from: sound_in + drift,
                    min_start: if t.end.is_none() || gap {
                        sound_in
                    } else {
                        f64::NEG_INFINITY
                    },
                    window,
                    // The same answer the frames rewritten at a seam were
                    // shaped with, from the same function and the same range
                    // list: a track re-encoded whole and one spliced have to
                    // fade alike, or two tracks of one recording would.
                    fades: crate::audio::fades_for(
                        fade_lengths.get(nth).copied().unwrap_or((0.0, 0.0)),
                        info.sample_rate,
                        nth,
                        ranges_in_all,
                        window,
                    ),
                    range_in: sound_in,
                    range_out: sound_out,
                    planned_out: plan.t_out,
                    mode: t.mode,
                })
            })
            .collect();
        // Where a dissolve or a wipe crosses from one reel into the next, on
        // the clock of the reel it starts on: `(where it begins on this
        // range, where the next reel's pictures start)`. The caption plane
        // is the incoming reel's from the first of those; see
        // [`take_caption`].
        let crosses = |p: Option<&RangePlan>| match p?.segments.last()? {
            Segment { start, retouch: Some(crate::plan::Retouch::Cross { theirs, .. }), .. } => {
                Some((*start, *theirs))
            }
            _ => None,
        };
        let crossing_out = (plan_no + 1 == reel_plans[reel_no].len())
            .then(|| crosses(Some(plan)))
            .flatten();
        let crossing_in = (plan_no == 0 && reel_no > 0)
            .then(|| crosses(reel_plans[reel_no - 1].last()))
            .flatten()
            .map(|(_, theirs)| theirs);
        let began = if crossing_in.is_some() { crossing_began.take() } else { None };
        if let Some((start, _)) = crossing_out {
            crossing_began = Some(start + target_start - plan.t_in);
        }
        // Where this range's 4K subtitles give way to the next reel's: where
        // that reel's first one goes up inside the crossing, on this reel's
        // clock. A document up then is clipped to it, and one this reel
        // would put up from then on is not carried -- what [`take_caption`]
        // does for a broadcast's. With nothing of the next reel's up in the
        // crossing, this reel's are carried to the range's end as before.
        let mut ttml_until = vec![plan.t_out; writer.captions.len()];
        if let (Some((start, theirs)), Some(next), Some(next_plan)) = (
            crossing_out,
            reels.get(reel_no + 1),
            reel_plans.get(reel_no + 1).and_then(|p| p.first()),
        ) {
            let lo = next_plan
                .segments
                .first()
                .map_or(next_plan.t_in, |s| s.start)
                .min(next_plan.t_in);
            for (track, t) in writer.captions.iter().enumerate() {
                let Some(info) = threads[reel_no + 1].captions[track].as_ref() else {
                    continue;
                };
                if !t.ttml || theirs >= lo {
                    continue;
                }
                let theirs_ctx = CaptionCtx {
                    track,
                    in_index: info.stream_index,
                    in_tb: info.time_base,
                    offset: 0.0,
                    ttml: true,
                    base: info.base,
                    range: (theirs, next_plan.t_out),
                    yields_from: f64::INFINITY,
                };
                let docs = read_ttml_crossing(next.src, &theirs_ctx, theirs, lo)?;
                if let Some((begin, _, _)) = docs.first() {
                    ttml_until[track] = plan.t_out.min(start + (begin.max(theirs) - theirs));
                }
            }
        }
        // Where on the reel's clock the range's first picture is, which is
        // what goes at `target_start`: the range's own start, except where a
        // re-encoded head opens between pictures, on the first picture after
        // it. The sound is laid from there (see [`sound_span`]), and so are
        // the captions, the subtitles and a DVD's subpictures: from the range
        // start they went in that much later than their pictures -- up to a
        // frame, on the command line's seconds.
        let picture_in = sound_spans[reel_no][plan_no].0;
        let caption_ctx: Vec<CaptionCtx> = writer
            .captions
            .iter()
            .enumerate()
            .filter_map(|(track, t)| {
                let info = thread.captions[track].as_ref()?;
                Some(CaptionCtx {
                    track,
                    in_index: info.stream_index,
                    in_tb: info.time_base,
                    offset: target_start - picture_in,
                    ttml: t.ttml,
                    base: info.base,
                    range: (plan.t_in, ttml_until[track]),
                    // Only where the next reel has a line of its own to put
                    // up on this track: with none, what this one sends in
                    // the crossing (a clear among it) is all there is.
                    yields_from: match crossing_out {
                        Some((start, _))
                            if threads
                                .get(reel_no + 1)
                                .is_some_and(|next| next.captions[track].is_some()) =>
                        {
                            start
                        }
                        _ => f64::INFINITY,
                    },
                })
            })
            .collect();
        // A 4K recording's subtitles that are already up when the range
        // opens. See [`read_ttml_before`].
        //
        // A reel that a dissolve or a wipe opens shows its own from where the
        // crossing begins, `theirs` on its clock: what is up there and what
        // goes up inside the crossing, each at its own time and not before
        // the crossing's first frame. See [`read_ttml_crossing`].
        let claims_from = plan.segments.first().map_or(plan.t_in, |s| s.start);
        let ttml_from = claims_from.min(plan.t_in);
        for caption in caption_ctx.iter().filter(|c| c.ttml) {
            match crossing_in.filter(|&theirs| theirs < ttml_from) {
                Some(theirs) => {
                    let from = began.map_or(theirs, |b| theirs.max(b - caption.offset));
                    let head = CaptionCtx {
                        range: (from, caption.range.1),
                        ..*caption
                    };
                    let docs = read_ttml_crossing(rsrc, &head, theirs, ttml_from)?;
                    for (begin, shift, data) in docs {
                        write_ttml(&head, &data, begin, shift, &mut writer)?;
                    }
                }
                None => {
                    for (begin, shift, data) in read_ttml_before(rsrc, caption, plan.t_in)? {
                        write_ttml(caption, &data, begin, shift, &mut writer)?;
                    }
                }
            }
        }
        // And a broadcast's caption line already up. See
        // [`read_caption_before`]. Looked back from where the first segment
        // begins claiming statements, so that none is carried twice or by
        // neither.
        //
        // A reel that a dissolve or a wipe opens has its pictures on screen
        // from where the crossing begins, `theirs` on its own clock, which is
        // before this range starts: the crossing is written by the reel
        // before. Its captions go with its pictures (see [`take_caption`]):
        // the line up at `theirs` goes up where the crossing begins, and what
        // it sends inside the crossing at its own time. Looked back from the
        // range's start instead, the line was held to the crossing's end and
        // the outgoing reel's last line stood through it.
        let crossed = crossing_in.filter(|&theirs| theirs < claims_from);
        for caption in caption_ctx.iter().filter(|c| !c.ttml) {
            let (up, sent) = read_caption_before(
                rsrc,
                caption,
                crossed.unwrap_or(claims_from),
                claims_from,
            )?;
            // Not before the crossing's first frame, which the reel's own
            // seconds can miss by a fraction of one: the crossing is laid
            // on the output's frames from where the reel before ended.
            let began = began.unwrap_or(f64::NEG_INFINITY);
            let at = match crossed {
                Some(theirs) => (theirs + caption.offset).max(began),
                // The line already up goes up with the range's first
                // picture, as it always has.
                None => claims_from.min(plan.t_in) - plan.t_in + target_start,
            };
            let mut out: Vec<(f64, ff::Packet)> = up.into_iter().map(|p| (at, p)).collect();
            out.extend(sent.into_iter().map(|(t, p)| ((t + caption.offset).max(began), p)));
            // What the reel before sent in the crossing, up to this reel's
            // first statement (see [`take_caption`]). Ahead of this reel's
            // own at the same instant, which replace it.
            let first = out
                .iter()
                .find(|(_, p)| {
                    let mut says = false;
                    if let Some(data) = p.data() {
                        crate::caption::data_groups(data, |id, _| {
                            says |= crate::caption::is_statement(id);
                        });
                    }
                    says
                })
                .map_or(f64::INFINITY, |(at, _)| *at);
            let held = std::mem::take(&mut writer.captions[caption.track].yielded);
            let mut all: Vec<(f64, ff::Packet)> =
                held.into_iter().filter(|(t, _)| *t < first).collect();
            all.extend(out);
            all.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (t, packet) in all {
                writer.push_caption(caption.track, packet, t)?;
            }
        }
        // Held for a reel that turned out to have nothing to replace it with.
        for track in 0..writer.captions.len() {
            for (t, packet) in std::mem::take(&mut writer.captions[track].yielded) {
                writer.push_caption(track, packet, t)?;
            }
        }
        // Only the master's, and the reason is in [`Threads::graphics`].
        let graphics_ctx: Vec<GraphicsCtx> = if thread.graphics {
            writer
                .graphics
                .iter()
                .enumerate()
                .map(|(track, t)| GraphicsCtx {
                    track,
                    in_index: t.in_index,
                    in_tb: t.in_tb,
                    offset: target_start - picture_in,
                    ends: plan.t_out,
                })
                .collect()
        } else {
            Vec::new()
        };
        // A disc's subtitles go with the pictures too, as the captions do
        // above: a reel a dissolve or a wipe opens (the master, whose
        // subtitles are the only ones carried) shows what is up at `theirs`
        // from the crossing's first frame, and what goes up inside the
        // crossing at its own time. Looked back from the range's start
        // instead, a subtitle shown and gone inside a 3 s crossing was lost
        // and the next one went up late. `look` is where the look back
        // stands on the reel's clock, `head` where that goes on the output.
        let shift = target_start - picture_in;
        let not_before = began.unwrap_or(f64::NEG_INFINITY);
        let (look, head) = match crossed {
            Some(theirs) => (theirs, (theirs + shift).max(not_before)),
            None => (plan.t_in, target_start),
        };
        // The same, for a DVD's subtitles: what was on screen when the range
        // opens is written again at its first frame. A unit that had already
        // taken itself down before the cut is not on screen and is not
        // written. See [`crate::vobsub`].
        if thread.graphics
            && !rsrc.subpictures.is_empty()
            && (writer.subpictures.is_some() || !writer.converted.is_empty())
        {
            let before = read_subpictures_before(rsrc, look, crossed.map_or(look, |_| claims_from))?;
            for (id, shown, unit) in before.up {
                let stops = crate::vobsub::stops_after(&unit);
                if stops.is_some_and(|after| shown + after <= look) {
                    continue;
                }
                // A stop is counted from when the unit is shown, which is
                // now the range's first frame: left as it was, the line
                // stood for as long again as it had already been up.
                let unit = match stops {
                    Some(after) => crate::vobsub::stopped_after(&unit, shown + after - look),
                    None => unit,
                };
                // And the start, the same way: a delay that ran from when
                // the unit was handed over is not counted again from the
                // range's first frame.
                let unit = match crate::vobsub::starts_after(&unit) {
                    Some(d) if d > 0.0 => crate::vobsub::started_after(&unit, shown + d - look),
                    _ => unit,
                };
                if let Some(subs) = writer.subpictures.as_mut() {
                    subs.take(id, head, &unit);
                }
                // As inside a segment (see `take_subpicture`): one unit the
                // decoder turns away costs that subtitle, not the cut.
                if let Err(e) = convert_subpicture(id, head, &unit, true, &mut writer) {
                    crate::say!(
                        "note: a subtitle on screen at {:.3}s could not be converted: {e}",
                        look
                    );
                }
            }
            // Shown inside the crossing: carried as a segment carries them.
            for (id, t, unit) in before.sent {
                let at = (t + shift).max(not_before);
                if let Some(subs) = writer.subpictures.as_mut() {
                    subs.take(id, at, &unit);
                }
                if let Err(e) = convert_subpicture(id, at, &unit, false, &mut writer) {
                    crate::say!("note: a subtitle at {t:.3}s could not be converted: {e}");
                }
            }
        }
        // What the recording had on screen at the instant this range opens
        // was put there by a display set the cut left behind, so it is put
        // up again here. See [`crate::pgs`].
        if thread.graphics && !writer.graphics.is_empty() {
            let GraphicsBefore { late, opening } = read_graphics_before(
                rsrc,
                look,
                crossed.map_or(look, |_| claims_from),
                &mut writer,
            )?;
            // How far each set moves: the range's shift, and not before the
            // crossing's first frame (see the captions above), the set kept
            // whole with its own spacing.
            let moved = |set: &[crate::pgs::Held]| {
                let first = set.iter().map(|h| h.pts.min(h.dts)).fold(f64::INFINITY, f64::min);
                if first.is_finite() { shift.max(not_before - first) } else { shift }
            };
            // When the first of the late sets goes up, on each track. A
            // replay is placed a few milliseconds into the range, and a late
            // set that goes up sooner than that would have the older line
            // drawn over it; that track's replay is left out, since the late
            // set replaces what it would have shown within a frame or two.
            let mut late_from = vec![f64::INFINITY; writer.graphics.len()];
            for (track, set) in &late {
                if let (Some(first), Some(at)) = (set.first(), late_from.get_mut(*track)) {
                    *at = at.min(first.pts + moved(set));
                }
            }
            for track in 0..writer.graphics.len() {
                // At a crossing the read went on past `look`; what the
                // crossing opens on is the plane as it stood there.
                let plane = match opening.get(track) {
                    Some(Some(p)) if crossed.is_some() => p,
                    _ => &writer.graphics[track].plane,
                };
                let replay = plane.replay(head);
                if replay.iter().any(|h| h.pts >= late_from[track]) {
                    continue;
                }
                for held in replay {
                    writer.push_graphics(track, &held, 0.0, true)?;
                }
            }
            for (track, set) in late {
                let by = moved(&set);
                for held in &set {
                    writer.push_graphics(track, held, by, true)?;
                }
            }
        }
        // The last range of the cut, on a recording whose last picture's
        // coded length is no measure of it, keeps that picture back for
        // [`Writer::ends`] -- on its own grid only, as [`held_to_the_end`].
        //
        // And on a recording of stills, whose last picture stops where the
        // range does ([`comes_as_stills`]): written for its coded frame, a
        // tenth-a-second slide show cut `--keep 25.5-45` ended on 10 s of
        // picture beside 5 of sound.
        writer.keep_last = reel_no + 1 == reels.len()
            && plan_no + 1 == reel_plans[reel_no].len()
            && (last_held_to_the_end(&rsrc.video) || comes_as_stills(&rsrc.video))
            && Grid::of(rsrc).unit() == grid.unit();
        writer.hold_latest = writer.keep_last && Grid::of(rsrc).divisor.is_some();
        for (n, seg) in plan.segments.iter().enumerate() {
            let first_segment = n == 0;
            // A stretch written in the master's shape -- a reel that does not
            // match it, or a transition -- comes out of an encoder opened for
            // the master's codec, so it is framed the way the master's own
            // pictures are. The reel's framing describes its own codec, and
            // is nothing at all where that is not H.264 or HEVC: an MPEG-2
            // clip joined onto an H.264 master in a `.mkv` had the encoder's
            // start codes written raw into a track that counts lengths.
            let afresh = seg.kind == SegmentKind::Reencode
                && (seg.retouch.is_some() || fits[reel_no].video);
            // What the seam is told where the copy after it holds it to
            // fewer reference frames; see `holding` below.
            let capped: Signalling;
            let mut ctx = SegmentCtx {
                display_base,
                grid,
                reframe: if afresh { reframe.as_ref() } else { reframe_here },
                unframe: unframe_here,
                audio: &audio_ctx,
                captions: &caption_ctx,
                graphics: &graphics_ctx,
                offset: target_start - picture_in,
                subpictures: thread.graphics,
                first: first_segment,
                last: n + 1 == plan.segments.len(),
                signalling: &signalling,
            };
            // Each segment reports the span it actually occupied, so the
            // next one starts exactly where it ended -- no reliance on the
            // planner's frame arithmetic, which cannot see either the
            // stream's frame phase or its pulldown.
            // A transition's pictures are in neither recording, so its
            // stretch goes through the path that makes pictures rather than
            // the one that splices them -- whatever shape the reel is.
            // A head written for an H.264 copy that follows it waits for
            // that copy's first picture, which is what says whether the
            // head's picture order has to be moved along. See [`poc_seam`].
            // A range's re-encoded tail is a head the same way to the next
            // range of this recording, where that one opens on a copy.
            //
            // The next range that writes anything, as [`open_the_reel`]
            // reads it: a range thinner than a picture writes nothing, and
            // asked about instead, it let the copy after it follow the tail
            // unheld -- `--keep` a sliver between two ranges of an x264
            // file with no IDR entry points lost 7 of 85 pictures and had
            // 53 copied ones differ.
            let after = match plan.segments.get(n + 1) {
                Some(next) => Some(next),
                None => reel_plans[reel_no]
                    .get(plan_no + 1..)
                    .and_then(|rest| rest.iter().find_map(|p| p.segments.first())),
            };
            let holding = seg.kind == SegmentKind::Reencode
                && !fits[reel_no].video
                && rsrc.video.codec == "h264"
                && after.is_some_and(|s| s.kind == SegmentKind::Copy);
            if holding {
                let head = match ctx.reframe {
                    Some(r) => NalFraming::Length(r.nal_length),
                    None => NalFraming::AnnexB,
                };
                let copy = match (reframe_here, unframe_here) {
                    (Some(r), _) => NalFraming::Length(r.nal_length),
                    (None, Some(_)) => NalFraming::AnnexB,
                    (None, None) => rsrc.video.framing,
                };
                writer.hold(head, copy)?;
                // And written with no more reference frames than that copy
                // keeps, where it is decoded on from the head. See
                // [`refs_before`].
                if let Some(refs) = after.and_then(|a| refs_before(rsrc, a.start)) {
                    capped = Signalling { refs: Some(refs), ..signalling.clone() };
                    ctx.signalling = &capped;
                }
            }
            // An HEVC range opening on a copy where the copy before it does
            // not run into it opens on a broken link, as a joined reel does.
            // See [`open_the_reel`] for H.264, whose plans answer it.
            if first_segment
                && rsrc.video.codec == "hevc"
                && written_last.is_some_and(|last| after_a_copy(rsrc, last, seg))
            {
                writer.opening = true;
            }
            written_last = Some((seg.kind, seg.copy_until));
            let span = match (seg.kind, &seg.retouch, fits[reel_no].video) {
                (SegmentKind::Copy, _, _) => copy_segment(rsrc, seg, &ctx, &mut writer)?,
                (SegmentKind::Reencode, Some(retouch), _) => {
                    // The clip on the far side of an overlapping crossing,
                    // which is read alongside this one.
                    let next = reels.get(reel_no + 1).map(|r| r.src);
                    // And whose transition this stretch belongs to. Every
                    // one of them belongs to the reel that gives way, so
                    // the half of a fade that *arrives* belongs to the reel
                    // before this one.
                    let whose = match retouch {
                        crate::plan::Retouch::Tint { going_in: false, .. } => {
                            reel_no.checked_sub(1)
                        }
                        _ => Some(reel_no),
                    };
                    let overlay = whose
                        .and_then(|n| reels.get(n))
                        .and_then(|r| r.after.overlay.as_deref());
                    conformed::crossing_segment(
                        rsrc, next, seg, retouch, overlay, &ctx, opts, &shaped, &mut writer,
                    )?
                }
                // A reel that is not the master's shape has no copied
                // pictures for a seam to stand among: it is the whole range,
                // and what it is written into is the master's shape rather
                // than its own. See [`conform_segment`].
                (SegmentKind::Reencode, None, true) => {
                    // Keyed as the master is keyed. See [`master_gop`].
                    let keyed = Signalling { gop: master_gop(src), ..ctx.signalling.clone() };
                    let ctx = SegmentCtx { signalling: &keyed, ..ctx };
                    conform_segment(rsrc, seg, &ctx, opts, &shaped, &mut writer)?
                }
                (SegmentKind::Reencode, None, false) => {
                    reencode_segment(rsrc, seg, &ctx, opts, &mut writer)?
                }
            };
            if holding {
                writer.seal();
            }
            display_base += span.fields;
            pictures += span.pictures;
        }
        // And what it has on screen as the range ends is taken down, since
        // the display set that would have done it belongs to the material
        // after the cut. Left undone, a subtitle stands into the next range
        // -- or, at the end of the file, to the end of the file.
        if thread.graphics && !writer.graphics.is_empty() {
            let ends_at = display_base as f64 * grid.unit();
            for track in 0..writer.graphics.len() {
                for held in writer.graphics[track].plane.clear(ends_at) {
                    writer.push_graphics(track, &held, 0.0, true)?;
                }
            }
        }
        // And a DVD's subtitles are taken down at the same instant, by a
        // unit that says stop and nothing else.
        if thread.graphics {
            let ends_at = display_base as f64 * grid.unit();
            if let Some(subs) = writer.subpictures.as_mut() {
                subs.end_range(ends_at);
            }
            for which in 0..writer.converted.len() {
                let c = &mut writer.converted[which];
                let (track, screen) = (c.track, c.screen);
                let sets = c.composer.take_down(screen, ends_at);
                for held in &sets {
                    writer.push_graphics(track, held, 0.0, true)?;
                }
            }
        }
        nth += 1;
        }
    }
    // What the menders still hold, and what they did. See
    // [`crate::audio::Mender`].
    for track in 0..writer.audio.len() {
        let ready = writer.audio[track].mender.as_mut().map(|m| m.close()).unwrap_or_default();
        writer.push_mended(track, ready)?;
        let t = &writer.audio[track];
        if let Some(m) = t.mender.as_ref() {
            let named = crate::track_name(writer.on_a_ts, t.info.pid, t.info.stream_index);
            crate::audio::mender_notes(m, &named, t.info.channels);
        }
    }
    // Flush whatever each audio encoder still holds before closing the file.
    for track in 0..writer.audio.len() {
        let mut tail = Vec::new();
        if let Some(re) = writer.audio[track].reencoder.as_mut() {
            re.finish(&mut tail)?;
        }
        for (p, pts) in tail {
            writer.push_audio_encoded(track, p, pts)?;
        }
    }
    if writer.keep_last {
        writer.ends = Some(display_base);
    }
    writer.flush()?;
    writer.octx.write_trailer()?;
    if let Some(shrink) = &writer.shrink {
        shrink.say();
    }

    if writer.written + writer.skipped + writer.repeats != pictures {
        bail!(
            "segments reported {pictures} pictures, wrote {}",
            writer.written
        );
    }
    // A track the output declares and holds not one frame of. Everything
    // else that can lose a track ends in an error the caller can read -- a
    // codec the container has no box for stops the header, an encoder that
    // will not open stops the setup -- and this was the one way of losing
    // one that said nothing: the file plays, the map lists the sound, and
    // there is no sound. It is worth the whole cut, because a cut with a
    // silent track in it is a cut that has to be made again anyway.
    for t in &writer.audio {
        if t.written > 0 {
            continue;
        }
        let name = crate::track_name(writer.on_a_ts, t.info.pid, t.info.stream_index);
        let why = if t.no_length > 0 {
            format!(
                ": {} frame(s) of it carry no length of their own, and the spacing of this \
                 track's timestamps could not be measured either",
                t.no_length
            )
        } else if t.refused > 0 {
            format!(
                ": the container's muxer turned away all {} frame(s) of it as damaged",
                t.refused
            )
        } else {
            ", and the kept ranges hold none of it".to_string()
        };
        bail!(
            "the sound on {name} is declared in the cut and not one frame of it was written{why}. \
             Leaving the track out of the cut is how to write the rest of it"
        );
    }
    if writer.skipped > 0 {
        // Two things hand pictures over in an order the output timeline cannot
        // take, and which one it was is known here: a recording read as
        // several stretches joined says so, and nothing else does.
        crate::say!(
            "note: {} picture(s) could not be placed on the output timeline -- {} -- and were \
             left out of the {} written.",
            writer.skipped,
            if src.joins.is_empty() {
                "a damaged recording hands them over out of any order a decoder could restore"
            } else if src.input.found_joined().is_some() {
                "where recordings joined end to end meet, the one before presents a little past \
                 the place the next begins, and a picture landing behind one already written \
                 has nowhere to go"
            } else {
                "where a recorder stopped and started, the stretch on one side of the join \
                 presents a little past the place the disc's index gives the next, and a \
                 picture landing behind one already written has nowhere to go"
            },
            writer.written,
        );
    }

    if std::env::var("SMARTCUT_DEBUG").is_ok() {
        for t in &writer.graphics {
            crate::say!(
                "  graphics on {}: {} packet(s) carried, {} written to open and close the \
                 kept ranges",
                crate::track_name(writer.on_a_ts, t.pid, t.in_index),
                t.written,
                t.mended,
            );
        }
    }

    // What a damaged recording -- or a join -- cost the sound, said once per
    // track rather than once per frame.
    for t in &writer.audio {
        if t.dropped == 0 {
            continue;
        }
        // A clock a frame long (an .avi's MP3, MP2 or AC-3) has a second
        // reason: a kept range opening on a frame that starts more than half
        // a frame inside the last one of the range before has no tick of its
        // own (see `push_audio`). That is not damage, and nothing was lost.
        let (why, cost) = if src.joins.is_empty() && t.out_tb > 2e-3 {
            (
                "on a clock that counts whole frames, as this file's does, that is a kept \
                 range's first frame starting more than half a frame inside the last one of \
                 the range before it, or damage to the recording's timestamps",
                "The range before already covers the instant of such a first frame; where it \
                 was damage, the sound there was lost with the packets that carried it.",
            )
        } else if src.joins.is_empty() {
            (
                "which is what damage does to a recording's timestamps",
                "The sound there was lost with the packets that carried it.",
            )
        } else if src.input.found_joined().is_some() {
            (
                "which is what a join does, where the sound of one recording joined end to \
                 end runs past the place the next begins",
                "Those instants are covered by the recording before them; what was left out \
                 is the second account of them.",
            )
        } else {
            (
                "which is what a join does, where the sound of one stretch runs past the \
                 place the disc's index gives the next",
                "Those instants are covered by the stretch in front of them; what was left \
                 out is the second account of them.",
            )
        };
        crate::say!(
            "note: {} frame(s) of the sound on {} do not follow the frame before them -- {why} \
             -- and were left out. {cost}",
            t.dropped,
            crate::track_name(writer.on_a_ts, t.info.pid, t.info.stream_index),
        );
    }

    // And what a recording whose packets say nothing about their own length
    // cost, where the spacing of the timestamps did not answer for all of
    // them either. A track that lost every frame this way never reaches
    // here; it is the whole cut, above.
    for t in &writer.audio {
        if t.no_length == 0 {
            continue;
        }
        crate::say!(
            "note: {} frame(s) of the sound on {} carry no length and none could be worked out \
             for them, and were left out. The output lays its sound end to end, so a frame of \
             no length would be written where the next one belongs.",
            t.no_length,
            crate::track_name(writer.on_a_ts, t.info.pid, t.info.stream_index),
        );
    }
    for t in &writer.audio {
        if t.refused == 0 {
            continue;
        }
        crate::say!(
            "note: {} frame(s) of the sound on {} have a damaged header the container's muxer \
             would not take, and were left out.",
            t.refused,
            crate::track_name(writer.on_a_ts, t.info.pid, t.info.stream_index),
        );
    }

    // What the conversion came to, where one was asked for. Where it went is
    // said by the note above for a `.sup` and by the stream itself for a cut.
    //
    // **None at all is said as none, and a stream with none is not declared.**
    // Every unit withdrawn or none inside the ranges, the run said "0
    // subtitle(s) ... were written into the cut" and the map (and so a disc's
    // clip index) still listed the stream, with nothing on it. Its number,
    // the disc's, goes on `unwritten` for the map below to leave it out; a
    // `.sup` with nothing in it is said by the note that writes them.
    let mut unwritten: Vec<i32> = Vec::new();
    for c in &writer.converted {
        let track = &writer.graphics[c.track];
        let name = crate::track_name(true, pids.graphics(c.track.saturating_sub(graphics.len()), c.id), 0);
        if c.composer.put_ups() == 0 && track.written == 0 && track.mended == 0 {
            if track.aside.is_none() {
                crate::say!(
                    "note: the kept ranges hold none of the subtitles on {name}. Nothing was \
                     written into the cut for them."
                );
                unwritten.push(c.id);
            }
            continue;
        }
        let into = if track.aside.is_some() {
            "written beside the cut"
        } else {
            "written into the cut"
        };
        crate::say!(
            "note: {} subtitle(s) the disc draws were {into} as the kind a transport \
             stream carries, on {name}. The pixels and the colours are the disc's; what \
             changed is how they are spelled.",
            c.composer.put_ups(),
        );
    }

    // The display sets that travelled beside the cut rather than into it,
    // written now that the cut is closed. Said out loud, as the pair below
    // is: a file nobody asked for by name is a file worth naming.
    // A file beside the cut is named after it, and a recording can carry
    // that name: a transport stream saved as `x.sub` or `x.sup` is still
    // one. The cut itself is refused over any reel's input (see
    // `join_with_progress`); the files beside it are passed over the same way.
    let reads = |at: &std::path::Path| {
        reels
            .iter()
            .any(|reel| reel.src.input.refuse_as_output(&at.to_string_lossy()).is_err())
    };
    for track in &writer.graphics {
        let Some(Aside::Sup(sup)) = &track.aside else {
            continue;
        };
        // A converted stream has no input stream to be named by -- it is
        // written, not carried -- so it is named by the number the disc knew
        // its subtitles by, which is where it would have gone.
        let name = crate::track_name(
            writer.on_a_ts || track.in_index == usize::MAX,
            track.pid,
            track.in_index,
        );
        if sup.is_empty() {
            crate::say!(
                "note: the kept ranges hold none of the subtitles on {name}. Nothing was \
                 written beside the cut for it."
            );
            continue;
        }
        let at = sup.named_after(output);
        if reads(&at) {
            crate::say!(
                "note: the subtitles on {name} were not written beside the cut: {} is a \
                 recording being read.",
                at.display()
            );
            continue;
        }
        match sup.write(output) {
            Ok(at) => crate::say!(
                "note: the subtitles on {name} are beside the cut, not in it, as asked. \
                 {at} carries {} segment(s), on the cut's own clock.",
                sup.count(),
            ),
            // A cut that came out right is not worth failing over the files
            // beside it.
            Err(e) => crate::say!("note: the subtitles could not be written beside {output}: {e}"),
        }
    }

    // The subtitles that travelled beside the cut, written now that it is
    // known how long it turned out to be. Said out loud: two files nobody
    // asked for by name are two files worth naming.
    if let Some(mut subs) = writer.subpictures.take() {
        // The palette invented on the way, where one was: it is not finished
        // until the last subtitle has gone past. See [`crate::vobsub::Ink`].
        let drawn_back = subs.ink.is_some();
        if let Some(ink) = subs.ink.as_ref() {
            subs.side.recolour(ink.palette());
        }
        if subs.refused > 0 {
            crate::say!(
                "note: {} subtitle(s) were too big to be written as the kind a DVD draws -- \
                 a unit states its own length in two bytes -- and are not in the pair \
                 beside the cut.",
                subs.refused,
            );
        }
        if subs.side.is_empty() {
            crate::say!(
                "note: this recording declares subtitles the disc draws, and the kept \
                 ranges hold none of them. Nothing was written beside the cut."
            );
        } else if let Some(at) = ["idx", "sub"]
            .into_iter()
            .map(|ext| crate::vobsub::named_after(output, ext))
            .find(|at| reads(at))
        {
            crate::say!(
                "note: the subtitles were not written beside the cut: {} is a recording \
                 being read.",
                at.display()
            );
        } else {
            match subs.side.write(output) {
                Ok((idx, sub)) => {
                    let counts: Vec<String> = subs
                        .side
                        .counts()
                        .iter()
                        .map(|(id, n)| format!("{n} on 0x{id:02x}"))
                        .collect();
                    let why = if drawn_back {
                        "the subtitles are beside the cut rather than in it, as asked -- read \
                         back out of the display sets the disc draws them with and written as \
                         the kind a DVD draws, palette and all"
                    } else if beside {
                        "the subtitles are beside the cut rather than in it, as asked"
                    } else {
                        // Converted only into a transport stream, which this
                        // is not: see the note said before the cut.
                        "the subtitles are beside the cut, not in it -- this output has no place \
                         for the kind a DVD draws"
                    };
                    crate::say!(
                        "note: {why}. {idx} and {sub} carry {}. A player opening the cut \
                         finds them by name.",
                        counts.join(", "),
                    );
                }
                // A cut that came out right is not worth failing over the
                // files beside it.
                Err(e) => {
                    crate::say!("note: the subtitles could not be written beside {output}: {e}")
                }
            }
        }
    }

    // Close the output before the tables go in. `write_trailer` flushes the
    // muxer, but the file handle is the output context's and only dropping it
    // gives it up -- and the graft finishes by renaming its rewritten copy
    // over this file, which Windows refuses to do while the file is open.
    // The writing pass's own reporter goes with it; what is left to report is
    // the tables, which have their own.
    drop(writer.progress.take());
    drop(writer);

    // A recording that never was a broadcast has no account of itself to put
    // back -- but it can still have been written with a track the muxer
    // cannot name. Asked for a plain `.ts` libavformat declares Blu-ray LPCM
    // as private data of no stated kind, and everything reads that back as
    // `bin_data`: a cut of a DVD title arrived with its sound carried,
    // declared, and silent. A Blu-ray's own LPCM copied through is the same
    // track under the same name, recoded or not: cut from a `.m2ts` into a
    // `.ts` with `--tables muxer` it came out as `bin_data` too. A disc's
    // subtitles come off the same edge of the same problem. (Asked for a `.m2ts` the same muxer gets both right,
    // which is why only this shape needs the visit.) So the map is rebuilt
    // from the one the muxer itself wrote, with those corrections and
    // nothing else added -- no selection table, no service, no event: there
    // was never a broadcast here to describe.
    let unnamed = to_ts
        && tables.is_none()
        && !writing_m2ts(output)
        && (setups
            .iter()
            .any(|s| s.target == ff::codec::Id::PCM_BLURAY)
            || !graphics.is_empty()
            || !converted_streams.is_empty());
    // Of the three, the sound is the one a file cannot do without: left as
    // `bin_data` it plays silent. Where naming it fails, the cut has failed.
    let pcm = unnamed
        && setups
            .iter()
            .any(|s| s.target == ff::codec::Id::PCM_BLURAY);
    let own_map = if unnamed {
        let at = crate::input::Input::plain(output);
        match crate::si::read_service(&at, pids.video(video_pid) as u16, &[]) {
            Ok(service) => Some(service),
            Err(e) if pcm => bail!("{output} cannot be read back to name its sound: {e}"),
            Err(e) => {
                crate::say!("note: {output} cannot be read back to name its tracks: {e}");
                None
            }
        }
    } else {
        None
    };
    // The file is complete and correct as a file; what it does not yet have
    // is the broadcast's own account of itself. See [`crate::si`].
    // Every other recording's own data broadcast, over its own stretch of
    // the output -- only where the master's tables are going in, since the
    // map that names a carousel is written by the pass that carries it. See
    // [`reel_carousels`].
    let others = match &tables {
        Some(service) if asked_for_data && reels.len() > 1 => {
            // Every PID a stream of the cut goes out on, worked out as
            // [`graft_tables`] places them, so that a carousel announced on
            // its own PID never lands on one of them.
            let given: Vec<i32> = std::iter::once(pids.video(video_pid))
                .chain(setups.iter().enumerate().map(|(n, s)| pids.audio(n, s.info.pid)))
                .chain(captions.iter().enumerate().map(|(n, c)| pids.caption(n, c.pid)))
                .chain(graphics.iter().enumerate().map(|(n, g)| pids.graphics(n, g.pid)))
                .chain(
                    converted_streams
                        .iter()
                        .enumerate()
                        .map(|(n, c)| pids.graphics(graphics.len() + n, c.id)),
                )
                .collect();
            let taken: Vec<u16> = given
                .iter()
                .enumerate()
                .map(|(k, &pid)| {
                    if STREAM_PIDS.contains(&pid) {
                        pid as u16
                    } else {
                        (numbered_from + k as i32) as u16
                    }
                })
                .chain(carried.iter().copied())
                .collect();
            reel_carousels(
                reels,
                master,
                service,
                &data,
                ours,
                &taken,
                opts.data_broadcast == Some(true),
            )
        }
        _ => ReelCarousels::default(),
    };
    let widened = (!others.announced.is_empty())
        .then(|| tables.clone())
        .flatten()
        .map(|mut service| {
            service.streams.extend(others.announced.iter().cloned());
            service
        });
    let announced: Vec<u16> = others.announced.iter().map(|es| es.pid).collect();
    let feeds: Vec<crate::si::Feed> = other_starts
        .iter()
        .filter_map(|&(reel_no, plan_no, after, start)| {
            let (carry, clock) = others.reels.get(reel_no)?.as_ref()?;
            let rsrc = reels[reel_no].src;
            Some(crate::si::Feed {
                after,
                start,
                input: &rsrc.input,
                carry: carry.clone(),
                source_pcr_pid: *clock,
                source: carousel_span(
                    rsrc,
                    reel_plans[reel_no].get(plan_no)?,
                    *sound_spans[reel_no].get(plan_no)?,
                ),
            })
        })
        .collect();
    if let Some(service) = widened.as_ref().or(tables.as_ref()).or(own_map.as_ref()) {
        match graft_tables(
            src,
            service,
            &setups,
            &captions,
            &graphics,
            &converted_streams,
            &unwritten,
            // Only where the broadcast's own tables are going in: the map
            // that names the carousel is written by the same pass that
            // carries it, and a file with the packets and no entry for them
            // is a file nothing can find them in.
            if tables.is_some() { data.as_slice() } else { &[] },
            video_pid,
            &pids,
            &range_starts,
            plans,
            &sound_spans[master],
            output,
            tables_report.as_ref().map(|f| &**f as &(dyn Fn(f64) + Sync)),
            // The recording's own tables where it had some; where it had
            // none, only the map is being corrected.
            if tables.is_some() {
                want
            } else {
                crate::si::Tables::Muxer
            },
            signalling.strip_dovi,
            numbered_from,
            &announced,
            feeds,
        ) {
            Ok(stats) if std::env::var("SMARTCUT_DEBUG").is_ok() => {
                crate::say!(
                    "  tables: {} list, {} map, {} service, {} event, {} clock, \
                     {} selection; {} clock references given a PID of their own; \
                     {} data broadcast packets and {} guide sections carried",
                    stats.pat,
                    stats.pmt,
                    stats.sdt,
                    stats.eit,
                    stats.tot,
                    stats.sit,
                    stats.pcr,
                    stats.data,
                    stats.schedule
                );
            }
            Ok(_) => {}
            Err(e) if pcm && tables.is_none() => {
                bail!("the cut's sound could not be declared as what it is, so it would play silent: {e}")
            }
            // A cut that came out right is not worth failing over a table.
            // Say what was lost and leave the file alone.
            Err(e) => crate::say!(
                "note: the cut is written, but the broadcast's own tables could not be put \
                 back: {e}"
            ),
        }
    }

    // A DVD's subtitles converted into Blu-ray's own framing, which the map
    // has to name the language of as the `.ts` above does -- and the muxer
    // writes none for a graphics stream, and no table of the recording's
    // goes into a `.m2ts` of a DVD to say it instead. Not through the graft:
    // into this framing that also moves the clock onto a PID of its own,
    // which is the disc's stamp's business and not a language's. Only the
    // map's own packets change, each within itself. See [`name_converted`].
    //
    // A Blu-ray's own subtitles carried from a file that has no tables --
    // a MakeMKV `.mkv`, or `--tables muxer` -- are the same graphics stream
    // under the same muxer, and came out of a `.m2ts` and onto a disc with
    // no language for a player's menu to show, where the `.ts` of the same
    // cut names them (`unnamed` above). Named here the same way.
    if to_ts
        && tables.is_none()
        && writing_m2ts(output)
        && (!converted_streams.is_empty() || !graphics.is_empty())
    {
        let named: Vec<(u16, [u8; 3])> = graphics
            .iter()
            .enumerate()
            .map(|(n, g)| (pids.graphics(n, g.pid), g.language.as_deref()))
            .chain(converted_streams.iter().enumerate().map(|(n, c)| {
                (pids.graphics(graphics.len() + n, c.id), c.language.as_deref())
            }))
            .filter_map(|(pid, language)| {
                let three = language.and_then(crate::dvd::three_letters)?;
                let b: [u8; 3] = three.as_bytes().try_into().ok()?;
                (STREAM_PIDS.contains(&pid) && b.iter().all(u8::is_ascii_alphabetic))
                    .then_some((pid as u16, b))
            })
            .collect();
        // And a converted stream with nothing on it taken out of the map,
        // as the graft does for a `.ts`.
        let left_out: Vec<u16> = converted_streams
            .iter()
            .enumerate()
            .filter(|(_, c)| unwritten.contains(&c.id))
            .map(|(n, c)| pids.graphics(graphics.len() + n, c.id))
            .filter(|pid| STREAM_PIDS.contains(pid))
            .map(|pid| pid as u16)
            .collect();
        if !named.is_empty() || !left_out.is_empty() {
            if let Err(e) = name_converted(output, &named, &left_out) {
                crate::say!("note: the subtitles' languages could not be named in {output}: {e:#}");
            }
        }
    }

    // Last, because the tables just went in between the packets: a `.m2ts`
    // of its own has the arrival times libavformat made up, which step
    // backwards. A clip on a disc is stamped by `crate::bdav` instead.
    // The cut is all written by now, and a pass over its arrival times that
    // fails part way leaves every 188-byte packet as it was: a note, not a
    // failure that removes the file (as in `crate::sound`).
    if arrivals {
        crate::m2ts::restamp_or_say_reporting(
            output,
            opts.notes.as_deref(),
            arrivals_report.as_ref().map(|f| &**f as &(dyn Fn(f64) + Sync)),
        );
    }

    // Whichever pass was the last one, ending on the end of it. A cut whose
    // tables were not going back in never left the first.
    if let Some(report) = &progress {
        report(
            if arrivals {
                Pass::Arrivals
            } else if wants_tables {
                Pass::Tables
            } else {
                Pass::Writing
            },
            1.0,
            1.0,
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A copied picture with no palette is given the recording's; one with
    /// its own keeps it. See [`head_palette`].
    #[test]
    fn a_copied_picture_is_given_the_palette() {
        let theirs: Vec<u8> = (0..1024u32).map(|i| i as u8).collect();
        let mut bare = ff::Packet::copy(&[1, 2, 3]);
        assert!(packet_palette(&bare).is_none());
        give_palette(&mut bare, &theirs);
        assert_eq!(packet_palette(&bare).as_deref(), Some(&theirs[..]));
        let own = vec![7u8; 1024];
        let mut kept = ff::Packet::copy(&[1, 2, 3]);
        give_palette(&mut kept, &own);
        give_palette(&mut kept, &theirs);
        assert_eq!(packet_palette(&kept).as_deref(), Some(&own[..]));
    }

    #[test]
    fn container_ticks_survive_a_rate_derived_grid() {
        for (rate, base, variable, tick) in [
            (6000.0 / 319.0, 25.0, true, 1.0 / 12800.0),
            (30000.0 / 1001.0, 30000.0 / 1001.0, true, 0.001),
        ] {
            let before = Grid::from_rates(rate, base, variable);
            let grid = before.on_clock(tick, 6000.0);
            assert!(grid.unit() <= before.unit());
            for i in 0..10000 {
                let t = i as f64 * tick;
                let restored = (t / grid.unit()).round() * grid.unit();
                assert!((restored - t).abs() < 1e-10);
            }
            assert!(grid.timescale() <= i64::from(i32::MAX));
        }
    }

    #[test]
    fn ordinary_cfr_does_not_acquire_a_new_clock() {
        for (rate, tick) in [(25.0, 1.0 / 12800.0), (25.0, 0.001),
                             (24000.0 / 1001.0, 1.0 / 24000.0),
                             (30000.0 / 1001.0, 1.0 / 30000.0),
                             (24000.0 / 1001.0, 0.001),
                             (30000.0 / 1001.0, 0.001)] {
            assert!(!needs_source_clock(false, 1.0 / rate, tick));
        }
        assert!(needs_source_clock(true, 1001.0 / 24000.0, 0.001));
        assert!(needs_source_clock(true, 1.0 / 25.0, 1.0 / 12800.0));
        let original = Grid::from_rates(25.0, 25.0, false);
        let already = original.on_clock(1.0 / 25.0, 60.0);
        assert_eq!(already.timescale(), original.timescale());
        assert_eq!(already.sub, original.sub);
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(!needs_source_clock(true, 0.04, bad));
            assert_eq!(original.on_clock(bad, 60.0).timescale(), original.timescale());
        }
    }



    #[test]
    fn a_last_picture_over_the_buffer_limit_is_written_not_refused() {
        use ff::codec::packet::{Mut, Ref};

        ff::init().unwrap();
        let sink = if cfg!(windows) { "NUL" } else { "/dev/null" };
        let mut output = ff::format::output_as(sink, "null").unwrap();
        {
            let mut stream = output.add_stream(ff::encoder::find(ff::codec::Id::RAWVIDEO)).unwrap();
            stream.set_time_base((1, 50));
            let mut parameters = stream.parameters();
            unsafe {
                let p = parameters.as_mut_ptr();
                (*p).codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_VIDEO;
                (*p).codec_id = ff::ffi::AVCodecID::AV_CODEC_ID_RAWVIDEO;
                (*p).width = 1;
                (*p).height = 1;
                (*p).format = ff::ffi::AVPixelFormat::AV_PIX_FMT_GRAY8 as i32;
            }
        }
        output.write_header().unwrap();
        let out_tb = output.stream(0).unwrap().time_base();
        let mut writer = Writer {
            octx: output, av1_mp4: None, on_a_ts: false, into_ts: false,
            field_ticks: 1, sub: 1, our_tb: (1, 50).into(), out_tb, depth: 2,
            pending: Default::default(), seen: Default::default(), shown: Default::default(),
            first_shown: None, last_dts: None, written: 0, skipped: 0, repeats: 0, ogg_theora: None, halves: 0,
            audio: Vec::new(), lengths: Default::default(), laid: Default::default(), captions: Vec::new(),
            graphics: Vec::new(), subpictures: None, converted: Vec::new(),
            progress: None, expected: 0, shrink: None, held: None, opening: false,
            keep_last: true, hold_latest: true, ends: None, top_written: None, h264_sets: None,
            mpeg4_delay: None,
        };
        // Exercise the real 256 MiB threshold without allocating that much.
        // These packets share one refcounted payload; queue counts their
        // declared sizes, and the null muxer needs no encoded picture data.
        let payload = ff::Packet::new(1 << 20);
        let packet = || {
            let mut p = ff::Packet::empty();
            unsafe { assert_eq!(ff::ffi::av_packet_ref(p.as_mut_ptr(), payload.as_ptr()), 0); }
            p
        };
        let count = HELD_AT_MOST / payload.size();
        for i in 0..count {
            writer.queue(Emitted {
                packet: packet(), display: if i == 0 { 1000 } else { (i as i64 - 1) * 2 }, fields: 2,
            }).unwrap();
        }
        assert_eq!(writer.written, 0);
        assert_eq!(writer.pending.len(), count);
        writer.queue(Emitted {
            packet: packet(), display: (count as i64 - 1) * 2, fields: 2,
        }).unwrap();
        assert!(writer.written > 0);
        assert!(writer.pending.iter().map(|p| p.packet.size()).sum::<usize>() <= HELD_AT_MOST);
        writer.flush().unwrap();
        assert_eq!(writer.written, count as i64 + 1);
        assert_eq!(writer.skipped, 0);
        writer.octx.write_trailer().unwrap();
    }

    /// Theora's repeats (pictures of no bytes) are taken into the picture
    /// before them, which is then up over their time: a cut ending on them
    /// ends where they would have, not where they began.
    #[test]
    fn theora_repeats_are_taken_into_the_picture_before() {
        ff::init().unwrap();
        let sink = if cfg!(windows) { "NUL" } else { "/dev/null" };
        let mut output = ff::format::output_as(sink, "null").unwrap();
        {
            let mut stream = output.add_stream(ff::encoder::find(ff::codec::Id::THEORA)).unwrap();
            stream.set_time_base((1, 50));
            let mut parameters = stream.parameters();
            unsafe {
                let p = parameters.as_mut_ptr();
                (*p).codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_VIDEO;
                (*p).codec_id = ff::ffi::AVCodecID::AV_CODEC_ID_THEORA;
                (*p).width = 16;
                (*p).height = 16;
            }
        }
        output.write_header().unwrap();
        let out_tb = output.stream(0).unwrap().time_base();
        let mut writer = Writer {
            octx: output, av1_mp4: None, on_a_ts: false, into_ts: false,
            field_ticks: 1, sub: 1, our_tb: (1, 50).into(), out_tb, depth: 0,
            pending: Default::default(), seen: Default::default(), shown: Default::default(),
            first_shown: None, last_dts: None, written: 0, skipped: 0, repeats: 0, ogg_theora: None, halves: 0,
            audio: Vec::new(), lengths: Default::default(), laid: Default::default(), captions: Vec::new(),
            graphics: Vec::new(), subpictures: None, converted: Vec::new(),
            progress: None, expected: 0, shrink: None, held: None, opening: false,
            keep_last: false, hold_latest: false, ends: None, top_written: None, h264_sets: None,
            mpeg4_delay: None,
        };
        let picture = |display: i64, bytes: usize| Emitted {
            packet: if bytes > 0 { ff::Packet::new(bytes) } else { ff::Packet::empty() },
            display,
            fields: 2,
        };
        writer.queue(picture(0, 64)).unwrap();
        for d in [2, 4, 6] {
            writer.queue(picture(d, 0)).unwrap();
        }
        assert_eq!(writer.written, 0);
        assert_eq!(writer.pending.len(), 1);
        assert_eq!(writer.pending[0].fields, 8);
        writer.queue(picture(8, 64)).unwrap();
        assert_eq!(writer.written, 1);
        writer.queue(picture(10, 0)).unwrap();
        assert_eq!(writer.pending[0].fields, 4);
        writer.flush().unwrap();
        assert_eq!((writer.written, writer.repeats, writer.skipped), (2, 4, 0));
        writer.octx.write_trailer().unwrap();
    }

    /// Stills are written a frame each only while the Ogg muxer can file
    /// them as what they are: one more and the count of frames since the
    /// key overflows its bits and the granule calls the still a key.
    /// A Theora record's KFGSHIFT is read and rewritten in place: bits 0-1
    /// of byte 40 and 5-7 of byte 41 of the identification header, the
    /// pixel format and reserved bits beside them left as they were.
    #[test]
    fn a_theora_key_shift_is_rewritten_alone() {
        let mut record = vec![0u8; 3];
        record.extend_from_slice(b"\x80theora");
        record.resize(3 + 42, 0xAA);
        record[3 + 40] = 0b1010_1000; // shift 0 high bits, rest kept
        record[3 + 41] = 0b0001_1010; // shift 0 low bits, 4:2:2 + reserved
        assert_eq!(theora_key_shift(&record), Some(0));
        for shift in [6, 9, 10, 30, 31] {
            let mut r = record.clone();
            set_theora_key_shift(&mut r, shift);
            assert_eq!(theora_key_shift(&r), Some(shift));
            assert_eq!(r[3 + 40] & !3, record[3 + 40] & !3);
            assert_eq!(r[3 + 41] & 0x1f, record[3 + 41] & 0x1f);
            assert_eq!(theora_superblocks(&r), theora_superblocks(&record));
        }
        assert_eq!(theora_key_shift(b"\x80theora short"), None);
    }

    #[test]
    fn ogg_stills_stop_short_of_a_granule_that_says_key() {
        let mut ogg = OggTheora {
            superblocks: 1, qis: vec![0], tick: Some(1), next: None, until: None, like: None,
            shift: 6, vrev: 1, key: 0,
        };
        ogg.filed(10, 1, true);
        assert!(!ogg.files_as_key(10 + 63, 1));
        assert!(ogg.files_as_key(10 + 64, 1));
        // One still over the rest is filed where it ends, and the count
        // starts again there, as the muxer starts it.
        ogg.filed(74, 300, false);
        assert_eq!(ogg.key, 374);
        assert!(!ogg.files_as_key(374, 1));
        // The first revision files a packet where it starts, and a granule
        // with no bits for the count has nothing to stop short of.
        assert!(!OggTheora { vrev: 0, ..ogg.clone() }.files_as_key(1000, 1));
        assert!(!OggTheora { shift: 0, ..ogg }.files_as_key(1000, 1));
    }

    /// The picture that codes nothing, which stands in for Theora's empty
    /// repeat in Ogg, decodes to the picture before it -- at a size whose
    /// superblocks fit in one long run and at one that needs three.
    #[test]
    fn a_theora_still_decodes_to_the_picture_before() {
        ff::init().unwrap();
        let Some(codec) = ff::encoder::find_by_name("libtheora") else { return };
        for (w, h) in [(64u32, 48u32), (3840, 2160)] {
            let mut enc = ff::codec::context::Context::new_with_codec(codec).encoder().video().unwrap();
            enc.set_width(w);
            enc.set_height(h);
            enc.set_format(ff::format::Pixel::YUV420P);
            enc.set_time_base((1, 25));
            enc.set_bit_rate(400_000);
            enc.set_gop(250);
            let mut enc = enc.open().unwrap();
            let mut frame = ff::frame::Video::new(ff::format::Pixel::YUV420P, w, h);
            for plane in 0..3 {
                let stride = frame.stride(plane);
                for (i, b) in frame.data_mut(plane).iter_mut().enumerate() {
                    *b = ((i % stride) * 7 + (i / stride) * 3 + plane * 40) as u8;
                }
            }
            frame.set_pts(Some(0));
            enc.send_frame(&frame).unwrap();
            enc.send_eof().unwrap();
            let mut key = ff::Packet::empty();
            enc.receive_packet(&mut key).unwrap();
            let extradata = unsafe {
                let e = enc.as_ptr();
                std::slice::from_raw_parts((*e).extradata, (*e).extradata_size as usize).to_vec()
            };
            let qis = theora_qis(key.data().unwrap()).unwrap();
            let still = theora_still(theora_superblocks(&extradata).unwrap(), &qis);
            assert_eq!(theora_qis(&still).unwrap(), qis);

            let mut dec = ff::codec::context::Context::new_with_codec(
                ff::decoder::find(ff::codec::Id::THEORA).unwrap(),
            );
            unsafe {
                let d = dec.as_mut_ptr();
                (*d).extradata = ff::ffi::av_mallocz(extradata.len() + 64) as *mut u8;
                std::ptr::copy_nonoverlapping(extradata.as_ptr(), (*d).extradata, extradata.len());
                (*d).extradata_size = extradata.len() as i32;
            }
            let mut dec = dec.decoder().video().unwrap();
            let mut shown = Vec::new();
            for packet in [key, ff::Packet::copy(&still)] {
                dec.send_packet(&packet).unwrap();
                let mut out = ff::frame::Video::empty();
                dec.receive_frame(&mut out).unwrap();
                shown.push((0..3).map(|p| out.data(p).to_vec()).collect::<Vec<_>>());
            }
            assert!(still.len() < 64, "{} bytes", still.len());
            assert!(shown[0] == shown[1], "{w}x{h}: the still is not the picture before it");
        }
    }

    /// Every `.sup` of one cut has a name of its own. A transport stream's
    /// are named as they always were, by language or else by PID; a Matroska
    /// file's, whose streams all sit on 0, by their stream where the language
    /// does not tell them apart.
    #[test]
    fn every_sup_of_a_cut_has_its_own_name() {
        let tags = |s: &[(Option<&str>, i32, Option<usize>)]| {
            sup_tags(
                &s.iter()
                    .map(|(l, id, at)| (l.map(String::from), *id, *at))
                    .collect::<Vec<_>>(),
            )
        };
        let names = |t: Vec<Option<String>>| {
            t.into_iter().map(|t| t.unwrap_or_default()).collect::<Vec<_>>()
        };
        assert_eq!(tags(&[(Some("eng"), 0, Some(2))]), [None]);
        assert_eq!(
            names(tags(&[(Some("eng"), 0x1200, Some(3)), (Some("jpn"), 0x1201, Some(4))])),
            ["eng", "jpn"]
        );
        assert_eq!(
            names(tags(&[(Some("eng"), 0x1200, Some(3)), (Some("ENG"), 0x1201, Some(4))])),
            ["1200", "1201"]
        );
        assert_eq!(names(tags(&[(None, 0x20, None), (None, 0x21, None)])), ["0020", "0021"]);
        assert_eq!(
            names(tags(&[(Some("eng"), 0, Some(2)), (Some("eng"), 0, Some(3))])),
            ["0002", "0003"]
        );
        assert_eq!(names(tags(&[(None, 0, Some(2)), (Some("jpn"), 0, Some(3))])), ["0002", "jpn"]);
        // Crafted: a language that reads as another's number.
        assert_eq!(
            names(tags(&[(Some("0003"), 0, Some(2)), (None, 0, Some(3))])),
            ["0003", "0003-2"]
        );
    }

    /// A width asked of plain PCM outside a transport stream is a codec of
    /// that width, whatever spelling the samples came in: float and eight
    /// bit samples included, whose encoders write only their own width.
    #[test]
    fn plain_pcm_is_written_at_the_width_asked_for() {
        use ff::codec::Id::*;
        let at = |source, bits| carriage(source, false, bits, AudioCodec::Source);
        assert_eq!(at(PCM_F32LE, 16), PCM_S16LE);
        assert_eq!(at(PCM_F32BE, 16), PCM_S16BE);
        assert_eq!(at(PCM_F32LE, 24), PCM_F32LE);
        assert_eq!(at(PCM_U8, 24), PCM_S24LE);
        assert_eq!(at(PCM_U8, 16), PCM_U8);
        assert_eq!(at(PCM_S24LE, 16), PCM_S16LE);
        assert_eq!(at(PCM_S16BE, 24), PCM_S24BE);
        // A transport stream keeps what it was given; see `carry`.
        assert_eq!(carriage(PCM_F32LE, true, 16, AudioCodec::Source), PCM_F32LE);
    }

    /// What reaches the muxer as chapters: one at the start, two within half
    /// a second one, none in the last half second,
    /// and nothing at all where the start would be the only one.
    #[test]
    fn chapter_points_are_held_to_the_rule() {
        assert_eq!(chapter_points(&[0.3, 10.0, 10.2, 59.8, f64::NAN], 60.0), vec![0.0, 10.0]);
        assert_eq!(chapter_points(&[30.0, 5.0], 60.0), vec![0.0, 5.0, 30.0]);
        assert!(chapter_points(&[0.0], 60.0).is_empty());
        assert!(chapter_points(&[0.0, 59.9], 60.0).is_empty());
        assert!(chapter_points(&[], 60.0).is_empty());
    }

    /// The instants a transition moves a copy's end or start to -- which the
    /// command line and the window measure before a join -- are the ones the
    /// planner then plans on: half a range at most, an overlapping crossing
    /// the same from both sides, a crossing on the last reel a fade, a range
    /// with no pictures giving nothing.
    #[test]
    fn transition_bounds_are_what_the_planner_plans_on() {
        use crate::transition::{Crossing, Transition};
        let range = |t_in: f64, t_out: f64, pictures: bool| RangePlan {
            t_in,
            t_out,
            segments: if pictures {
                vec![Segment {
                    kind: SegmentKind::Copy,
                    start: t_in,
                    end: t_out,
                    frames: 0,
                    copy_until: None,
                    seek_from: t_in,
                    retouch: None,
                }]
            } else {
                Vec::new()
            },
        };
        let crossing = |kind, seconds| Transition { kind, seconds, ..Default::default() };
        let a = [range(0.0, 10.0, true), range(20.0, 40.0, true)];
        let b = [range(5.0, 17.0, true)];
        let plans: Vec<&[RangePlan]> = vec![&a, &b];
        // A dissolve of 20 s: the clip after it allows 6, so both give 6.
        let dissolve = [crossing(Crossing::Dissolve, 20.0), Transition::default()];
        assert_eq!(transition_bounds(&plans, &dissolve), vec![vec![34.0], vec![11.0]]);
        // A fade: each side half of it, capped on its own.
        let fade = [crossing(Crossing::Fade(crate::transition::Shade::Black), 16.0), Transition::default()];
        assert_eq!(transition_bounds(&plans, &fade), vec![vec![32.0], vec![11.0]]);
        // On the last reel a dissolve is a fade to black at the end.
        let last = [Transition::default(), crossing(Crossing::Dissolve, 4.0)];
        assert_eq!(transition_bounds(&plans, &last), vec![vec![], vec![15.0]]);
        // A sliver with no pictures in it gives the crossing nothing.
        let sliver = [range(17.0, 17.01, false)];
        let plans: Vec<&[RangePlan]> = vec![&a, &sliver];
        assert_eq!(transition_bounds(&plans, &dissolve), vec![Vec::<f64>::new(), vec![]]);
    }

    /// Two streams of a recording that has no PIDs of its own -- a Matroska
    /// file, where libavformat leaves every stream's id at nought -- have to
    /// come out on two PIDs all the same. Asked by the number they arrived
    /// on, as this was, both were given the pictures' 0x1011 and the muxer
    /// refused the pair with `Invalid argument`.
    #[test]
    fn a_disc_numbers_its_streams_by_position() {
        let disc = Pids::bluray();
        assert_eq!(disc.video(0), 0x1011);
        assert_eq!((disc.audio(0, 0), disc.audio(1, 0)), (0x1100, 0x1101));
        assert_eq!(disc.caption(0, 0), 0x1110);
        // The subtitles converted from a DVD's are numbered after the ones
        // the recording carried, in the same run.
        assert_eq!((disc.graphics(0, 0), disc.graphics(1, 0)), (0x1200, 0x1201));
        // And a `.ts` keeps whatever the recording had, which for that same
        // Matroska file is nothing at all: the muxer numbers them itself.
        let kept = Pids::kept();
        assert_eq!(kept.video(0x100), 0x100);
        assert_eq!(kept.audio(1, 0x101), 0x101);
        assert_eq!(kept.graphics(0, 0), 0);
        // An MP4's track numbers are not PIDs, and are not kept as them.
        let afresh = Pids::afresh();
        assert_eq!((afresh.video(1), afresh.audio(0, 256)), (0, 0));
    }

    /// A grid from the two rates and whether the walk called the recording
    /// variable, without a whole `Source` to hang them off.
    fn grid(frame_rate: f64, base_rate: f64, variable: bool) -> Grid {
        Grid::from_rates(frame_rate, base_rate, variable)
    }

    /// A constant recording is counted in whole fields of its own rate, and
    /// the output it has always had comes out unchanged.
    #[test]
    fn a_constant_recording_is_counted_in_fields() {
        let g = grid(30000.0 / 1001.0, 30000.0 / 1001.0, false);
        assert_eq!(g.sub, 1);
        assert_eq!(g.timescale(), 60000);
        assert!((g.unit() - 1001.0 / 60000.0).abs() < 1e-12);
    }

    /// A recording whose pictures average out faster than it declares is
    /// counted on the rate it declares, finely enough for the fast ones.
    #[test]
    fn a_recording_faster_than_it_declares_takes_the_declared_rate() {
        let g = grid(24.926, 24000.0 / 1001.0, true);
        assert_eq!(g.sub, FINE);
        assert_eq!(g.timescale(), 2 * 24000 * FINE);
        // Two pictures a sixtieth of a second apart have to land on places
        // of their own, which is what a field of 23.976 could not give them.
        assert!(1.0 / 60.0 / g.unit() > 2.0);
    }

    /// **An interlaced recording declares the rate of its fields**, which is
    /// twice its pictures'. Taken for a frame rate it would make every
    /// picture half as long as it is, so it is not taken: the average
    /// stands, and only the division gets finer.
    #[test]
    fn a_field_rate_is_never_mistaken_for_a_frame_rate() {
        let avg = 30000.0 / 1001.0;
        let g = grid(avg, 60000.0 / 1001.0, true);
        let plain = grid(avg, avg, false);
        assert!(
            (g.unit() * FINE as f64 - plain.unit()).abs() < 1e-9,
            "a field of the fine grid is a field of the plain one"
        );
    }

    /// And a container that would not say leaves the average standing too.
    #[test]
    fn no_declared_rate_leaves_the_average() {
        let avg = 30000.0 / 1001.0;
        let g = grid(avg, 0.0, true);
        assert_eq!(g.timescale(), 2 * 30000 * FINE);
    }

    /// **A rate that is not round has a numerator to match**, and the
    /// timescale twice it comes to is past what an MP4 can state. A phone
    /// recording at 60 that holds a picture whenever the light drops
    /// averages this, and it used to be refused by the muxer with
    /// `Numerical result out of range` and no output at all.
    #[test]
    fn an_unround_rate_still_fits_what_a_container_can_state() {
        let avg = 2033620773.0 / 34906711.0;
        for (g, sub) in [(grid(avg, 60.0, false), 1), (grid(avg, 0.0, true), FINE)] {
            assert_eq!(g.sub, sub);
            assert!(
                g.timescale() <= i64::from(i32::MAX),
                "timescale {} at sub {sub}",
                g.timescale(),
            );
            // And the rate it settled on is the same rate: a part in a
            // billion of it, which is under a nanosecond a second.
            let rate = g.num as f64 / g.den as f64;
            assert!((rate - avg).abs() / avg < 1e-9, "rate {rate} against {avg}");
        }
    }

    /// What the output settings screen offers, which is what it asks about.
    /// A zero is its `入力と同じ`.
    fn offered() -> SoundChoices {
        SoundChoices {
            codecs: vec![
                AudioCodec::Source,
                AudioCodec::Aac,
                AudioCodec::Ac3,
                AudioCodec::Dts,
                AudioCodec::Lpcm,
            ],
            channels: vec![0, 1, 2, 6],
            sample_rates: vec![0, 96_000, 48_000, 44_100, 32_000],
            bits: vec![0, 16, 24],
            bit_rates: vec![384_000, 512_000, 768_000, 1_536_000],
        }
    }

    /// A 5.1 broadcast, going where the container argument says.
    fn surround(to_ts: bool) -> SoundAsIs {
        SoundAsIs {
            codec: "aac".into(),
            channels: 6,
            sample_rate: 48_000,
            bits: 16,
            to_ts,
        }
    }

    #[test]
    fn offers_only_the_rates_the_codec_is_written_at() {
        let opts = CutOptions {
            audio_codec: AudioCodec::Lpcm,
            ..Default::default()
        };
        // Blu-ray LPCM -- the only linear PCM a transport stream can declare
        // -- has 48, 96 and 192 kHz and nothing between.
        let can = writable_sound(&[surround(true)], &opts, &offered());
        assert_eq!(can.sample_rates, vec![0, 96_000, 48_000]);
        // Into an MP4 the same samples go in as plain big-endian PCM, which
        // lists no rates at all and takes whatever it is handed.
        let can = writable_sound(&[surround(false)], &opts, &offered());
        assert_eq!(can.sample_rates, vec![0, 96_000, 48_000, 44_100, 32_000]);
        // The window asks about every rate on its list, the ceiling that
        // decides which of them a given recording may be offered being its
        // own arithmetic and not this. So which codecs have 96 kHz is a
        // question that reaches here: AAC does; AC-3 has 32, 44.1 and 48 and
        // nothing above.
        let opts = CutOptions {
            audio_codec: AudioCodec::Aac,
            ..Default::default()
        };
        let can = writable_sound(&[surround(true)], &opts, &offered());
        assert!(can.sample_rates.contains(&96_000));
        let opts = CutOptions {
            audio_codec: AudioCodec::Ac3,
            ..Default::default()
        };
        let can = writable_sound(&[surround(true)], &opts, &offered());
        assert_eq!(can.sample_rates, vec![0, 48_000, 44_100, 32_000]);
    }

    #[test]
    fn offers_only_the_rungs_above_the_codecs_floor() {
        let opts = CutOptions {
            audio_codec: AudioCodec::Dts,
            ..Default::default()
        };
        // A DTS frame carries a fixed number of samples and has to be long
        // enough to describe every channel in it, so 5.1 at 48 kHz has a
        // floor between 640 and 768 kbit/s.
        let can = writable_sound(&[surround(true)], &opts, &offered());
        assert_eq!(can.bit_rates, vec![768_000, 1_536_000]);
        // The floor comes down with the rate, since the same frame then
        // covers more of a second.
        let opts = CutOptions {
            audio_sample_rate: Some(32_000),
            ..opts
        };
        let can = writable_sound(&[surround(true)], &opts, &offered());
        assert_eq!(can.bit_rates, vec![512_000, 768_000, 1_536_000]);
        // And AAC has no floor at all.
        let opts = CutOptions {
            audio_codec: AudioCodec::Aac,
            ..Default::default()
        };
        let can = writable_sound(&[surround(true)], &opts, &offered());
        assert_eq!(can.bit_rates, offered().bit_rates);
    }

    #[test]
    fn withholds_a_codec_the_channels_cannot_be_written_in() {
        // DTS is written mono, stereo, quad, 5.0 or 5.1 and in no other
        // count, so a three channel recording carried through as it is has
        // nowhere to put its middle channel.
        let three = SoundAsIs {
            channels: 3,
            ..surround(true)
        };
        let can = writable_sound(&[three], &CutOptions::default(), &offered());
        assert!(!can.codecs.contains(&AudioCodec::Dts));
        assert!(can.codecs.contains(&AudioCodec::Ac3));
        // Folded to stereo on the way it is a count DTS does have, so the
        // codec is on offer again the moment the channels are chosen.
        let three = SoundAsIs {
            channels: 3,
            ..surround(true)
        };
        let opts = CutOptions {
            audio_channels: Some(2),
            ..Default::default()
        };
        let can = writable_sound(&[three], &opts, &offered());
        assert!(can.codecs.contains(&AudioCodec::Dts));
    }

    #[test]
    fn a_track_of_its_own_count_leaves_the_others_to_the_run() {
        let opts = CutOptions {
            audio_channels: Some(6),
            track_channels: vec![(2, 2)],
            ..Default::default()
        };
        assert_eq!(opts.channels_for(2), Some(2));
        assert_eq!(opts.channels_for(1), Some(6));
        let own = CutOptions {
            track_channels: vec![(1, 1)],
            ..Default::default()
        };
        assert_eq!(own.channels_for(1), Some(1));
        assert_eq!(own.channels_for(2), None);
    }

    #[test]
    fn answers_for_every_track_that_will_be_written() {
        // One recording DTS can be written from and one it cannot: the
        // second is enough to take the codec off the list, because the cut
        // writes both.
        let tracks = [
            surround(true),
            SoundAsIs {
                channels: 3,
                ..surround(true)
            },
        ];
        let can = writable_sound(&tracks, &CutOptions::default(), &offered());
        assert!(!can.codecs.contains(&AudioCodec::Dts));
    }

    #[test]
    fn judges_the_lists_against_answers_that_could_themselves_be_written() {
        // A bitrate under the floor -- out of a project written before there
        // was a floor to know of. Judged against it, every rate and every
        // channel count would come back refused and the screen would have
        // nothing on it to choose.
        let opts = CutOptions {
            audio_codec: AudioCodec::Dts,
            audio_bit_rate: Some(384_000),
            ..Default::default()
        };
        let can = writable_sound(&[surround(true)], &opts, &offered());
        // 96 kHz is not among them: DTS is written at 48 and no higher.
        assert_eq!(can.sample_rates, vec![0, 48_000, 44_100, 32_000]);
        assert_eq!(can.channels, vec![0, 1, 2, 6]);
        // And the rung itself is not on offer, which is what puts the
        // setting back inside the list.
        assert_eq!(can.bit_rates, vec![768_000, 1_536_000]);
    }

    #[test]
    fn says_nothing_about_a_track_it_cannot_name() {
        // A recording read by a version that did not send the codec down.
        // Nothing here can say what it could be written as, and a list
        // greyed out on a guess is worse than one that was not.
        let unnamed = SoundAsIs {
            codec: String::new(),
            ..surround(true)
        };
        let can = writable_sound(&[unnamed], &CutOptions::default(), &offered());
        assert_eq!(can.codecs.len(), offered().codecs.len());
        assert_eq!(can.bit_rates, offered().bit_rates);
    }

    #[test]
    fn a_file_carries_the_broadcast_and_a_clip_is_a_partial_stream() {
        use crate::si::Tables;
        // What a player opens is a `.ts`, and what it reads there is the
        // broadcast's own EIT, SDT and TOT.
        assert_eq!(tables_for("cut.ts", None), Tables::Broadcast);
        assert_eq!(tables_for("/tmp/CUT.TS", None), Tables::Broadcast);
        // A Blu-ray clip is a partial transport stream because that is what
        // the format is -- on a disc under `--bdav` or standing on its own.
        assert_eq!(tables_for("BDAV/STREAM/00001.m2ts", None), Tables::Partial);
        assert_eq!(tables_for("cut.M2TS", None), Tables::Partial);
        // Not a transport stream at all: the answer is never looked at, and
        // the one given here is the file-shaped one.
        assert_eq!(tables_for("cut.mp4", None), Tables::Broadcast);
    }

    #[test]
    fn asking_for_a_shape_overrides_the_name() {
        use crate::si::Tables;
        for name in ["cut.ts", "cut.m2ts"] {
            for want in [Tables::Muxer, Tables::Broadcast, Tables::Partial] {
                assert_eq!(tables_for(name, Some(want)), want);
            }
        }
    }

    #[test]
    fn only_a_plain_transport_stream_holds_a_carousel() {
        use crate::si::Tables;
        // The shape it is written in: a `.ts`, keeping the broadcast's own
        // tables, which is what a `.ts` does unasked.
        assert!(can_carry_data_broadcast("cut.ts", None));
        assert!(can_carry_data_broadcast("CUT.TS", Some(Tables::Partial)));
        // A disc's stream, whether it is being written onto a disc or
        // standing on its own. A clip index has nowhere to name one and a
        // player has nowhere to show it, so a run that writes one says so
        // rather than promising a carousel it then leaves out.
        assert!(!can_carry_data_broadcast("BDAV/STREAM/00001.m2ts", None));
        assert!(!can_carry_data_broadcast("cut.M2TS", Some(Tables::Broadcast)));
        // Nothing else has a PID to put one on.
        assert!(!can_carry_data_broadcast("cut.mp4", None));
        // And nothing carries it where the pass that writes it does not run.
        assert!(!can_carry_data_broadcast("cut.ts", Some(Tables::Muxer)));
    }

    /// Just enough of an H.264 stream for [`poc_seam`]: headers, and a few
    /// bytes standing in for the pictures.
    struct Nal(Vec<u8>, u32, usize);

    impl Nal {
        fn new(header: u8) -> Self {
            Nal(vec![header], 0, 0)
        }
        fn u(mut self, n: usize, v: u32) -> Self {
            for k in (0..n).rev() {
                self.1 = (self.1 << 1) | ((v >> k) & 1);
                self.2 += 1;
                if self.2 == 8 {
                    self.0.push(self.1 as u8);
                    (self.1, self.2) = (0, 0);
                }
            }
            self
        }
        fn ue(self, v: u32) -> Self {
            let n = 32 - (v + 1).leading_zeros() as usize;
            self.u(n - 1, 0).u(n, v + 1)
        }
        fn done(mut self) -> Vec<u8> {
            self = self.u(1, 1);
            while self.2 != 0 {
                self = self.u(1, 0);
            }
            self.0
        }
    }

    fn sps_pps() -> Vec<u8> {
        sets_with(6)
    }

    /// Baseline, four bits of frame_num, `bits` of picture order.
    fn sets_with(bits: u32) -> Vec<u8> {
        let sps = Nal::new(0x67).u(8, 66).u(16, 40).ue(0).ue(0).ue(0).ue(bits - 4).ue(4).u(1, 0);
        let sps = sps.ue(119).ue(67).u(1, 1).u(1, 1).u(1, 0).u(1, 0).done();
        let pps = Nal::new(0x68).ue(0).ue(0).done();
        [&[0, 0, 0, 1][..], &sps, &[0, 0, 0, 1], &pps].concat()
    }

    fn picture(idr: bool, reference: bool, frame_num: u32, lsb: u32) -> Vec<u8> {
        picture_with(6, idr, reference, frame_num, lsb)
    }

    fn picture_with(bits: usize, idr: bool, reference: bool, frame_num: u32, lsb: u32) -> Vec<u8> {
        let header = if idr { 0x65 } else if reference { 0x41 } else { 0x01 };
        let slice = Nal::new(header).ue(0).ue(if idr { 7 } else { 5 }).ue(0).u(4, frame_num);
        let slice = if idr { slice.ue(0) } else { slice };
        // Zeros after the header, so that the escaping is exercised.
        let slice = slice.u(bits, lsb).u(24, 0).u(8, 0x80).done();
        let mut out = vec![0, 0, 0, 1];
        let mut zeros = 0;
        for b in slice {
            if zeros >= 2 && b <= 3 {
                out.push(3);
                zeros = 0;
            }
            out.push(b);
            zeros = if b == 0 { zeros + 1 } else { 0 };
        }
        out
    }

    fn lsb_of(packet: &[u8]) -> u32 {
        // Every slice here is written the same way up to the order field.
        let at = packet.windows(4).rposition(|w| w == [0, 0, 0, 1]).unwrap() + 4;
        let idr = packet[at] & 0x1F == 5;
        let bits: Vec<u8> = packet[at + 1..at + 4]
            .iter()
            .flat_map(|b| (0..8).rev().map(move |k| (b >> k) & 1))
            .collect();
        // first_mb 0 (1 bit), slice_type 7 or 5 (7 bits or 5 bits), pps 0
        // (1 bit), frame_num (4), idr_pic_id 0 (1 bit, IDR only).
        let from = if idr { 1 + 7 + 1 + 4 + 1 } else { 1 + 5 + 1 + 4 };
        bits[from..from + 6].iter().fold(0, |a, &b| (a << 1) | u32::from(b))
    }

    /// A run of pictures with no time longer than half the order field's
    /// range is counted picture by picture, not from the last one with a
    /// time: each is placed where it is shown, and the IDR after the run one
    /// picture after the last of them.
    #[test]
    fn a_long_run_with_no_times_is_counted_on() {
        // Four bits of order, two steps a picture: 8 pictures wrap it.
        let frame = 1800;
        let mut order = poc_seam::Order::default();
        order.timed(&[sets_with(4), picture_with(4, true, true, 0, 0)].concat(), 0);
        order.timed(&picture_with(4, false, true, 1, 2), frame);
        for k in 2..14u32 {
            let placed = order.untimed(&picture_with(4, false, true, k % 16, (2 * k) % 16));
            assert_eq!(placed, Some(i64::from(k) * frame), "picture {k}");
        }
        assert_eq!(order.untimed(&picture_with(4, true, true, 0, 0)), Some(14 * frame));
        assert_eq!(order.untimed(&picture_with(4, false, true, 1, 2)), Some(15 * frame));
    }

    /// Pictures laid on a field grid three fields and two in turn (2:3
    /// pulldown timing), then a run with no times: counted on by the
    /// average step, each lands within half a field of where it is shown
    /// and after the one before -- by the last measure alone (a step and a
    /// half per step of the order) the run drifted a field further every
    /// two pictures. Evenly spaced pictures keep the last measure exactly.
    #[test]
    fn uneven_steps_are_counted_on_by_their_average() {
        // A field is 4 ticks; frames last 12 and 8 in turn.
        let shown = |k: u32| i64::from(k / 2 * 20 + if k % 2 == 1 { 12 } else { 0 });
        let pic = |k: u32| picture_with(6, k == 0, true, k % 16, (2 * k) % 64);
        let mut order = poc_seam::Order::default();
        order.timed(&[sets_with(6), pic(0)].concat(), 0);
        for k in 1..9 {
            order.timed(&pic(k), shown(k));
        }
        let mut last = shown(8);
        for k in 9..21 {
            let placed = order.untimed(&pic(k)).expect("placed");
            assert!((placed - shown(k)).abs() <= 2, "picture {k}: {placed} for {}", shown(k));
            assert!(placed > last, "picture {k}");
            last = placed;
        }
        // Evenly spaced, 3003 ticks a frame: the step is the last measure.
        let mut order = poc_seam::Order::default();
        order.timed(&[sets_with(6), pic(0)].concat(), 0);
        for k in 1..8 {
            order.timed(&pic(k), i64::from(k) * 3003);
        }
        assert_eq!(order.untimed(&pic(8)), Some(8 * 3003));
    }

    /// A field-coded sequence (a recorder's 1080i): a field whose packet
    /// has no time is placed by its order field, a field after its pair,
    /// where it was passed over.
    #[test]
    fn a_field_with_no_time_is_placed() {
        let sps = Nal::new(0x67).u(8, 77).u(16, 40).ue(0).ue(0).ue(0).ue(2).ue(4).u(1, 0);
        // frame_mbs_only 0, mb_adaptive_frame_field 0.
        let sps = sps.ue(119).ue(33).u(1, 0).u(1, 0).u(1, 1).u(1, 0).u(1, 0).done();
        let pps = Nal::new(0x68).ue(0).ue(0).done();
        let sets = [&[0, 0, 0, 1][..], &sps, &[0, 0, 0, 1], &pps].concat();
        let field = |idr: bool, n: u32, bottom: bool, lsb: u32| {
            let header = if idr { 0x65 } else { 0x41 };
            let slice = Nal::new(header).ue(0).ue(if idr { 7 } else { 5 }).ue(0).u(4, n).u(1, 1).u(1, u32::from(bottom));
            let slice = if idr { slice.ue(0) } else { slice };
            [&[0, 0, 0, 1][..], &slice.u(6, lsb).u(8, 0x80).done()].concat()
        };
        let half = 1501;
        let mut order = poc_seam::Order::default();
        order.timed(&[sets, field(true, 0, false, 0)].concat(), 0);
        order.timed(&field(false, 0, true, 1), half);
        order.timed(&field(false, 1, false, 2), 2 * half);
        order.timed(&field(false, 1, true, 3), 3 * half);
        assert_eq!(order.untimed(&field(false, 2, false, 4)), Some(4 * half));
        assert_eq!(order.untimed(&field(false, 2, true, 5)), Some(5 * half));
    }

    /// With B pictures, a read whose first picture alone has a time among
    /// many (a fade up from black in an `ffmpeg -f mpeg`): told the rate,
    /// the ones before a step is measured are placed two steps a frame, and
    /// an IDR with no time after two times many pictures apart is placed one
    /// picture -- not as many as that -- after the last shown. Not told it,
    /// they are passed over as before.
    #[test]
    fn a_head_with_one_time_is_placed_by_the_rate() {
        let frame = 3600i64;
        let pic = |idr: bool, n: u32, lsb: u32| picture_with(6, idr, true, n % 16, lsb % 64);
        for paced in [true, false] {
            let order = poc_seam::Order::default();
            let mut order = if paced { order.paced(frame as f64) } else { order };
            order.timed(&[sets_with(6), pic(true, 0, 0)].concat(), 0);
            // Decode order 0, 4, 2, 1, 3 (by frames), none timed.
            for (k, shown) in [4u32, 2, 1, 3].into_iter().enumerate() {
                let placed = order.untimed(&pic(false, k as u32 + 1, 2 * shown));
                assert_eq!(placed, paced.then(|| i64::from(shown) * frame), "paced {paced}, {shown}");
            }
            if !paced {
                continue;
            }
            // Frame 10 timed, 10 frames after the IDR; then 5..=9, none timed.
            order.timed(&pic(false, 5, 20), 10 * frame);
            for shown in 5..10u32 {
                assert_eq!(order.untimed(&pic(false, shown, 2 * shown)), Some(i64::from(shown) * frame));
            }
            // The IDR after them, with none: frame 11.
            assert_eq!(order.untimed(&pic(true, 0, 0)), Some(11 * frame));
            assert_eq!(order.untimed(&pic(false, 1, 2)), Some(12 * frame));
        }
    }

    /// Without B pictures (`pic_order_cnt_type` 2), after a read that starts
    /// on an IDR with no time: a picture passed over for want of a step is
    /// still counted, so the ones after it are not one off; told the rate,
    /// it is placed itself. And the sets come from the record.
    #[test]
    fn a_picture_in_decode_order_passed_over_still_counts() {
        let sets = [&[0, 0, 0, 1][..], &{
            let sps = Nal::new(0x67).u(8, 66).u(16, 40).ue(0).ue(0).ue(2).ue(1).u(1, 0);
            sps.ue(119).ue(67).u(1, 1).u(1, 1).u(1, 0).u(1, 0).done()
        }, &[0, 0, 0, 1], &Nal::new(0x68).ue(0).ue(0).done()]
            .concat();
        let record: Vec<Vec<u8>> =
            crate::bitstream::nal_payloads(&sets, NalFraming::AnnexB).into_iter().map(<[u8]>::to_vec).collect();
        let pic = |n: u32| picture_with(0, n == 100, true, n % 16, 0);
        let frame = 3600i64;
        let at = |n: u32| i64::from(n) * frame;
        for paced in [false, true] {
            let order = poc_seam::Order::knowing(&record);
            let mut order = if paced { order.paced(frame as f64) } else { order };
            // The read starts on the IDR, which has no time: nothing to count
            // it from.
            assert_eq!(order.untimed(&pic(100)), None);
            order.timed(&pic(101), at(101));
            assert_eq!(order.untimed(&pic(102)), paced.then(|| at(102)));
            order.timed(&pic(103), at(103));
            assert_eq!(order.untimed(&pic(104)), Some(at(104)), "paced {paced}");
            order.timed(&pic(105), at(105));
            assert_eq!(order.untimed(&pic(106)), Some(at(106)), "paced {paced}");
        }
        // Knowing no sets, nothing is told.
        let mut blind = poc_seam::Order::default();
        assert_eq!(blind.untimed(&pic(100)), None);
        blind.timed(&pic(101), at(101));
        blind.timed(&pic(102), at(102));
        assert_eq!(blind.untimed(&pic(103)), None);
    }

    /// Two pictures handed over with one time and byte: the first is told
    /// in doubt and placed by its order, the second keeps its time; the
    /// other streams' packets keep their places between them, and the last
    /// picture goes once the read is over. Where the order cannot be told,
    /// the time it came with stands.
    #[test]
    fn two_pictures_with_one_time_are_told_apart() {
        let frame = 3600;
        let packet = |stream: usize, data: &[u8], pts: Option<i64>, pos: isize| {
            let mut p = ff::Packet::copy(data);
            p.set_stream(stream);
            p.set_pts(pts);
            p.set_position(pos);
            p
        };
        let read = vec![
            packet(0, &[sets_with(6), picture(true, true, 0, 0)].concat(), Some(0), 100),
            packet(0, &picture(false, true, 1, 2), Some(frame), 200),
            packet(1, &[1], Some(5), 250),
            // Pictures 2 and 3 begin in one PES: both have picture 3's time.
            packet(0, &picture(false, true, 2, 4), Some(3 * frame), 300),
            packet(1, &[2], Some(6), 310),
            packet(0, &picture(false, true, 3, 6), Some(3 * frame), 300),
            packet(0, &picture(false, true, 4, 8), Some(4 * frame), 400),
        ];
        let mut pairs = poc_seam::Pairs::new(Some(0));
        let mut out = Vec::new();
        let mut order = poc_seam::Order::default();
        let mut take = |p: ff::Packet, doubted: bool, out: &mut Vec<(usize, Option<i64>, bool)>| {
            let pts = if p.stream() == 0 { order.pts_of(&p, doubted) } else { p.pts() };
            out.push((p.stream(), pts, doubted));
        };
        for p in read {
            pairs.push(p);
            while let Some((p, doubted)) = pairs.pop() {
                take(p, doubted, &mut out);
            }
        }
        // The last picture waits for the end of the read.
        assert_eq!(out.len(), 6);
        pairs.end();
        while let Some((p, doubted)) = pairs.pop() {
            take(p, doubted, &mut out);
        }
        let f = Some(frame);
        assert_eq!(
            out,
            vec![
                (0, Some(0), false),
                (0, f, false),
                (1, Some(5), false),
                (0, Some(2 * frame), true),
                (1, Some(6), false),
                (0, Some(3 * frame), false),
                (0, Some(4 * frame), false),
            ]
        );
        // Knowing no sets, the order says nothing: the time it came with.
        let mut blind = poc_seam::Order::default();
        assert_eq!(blind.doubted(&picture(false, true, 2, 4), 3 * frame), 3 * frame);
    }

    /// The reference frames a copy keeps are read off its restated header
    /// only where it opens on a picture other than an IDR.
    #[test]
    fn a_copy_that_is_not_an_idr_says_how_many_frames_it_keeps() {
        let annexb = NalFraming::AnnexB;
        // `sets_with` writes max_num_ref_frames 4.
        let open = [sps_pps(), picture(false, true, 6, 2)].concat();
        assert_eq!(poc_seam::restated_refs(&open, annexb), Some(4));
        let idr = [sps_pps(), picture(true, true, 0, 0)].concat();
        assert_eq!(poc_seam::restated_refs(&idr, annexb), None);
        // No header ahead of the picture: nothing to go by.
        assert_eq!(poc_seam::restated_refs(&picture(false, true, 6, 2), annexb), None);
    }

    /// A head whose last pictures are shown after where the copy's first
    /// one lands -- or whose frames the decoder makes up for the copy's
    /// frame_num would -- is moved along until the copy comes after all of
    /// it; one that is already in order and clear, or a copy that opens on
    /// an IDR, is left as it is.
    #[test]
    fn a_head_hands_the_copy_an_order_it_can_follow() {
        let head = [
            [sps_pps(), picture(true, true, 0, 0)].concat(),
            picture(false, true, 1, 6),
            picture(false, false, 2, 2),
            picture(false, false, 2, 4),
        ];
        let head: Vec<&[u8]> = head.iter().map(|p| p.as_slice()).collect();
        let copy = |idr: bool, lsb: u32| [sps_pps(), picture(idr, true, 6, lsb)].concat();
        let annexb = NalFraming::AnnexB;
        let moved = poc_seam::carry_on(&head, annexb, &copy(false, 2), annexb).unwrap();
        // The copy's I at 2 against a head shown up to 6: the head goes 51
        // along, so that its last picture is at 57 and the copy's at 66 --
        // more than the eight the copy's four reference frames take when the
        // decoder makes up the ones its frame_num skips.
        let lsbs: Vec<u32> = moved.iter().map(|p| lsb_of(p)).collect();
        assert_eq!(lsbs, [51, 57, 53, 55]);
        let again: Vec<&[u8]> = moved.iter().map(|p| p.as_slice()).collect();
        assert!(poc_seam::carry_on(&again, annexb, &copy(false, 2), annexb).is_none());
        // In order and clear of the eight: left as it is.
        assert!(poc_seam::carry_on(&head, annexb, &copy(false, 16), annexb).is_none());
        // In order but not clear -- 10 is four past the head's last
        // reference picture, within the eight -- is moved until it is, and
        // what that leaves is not moved again.
        let cleared = poc_seam::carry_on(&head, annexb, &copy(false, 10), annexb).unwrap();
        let cleared: Vec<&[u8]> = cleared.iter().map(|p| p.as_slice()).collect();
        assert!(poc_seam::carry_on(&cleared, annexb, &copy(false, 10), annexb).is_none());
        assert!(poc_seam::carry_on(&head, annexb, &copy(true, 0), annexb).is_none());
        // And the same stream counted in lengths, as an MP4 carries it.
        let framed = |p: &[u8]| crate::bitstream::annexb_to_length(p, 4).unwrap();
        let long: Vec<Vec<u8>> = head.iter().map(|p| framed(p)).collect();
        let long: Vec<&[u8]> = long.iter().map(|p| p.as_slice()).collect();
        let lengths = NalFraming::Length(4);
        let moved_long =
            poc_seam::carry_on(&long, lengths, &framed(&copy(false, 2)), lengths).unwrap();
        for (a, b) in moved.iter().zip(&moved_long) {
            assert_eq!(&framed(a), b);
        }
    }

    /// Where the head's field is too narrow for the copy's order to be
    /// read as coming after it -- the recorder's disc writes eight bits and
    /// x264 six -- the field is widened by a byte, and the head then hands
    /// over an order the copy follows.
    #[test]
    fn a_narrow_order_field_is_widened() {
        let head = [
            [sps_pps(), picture(true, true, 0, 0)].concat(),
            picture(false, true, 1, 6),
            picture(false, false, 2, 2),
            picture(false, false, 2, 4),
        ];
        let head: Vec<&[u8]> = head.iter().map(|p| p.as_slice()).collect();
        let copy = [sets_with(8), picture_with(8, false, true, 200, 232)].concat();
        let annexb = NalFraming::AnnexB;
        let moved = poc_seam::carry_on(&head, annexb, &copy, annexb).unwrap();
        // One byte more in each slice, and in the sequence header's ue(v)
        // however long it came out. Counted without the escaping, which
        // depends on the value written.
        let unescaped = |p: &[u8]| {
            let mut zeros = 0;
            p.iter()
                .filter(|&&b| {
                    let escape = zeros >= 2 && b == 3;
                    zeros = if escape { 0 } else if b == 0 { zeros + 1 } else { 0 };
                    !escape
                })
                .count()
        };
        for (a, b) in head.iter().zip(&moved).skip(1) {
            assert_eq!(unescaped(b), unescaped(a) + 1);
        }
        let again: Vec<&[u8]> = moved.iter().map(|p| p.as_slice()).collect();
        assert!(poc_seam::carry_on(&again, annexb, &copy, annexb).is_none());
        // Counted in lengths, each length says the NAL it now is.
        let framed = |p: &[u8]| crate::bitstream::annexb_to_length(p, 4).unwrap();
        let long: Vec<Vec<u8>> = head.iter().map(|p| framed(p)).collect();
        let long: Vec<&[u8]> = long.iter().map(|p| p.as_slice()).collect();
        let lengths = NalFraming::Length(4);
        let moved_long = poc_seam::carry_on(&long, lengths, &framed(&copy), lengths).unwrap();
        for (a, b) in moved.iter().zip(&moved_long) {
            assert_eq!(&framed(a), b);
        }
    }

    /// A joined HEVC reel opening on a CRA opens on a BLA, the pictures
    /// before still shown; an IDR, and anything else, is left alone.
    #[test]
    fn a_reel_opening_on_a_cra_opens_on_a_broken_link() {
        // AUD, then two slices of a CRA: one with its first-slice flag and
        // no_output_of_prior_pics_flag set, one without the first.
        let aud = [0x46, 0x01, 0x10];
        let first = [0x2A, 0x01, 0xC0 | 0x2C, 0x55];
        let second = [0x2A, 0x01, 0x20, 0x77];
        let annexb: Vec<u8> = [&aud[..], &first, &second]
            .iter()
            .flat_map(|n| [&[0u8, 0, 0, 1][..], n].concat())
            .collect();
        let out = broken_link(&annexb, NalFraming::AnnexB).unwrap();
        let want: Vec<u8> = [&aud[..], &[0x20, 0x01, 0x80 | 0x2C, 0x55], &[0x20, 0x01, 0x20, 0x77]]
            .iter()
            .flat_map(|n| [&[0u8, 0, 0, 1][..], n].concat())
            .collect();
        assert_eq!(out, want);
        // The same with lengths.
        let framed = |nals: &[&[u8]]| -> Vec<u8> {
            nals.iter().flat_map(|n| [&(n.len() as u32).to_be_bytes()[..], n].concat()).collect()
        };
        assert_eq!(
            broken_link(&framed(&[&aud, &first, &second]), NalFraming::Length(4)).unwrap(),
            framed(&[&aud, &[0x20, 0x01, 0x80 | 0x2C, 0x55], &[0x20, 0x01, 0x20, 0x77]])
        );
        // An IDR restarts everything already; a trailing picture has no CRA.
        let idr = [0x26, 0x01, 0xC0, 0x55];
        assert!(broken_link(&framed(&[&aud, &idr]), NalFraming::Length(4)).is_none());
        assert!(broken_link(&framed(&[&aud, &[0x02, 0x01, 0x80, 0x11]]), NalFraming::Length(4)).is_none());
        // A length past the packet's end is not read as anything.
        assert!(broken_link(&[0, 0, 0, 9, 0x2A, 0x01], NalFraming::Length(4)).is_none());
    }

    /// Where a container states the pictures' shape over their heads, a
    /// transport stream's pictures say it themselves; a container that says
    /// the same shape to the pixel leaves them as they were.
    #[test]
    fn a_container_aspect_is_restated_only_where_it_differs() {
        let q = |num, den| ff::ffi::AVRational { num, den };
        let to = |sar| Signalling { restate_sar: sar, ..Default::default() };
        // Not a stream that keeps no aspect of its own: nothing to do.
        assert_eq!(restated_sar(&to(None), "h264", q(1, 1), 720, 480), None);
        // mkvmerge's 16:9 over a 1:1 SPS.
        assert_eq!(restated_sar(&to(Some((32, 27))), "h264", q(1, 1), 720, 480), Some((32, 27)));
        assert_eq!(restated_sar(&to(Some((32, 27))), "hevc", q(0, 1), 720, 480), Some((32, 27)));
        // A DisplayWidth of 853 read back near 32:27, and an unstated SPS
        // under a container saying square: the same shape.
        assert_eq!(restated_sar(&to(Some((147, 124))), "h264", q(32, 27), 720, 480), None);
        assert_eq!(restated_sar(&to(Some((1, 1))), "h264", q(0, 1), 1920, 1080), None);
        assert_eq!(restated_sar(&to(Some((1, 1))), "h264", q(1, 1), 1920, 1080), None);
        // Not a codec this rewrites.
        assert_eq!(restated_sar(&to(Some((32, 27))), "vc1", q(1, 1), 720, 480), None);
        // MPEG-2: which of its four shapes each is nearest.
        assert_eq!(mpeg2_aspect_code(8.0 / 9.0, 720, 480), 2);
        assert_eq!(mpeg2_aspect_code(10.0 / 11.0, 720, 480), 2);
        assert_eq!(mpeg2_aspect_code(32.0 / 27.0, 720, 480), 3);
        assert_eq!(mpeg2_aspect_code(4.0 / 3.0, 1440, 1080), 3);
        assert_eq!(mpeg2_aspect_code(1.0, 720, 480), 1);
        assert_eq!(mpeg2_code_sar(3, 720, 480), (32, 27));
        assert_eq!(mpeg2_code_sar(2, 720, 480), (8, 9));
        assert_eq!(mpeg2_code_sar(1, 720, 480), (1, 1));
        assert_eq!(restated_sar(&to(Some((32, 27))), "mpeg2video", q(8, 9), 720, 480), Some((32, 27)));
        assert_eq!(restated_sar(&to(Some((10, 11))), "mpeg2video", q(8, 9), 720, 480), None);
    }

    /// The copied sequence headers say the new aspect, and nothing else in
    /// the packet changes.
    #[test]
    fn copied_sequence_headers_are_rewritten_and_nothing_else() {
        let hex = |h: &str| -> Vec<u8> {
            (0..h.len() / 2).map(|i| u8::from_str_radix(&h[i * 2..i * 2 + 2], 16).unwrap()).collect()
        };
        // x264's 720x480 SPS saying 1:1, its PPS and a slice's first bytes.
        let sps = hex("6764001eacd940b43db01100000303e90000ea600f162d96");
        let pps = hex("68ef8fcb");
        let slice = hex("6588840033ff");
        let packet = [&[0, 0, 0, 1][..], &sps, &[0, 0, 0, 1], &pps, &[0, 0, 1], &slice].concat();
        let mut r = SarRestate::new("h264", (32, 27), 720, 480).unwrap();
        let out = r.packet(&packet).unwrap().expect("rewritten");
        let nals = crate::bitstream::nal_payloads(&out, NalFraming::AnnexB);
        assert_eq!(nals.len(), 3);
        assert_ne!(nals[0], &sps[..]);
        assert_eq!(nals[1], &pps[..]);
        assert_eq!(nals[2], &slice[..]);
        // aspect_ratio_idc 255, then 32 and 27, read back the long way.
        let mut b = crate::bitstream::Bits::new(&nals[0][1..]);
        b.skip(24).unwrap();
        for _ in 0..2 {
            b.ue().unwrap(); // seq_parameter_set_id, chroma_format_idc
        }
        b.ue().unwrap();
        b.ue().unwrap();
        b.skip(2).unwrap(); // qpprime, scaling matrix flag
        b.ue().unwrap(); // log2_max_frame_num
        assert_eq!(b.ue().unwrap(), 0); // pic_order_cnt_type
        b.ue().unwrap();
        b.ue().unwrap(); // max_num_ref_frames
        b.skip(1).unwrap();
        assert_eq!(b.ue().unwrap(), 44); // width in macroblocks - 1
        assert_eq!(b.ue().unwrap(), 29);
        assert_eq!(b.u(1).unwrap(), 1); // frame_mbs_only
        b.skip(1).unwrap();
        assert_eq!(b.u(1).unwrap(), 0); // no cropping
        assert_eq!(b.u(1).unwrap(), 1); // vui
        assert_eq!(b.u(1).unwrap(), 1);
        assert_eq!(b.u(8).unwrap(), 255);
        assert_eq!((b.u(16).unwrap(), b.u(16).unwrap()), (32, 27));
        // Restated in front of the next entry point, the same way.
        assert_eq!(r.packet(&packet).unwrap().unwrap(), out);
        // A packet with no sequence header is not touched.
        assert!(r.packet(&[&[0, 0, 1][..], &slice].concat()).unwrap().is_none());

        // MPEG-2: the four bits, every sequence header, nothing else.
        let seq = [0, 0, 1, 0xB3, 0x2D, 0x01, 0xE0, 0x24, 0x17, 0xFF];
        let pic = [0, 0, 1, 0x00, 0x00, 0x0F];
        let packet = [&seq[..], &pic, &seq].concat();
        let mut r = SarRestate::new("mpeg2video", (32, 27), 720, 480).unwrap();
        let out = r.packet(&packet).unwrap().unwrap();
        assert_eq!(out[7], 0x34);
        assert_eq!(out[23], 0x34);
        let mut back = out.clone();
        back[7] = 0x24;
        back[23] = 0x24;
        assert_eq!(back, packet);
        assert!(r.packet(&out).unwrap().is_none());
    }

    /// Display slots in decode order for an I B B P... stream: each
    /// reference ahead of the two B pictures shown before it.
    fn ibbp(n: usize) -> Vec<usize> {
        let mut order = vec![0];
        let mut r = 3;
        while r < n {
            order.extend([r, r - 2, r - 1]);
            r += 3;
        }
        order
    }

    /// One reference picture whose shown time alone is damaged, 4444 s ahead,
    /// is put back in its own slot; see [`stray_place`].
    #[test]
    fn a_picture_whose_time_alone_is_damaged_is_put_back() {
        let fd = 1.0 / 30.0;
        let order = ibbp(400);
        let hit = order.iter().position(|&k| k == 150).unwrap();
        let shown: Vec<f64> = order.iter().map(|&k| k as f64 * fd).collect();
        let recent: Vec<f64> = shown[..hit].iter().rev().take(64).copied().collect();
        let after: Vec<f64> = shown[hit + 1..hit + 65].to_vec();
        // Its decode time, the one shown just before it in decode order.
        let dts = Some(shown[hit - 1] - 1e-6);
        let t = shown[hit] + 4444.0;
        let at = stray_slot(t, dts, fd, &recent, &after).unwrap();
        assert!((at - shown[hit]).abs() < fd / 4.0, "{at}");
        // With its decode time damaged too, from the picture before it.
        let at = stray_slot(t, Some(t), fd, &recent, &after).unwrap();
        assert!((at - shown[hit]).abs() < fd / 4.0, "{at}");
    }

    /// A picture after a hold longer than the rule's reach, a clock that
    /// jumps, and a recording's last picture keep their times.
    #[test]
    fn a_long_hold_a_jump_and_the_last_picture_keep_their_times() {
        let fd = 1.0 / 30.0;
        let recent: Vec<f64> = (0..64).map(|k| (100 - k) as f64 * fd).collect();
        let t = 100.0 * fd + 70.0;
        // A hold whose B pictures were shown before it: the next ones come
        // after it again.
        let mut after: Vec<f64> = vec![101.0 * fd, 102.0 * fd];
        after.extend((1..63).map(|k| t + k as f64 * fd));
        assert_eq!(stray_slot(t, Some(100.0 * fd), fd, &recent, &after), None);
        // A clock that jumps: everything after it comes after it.
        let after: Vec<f64> = (1..65).map(|k| t + k as f64 * fd).collect();
        assert_eq!(stray_slot(t, Some(t - fd), fd, &recent, &after), None);
        // The last picture, after a long still: too few after it to judge.
        let after: Vec<f64> = vec![101.0 * fd, 102.0 * fd];
        assert_eq!(stray_slot(t, Some(100.0 * fd), fd, &recent, &after), None);
        // And an ordinary picture is not asked at all.
        let after: Vec<f64> = (0..64).map(|k| (101 + k) as f64 * fd).collect();
        assert_eq!(stray_slot(101.0 * fd, None, fd, &recent, &after), None);
    }
}
