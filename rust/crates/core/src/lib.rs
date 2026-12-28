//! Smart-rendering cut engine.
//!
//! Port of the Python reference implementation in `../../../smartcut`, moved
//! onto libav directly so that packets -- and their timestamps -- are ours to
//! place. The prototype drove the ffmpeg CLI and paid for it: an elementary
//! stream carries no timestamps, so ffmpeg had to synthesise them and could
//! not reorder the first few packets, leaving the opening frame 13 ms early.

use anyhow::{anyhow, Result};
use ffmpeg_next as ff;
use crate::input::ReadPackets;

pub mod aac;
pub mod adts;
pub mod arib;
pub mod audio;
pub(crate) mod av1_mp4;
pub mod bdav;
pub mod bitstream;
pub mod blank;
pub mod blend;
pub mod carousel;
pub mod carry;
pub mod caption;
mod crawl;
pub mod cm;
pub mod conform;
pub mod crossview;
pub mod cue;
pub mod cut;
pub mod disc;
pub mod divide;
pub mod dvd;
pub mod entrypool;
pub mod fit;
pub mod index;
pub mod input;
pub mod latm;
pub(crate) mod leadrefs;
pub mod log;
pub mod logo;
pub mod m2ts;
pub mod mediainfo;
pub mod netpath;
pub mod nice;
pub mod pgs;
pub(crate) mod mp3_seam;
pub mod plan;
pub mod playback_audio;
pub mod preview;
pub mod proxy;
pub mod restamp;
pub mod seek_index;
pub mod series;
pub mod si;
pub mod sound;
pub mod subs;
pub mod text;
pub mod thumbs;
pub mod transition;
pub mod ttml;
pub mod udf;
pub mod udfw;
pub mod verify;
pub mod vobsub;
pub mod wave;
pub mod weave;

pub use aac::Framing;
pub use adts::{AacVersion, AdtsFormat};
pub use latm::LatmFormat;
pub use blank::{
    find_runs as find_blank_runs, find_runs_with as find_blank_runs_with, BlankOptions,
    Run as BlankRun, Shade,
};
pub use cm::{
    blocks as cm_blocks, blocks_from_logo as cm_blocks_from_logo,
    blocks_from_resets as cm_blocks_from_resets, candidates as cm_candidates, find_silences,
    find_silences_with, marks_every_junction as cm_marks_every_junction,
    refine_boundaries as cm_refine_boundaries, silences_and_resets as cm_silences_and_resets,
    DetectOptions,
};
pub use cut::{
    can_carry_data_broadcast, cut, cut_with_progress, tables_for, writable_sound, write_audio_es,
    carries_chapters, carries_poster, AudioCodec, AudioMode, CutOptions, Poster, SoundAsIs, SoundChoices,
};
pub use index::{ContainerIndex, DiscIndex, IndexSource, PacketScan};
pub use plan::{
    plan, plan_on, plan_range, reencode_range, PlanOptions, RangePlan, Segment, SegmentKind,
};
pub use playback_audio::{peaks_at, play_audio, play_audio_across, Fold, Heard, Levels, Start, Volume};
pub use preview::{
    frame_at, glance, glance_at, glance_run, glance_sweep, play_from, poster_at, save_still, shot_at, still_shot_at,
    shots_at, Pace, Shot, STILL_EXTENSIONS,
};
pub use proxy::{Marks, ProxyOptions};
pub use seek_index::SeekIndex;
pub use thumbs::{ThumbOptions, Track};

/// A random access point and the leading pictures that hang off it.
#[derive(Debug, Clone)]
pub struct AccessPoint {
    /// Presentation time of the I picture, rebased to the start of the file.
    pub time: f64,
    /// Earliest presentation time among its leading pictures; equals `time`
    /// when the GOP is closed.
    pub lead_start: f64,
    /// Decode-order offsets, relative to the I picture, of those leading
    /// pictures.
    pub lead_indices: Vec<usize>,
    /// Whether those leading pictures may be cut away, i.e. none of them is
    /// itself a reference picture.
    pub droppable: bool,
    /// Byte offset of the packet the I picture arrives in, or -1 when the
    /// index could not say.
    ///
    /// This is what makes a seek exact. A transport stream has no seek table,
    /// so libavformat answers a timestamp by bisecting the file on byte
    /// position -- which lands near the instant asked for and not on it, and
    /// in decode order an I picture sits *before* its leading pictures, so
    /// landing a little late means missing the entry point entirely. Given
    /// the byte it starts at there is nothing left to approximate.
    pub pos: i64,
    /// Whether the leading pictures above were read off the stream rather
    /// than assumed.
    ///
    /// A disc's entry-point map and a container's seek table give an entry
    /// point's time and byte and nothing about what hangs off it, so their
    /// points start out assumed closed and [`index::refine_leading`] reads the
    /// ones a cut lands near. Marked here so that it reads each of them once:
    /// the plan is made again on every edit, and it used to measure the same
    /// points every time -- thirty seconds a plan on a UHD disc, with the
    /// recording locked away from the preview for all of it.
    pub measured: bool,
}

impl AccessPoint {
    pub fn open_gop(&self) -> bool {
        !self.lead_indices.is_empty()
    }
}

#[derive(Debug, Clone)]
pub struct VideoInfo {
    pub stream_index: usize,
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub frame_rate: f64,
    /// The rate the container says its pictures are *meant* to come at --
    /// libavformat's `r_frame_rate`, which for an MP4 is the commonest
    /// duration in the sample table.
    ///
    /// Not the same number as [`frame_rate`], which is the average over the
    /// whole recording. On anything constant they agree; on an interlaced
    /// Blu-ray this is the *field* rate and so is twice the other; and on a
    /// variable-rate recording it is the rate the material was authored at
    /// while the average is whatever the pictures happened to come to. **The
    /// last of those is the one worth having**: it is the only round number
    /// in sight, and a timeline built on the average of a variable recording
    /// is built on a number nothing in the recording ever meant. See
    /// [`crate::cut`], which builds one.
    ///
    /// 0 where the container would not say.
    ///
    /// [`frame_rate`]: VideoInfo::frame_rate
    pub base_rate: f64,
    /// Reorder depth: how far DTS trails PTS.
    pub has_b_frames: i32,
    pub time_base: f64,
    /// Pixel aspect ratio. Broadcast 1440x1080 is not square-pixel.
    pub sample_aspect_ratio: f64,
    pub framing: bitstream::NalFraming,
    /// What a decoder hands the pictures over as, and what the numbers in
    /// them mean. Only [`crate::conform`] reads it, and only to answer one
    /// question: whether two recordings are the same shape of picture. See
    /// [`PictureShape`].
    pub shape: PictureShape,
    /// Whether the stream carries 2:3 pulldown, i.e. pictures are shown for
    /// varying numbers of fields. Such a stream is not constant frame rate at
    /// the picture level, whatever its container claims.
    pub pulldown: bool,
    /// Whether the pictures come at a rate the frame arithmetic can predict.
    ///
    /// **A container states one rate for every stream, whether or not the
    /// stream has one.** A screen capture holds a picture for as long as
    /// nothing changed, and anything that has been through `mpdecimate`
    /// holds one wherever the repeats came out; both still declare a rate,
    /// and it is the fastest the recording ever managed rather than what it
    /// does. Nothing about a cut depends on this -- each picture is placed by
    /// its own timestamp and each segment lasts until the next one starts,
    /// which is right either way -- but a frame *number* is not a coordinate
    /// anybody can act on where it is true, so what is counted in frames says
    /// so instead. See [`index::varies`], and the [pulldown] field above,
    /// which is the same fact about a stream that only varies by a field.
    ///
    /// False where the index never read the pictures and could not tell.
    ///
    /// [pulldown]: VideoInfo::pulldown
    pub variable_rate: bool,
    /// The shortest time between two pictures shown one after the other, in
    /// seconds, where something read every picture's time: the walk, or an
    /// MP4's or QuickTime file's own table of them. 0 where nothing did.
    ///
    /// Asked only of a variable recording, by [`VideoInfo::least_gap`]: what
    /// the container declares beside its average is not always the rate the
    /// pictures come at. An Android screen capture counting at 90 kHz
    /// declares 90000; a screen recording remuxed into Matroska declares its
    /// average; and both send pictures three to five times as close as that
    /// average while something moves.
    pub closest: f64,
    /// AVFieldOrder from the source. Broadcast material is interlaced, and an
    /// encoder told nothing about that quietly produces progressive pictures
    /// -- which comb against the copied ones at every splice.
    pub field_order: i32,
    /// Bits per second the pictures actually take, counted while the index
    /// was built.
    ///
    /// This is what a re-encoded stretch is written at, so that the pictures
    /// spliced in are worth about what the ones around them are worth. The
    /// frame size alone cannot say: the same 1920x1080 is 17 Mbit/s off the
    /// air and 27 off a Blu-ray, and a figure derived from the size gave the
    /// Blu-ray a sixth of what it came in at.
    ///
    /// `None` where the index came from somewhere that never read the
    /// pictures and could not be made to read a little of them -- a
    /// container's own seek table -- and then there is nothing to do but
    /// derive one from the frame size after all. A recording read off a
    /// disc's entry-point map is not that case: see
    /// [`index::sample_bit_rate`].
    pub bit_rate: Option<f64>,
    /// The sequence and entry-point headers a VC-1 stream declares itself
    /// with, when it is one.
    ///
    /// Every other codec here can be read a packet at a time. VC-1 cannot:
    /// the shape of a picture header depends on flags that appear only in
    /// the sequence header, which a transport stream restates in front of
    /// every entry point and libavformat hands over as extradata. They are
    /// also what an encoded picture has to be introduced by, so that the
    /// copied pictures across the splice are decoded against the parameters
    /// they were coded with. See [`smartcut_vc1`].
    pub vc1: Option<smartcut_vc1::Shape>,
    /// What a picture of this recording is read against to say whether it is
    /// a whole frame or one field of a pair.
    ///
    /// `None` for every recording that codes whole frames, which is nearly
    /// all of them: broadcast 1080i is interlaced content coded as frames,
    /// and only a recorder writing its own discs was found to code the two
    /// fields separately. See [`bitstream::is_field_picture`].
    pub field_shape: Option<bitstream::FieldShape>,
    /// Whether these are the larger of two streams of moving pictures,
    /// where libav's best stream was the smaller
    /// ([`input::main_pictures`]): what 0.9.9 and before opened such a
    /// recording as, and kept a proxy of, was the other one.
    pub chosen_by_size: bool,
    /// Whether these are the larger of two or more streams of moving
    /// pictures, whichever stream libav ranked first
    /// ([`input::pictures_among_sizes`]), or were [`Self::chosen_by_size`]:
    /// the recordings whose pictures need not run as long as the file
    /// ([`chosen_pictures_span`]). Notes only.
    pub among_sizes: bool,
}

/// How the samples of a picture are laid out, and what their numbers mean.
///
/// Four fields libavformat states about every video stream and this program
/// had no reason to keep until clips began to be written into one file
/// beside each other. A copy carries the pictures as they were coded, and
/// the output declares one shape for the lot -- so two clips that disagree
/// about any of these cannot both be copied into it, whatever else they
/// have in common. See [`crate::conform`].
///
/// Held as the plain integers the container states, not as names: what is
/// asked of them is whether two are the same, and a name would be one more
/// table to keep in step with libavutil.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PictureShape {
    /// `AVPixelFormat` -- 4:2:0 against 4:2:2, eight bits against ten.
    pub pix_fmt: i32,
    pub primaries: i32,
    pub transfer: i32,
    pub matrix: i32,
    /// `AVColorRange`: 0 unspecified, 1 studio (16..235), 2 full (0..255).
    pub range: i32,
    /// How the container says the pictures are turned to be shown (a phone
    /// held upright stores them on their side). See [`blend::Turn`].
    pub turn: blend::Turn,
}

impl PictureShape {
    /// Whether the samples run over the full range rather than studio
    /// levels: said so outright, or implied by one of the YUVJ formats,
    /// which are full range by definition and say nothing. Unspecified is
    /// studio, which is what every broadcast is and what a decoder assumes.
    pub fn full_range(&self) -> bool {
        use ff::ffi::AVPixelFormat::{
            AV_PIX_FMT_YUVJ411P, AV_PIX_FMT_YUVJ420P, AV_PIX_FMT_YUVJ422P, AV_PIX_FMT_YUVJ440P,
            AV_PIX_FMT_YUVJ444P,
        };
        self.range == ff::ffi::AVColorRange::AVCOL_RANGE_JPEG as i32
            || [
                AV_PIX_FMT_YUVJ420P,
                AV_PIX_FMT_YUVJ422P,
                AV_PIX_FMT_YUVJ444P,
                AV_PIX_FMT_YUVJ440P,
                AV_PIX_FMT_YUVJ411P,
            ]
            .iter()
            .any(|f| *f as i32 == self.pix_fmt)
    }
}

/// Field orders that mean "interlaced" (AV_FIELD_TT/BB/TB/BT).
pub const INTERLACED_FIELD_ORDERS: [i32; 4] = [2, 3, 4, 5];

impl VideoInfo {
    pub fn interlaced(&self) -> bool {
        INTERLACED_FIELD_ORDERS.contains(&self.field_order)
    }

    /// AV_FIELD_TT and AV_FIELD_TB lead with the top field.
    pub fn top_field_first(&self) -> bool {
        self.field_order == 2 || self.field_order == 4
    }

    /// Whether the recording said how fast its pictures come, rather than
    /// being given the thirty a second a recording that says nothing is
    /// read at (see where `frame_rate` is worked out). A join compares rates
    /// only where both said: an assumed thirty against a 29.97 master was
    /// reported as a different rate.
    pub fn rate_known(&self) -> bool {
        let base = self.base_rate.is_finite() && self.base_rate > 0.0 && self.base_rate <= 1000.0;
        self.frame_rate > 0.0 && (base || self.frame_rate != 30.0)
    }

    pub fn frame_duration(&self) -> f64 {
        if self.frame_rate > 0.0 {
            1.0 / self.frame_rate
        } else {
            1.0 / 30.0
        }
    }

    /// The pictures come finer than the average this recording's grid is built on.
    ///
    /// A recording whose pictures vary and whose declared rate is above its
    /// average: held pictures (a screen recording), or a 2:3 pulldown stated
    /// as its fields. A variable recording whose average is its rate (a
    /// phone's, dropping a picture now and then) is not; nor one whose
    /// declared rate is unknown (`base_rate` 0).
    ///
    /// **Nor an interlaced one declaring its fields.** A recorder's 1080i
    /// BD-RE title is PAFF, which the walk calls variable, and states 59.94
    /// beside an average of 29.97: its pictures come at the average, and the
    /// declared rate is its fields. Taken as pictures finer than that, a 24p
    /// clip joined to it was written afresh at its own 23.976 instants inside
    /// the 29.97i master instead of on the master's frames (120 pictures
    /// fewer over 20 s), and a plain cut of it was planned to half a frame.
    /// The same margin as `variable_rate`'s twice; a 2:3 pulldown stated as
    /// its fields is two and a half times its average, well past it.
    ///
    /// **And where the pictures were measured, they say so themselves**, as
    /// a declared rate cannot always: see [`VideoInfo::closest`]. Two in
    /// three frames of the average or closer, which a recording that holds
    /// its pictures is many times over (a remuxed screen recording's are a
    /// third of one) and an iPhone's that only wanders is not (its closest
    /// two are nine tenths of one apart): such a master's reels are laid on
    /// its frames, as they were. An Android phone's or a Pixel's often is:
    /// their capture clock puts a pair of pictures a third to two thirds of
    /// a frame apart now and then (38 of the 53 variable phone recordings
    /// measured here), and a reel joined to one is laid at its own instants
    /// -- a 25p clip at 25 a second, not repeated onto the phone's 30.
    pub fn off_the_average(&self) -> bool {
        let fields = self.interlaced()
            && self.base_rate >= self.frame_rate * 1.98
            && self.base_rate <= self.frame_rate * 2.02;
        let declared = self.variable_rate
            && self.base_rate.is_finite()
            && self.base_rate > self.frame_rate * 1.01
            && !fields;
        declared || self.measured_finer(2.0 / 3.0).is_some()
    }

    /// The closest two pictures were measured to come, where that is under
    /// `share` of a frame of the average on a variable recording.
    ///
    /// Never at a share near one: a hair inside a frame is not a recording
    /// whose pictures come finer than its average but one whose clock rounds
    /// -- a broadcast's 29.97 counted in 90 kHz ticks, a walked recording
    /// whose times wander a tick -- and the average stands for it as it
    /// always did. Held to a 480th of a second, below which a gap is a
    /// timestamp nudged by a muxer, not a picture (an Android recording's
    /// table has one tick between two pictures where its decode times were
    /// shifted).
    fn measured_finer(&self, share: f64) -> Option<f64> {
        /// Never closer than this.
        const SHORTEST: f64 = 1.0 / 480.0;
        let fd = self.frame_duration();
        (self.variable_rate
            && self.closest.is_finite()
            && self.closest > 0.0
            && self.closest < fd * share)
            .then(|| self.closest.max(SHORTEST))
    }

    /// The shortest time a picture of this recording can be up for.
    ///
    /// A frame of the declared rate where [`off_the_average`] holds -- the
    /// rate the pictures come at while they come -- and that is a rate at all
    /// (not the thousand a Matroska clock that turned over states, see
    /// `base_rate`); a frame of the average otherwise.
    ///
    /// **There the average is no measure of it.** A screen recording sends
    /// thirty pictures a second while something moves and holds one for as long
    /// as nothing does, and one made here declares 30 and averages 12.8: a frame
    /// of the average is 78 ms, two and a half of the pictures that come while
    /// the screen moves. `plan_range` asked a head for a whole frame of that
    /// before an entry point and a tail for half of one after the last, so a
    /// range opened on either of the two pictures before an entry point, or
    /// ended on the one just after it, lost them -- the cut opened on the entry
    /// point, or stopped there -- and it took an entry point within half a frame
    /// of the average past OUT for OUT itself, which put the picture before that
    /// entry point in the cut as well. The declared rate is the one the pictures come
    /// at while they come, so a frame of it is the closest two of them are.
    ///
    ///
    /// **Nor is the declared rate always one.** An Android screen capture
    /// counting in 90 kHz ticks declares 90000, and a screen recording
    /// remuxed into Matroska declares its average: there the closest two
    /// pictures were measured come in where a declared rate would (see
    /// [`VideoInfo::closest`]), and the closer of the two is taken where
    /// both are known.
    ///
    /// [`off_the_average`]: VideoInfo::off_the_average
    pub fn least_gap(&self) -> f64 {
        let fd = self.frame_duration();
        let mut gap = fd;
        if self.off_the_average() && self.base_rate.is_finite() && self.base_rate > 0.0 && self.base_rate < 1000.0 {
            // But never closer than they were seen to come, where they were
            // measured: a 2:3 pulldown declared as its fields has no picture
            // shorter than two of them. Taken at one field, a ✂ whose OUT was
            // a picture of three resumed a field and a half into it, and as
            // nothing came within a field of that, the picture the cut had
            // taken out was put back at the seam for the rest of its time.
            let declared = 1.0 / self.base_rate;
            let seen = self.measured_finer(f64::INFINITY).unwrap_or(0.0);
            gap = gap.min(declared.max(seen));
        }
        // Nine tenths: an iPhone's two closest, 29.5 ms apart against its
        // average's 33.3, are closer than a frame of the average allows.
        if let Some(measured) = self.measured_finer(0.9) {
            gap = gap.min(measured);
        }
        gap
    }
}

#[derive(Debug, Clone)]
pub struct AudioInfo {
    pub stream_index: usize,
    /// The PID this arrived on, when the recording is a transport stream.
    ///
    /// Written back out as it was. A broadcast names its tracks by PID and
    /// by the component tag beside it in the map -- 0x10 the main sound,
    /// 0x11 the second -- and a bilingual recording whose two tracks come
    /// back on fresh PIDs has lost which was which.
    pub pid: i32,
    /// The language the map declared, when it declared one.
    pub language: Option<String>,
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u16,
    /// How wide this track's samples are once they are written as linear
    /// PCM: 24 for a recording that has more than 16 bits in it, 16 for
    /// everything else. See [`audio::pcm_bits`].
    ///
    /// Not a description of the recording so much as of what it costs: an
    /// uncompressed track's size is channels times this times the sample
    /// rate, which is the figure the output settings screen shows in place
    /// of a bitrate nobody can choose.
    pub bits: u8,
    pub time_base: f64,
    pub bit_rate: Option<usize>,
    /// What the broadcast says this track is: the main sound or a second
    /// one, in what language, under what name. See [`si::SoundTrack`].
    ///
    /// `None` for everything that is not a broadcast recording carrying more
    /// than one track -- a disc, a cut this program made, a recording with a
    /// single track, which is the ordinary case and needs no describing.
    pub said: Option<si::SoundTrack>,
}

/// Which of the two text streams a broadcast sends this is.
///
/// They are the same kind of stream doing different jobs. The captions are
/// the programme's own subtitles and belong to it; the crawl is the station
/// writing across whatever is on air -- an earthquake, a vote count, a
/// missing child -- and belongs to the hour rather than to the programme.
/// Both are carried, and a reader is told which it is looking at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextKind {
    Caption,
    Superimpose,
}

/// And which of the two ways it is written.
///
/// A high definition broadcast writes ARIB STD-B24: characters, where to put
/// them, and what to draw them in, as a byte stream with shifts and escapes
/// in it. A 4K broadcast writes TTML instead -- an XML document per caption,
/// with the words in it and the region they go in stated in pixels. Nothing
/// decodes either one for us; see [`crate::caption`] and [`crate::ttml`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextFormat {
    Arib,
    Ttml,
}

/// Which of the three text streams a stream is, from what the recording's
/// own map says about it and what libav made of it.
///
/// **libav names one of them and lumps the other two together.** The captions
/// of a high definition broadcast come back as `arib_caption`; its crawl and
/// a 4K recording's subtitles both come back as `bin_data`, which is to say
/// as bytes of no stated kind. What tells those apart is the component tag
/// the map carries -- 0x30..0x37 the captions, 0x38..0x3F the crawl -- and
/// whether the map also carries the data component descriptor that says the
/// text is ARIB's. A 4K recording carries neither that descriptor nor ARIB
/// text: its subtitles are TTML documents. See [`crate::ttml`].
///
/// `named` is libav's own answer, which stands in for the map on a recording
/// whose map could not be read -- a clip taken off a disc, or a broadcast
/// that adds its caption stream to the map a minute in.
fn text_stream(
    tag: Option<u8>,
    data_component_id: Option<u16>,
    named: bool,
) -> Option<(TextKind, TextFormat)> {
    let kind = match tag {
        Some(0x30..=0x37) => TextKind::Caption,
        Some(0x38..=0x3F) => TextKind::Superimpose,
        _ if named => TextKind::Caption,
        _ => return None,
    };
    let format = match data_component_id {
        // 0x0008 is ARIB STD-B24, which is what a high definition broadcast
        // writes both of these in.
        Some(0x0008) => TextFormat::Arib,
        Some(_) => TextFormat::Arib,
        None if named => TextFormat::Arib,
        None => TextFormat::Ttml,
    };
    Some((kind, format))
}

/// A caption stream: the subtitles the broadcast itself sends, or the crawl
/// it writes over them.
///
/// Kept as its own thing rather than as one more elementary stream, because
/// it is the one non-audio stream that can be put on a cut timeline. Its
/// packets carry a presentation time each, so they shift with the pictures
/// the way audio frames do -- and unlike audio there is nothing to splice,
/// since a caption statement is whole in one packet.
///
/// A 4K recording's subtitles are the exception to that presentation time,
/// and [`crate::ttml`] is where it is dealt with: the packets carry a
/// counter where the clock should be, and the times the words are shown at
/// are inside the document.
#[derive(Debug, Clone)]
pub struct CaptionInfo {
    pub stream_index: usize,
    pub pid: i32,
    pub language: Option<String>,
    pub time_base: f64,
    pub kind: TextKind,
    pub format: TextFormat,
    /// The moment the times inside a TTML document are counted from, on the
    /// same clock as everything else here -- which is to say where the disc
    /// says this clip begins to present, less where the file begins; with no
    /// disc index beside the file, where its pictures begin. Zero for ARIB
    /// text, whose packets carry their own times.
    pub base: f64,
}

impl CaptionInfo {
    /// Whether this is the ARIB text [`crate::caption`] reads. The other two
    /// -- a 4K recording's TTML, and a crawl in either -- are carried, and
    /// only the captions themselves are read for where a break is or turned
    /// into the pictures a disc draws.
    pub fn is_arib_caption(&self) -> bool {
        self.kind == TextKind::Caption && self.format == TextFormat::Arib
    }
}

/// A graphics stream: the subtitles a disc draws rather than writes.
///
/// Blu-ray's own subtitles are pictures. What arrives is not a statement but
/// a *display set* -- a composition, a window, a palette, a run-length coded
/// image -- spread over several packets that mean nothing apart from one
/// another. That grouping is the only thing that makes this different from
/// [`CaptionInfo`], and [`crate::pgs`] is where it is dealt with.
#[derive(Debug, Clone)]
pub struct GraphicsInfo {
    pub stream_index: usize,
    pub pid: i32,
    pub language: Option<String>,
    pub time_base: f64,
}

/// A subpicture stream: the subtitles a DVD draws.
///
/// The same kind of thing as [`GraphicsInfo`] and it cannot travel the same
/// way: a transport stream has a number for a Blu-ray's graphics and none at
/// all for a DVD's, so these are written beside the cut instead of inside
/// it. See [`crate::vobsub`].
///
/// Named by the substream id the disc gives it -- 0x20 to 0x3F -- because
/// that is the one name everything agrees on. A DVD's subtitles share one
/// stream with the sound and are told apart by the byte in front of each
/// packet, so what libavformat calls a stream index here is a thing it makes
/// up when it first meets one, and it may not meet one for the first
/// gigabyte. The disc's own index has known all along.
#[derive(Debug, Clone)]
pub struct SubpictureInfo {
    pub id: i32,
    pub language: Option<String>,
}

/// A stream the recording carries that a cut cannot take with it.
///
/// The data broadcast sits on PIDs of its own and is a carousel of sections
/// rather than a stream of timed packets, so nothing here can move it onto a
/// new timeline (a `.ts` is given it another way: [`crate::carousel`]).
///
/// A crawl is here only where nothing says it is one. Its packets carry no
/// time either, and one that is known for a crawl is among
/// [`Source::captions`] and carried by the pictures it was sent beside: see
/// [`crate::crawl`].
///
/// A `"substream"` is the third kind and the odd one: a piece the demuxer
/// split out of a track that *is* being carried. See [`one_track_per_pid`].
///
/// Naming them is so the tool can say what it left behind instead of quietly
/// dropping it.
#[derive(Debug, Clone)]
pub struct DroppedStream {
    pub pid: i32,
    /// Its index among the container's streams, which is how it is named
    /// where the `pid` beside it is not a PID. See [`track_name`].
    pub stream_index: usize,
    /// Which of them it is: `"superimpose"`, `"data"`, `"data stream"`,
    /// `"menu"`, `"text subtitles"`, `"video stream"` (a picture track
    /// beside the one written) or `"subtitle stream"`. The last is any
    /// subtitle stream none of the readers takes -- SubRip, ASS, mov_text or
    /// WebVTT in a .mkv/.mp4, a DVD's subpictures outside a DVD, a DVB
    /// broadcast's -- where `"text subtitles"` is a Blu-ray's own text
    /// format, whose typeface is on the disc. `"data"` is a transport stream's,
    /// which may be a data broadcast; `"data stream"` is any other
    /// container's -- a camera's timecode or metadata track, a DVD's
    /// navigation packets -- which never is, or a transport stream's that its
    /// map names as something else (KLV, SCTE-35, timed ID3), or its private
    /// data of no stated kind outside an ARIB broadcast (where it is
    /// `"superimpose"`). A name rather than a sentence,
    /// because the window says this in the language it is set to and the
    /// command line says it in English.
    pub what: &'static str,
}

impl DroppedStream {
    /// What to call it in English, which is what the command line prints.
    pub fn describe(&self) -> &'static str {
        match self.what {
            "superimpose" => "superimposed text",
            "substream" => "a compatibility stream folded into the track written",
            // The two a disc carries that no cut can take with it. See
            // [`disc::unreadable`].
            "menu" => "a menu",
            "text subtitles" => "text subtitles, whose typeface is on the disc",
            "data stream" => "a data stream",
            "subtitle stream" => "a subtitle stream (its format is not one a cut carries)",
            "video stream" => "another video stream (a cut writes one)",
            "sound stream" => "a sound stream (its codec is not one this program knows)",
            _ => "data broadcast",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Source {
    /// The name the recording is known by: a path, or a path into a disc
    /// image. What the list shows, what the caches are keyed on, and what
    /// the output is named beside.
    pub path: String,
    /// How that name is opened. Everything that hands the recording to
    /// libavformat gives it [`input::Input::url`], which for a clip inside
    /// an image is the range of the image it occupies.
    pub input: input::Input,
    pub video: VideoInfo,
    /// The main sound, which is the track everything that reads one track
    /// reads: commercial detection, the preview player, the sidecar.
    pub audio: Option<AudioInfo>,
    /// Every audio track, in the order the recording carries them.
    ///
    /// A bilingual broadcast sends two -- the original and the dub, or the
    /// commentary and the crowd -- on separate PIDs, and until this existed
    /// the second one was simply not looked at. `audio` is the first of
    /// these unless the container nominated another.
    pub audios: Vec<AudioInfo>,
    /// Every caption stream. More than one means more than one language.
    pub captions: Vec<CaptionInfo>,
    /// Every graphics stream: a disc's own subtitles, one per language.
    pub graphics: Vec<GraphicsInfo>,
    /// Every subpicture stream, which is what a DVD calls the same thing.
    pub subpictures: Vec<SubpictureInfo>,
    /// What the recording carries that the output cannot; see
    /// [`DroppedStream`].
    pub dropped: Vec<DroppedStream>,
    pub duration: f64,
    /// Container start time. MPEG-TS does not begin at zero.
    pub start_time: f64,
    /// The chapter points the container itself carries, in seconds on the
    /// stream's own clock (not rebased by `start_time`, the same as a disc's
    /// chapters). Matroska and MP4 have a list of them; a transport stream
    /// has none, and a disc's are in its index, not in the stream.
    pub chapters: Vec<f64>,
    pub points: Vec<AccessPoint>,
    /// Whether the index could speak for the leading pictures. A precomputed
    /// index cannot; call [`index::refine_leading`] before planning.
    pub leading_known: bool,
    /// Which strategy produced the index, for reporting.
    pub index_name: &'static str,
    /// Whether the index came of a read that reached the end of the
    /// recording. See [`index::Index::whole`]: one that did not is used for
    /// this open and never written down as the recording's.
    pub read_whole: bool,
    /// How far before a target to seek. MPEG-TS seeking is byte-position
    /// based and only approximately honours timestamps, so it can land past
    /// the picture that was asked for -- and in decode order an I picture
    /// sits *before* its leading pictures, so overshooting is invisible
    /// until the entry point simply never turns up.
    ///
    /// The fallback, now: where the index knows the byte an access point
    /// starts at, [`index::seek_to_entry`] goes straight there and no margin
    /// is spent. This is what is left for the containers and the indexes that
    /// cannot say.
    pub seek_margin: f64,
    /// Whether a track's `pid` is really a PID.
    ///
    /// A transport stream names its tracks that way and a cut puts them back
    /// on the same numbers, so a PID is what a person reading about one
    /// should be told. **Nothing else has PIDs.** An MP4 numbers its tracks
    /// and libavformat hands that number over in the same field, so a note
    /// about "the sound on pid 0x0102" of an MP4 is a note using a word for
    /// something that is not there. See [`track_name`].
    pub on_a_ts: bool,
    /// The seams: where a recording that is several stretches of one clip
    /// joined together passes from one stretch to the next.
    ///
    /// Empty for every ordinary recording. Where there are some, a copy
    /// cannot be carried across one -- the pictures on the far side reference
    /// pictures the recorder made minutes earlier and did not write down --
    /// so a cut is planned as though the seam were a cut of its own. See
    /// [`plan::plan_on`] and [`restamp`].
    pub joins: Vec<restamp::Seam>,
    /// Whether a raw byte offset may be seeked to.
    ///
    /// True of the stream formats, which are demuxed by reading forward from
    /// wherever the file happens to be positioned. Not true of MP4 or
    /// Matroska: their demuxers walk an internal sample table and a
    /// repositioned file handle does not move it, so a byte seek there would
    /// be quietly ignored -- and they carry a real seek table anyway, which
    /// is exact already.
    pub byte_seekable: bool,
    /// The H.264 parameter sets restated in band, where the walk met and
    /// kept them: each SPS and PPS that is not the last of its kind and
    /// number before it, with the byte its packet starts at, in file order
    /// (see [`cut::SetsMet`]). What a key picture carrying none is decoded
    /// by is worked out from these without reading the recording again
    /// ([`cut::sets_in_force`]). `None` where they are not known -- another
    /// codec, an index off a table, one held from before there was this --
    /// and the recording is read back for them as before.
    pub sets_restated: Option<Vec<(u64, Vec<u8>)>>,
    /// Where an MP4's edit list passes from one piece of the recording to
    /// another with pictures hidden between them, or to nothing with hidden
    /// pictures left in the file: the last entry point before, and the first
    /// after that a copy can start on. No copy goes from one to the other:
    /// the hidden pictures are in the file there and a copy would show them.
    /// See [`plan::plan_range_on`]. Empty for every file of one edit that
    /// shows its last picture, which is nearly every file.
    pub edits: Vec<(f64, Option<f64>)>,
}

impl Source {
    /// The stretches of the recording no cut of it writes, whatever is kept:
    /// at each seam, from where the stretch before it stops having pictures
    /// to the first entry point of the stretch after it. In seconds, in
    /// order; empty for every recording without seams.
    ///
    /// The planner's own two rules, said once more for whoever has to know
    /// how long a cut comes out without planning it: a range stops at a
    /// seam's `ends` ([`plan`]'s `at_the_seams`), and one that resumes past
    /// a seam resumes at the first entry point there (`past_the_seam`). On
    /// most recorder discs that is a few pictures; where a sequence table
    /// overstates a stretch it is seconds of clock with no picture at all,
    /// and a list that counted them put every chapter after them that much
    /// late.
    pub fn unwritten(&self) -> Vec<(f64, f64)> {
        let eps = self.video.frame_duration() / 2.0;
        self.joins
            .iter()
            .filter_map(|seam| {
                let from = seam.ends.min(seam.time);
                let to = self
                    .points
                    .iter()
                    .find(|p| p.time >= seam.time - eps)
                    .map_or(seam.time, |p| p.time);
                (to - from > eps).then_some((from, to))
            })
            .collect()
    }
}

/// Whether a join writes `reel` afresh for its record -- Ut Video / FFV1
/// slices, a Theora setup header -- though [`conform::fit`] finds it the
/// master's shape, and the reason as the engine's note gives it. The same
/// question `cut_into` asks (see `cut::record_unlike`), for a window that
/// says beforehand what a join will do. Opens both recordings, and only for
/// those three codecs.
pub fn record_unlike(master: &Source, reel: &Source) -> Option<&'static str> {
    cut::record_unlike(master, reel)
}

/// How to name one track where a person will read it.
///
/// `pid 0x1100` off a transport stream, `stream 1` out of anything else. The
/// number in [`AudioInfo::pid`] is whatever the container calls the track, and
/// only one kind of container calls it a PID. See [`Source::on_a_ts`].
pub fn track_name(on_a_ts: bool, pid: i32, stream_index: usize) -> String {
    if on_a_ts {
        format!("pid 0x{pid:04x}")
    } else {
        format!("stream {stream_index}")
    }
}

/// Say something about a recording once, however many times it is opened.
///
/// A single run opens the same file more than once -- the outline a list row
/// is filled from, the scan that indexes it, the cut's own look at it -- and
/// a note about what is in the recording is as true the third time as the
/// first and no more use to anybody. Keyed on the line itself, so two tracks
/// with the same thing to say about them still say it twice.
pub(crate) fn note_once(line: String) {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};
    static SAID: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let fresh = SAID
        .get_or_init(Mutex::default)
        .lock()
        .map_or(true, |mut said| said.insert(line.clone()));
    if fresh {
        // As `log::line` prints: a note now names the recording, whose name
        // is the file's own words, and `eprintln!` panics once standard
        // error has gone.
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr().lock(), "{}", crate::log::plain(&line));
    }
    // Into each run's log once, whether or not the terminal has had it: the
    // window is one process for many runs.
    crate::log::write_once(&line);
}

/// Start libav, and stop it talking over the top of this program.
///
/// **What libav prints is not addressed to anyone here.** It is a running
/// commentary from inside the decoders and muxers -- `co located POCs
/// unavailable` from a decoder handed a GOP to re-encode, `Could not find
/// codec parameters` for a subtitle stream a cut was never going to carry,
/// `The encoder 'truehd' is experimental` from a probe that exists only to
/// find that out, printed directly beside this program's own note saying the
/// track is being carried through untouched instead. None of it is a fault,
/// every line of it looks like one, and the program has its own words for
/// everything it actually needs to say.
///
/// So the default is silence, and `SMARTCUT_FFMPEG_LOG` brings it back:
/// `1` for the warnings, `2` for everything libav has to say. Nothing is
/// lost by the default -- a call that fails returns its error, which is
/// carried and reported here rather than printed there.
pub fn init() -> Result<()> {
    ff::init().map_err(|e| anyhow!("ffmpeg init failed: {e}"))?;
    // So that what libav says reaches a run's log as well as the terminal.
    // See [`log`].
    log::install_libav();
    // Only where nothing has chosen a level yet. This runs at the head of
    // every scan, outline and build, and read afresh each time it put the
    // level back to what the environment says -- so a window whose 環境設定
    // had turned the log up was turned back to silence by the next file it
    // opened.
    if !LOG_CHOSEN.swap(true, std::sync::atomic::Ordering::Relaxed) {
        let level = match std::env::var("SMARTCUT_FFMPEG_LOG").as_deref() {
            Ok("2") | Ok("all") => 2,
            Ok("1") | Ok("on") | Ok("yes") => 1,
            _ => 0,
        };
        apply_ffmpeg_log(level);
    }
    Ok(())
}

/// Whether the log level has been settled, by [`init`] from the environment
/// or by [`set_ffmpeg_log`].
static LOG_CHOSEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// How much of that to let through, after the fact.
///
/// The same three settings [`init`] reads out of the environment -- 0 for
/// silence, 1 for the warnings, 2 for everything -- as something a window
/// can change while it is running. The level lives inside libav rather than
/// here, so this is the whole of it: nothing has to be told, and the next
/// line printed is the first one the new setting applies to.
pub fn set_ffmpeg_log(level: u8) {
    LOG_CHOSEN.store(true, std::sync::atomic::Ordering::Relaxed);
    apply_ffmpeg_log(level);
}

fn apply_ffmpeg_log(level: u8) {
    ff::util::log::set_level(match level {
        0 => ff::util::log::Level::Quiet,
        1 => ff::util::log::Level::Warning,
        _ => ff::util::log::Level::Verbose,
    });
    // SVT-AV1 writes its banner and its settings to the terminal itself
    // rather than through libav, the way x265 does -- so quietening libav
    // does not quieten it, and a cut of an AV1 recording printed a dozen
    // lines about an encoder nobody asked for at every seam. The one thing
    // it reads is this, and it reads it when an encoder is opened, so a
    // window that changes the setting while it is running is obeyed by the
    // next seam. `1` is its errors only, which is what is left when the
    // commentary is taken away. See [`crate::cut::encoders_for`].
    std::env::set_var("SVT_LOG", if level >= 2 { "3" } else { "1" });
}

/// This crate's own version, which is the version of the cutting engine --
/// the workspace carries one number and the CLI, the engine and the windows
/// all take it.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What libav says about itself.
///
/// The versions of the libraries actually loaded, not the ones this was
/// compiled against: the AppImage carries its own and a distribution build
/// takes the system's, and which of them answered is the first thing worth
/// knowing about a recording that decoded differently on one machine than on
/// another.
#[derive(Debug, Clone)]
pub struct Libav {
    /// `major.minor.micro` of libavformat, the demuxer and muxer.
    pub avformat: String,
    /// ...of libavcodec, the decoders and the one encoder.
    pub avcodec: String,
    /// ...of libavutil, which the other two are versioned alongside.
    pub avutil: String,
    /// What the build was licensed under -- "LGPL version 2.1 or later",
    /// or GPL for one built with the GPL-only parts turned on. It is not
    /// this program's licence and it need not agree with it.
    pub license: String,
}

/// Read the loaded libraries' version numbers.
pub fn libav() -> Libav {
    /// libav packs a version into one word, a byte per part.
    fn triple(v: u32) -> String {
        format!("{}.{}.{}", v >> 16, (v >> 8) & 0xff, v & 0xff)
    }
    Libav {
        avformat: triple(ff::format::version()),
        avcodec: triple(ff::codec::version()),
        avutil: triple(ff::util::version()),
        license: ff::util::license().to_string(),
    }
}

/// How often a pass says where it has got to.
///
/// A pass over a recording knows after every piece it reads how far along it
/// is. Saying so every time is a message a window has to carry, decode and
/// draw for a bar that has not moved: writing a 20 GB image a megabyte at a
/// time came to twenty thousand of them, all but a hundred of which said
/// what the one before had said. Saying so too rarely is the same fault the
/// other way -- the pass that reads a stream back for its entry points
/// counted packets rather than bytes, and a stream of whole pictures made
/// that five reports in six hundred megabytes, which is a bar that stands
/// still and then jumps.
///
/// So neither is left to what the pass happens to be reading: **a
/// five-hundredth of the whole**. The bar has a hundred steps, so it moves
/// smoothly, and the count is bounded whatever the pass is over.
pub struct Told {
    said: f64,
}

/// How much of a pass has to have gone by before it is worth saying so.
const TOLD_STEP: f64 = 0.002;

impl Default for Told {
    fn default() -> Self {
        Self::new()
    }
}

impl Told {
    /// Nothing said yet, so that the first thing offered is said.
    pub fn new() -> Self {
        Self { said: f64::NEG_INFINITY }
    }

    /// Offer `done`, a fraction of the whole, to whoever is waiting. It goes
    /// no further unless the pass has moved far enough since the last one.
    pub fn at(&mut self, on: Option<&(dyn Fn(f64) + Sync)>, done: f64) {
        let Some(f) = on else { return };
        if done - self.said < TOLD_STEP {
            return;
        }
        self.said = done;
        f(done.clamp(0.0, 1.0));
    }
}

/// A video decoder allowed to use every core.
///
/// libavcodec threads only when it is told a number, and its own default is
/// one -- which for a straight pass over 1440x1080 MPEG-2 is most of the wall
/// clock: the same half hour decodes in 23.6s on one core and 10.6s across
/// four. Which *kind* of threading is left to the codec, because they do not
/// all offer the same one (MPEG-2 has slice threading only, H.264 frame
/// threading as well) and `thread_type` already asks for whichever is there.
///
/// For passes over the whole file only. A decoder opened to fetch one
/// picture, or one that stops as soon as it has read far enough, wants its
/// answer back on the packet that carried it -- and frame threading holds
/// pictures back until the pipeline fills, so the last few would never come.
pub fn video_decoder(params: ff::codec::Parameters) -> Result<ff::decoder::Video> {
    video_decoder_with(params, 0)
}

/// A decoded picture's luma, read as eight bits whatever it was decoded in.
///
/// The passes that look at pictures -- the logo, the scene signature -- were
/// written against eight-bit luma and read a sample as a byte. A ten-bit
/// picture has two bytes a sample: read that way, a corner at the right of
/// the picture was a place near its middle, and every value was half of one
/// sample and half of the next. HEVC Main10 is what a 4K broadcast and every
/// HDR recording is.
pub(crate) struct Luma8<'a> {
    data: &'a [u8],
    stride: usize,
    /// Two bytes a sample: where the sample sits in them, its depth, and
    /// whether they are big-endian.
    wide: Option<(u32, u32, bool)>,
    /// Bytes from one sample to the next in a row, and to the first: one and
    /// nought for the planar formats, two and one for packed UYVY.
    step: usize,
    offset: usize,
    /// False for a format that does not lay its luma out in bytes -- a
    /// bitstream one counts its step in bits, and a row of it is an eighth
    /// of the width. Read as black rather than read wrongly or past the row.
    usable: bool,
    /// The last row's number, where the rows run up the memory instead of
    /// down it: an uncompressed `.avi` as Windows writes one, which libav
    /// hands over with a negative `linesize`.
    upward: Option<usize>,
}

impl<'a> Luma8<'a> {
    pub(crate) fn of(frame: &'a ff::frame::Video) -> Self {
        let desc = unsafe { ff::ffi::av_pix_fmt_desc_get(frame.format().into()) };
        let desc = (!desc.is_null()).then(|| unsafe { &*desc });
        let wide = desc.and_then(|d| {
            let depth = d.comp[0].depth as u32;
            let big = d.flags & ff::ffi::AV_PIX_FMT_FLAG_BE as u64 != 0;
            // `shift` is where the bits sit in their two bytes: nought for
            // the planar formats, six for P010's high-aligned samples.
            (depth > 8).then(|| (d.comp[0].shift as u32, depth, big))
        });
        let width = if wide.is_some() { 2 } else { 1 };
        let (step, offset, usable) = match desc {
            Some(d) => (
                d.comp[0].step.max(0) as usize,
                d.comp[0].offset.max(0) as usize,
                d.flags & ff::ffi::AV_PIX_FMT_FLAG_BITSTREAM as u64 == 0
                    && d.comp[0].step.max(0) as usize >= width
                    && (wide.is_some() || d.comp[0].shift == 0),
            ),
            None => (width, 0, true),
        };
        // Read as the count of bytes the binding takes it for, a negative
        // stride made every row but the first black, and a slice of the
        // plane longer than any can be.
        // SAFETY: a decoded picture's own fields, borrowed as it is.
        let (first, by) = unsafe { ((*frame.as_ptr()).data[0], (*frame.as_ptr()).linesize[0]) };
        if by < 0 && !first.is_null() && frame.height() > 0 {
            let (stride, last) = (by.unsigned_abs() as usize, frame.height() as usize - 1);
            // SAFETY: `first` is the top row and each row after it is `stride`
            // bytes in front of the one before, so the lowest address is the
            // last row's. The top row is taken only as far as it has samples.
            let data = unsafe {
                std::slice::from_raw_parts(
                    first.sub(stride * last),
                    stride * last + (frame.width() as usize * step).min(stride),
                )
            };
            return Luma8 { data, stride, wide, step, offset, usable, upward: Some(last) };
        }
        Luma8 {
            data: frame.data(0),
            stride: frame.stride(0),
            wide,
            step,
            offset,
            usable,
            upward: None,
        }
    }

    /// Whether a picture of `w` by `h` is all there to be read.
    pub(crate) fn holds(&self, w: usize, h: usize) -> bool {
        let row = if self.bytes() { w } else { 2 * w };
        let row = if self.upward.is_some() { w * self.step } else { row };
        w > 0 && h > 0 && self.data.len() >= (h - 1) * self.stride + row.min(self.stride)
    }

    /// Whether a row is a run of bytes, one a sample, and the rows follow one
    /// another, which is what lets a caller copy rows.
    pub(crate) fn bytes(&self) -> bool {
        self.upward.is_none() && self.usable && self.wide.is_none() && self.step == 1 && self.offset == 0
    }

    #[inline]
    pub(crate) fn at(&self, x: usize, y: usize) -> u8 {
        if !self.usable {
            return 0;
        }
        let y = match self.upward {
            None => y,
            Some(last) if y <= last => last - y,
            Some(_) => return 0,
        };
        let i = y * self.stride + self.offset + x * self.step;
        match self.wide {
            None => self.data.get(i).copied().unwrap_or(0),
            Some((shift, depth, big)) => {
                let (Some(&a), Some(&b)) = (self.data.get(i), self.data.get(i + 1)) else {
                    return 0;
                };
                let pair = [a, b];
                let v = if big { u16::from_be_bytes(pair) } else { u16::from_le_bytes(pair) } as u32;
                // Masked to the sample's own bits before it is narrowed: in a
                // packed format (XV30, V30X) the next component shares the
                // word, and its bits sat above the luma's and read as white.
                // Checked: a float format states a depth of 32, which is a
                // shift past the sixteen bits read here. Nothing sensible can
                // be read off one this way, and a shift that wide is a panic.
                let mask = 1u32.checked_shl(depth).map_or(u32::MAX, |m| m - 1);
                let sample = v.checked_shr(shift).unwrap_or(0) & mask;
                sample.checked_shr(depth - 8).unwrap_or(0).min(255) as u8
            }
        }
    }
}

/// As [`video_decoder`], but held to `threads` of them; zero still means
/// every core.
///
/// For a pass that is not the one being waited on. The clip list reads its
/// recordings while another one is open in the cut editor, and a pass that
/// takes every core is precisely what leaves nothing for the picture the
/// pointer is asking for -- the film strip stops following it, which is a
/// worse trade than the pass finishing a few seconds later.
pub fn video_decoder_with(
    params: ff::codec::Parameters,
    threads: usize,
) -> Result<ff::decoder::Video> {
    let mut ctx = video_context(params)?;
    // ffmpeg-next's `set_threading` writes the kind as well as the count, and
    // naming one kind is exactly how a codec that only has the other ends up
    // single threaded anyway. The count is the one field that needs saying:
    // zero means "as many as this machine has".
    unsafe {
        (*ctx.as_mut_ptr()).thread_count = threads as i32;
    }
    Ok(ctx.decoder().video()?)
}

/// A video decoder's context for `params`, told what libavcodec cannot
/// work out for itself before it opens: the IDCT of an MPEG-quantised Xvid
/// recording (see [`cut::xvid_mpeg_quant`]). Every video decoder here is
/// opened through it, so the cut, its seams, the check and the previews all
/// see the same pictures.
// `FF_THREAD_SLICE` is whatever bindgen made of a `#define`, which is not the
// same type on every platform this is built for.
#[allow(clippy::unnecessary_cast)]
pub(crate) fn video_context(
    params: ff::codec::Parameters,
) -> Result<ff::codec::context::Context> {
    let xvid = cut::xvid_mpeg_quant(&params);
    let fields_and_b = cut::mpeg4_interlaced_with_b(&params);
    let theora = matches!(params.id(), ff::codec::Id::THEORA | ff::codec::Id::VP3 | ff::codec::Id::VP4);
    let mut ctx = ff::codec::context::Context::from_parameters(params)?;
    // **The crop the stream states, to the pixel.** Without this flag
    // libavcodec rounds a crop on the LEFT down to what keeps the planes
    // aligned -- an H.264 SPS or an HEVC conformance window cropping 8 pixels
    // off the left came out 8 pixels wider than the stream says, so every
    // re-encoded seam picture was shifted 8 pixels against the copies and,
    // since the size re-open, a different size too. A crop of the top,
    // right and bottom only -- every 1080-line H.264 -- is applied exactly
    // as without it.
    unsafe {
        (*ctx.as_mut_ptr()).flags |= ff::ffi::AV_CODEC_FLAG_UNALIGNED as i32;
    }
    if xvid {
        unsafe {
            (*ctx.as_mut_ptr()).idct_algo = ff::ffi::FF_IDCT_XVID;
        }
    }
    // **Interlaced MPEG-4 Part 2 with B-VOPs, on one thread.** libavcodec's
    // frame-threaded decoder gets the field-direct B-VOPs of such a stream
    // wrong: on libavcodec's own `-flags +ildct+ilme -bf 2` encode, 174 of
    // 300 pictures came out other than one thread decodes them, 36.5 dB from
    // the encoder's input against one thread's 42.2. Every reader here saw
    // its own wrong pictures, and `--verify` called copies that one thread
    // decodes bit for bit like the recording "re-encoded". A recording of
    // any other shape keeps every core.
    // **Theora (and VP3) on one thread too.** libavcodec 7.1's frame
    // threads hand a frame's dequantisation over by comparing each of its
    // quantisers with the previous frame's SECOND (vp3.c
    // vp3_update_thread_context, `s1->qps[1]`; put right after 7.1), so where
    // the quantisers change from frame to frame -- libtheora's rate control,
    // the seams written here -- a thread decoded with the matrices of
    // another frame: a Theora reel conformed into an H.264 join came out with
    // 13 pictures under 30 dB, as many as the machine had cores decided.
    // Theora has no slice threads, so this is one thread; it is cheap. VP4
    // is decoded by the same code (vp3.c) and handed over the same way.
    if fields_and_b || theora {
        unsafe {
            (*ctx.as_mut_ptr()).thread_type = ff::ffi::FF_THREAD_SLICE as i32;
        }
    }
    Ok(ctx)
}

/// What a pass that decodes only entry pictures has to hand its decoder.
///
/// Three passes here read a recording for its entry points alone -- the
/// thumbnail track, the one-read scan, the film strip's own decode -- and all
/// three skip the packets between them unparsed, which is most of the file
/// and nearly all of the saving. The rule they skipped by was the key flag:
/// an entry picture is a key packet and a key packet is an entry picture.
///
/// **A field-coded entry picture is two packets and only the first is
/// marked.** A recorder's own BD-RE codes 1440x1080 as PAFF, and libavcodec's
/// H.264 parser hands each field of a pair over separately (its MPEG-2 parser
/// joins them, which is why this only shows up on the discs). Fed the first
/// half on its own, a decoder holds it back waiting for the other and hands
/// nothing over -- not late, never: 0 pictures out of 3802 entry points on the
/// disc measured here. Every picture in the application was then missing at
/// once -- no film strip, no row picture, no scene marks -- which is what the
/// symptom looked like from outside.
///
/// So the half is sent, nothing is read back, and the packet that follows it
/// -- always its other half -- goes in behind it. Then the picture is whole
/// and the decoder can be drained.
pub struct EntryPictures<'a> {
    video: &'a VideoInfo,
    /// A half has gone in and the next packet completes it.
    partner: bool,
    /// The sequence the entry pictures are read by, as the stream last
    /// restated it: a cut of a PAFF recording opens on the encoder's MBAFF
    /// pictures with a sequence of their own. See `copy_segment` in
    /// [`cut`].
    shape: Option<bitstream::FieldShape>,
    /// The entry points the index listed and the start they are rebased on,
    /// where an entry picture libavformat does not flag may be among them:
    /// see [`Self::of`]. `None` takes the key flag alone, as always.
    listed: Option<(&'a [AccessPoint], f64)>,
}

/// What [`EntryPictures::step`] says to do with a packet.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    /// No part of an entry picture. Skip it unparsed.
    Skip,
    /// Send it and read nothing back yet: this is one field of a pair.
    Half,
    /// Send it. The entry picture is complete and the decoder can be drained.
    Whole,
}

impl<'a> EntryPictures<'a> {
    pub fn new(video: &'a VideoInfo) -> Self {
        Self {
            video,
            partner: false,
            shape: video.field_shape,
            listed: None,
        }
    }

    /// As [`Self::new`], for the entry points `src`'s index listed.
    ///
    /// **An entry point libavformat does not flag is an entry picture too.**
    /// An AVCHD disc whose map enters on I pictures that are neither IDR nor
    /// recovery points -- cut since 0.8.52 (`copy_segment` in [`cut`]) -- has
    /// no packet libavformat calls key, and a pass that took the key flag for
    /// the entry pictures found none: no thumbnails, an empty film strip.
    /// Such a picture is taken where the index lists an entry point on it and
    /// nowhere else, so an I picture between two entry points (an encoder's
    /// scene change) is skipped as it always was; the decoder that gets it
    /// has to be told to show it ([`entrypool`], and `walk` in [`preview`]).
    pub fn of(src: &'a Source) -> Self {
        let mut entries = Self::new(&src.video);
        if src.video.codec == "h264" {
            entries.listed = Some((&src.points, src.start_time));
        }
        entries
    }

    /// Whether `packet`, not flagged key, is an entry picture [`Self::of`]
    /// takes: on a listed entry point, and an unmarked intra H.264 picture.
    fn unflagged_entry(&self, packet: &ff::Packet) -> bool {
        let Some((points, start)) = self.listed else { return false };
        let Some(pts) = packet.pts() else { return false };
        let t = pts as f64 * self.video.time_base - start;
        let half = self.video.frame_duration() / 2.0;
        let i = points.partition_point(|p| p.time < t - half);
        points.get(i).is_some_and(|p| (p.time - t).abs() < half)
            && bitstream::h264_unmarked_intra(packet.data().unwrap_or(&[]), self.video.framing)
    }

    /// What to do with the next packet of the video stream.
    pub fn step(&mut self, packet: &ff::Packet) -> Step {
        // The other half of a pair, whether or not it is marked: a recording
        // that marks both fields of its entry pictures is still describing
        // one picture, and the field after a field is that picture's second
        // half either way.
        if std::mem::take(&mut self.partner) {
            return Step::Whole;
        }
        if !packet.is_key() && !self.unflagged_entry(packet) {
            return Step::Skip;
        }
        let data = packet.data().unwrap_or(&[]);
        if self.video.field_shape.is_some() {
            if let Some(restated) =
                bitstream::restated_field_shape(&self.video.codec, data, self.video.framing)
            {
                self.shape = restated;
            }
        }
        self.partner = bitstream::is_field_picture(
            data,
            &self.video.codec,
            self.video.framing,
            self.shape.as_ref(),
        );
        if self.partner {
            Step::Half
        } else {
            Step::Whole
        }
    }

    /// Forget a half the caller could not send, so that the packet behind it
    /// is not taken for a partner of nothing.
    pub fn broke(&mut self) {
        self.partner = false;
    }
}

/// Index the video stream's random access points by walking packets.
///
/// Packets arrive in decode order and need no decoding, which matters twice
/// over: a decode-based scan silently loses entry points on open-GOP streams
/// (the decoder cannot output an I picture whose references are missing), and
/// decoding a long file just to find its keyframes is slow.
///
/// Decode order is also what exposes leading pictures: a picture that follows
/// an I picture in decode order but presents *before* it references the
/// previous GOP, so a copy starting at that I picture cannot include it.
///
/// Each packet's reference flag is read in the same pass, which is what makes
/// `droppable` exact here. The Python prototype could only sample one access
/// point and assume the encoder never changed strategy, because answering the
/// question at all cost it a separate ffmpeg invocation.
pub fn scan(path: &str) -> Result<Source> {
    scan_with(path, &index::PacketScan)
}

/// Container formats whose demuxer reads forward from wherever the file is
/// positioned, and so can be placed by byte offset. See
/// [`Source::byte_seekable`].
const BYTE_SEEKABLE: [&str; 5] = ["mpegts", "mpeg", "h264", "hevc", "mpegvideo"];

/// libavformat's names for a bare video elementary stream: pictures and
/// nothing to time them by. See [`outline_of`].
const RAW_VIDEO: [&str; 8] =
    ["mpegvideo", "h264", "hevc", "m4v", "cavsvideo", "vc1", "h261", "h263"];

/// **The AVIs whose pictures' times cannot be worked out**, said as such.
///
/// An AVI keeps one time per chunk, in stored order. MPEG-1, MPEG-2 and
/// MPEG-4 Part 2 with B pictures are opened asking libavformat to work the
/// presentation times out of that order (see `avi_untimed` in
/// [`crate::input`]). Two shapes it cannot be asked for were refused with
/// "no random access points found" and nothing more; they are refused here,
/// before anything is read, with what they are and the way out:
///
/// - H.264, with B pictures or without: libavformat gives it no
///   presentation time in an AVI, and asked to work them out it puts a
///   B-less encode a frame behind its sound and a reordered one out of
///   order (the order is in the slices, which it does not read).
/// - MPEG-4 Part 2 with "packed" B pictures (DivX's and Xvid's default in an
///   AVI: the B picture rides in the chunk of the picture before it, and an
///   empty placeholder takes its slot), which its user data names with a
///   `p` after the build (`DivX503b1393p`). Only where it has B pictures at
///   all: an encode without, which opened before, opens as it did.
fn avi_refusal(ictx: &ff::format::context::Input) -> Option<String> {
    use ff::codec::Id;
    if !input::is_avi(ictx) {
        return None;
    }
    let s = crate::input::main_pictures(ictx)?;
    let params = s.parameters();
    let extradata = unsafe {
        let p = params.as_ptr();
        if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize).to_vec()
        }
    };
    match params.id() {
        Id::H264 => Some(
            "H.264 in an AVI comes with no presentation times (an AVI keeps none, and \
             libavformat does not work them out for H.264), so no picture can be found to \
             start a cut from. Remux it to .mkv with a tool that works the times out of the \
             stream, such as mkvmerge: mkvmerge -o out.mkv in.avi"
                .to_string(),
        ),
        Id::MPEG4 if unsafe { (*params.as_ptr()).video_delay } > 0 && packed_b(&extradata) => Some(
            "this AVI stores its MPEG-4 B pictures packed into the chunk of the picture before \
             them (\"packed bitstream\", as DivX and Xvid write it), so the times they are \
             shown at cannot be told from the file. Unpack them first, which changes no \
             picture: ffmpeg -i in.avi -c copy -bsf:v mpeg4_unpack_bframes out.avi"
                .to_string(),
        ),
        _ => None,
    }
}

/// Whether MPEG-4 Part 2 headers carry DivX's user data saying the B
/// pictures are packed: `DivX<version>b<build>p` or `DivX<version>Build<build>p`,
/// read as libavcodec reads it.
fn packed_b(headers: &[u8]) -> bool {
    let mut at = 0;
    while let Some(i) = headers[at..].windows(4).position(|w| w == b"DivX") {
        let rest = &headers[at + i + 4..];
        let digits = |s: &[u8]| s.iter().take_while(|b| b.is_ascii_digit()).count();
        let v = digits(rest);
        if v > 0 {
            let after = &rest[v..];
            let skip = if after.starts_with(b"Build") {
                5
            } else if after.starts_with(b"b") {
                1
            } else {
                0
            };
            if skip > 0 {
                let build = digits(&after[skip..]);
                if build > 0 && after.get(skip + build) == Some(&b'p') {
                    return true;
                }
            }
        }
        at += i + 4;
    }
    false
}

/// One sound track per PID, and what that leaves out.
///
/// A PID is how a transport stream names a track, and a cut puts each stream
/// back on the PID it arrived on. Two streams cannot share one: ask the
/// muxer for that and it says so and stops -- `Duplicate stream id 4352`.
///
/// They do share one on a Blu-ray. Its lossless sound is a TrueHD track with
/// an AC-3 core folded into the same PES for a player that cannot decode the
/// rest, and libavformat hands the two halves over as separate streams
/// carrying the same PID.
///
/// The first is the stream the programme map named; anything after it on the
/// same PID is a piece the demuxer split out of it. So the first is kept --
/// which for a Blu-ray is the TrueHD, and a TrueHD elementary stream on its
/// own is a track a player decodes -- and the rest are named as left behind,
/// because what goes is real: the fallback that was folded inside it.
fn one_track_per_pid(
    audios: Vec<AudioInfo>,
    on_a_ts: bool,
) -> (Vec<AudioInfo>, Vec<DroppedStream>) {
    // Only a transport stream names its streams by PID. Every other container
    // numbers them however it likes, and more than one of them numbers them
    // all the same -- which would fold a whole recording's sound into its
    // first track.
    if !on_a_ts {
        return (audios, Vec::new());
    }
    let mut kept: Vec<AudioInfo> = Vec::with_capacity(audios.len());
    let mut folded = Vec::new();
    for a in audios {
        if kept.iter().any(|k| k.pid == a.pid) {
            folded.push(DroppedStream {
                pid: a.pid,
                stream_index: a.stream_index,
                what: "substream",
            });
        } else {
            kept.push(a);
        }
    }
    (kept, folded)
}

/// Probe the source and build its access-point index with the given strategy.
pub fn scan_with(path: &str, source: &dyn index::IndexSource) -> Result<Source> {
    scan_reporting(path, source, None)
}

/// As [`scan_with`], saying how far through the read is as it goes.
///
/// Worth having only for [`index::PacketScan`], and worth having *there*
/// because the walk is the whole of the wait before anything else can begin:
/// around a second a gigabyte from a local disc and as long again over a
/// share. Whoever asked for the scan is otherwise looking at a bar that does
/// not move until the pass after this one starts reporting.
pub fn scan_reporting(
    path: &str,
    source: &dyn index::IndexSource,
    on: Option<index::OnProgress>,
) -> Result<Source> {
    scan_stoppable(path, source, on, None)
}

/// As [`scan_reporting`], giving up where `stop` says to.
pub fn scan_stoppable(
    path: &str,
    source: &dyn index::IndexSource,
    on: Option<index::OnProgress>,
    stop: Option<&(dyn Fn() -> bool + Sync)>,
) -> Result<Source> {
    match scan_once(path, source, on, stop) {
        // Read again on one clock, now that the walk has shown the recording
        // to be several joined end to end ([`restamp::confirm`]). By a walk
        // whatever answered first: an index held from an earlier open was
        // made on the clock the file states.
        Err(e) if e.downcast_ref::<Rejoined>().is_some() => {
            let walk = index::PacketScan;
            let anew = e.downcast_ref::<Rejoined>().is_some_and(|r| r.walk);
            let again: &dyn index::IndexSource = if anew { &walk } else { source };
            scan_once(path, again, on, stop)
        }
        done => done,
    }
}

fn scan_once(
    path: &str,
    source: &dyn index::IndexSource,
    on: Option<index::OnProgress>,
    stop: Option<&(dyn Fn() -> bool + Sync)>,
) -> Result<Source> {
    let (outline, ictx) = outline_of(path)?;
    let idx = source.build(index::IndexInput {
        path,
        video: &outline.video,
        start_time: outline.start_time,
        ictx,
        on,
        stop,
    })?;
    assemble(path, outline, idx, source.name())
}

/// How many times the usual stretch of bytes between two entry points one
/// has to be, and the least it has to be, for [`assemble`] to look in its
/// middle for a recording on other streams.
const BETWEEN_WIDE: i64 = 8;
const BETWEEN_FLOOR: i64 = 4 << 20;
/// The same for the time between them, and the least, in seconds.
const BETWEEN_LEAP: f64 = 3.0;

/// A walk found a transport stream to be recordings joined end to end that
/// the look [`input::Input::parse`] takes had missed, and the recording is
/// to be read again: every open after this one reads it on one clock. Only
/// ever seen inside [`scan_stoppable`] and [`scan_with_pictures`], which do
/// that.
#[derive(Debug)]
pub(crate) struct Rejoined {
    /// Whether the recording is to be walked again: an index held from an
    /// earlier open was made on the clock the file states. Not where the
    /// index itself said it was made on the joined one
    /// ([`seek_index::SeekIndex`]), which then fits.
    pub(crate) walk: bool,
}

impl std::fmt::Display for Rejoined {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the recording is to be read again, as recordings joined end to end")
    }
}

impl std::error::Error for Rejoined {}

/// Read a recording once and come back with both its index and its pictures.
///
/// Otherwise these are two passes over the same file: [`scan`] walks every
/// packet and decodes none of them, and [`thumbs::build`] walks every packet
/// again to decode the key ones. The second read is nearly free where the
/// machine still holds the file in its page cache -- measured at a tenth of
/// the pair on a local disc -- and is a second transfer where it does not,
/// which a recording on a share always is. There the pair costs twice what
/// this does.
///
/// What is given up is when the index arrives. Two passes can hand it over
/// after the first of them, at disc speed; this has it only when the read is
/// over, which is decoder speed -- around four seconds a gigabyte against
/// one. So it is worth choosing between the two rather than doing one of them
/// always, and the thing to choose on is where the recording is.
///
/// `on` is told how far through the read it is; `stop` is asked the same
/// question the passes are asked, and gives up where it stands.
pub fn scan_with_pictures(
    path: &str,
    opts: &thumbs::ThumbOptions,
    on: Option<index::OnProgress>,
    stop: Option<&(dyn Fn() -> bool + Sync)>,
) -> Result<(Source, thumbs::Track)> {
    match with_pictures_once(path, opts, on, stop) {
        // See [`scan_stoppable`].
        Err(e) if e.downcast_ref::<Rejoined>().is_some() => with_pictures_once(path, opts, on, stop),
        done => done,
    }
}

fn with_pictures_once(
    path: &str,
    opts: &thumbs::ThumbOptions,
    on: Option<index::OnProgress>,
    stop: Option<&(dyn Fn() -> bool + Sync)>,
) -> Result<(Source, thumbs::Track)> {
    let (outline, ictx) = outline_of(path)?;
    let params = ictx
        .stream(outline.video.stream_index)
        .ok_or_else(|| anyhow!("video stream vanished"))?
        .parameters();
    let mut decoder = video_decoder_with(params, opts.threads)?;
    // The container's length is all there is to go on here, and on a program
    // stream it can be wildly wrong. The collector corrects itself as the
    // read goes on, and the real length goes in at the end; see
    // [`thumbs::Collector::about`].
    let mut collector =
        thumbs::Collector::about(outline.duration, outline.video.sample_aspect_ratio, opts);
    let mut frame = ff::frame::Video::empty();
    let time_base = outline.video.time_base;
    let start_time = outline.start_time;

    let idx = {
        // Non-key packets never reach the decoder: it would still have to
        // parse them to throw them away. Skipping is done here rather than
        // with `skip_frame`, which would be wrong -- see the note in
        // [`thumbs::build_with`], which learned it the hard way on a field
        // coded entry point.
        let mut take = |packet: &ff::Packet| -> Result<()> {
            if decoder.send_packet(packet).is_err() {
                return Ok(());
            }
            while decoder.receive_frame(&mut frame).is_ok() {
                if let Some(pts) = frame.pts() {
                    collector.feed(pts as f64 * time_base - start_time, &frame)?;
                }
            }
            Ok(())
        };
        index::walk(&outline.video, start_time, ictx, on, &mut take, stop)?
    };
    // The decoder holds a picture back for reordering, so the last entry
    // point only comes out on a flush. Without it the strip's final cell has
    // a hole in it.
    let _ = decoder.send_eof();
    while decoder.receive_frame(&mut frame).is_ok() {
        if let Some(pts) = frame.pts() {
            collector.feed(pts as f64 * time_base - start_time, &frame)?;
        }
    }

    // The real length, which only the read knows, before the scenes are
    // spaced against it.
    let duration = match idx.end {
        Some(end) if end > outline.duration => end,
        _ => outline.guessed.unwrap_or(outline.duration),
    };
    let track = collector.finish(duration);
    let src = assemble(path, outline, idx, "packet scan")?;
    Ok((src, track))
}

/// The entry point of the recording after an overlapped join to begin it
/// at: `first`, its first, unless its sound begins after that picture.
///
/// **The two recordings do not stop and start their sound where they stop
/// and start their pictures.** A broadcast sends a picture up to a second
/// ahead of when it is shown and the sound with it about half a second
/// ahead, so the recording after a join can begin just in front of an I
/// picture whose sound had already gone by: from that picture to its first
/// sound frame it has none, and the cut, keeping the recording before only
/// up to that picture, was silent there (0.15 s on a CS channel) although
/// the recording before holds that sound. So where it does, the join moves
/// on to the first entry point the recording after has sound for, as long
/// as the recording before still holds everything up to it: a whole entry
/// point beyond it, and its sound. Otherwise it stays where it was.
///
/// `Some` with the time of that later entry point, `None` to keep `first`.
fn sound_ready(
    input: &input::Input,
    seam: &restamp::Seam,
    tracks: &[usize],
    start_time: f64,
    points: &[AccessPoint],
    fd: f64,
    first: f64,
) -> Option<f64> {
    /// How far in front of the join the recording before's last sound is
    /// looked for, and how far after it the one after's first.
    const BEFORE: u64 = 1 << 20;
    const AFTER: u64 = 8 << 20;
    if tracks.is_empty() {
        return None;
    }
    let mut ictx = input::demux(&input.url).ok()?;
    let from = seam.at.saturating_sub(BEFORE);
    if !index::seek_byte(&mut ictx, from as i64) {
        return None;
    }
    // Per track: where the sound of the recording before ends, and where
    // that of the one after begins, in seconds on the points' clock.
    let mut before = vec![f64::NEG_INFINITY; tracks.len()];
    let mut after: Vec<Option<f64>> = vec![None; tracks.len()];
    for (s, p) in ictx.read_packets() {
        let pos = p.position();
        if pos >= 0 && pos as u64 > seam.at + AFTER {
            break;
        }
        let Some(k) = tracks.iter().position(|&t| t == s.index()) else { continue };
        let (Some(pts), true) = (p.pts(), pos >= 0) else { continue };
        let tb = f64::from(s.time_base());
        let at = pts as f64 * tb - start_time;
        if (pos as u64) < seam.at {
            before[k] = before[k].max(at + p.duration() as f64 * tb);
        } else if after[k].is_none() {
            after[k] = Some(at);
            if after.iter().all(Option::is_some) {
                break;
            }
        }
    }
    let heard = after.iter().flatten().fold(f64::NEG_INFINITY, |a, &b| a.max(b));
    let held = before.iter().fold(f64::INFINITY, |a, &b| a.min(b));
    // A stamp a whole turn of the clock away, or none: nothing to go on.
    if !heard.is_finite() || !held.is_finite() || (heard - first).abs() > 60.0 || heard <= first + 1e-3 {
        return None;
    }
    let ready = points.iter().find(|p| p.time >= heard - 1e-3)?.time;
    let ends = seam.ends + (ready - seam.time);
    let pictures = points
        .iter()
        .any(|p| p.pos >= 0 && (p.pos as u64) < seam.at && p.time > ends + fd / 2.0);
    (pictures && held >= ends - 1e-3).then_some(ready)
}

/// Put a [`Source`] together out of the container's answer and an index.
fn assemble(
    path: &str,
    outline: Outline,
    idx: index::Index,
    index_name: &'static str,
) -> Result<Source> {
    let Outline {
        path: _,
        input,
        mut video,
        audio,
        audios,
        captions,
        graphics,
        subpictures,
        dropped,
        duration,
        guessed,
        holds,
        edit_keys,
        opens,
        stated_end,
        start_time,
        chapters,
        byte_seekable,
        on_a_ts,
        mut joins,
        // The walk is about to say where every picture a cut can start from
        // is, which is this one and all the rest.
        head: _,
    } = outline;
    let mut points = idx.points;
    if points.is_empty() {
        // VC-1 in Matroska: libavformat gives its packets decoding times
        // only, so no entry picture has a time. Said with the way out (the
        // GUI's i18n.js `engine.vc1Matroska` matches these words whole).
        let matroska = || {
            input::demux(&input.url)
                .is_ok_and(|c| c.format().name().split(',').any(|n| n.trim() == "matroska"))
        };
        if video.codec == "vc1" && matroska() {
            return Err(anyhow!(
                "{path}: VC-1 in a Matroska file carries no presentation times (libavformat reads only \
                 decoding times for it), so no picture can be found to start a cut from. Remux it to \
                 .m2ts first, letting ffmpeg make the times up: ffmpeg -fflags +genpts -i in.mkv -c \
                 copy out.m2ts"
            ));
        }
        return Err(anyhow!("no random access points found in {path}"));
    }
    // **Two recordings in one program stream** cannot be read as one; see
    // [`index::clock_restart`]. Here, where a held index (.scix) arrives as
    // well as a walk, so that one written before this was asked is refused
    // the same. A program stream is the byte-seekable kind that is not a
    // transport stream (the bare elementary streams are refused already).
    if byte_seekable && !on_a_ts {
        if let Some((pos, at, latest)) = index::clock_restart(&points) {
            return Err(anyhow!(
                "{path}: the pictures' clock starts again part-way through the file (at byte \
                 {pos}, {at:.3}s comes after {latest:.3}s), so it holds more than one recording \
                 one after another -- files joined end to end (cat, copy /b), the .VOB files of \
                 a DVD set holding more than one title, or a DVD recorder's .VRO -- and it \
                 cannot be cut as one. Open each recording on its own: the files as they were \
                 before they were joined, or a DVD's folder (VIDEO_TS) rather than its .VOB \
                 files."
            ));
        }
    }
    // **Recordings joined end to end in a transport stream** that the look
    // the name was given missed ([`restamp::cat_of`]): the walk shows their
    // pictures' clock going back. Where the clock references go back there
    // too, the file is read for its joins and opened again on one clock (see
    // [`scan_stoppable`]); where the two sides cannot be told apart it is
    // refused, as at the outline. A picture's time put back by reception
    // damage leaves the references alone and the recording reads as before.
    if byte_seekable && on_a_ts && joins.is_empty() {
        // **Or where an entry point comes again at the very time of one
        // before it.** Two recordings of one channel overlapping by a second
        // or two, with a GOP of about as much, can give the later one a first
        // entry point that is the same picture as the earlier one's last: no
        // entry goes back, and the join was never looked for. Within one
        // recording no two entry points share a time.
        let again = || {
            let mut by_byte: Vec<&AccessPoint> = points.iter().filter(|p| p.pos >= 0).collect();
            by_byte.sort_by_key(|p| p.pos);
            let mut latest = f64::NEG_INFINITY;
            for p in by_byte {
                if (p.time - latest).abs() < 1e-3 {
                    return Some((p.pos, p.time, latest));
                }
                latest = latest.max(p.time);
            }
            None
        };
        if let Some((pos, _, _)) = index::clock_restart(&points).or_else(again) {
            match input.rejoin(pos as u64) {
                Some(restamp::Cat::Joined(_)) => return Err(anyhow::Error::new(Rejoined { walk: true })),
                Some(restamp::Cat::Tangled(why)) => {
                    return Err(anyhow!(
                        "{path}: {why}. It holds more than one recording one after another -- files \
                         joined end to end (cat, copy /b) -- and cannot be cut as one. Open each \
                         recording on its own: the files as they were before they were joined."
                    ))
                }
                _ => {}
            }
        }
        // **Or where the bytes between two entry points are many times what
        // they usually are**: a recording on other streams can lie there,
        // too short for the open's places, while the pictures the walk follows
        // only pause across it ([`restamp::confirm_between`]). **Or where
        // the pictures' time leaps on there** by many times the usual step:
        // a recording too short to hold more bytes than a few GOPs shows the
        // walk nothing else. Looked at a quarter, half and three quarters in.
        let mut at: Vec<(i64, f64)> = points.iter().filter(|p| p.pos >= 0).map(|p| (p.pos, p.time)).collect();
        at.sort_by_key(|p| p.0);
        at.dedup_by_key(|p| p.0);
        let usual = |mut all: Vec<f64>| {
            all.sort_by(f64::total_cmp);
            all.get(all.len() / 2).copied()
        };
        let bytes = usual(at.windows(2).map(|w| (w[1].0 - w[0].0) as f64).collect());
        let step = usual(at.windows(2).map(|w| w[1].1 - w[0].1).collect());
        if let (Some(bytes), Some(step)) = (bytes, step) {
            let wide = (bytes * BETWEEN_WIDE as f64).max(BETWEEN_FLOOR as f64);
            let leap = (step * BETWEEN_WIDE as f64).max(BETWEEN_LEAP);
            // The stretches holding the most bytes first: only so many places
            // are looked at, and a recording that lost its signal many times
            // over shows a stretch at every loss -- with fewer bytes than the
            // usual one, where a recording on other streams brings its own.
            let mut wide_ones: Vec<(i64, i64)> = at
                .windows(2)
                .filter(|w| (w[1].0 - w[0].0) as f64 > wide || w[1].1 - w[0].1 > leap)
                .map(|w| (w[0].0, w[1].0))
                .collect();
            wide_ones.sort_by_key(|&(a, b)| std::cmp::Reverse(b - a));
            let places: Vec<u64> = wide_ones
                .into_iter()
                .flat_map(|(a, b)| (1..4).map(move |k| (a + (b - a) * k / 4) as u64))
                .collect();
            match input.rejoin_between(&places) {
                Some(restamp::Cat::Joined(_)) => return Err(anyhow::Error::new(Rejoined { walk: true })),
                Some(restamp::Cat::Tangled(why)) => {
                    return Err(anyhow!(
                        "{path}: {why}. It holds more than one recording one after another -- files \
                         joined end to end (cat, copy /b) -- and cannot be cut as one. Open each \
                         recording on its own: the files as they were before they were joined."
                    ))
                }
                _ => {}
            }
        }
    }
    // How many of the points stand from each edit of an edit list on, counted
    // from the end: what is taken away below is taken from the front.
    let edited = edit_keys.map(|keys| (keys.longest, keys.take_hidden(&mut points, video.frame_duration())));
    // Times are rebased by the container's start time, and the first picture
    // can land a fraction of a microsecond below zero when the two disagree
    // in the last bit. Nothing can be seeked to before the file begins, and
    // a range clamped to a negative entry point simply fails, so the floor
    // goes in here rather than at every call site.
    //
    // **An entry point well before zero is not that rounding: it is pre-roll.**
    // An MP4 cut with `ffmpeg -ss X -c copy` begins on the key picture before
    // X and hides the pictures up to X behind an edit list: they are decoded
    // and never shown, and the first picture shown, at 0, is not a key
    // picture. Floored to 0 like the rest, the hidden key picture became an
    // entry point at 0, a copy was planned from it, and the copy -- looking
    // for a key picture at 0 -- met none and stopped every range that began
    // at the start ("passed without being met"). Copied from it, it would
    // have shown the hidden pictures. So only the last of them is kept, as
    // the place decoding starts from, standing at 0 and marked as a point no
    // copy can start at -- which is what it is: the head is re-encoded from
    // the first picture shown, the way a range opening mid-GOP is. Where a
    // key picture is shown at 0 after all, the hidden ones are not needed.
    //
    // **Nor is the first picture shown always at 0**: a track that opens
    // after the sound (an empty edit) and then on a hidden key picture shows
    // its first at `opens`, and the hidden one can stand after 0 itself. Left
    // where it was, or put at 0, a cut from the start began on the pictures
    // hidden (28 of them, once) or had its sound half a second out.
    let fd = video.frame_duration();
    // And hidden is a picture ahead by half the shortest one there is, not by
    // half the average: of a recording of stills, 9.8 a second and 30 where
    // it moves, `-ss` a picture past the key left that one 33 ms ahead, and it
    // was taken for the first shown. The copy from it began on it, and every
    // picture came that much late against the sound.
    let (opens, hidden_head) = opens.unzip();
    let hidden_head: Vec<i64> = hidden_head.unwrap_or_default();
    let half = match opens {
        Some(_) => hidden_ahead(fd, video.base_rate, idx.closest.unwrap_or(video.closest)),
        None => fd / 2.0,
    };
    let opens = opens.filter(|&o| o > half).unwrap_or(0.0);
    // Or by its byte: an index of 0.9.23 or before has such a one at 0.
    let hidden = points
        .iter()
        .take_while(|p| p.time < opens - half || (p.time < opens + half && hidden_head.contains(&p.pos)))
        .count();
    if hidden > 0 {
        if points.get(hidden).is_some_and(|p| p.time <= opens + half) {
            points.drain(..hidden);
        } else {
            points.drain(..hidden - 1);
            let p = &mut points[0];
            p.time = opens;
            p.lead_start = opens;
            if p.lead_indices.is_empty() {
                p.lead_indices.push(1);
            }
            p.droppable = false;
            // Nothing for [`index::refine_leading`] to read: what it would
            // look for is a key picture at 0, and there is none.
            p.measured = true;
        }
    }
    for p in points.iter_mut() {
        p.time = p.time.max(0.0);
        p.lead_start = p.lead_start.max(0.0);
        // **A point with leading pictures has been read already**, and a
        // second read is not to undo it. Nothing but a read -- the walk, or
        // [`index::refine_leading`] -- puts them there, whatever an index
        // held in the cache says about `measured` (before VERSION 12 it kept
        // one flag for the whole index, not one a point). The
        // pre-roll point above is the one where this matters: reloaded and
        // read again, the key picture refine_leading looks for at 0 was
        // found by its decode time in the next GOP's -- two frames on, on an
        // MP4 cut two frames before a key picture -- and the point moved
        // there. The second open of such a file cut from the start lost its
        // first two pictures, and verify, holding the output to the same
        // points, passed it.
        if !p.lead_indices.is_empty() {
            p.measured = true;
        }
    }

    // **Two recordings of one channel whose reservations overlapped**, joined
    // end to end: the one before the join stops where the one after it
    // begins by the broadcast's clock ([`restamp::Restamp::seams`]), and the
    // one after begins where it can be cut from, its first entry point. So
    // the one before stops where that picture was broadcast, and the cut
    // passes from one to the other without a picture twice or one missing.
    if input.found_joined().is_some() {
        let mut tracks: Vec<usize> = audios
            .iter()
            .chain(audio.iter())
            .map(|a| a.stream_index)
            .collect();
        tracks.sort_unstable();
        tracks.dedup();
        for seam in joins.iter_mut().filter(|s| s.ends < s.time) {
            if let Some(first) = points.iter().find(|p| p.time >= seam.time - fd / 2.0) {
                let twice = seam.time - seam.ends;
                let mut first = first.time;
                // Begun later, where its sound has begun: the entry points
                // in front of that are taken out, so that everything that
                // says where the recording after begins -- the planner, the
                // stretch the cut leaves unwritten, the captions' look back,
                // the editor -- says it from the same one. What they named
                // is the recording before's, kept from it.
                if let Some(ready) = sound_ready(&input, seam, &tracks, start_time, &points, fd, first) {
                    let at = seam.time;
                    points.retain(|p| !(p.time >= at - fd / 2.0 && p.time < ready - fd / 2.0));
                    first = ready;
                }
                seam.ends = (seam.ends + (first - seam.time)).min(seam.time);
                // **Not where the recording after can first be cut from
                // where the one before has already ended** (an overlap
                // shorter than a GOP): the one before is kept to its end and
                // the one after from that picture, so what was broadcast
                // between the two is in neither cut -- a part of a GOP. No
                // broadcast measured here has a GOP longer than the shortest
                // overlap taken out ([`restamp::CAT_APART_REPEAT`]), and the
                // note, which says nothing is lost, is not said.
                if seam.ends >= seam.time {
                    continue;
                }
                note_once(format!(
                    "note: {path}: the recording joined on at {:.3}s began {twice:.3}s before the \
                     one in front of it ended (the same channel, by the broadcast's own clock), so \
                     what the two both hold is kept once, from the recording after the join.",
                    seam.time
                ));
            }
        }
    }

    // A map the recording did not read for itself can be about something
    // else. See [`index::mend_stretches`]: on one recorder clip of the twenty
    // measured here, one of its six stretches carries entry points six
    // seconds ahead of the pictures they name, and the cut of that clip
    // stopped. Asked only of a clip that has seams -- which is a clip a
    // recorder wrote. The points of an index that came from the stream are
    // left as they are, since a walk cannot disagree with what it read; its
    // seams are not, whatever the index: where each stretch's pictures stop
    // is read off the stream, not off the walk, and a walked clip -- `--index
    // scan`, a map that could not be read, a walk held from an earlier open --
    // otherwise kept every span the sequence table gives (8.8 s of held
    // picture and silence in a `--keep` across the stretch that needs mending).
    let mut mended_any = false;
    // Not where the seams were found by reading the stream: each stretch's
    // ends were read off its own last stamps there ([`restamp::cat_of`]).
    if !joins.is_empty() && input.found_joined().is_none() {
        let walked = idx.leading_known;
        match index::mend_stretches(&input.url, &video, start_time, &mut joins, &mut points, walked) {
            Ok(mended) => {
                mended_any = !mended.is_empty();
                for at in mended {
                    note_once(format!(
                        "note: the entry points this disc records for the stretch of {path} \
                         beginning at {at:.3}s do not name the pictures they sit in front of, \
                         so that stretch was read for its own. The rest of the map is used as \
                         it stands.",
                    ));
                }
            }
            // Nothing here is worth failing an open over: the map is what
            // it was, and a cut that lands in a bad stretch says so itself.
            Err(e) => crate::say!("note: could not check this recording's entry-point map: {e}"),
        }
    }

    let gaps: Vec<f64> = points.windows(2).map(|w| w[1].time - w[0].time).collect();
    let mean_gop = if gaps.is_empty() {
        1.0
    } else {
        gaps.iter().sum::<f64>() / gaps.len() as f64
    };
    let mut seek_margin = (3.0 * mean_gop).clamp(1.0, 30.0);
    let mut edits = Vec::new();
    if let Some((longest, after)) = edited {
        // The table's times go back at an edit by as much as it hides, and a
        // search through them can land that much late.
        seek_margin += longest as f64 * fd;
        let nexts: Vec<usize> =
            after.iter().map(|n| points.len().saturating_sub(*n)).filter(|&next| next > 0).collect();
        // Read now, whatever the ranges asked for later: a cut from end to
        // end stops a copy at each. In one go, which opens the file once.
        let mut near: Vec<usize> =
            nexts.iter().flat_map(|&next| [next - 1, next]).filter(|&i| i < points.len()).collect();
        near.sort_unstable();
        near.dedup();
        let mut read: Vec<AccessPoint> = near.iter().map(|&i| points[i].clone()).collect();
        let at: Vec<(f64, f64)> = read.iter().map(|p| (p.time, p.time)).collect();
        index::refine_leading(&input.url, &video, start_time, byte_seekable, &mut read, &at, &[])?;
        for (i, p) in near.into_iter().zip(read) {
            points[i] = p;
        }
        for next in nexts {
            edits.push((points[next - 1].time, points.get(next).map(|p| p.time)));
        }
    }

    video.pulldown = idx.pulldown.unwrap_or(false);
    // Or the table saw pictures held where the walk's share of long gaps did
    // not, or where nothing walked them. See [`Outline::holds`].
    video.variable_rate |= idx.variable.unwrap_or(false) || holds;
    // The closer of the two, where both measured: the table is the
    // container's, the walk the pictures' own times.
    if let Some(walked) = idx.closest.filter(|g| g.is_finite() && *g > 0.0) {
        video.closest = if video.closest > 0.0 { video.closest.min(walked) } else { walked };
    }
    video.bit_rate = idx.bit_rate;

    // A container that says it is shorter than the pictures it holds is a
    // program stream; see [`index::Index::end`]. Only ever longer, so that a
    // container which knows its own length keeps it: trailing sound after the
    // last picture is part of a recording, and the pictures do not bound it.
    //
    // Taken again off the points where a stretch was mended, because that is
    // what it was taken off the first time: an index with no length in it
    // stands the last entry point up as one, and a mended stretch may have
    // moved which entry point that is.
    let end = match (idx.end, mended_any) {
        (Some(_), true) => {
            let last = points
                .iter()
                .map(|p| p.time)
                .fold(f64::NEG_INFINITY, f64::max);
            last.is_finite().then(|| last + video.frame_duration())
        }
        (end, _) => end,
    };
    // **Not the stated end of a Matroska read as one** ([`stated_end_length`]):
    // a seek index written before keeps the length that was read off it then,
    // that figure to the bit, and taken as the walk's end it put the start
    // back on. Every other end an index holds is the pictures' own.
    let end = end.filter(|e| stated_end.is_none_or(|s| e.to_bits() != s.to_bits()));
    // Nor the pictures an edit list hides at the end, which an index written
    // before counts: the list says how long the recording is shown.
    let end = end.filter(|_| edits.is_empty());
    let duration = match end {
        Some(end) if end > duration => end,
        _ => guessed.unwrap_or(duration),
    };
    // **Nor does a recording end a rounding ahead of its last entry point.**
    // An `.mp4` or `.mov` whose last picture has no length of its own is as
    // long as that picture's time, cut to a microsecond; where that is the
    // point's own time less a fraction, a copy to the end stopped at the
    // point, and an all-key recording lost its last picture.
    let last = points.last().map_or(duration, |p| p.time);
    let duration = if last > duration && last - duration < 1e-3 { last } else { duration };

    let mut src = Source {
        path: path.to_string(),
        joins,
        input,
        audio,
        audios,
        captions,
        graphics,
        subpictures,
        dropped,
        seek_margin,
        byte_seekable,
        on_a_ts,
        video,
        duration,
        start_time,
        chapters,
        points,
        leading_known: idx.leading_known,
        index_name,
        read_whole: idx.whole,
        sets_restated: idx.sets,
        edits,
    };
    // A recording on a disc has its languages written beside it and nowhere
    // in it. Done here, once, so that a cut carries them however the
    // recording was reached -- named on the command line, chosen from the
    // list, or opened again out of a project.
    disc::carry_disc_languages(&mut src);
    Ok(src)
}

/// What the container itself says about a recording, before a byte of it has
/// been walked.
///
/// All of this comes out of libavformat's own probe -- a few megabytes off
/// the head of the file -- so it costs tens of milliseconds whether the
/// recording is a hundred megabytes or four gigabytes. What it cannot say is
/// where the access points are: that is [`scan`], and that is a pass over
/// every byte at around a second a gigabyte.
///
/// Which makes this the answer a list can put on a row the instant a file is
/// dropped on it -- how long, how big, how fast, what it is written in, what
/// sound it carries -- with the walk filling in the rest behind it.
pub struct Outline {
    pub path: String,
    pub input: input::Input,
    pub video: VideoInfo,
    pub audio: Option<AudioInfo>,
    pub audios: Vec<AudioInfo>,
    pub captions: Vec<CaptionInfo>,
    pub graphics: Vec<GraphicsInfo>,
    pub subpictures: Vec<SubpictureInfo>,
    pub dropped: Vec<DroppedStream>,
    /// The container's own length, which is usually right and on a program
    /// stream can be wildly wrong -- a DVD's four gigabytes have been seen
    /// to come back as eight seconds. Only the walk can correct that; see
    /// [`index::Index::end`].
    pub duration: f64,
    /// The length the container stated, where it was read as where the
    /// recording ends instead and `duration` is it less the start: see
    /// [`stated_end_length`]. Kept to know a seek index that holds it.
    pub(crate) stated_end: Option<f64>,
    /// The length libavformat worked out of the codecs' nominal bit rates
    /// where the container states none ([`index::length_guessed`]).
    /// `duration` is nought there, as it is where no guess could be made, and
    /// the walk's end is the length: a Matroska whose recorder was killed
    /// opened as 104 s for 14.9, and what was joined to it began at 104. Used
    /// only where no walk gives one.
    pub(crate) guessed: Option<f64>,
    /// Whether the container's table shows pictures with B pictures among
    /// them held past the declared rate ([`held_in_table`]). Not said in
    /// `video.variable_rate` here: that would have the index taken from the
    /// table, where such a recording is walked for the times its pictures are
    /// shown at ([`index::ContainerIndex`]). [`assemble`] adds it, whatever
    /// index the points came from, a kept one included.
    pub(crate) holds: bool,
    /// The key pictures of a table whose edit list hides pictures between
    /// shown ones or after them; `None` for every other. See [`EditKeys`].
    pub(crate) edit_keys: Option<EditKeys>,
    /// When the first picture is shown, where the edit list hides the ones
    /// before it, and where the key pictures among those lie. See
    /// [`opens_hidden`].
    pub(crate) opens: Option<(f64, Vec<i64>)>,
    /// Container start time. MPEG-TS does not begin at zero.
    pub start_time: f64,
    /// The chapter points the container itself carries, in seconds on the
    /// stream's own clock (not rebased by `start_time`, the same as a disc's
    /// chapters). Matroska and MP4 have a list of them; a transport stream
    /// has none, and a disc's are in its index, not in the stream.
    pub chapters: Vec<f64>,
    pub byte_seekable: bool,
    /// Whether a track's `pid` is really a PID. See [`Source::on_a_ts`].
    pub on_a_ts: bool,
    /// See [`Source::joins`].
    pub joins: Vec<restamp::Seam>,
    /// Where the material begins: the presentation time of the first picture
    /// a cut could start from, which is the walk's `points[0]` arrived at
    /// without the walk. `None` where the front of the file did not hold one,
    /// and `None` for every way in but [`outline_with_head`], which is the
    /// only one that pays the read. See [`first_picture`].
    pub head: Option<f64>,
}

impl Outline {
    /// The container's answer wearing a [`Source`]'s shape, with no index in
    /// it.
    ///
    /// For the passes that *read* a recording rather than seek about in it --
    /// the captions, the audio, the logo -- every one of which takes a
    /// `Source` and none of which so much as looks at `points`. That is what
    /// lets a commercial detection start on a recording the walk has not
    /// finished: those three passes are minutes long, and the walk that would
    /// have gated them is seconds.
    ///
    /// **Not a `Source` to plan, cut or take an exact picture from.** Anything
    /// that seeks by access point finds none here and falls back to reading
    /// from the beginning of the file, which is not wrong but is not
    /// affordable either. Those want [`scan`]. `points` being empty is the
    /// test, and the passes that cannot do without them make it --
    /// [`cm::refine_boundaries`] is the one that has to.
    pub fn into_source(self) -> Source {
        Source {
            path: self.path,
            joins: self.joins,
            input: self.input,
            video: self.video,
            audio: self.audio,
            audios: self.audios,
            captions: self.captions,
            graphics: self.graphics,
            subpictures: self.subpictures,
            dropped: self.dropped,
            // Nothing was walked: the guess is all there is.
            duration: self.guessed.unwrap_or(self.duration),
            start_time: self.start_time,
            chapters: self.chapters,
            byte_seekable: self.byte_seekable,
            on_a_ts: self.on_a_ts,
            points: Vec::new(),
            // Nothing was measured, so nothing is known: a caller that cares
            // about leading pictures must refine before it believes any.
            leading_known: false,
            index_name: "no index",
            read_whole: true,
            // The floor `scan` would clamp to. There are no gaps to take a
            // mean of, and this is only ever used as a "read from a little
            // earlier" margin.
            seek_margin: 1.0,
            sets_restated: None,
            edits: Vec::new(),
        }
    }
}

/// **H.264 or HEVC in start codes is read in a program stream** (an `ffmpeg
/// -f vob` of a `.ts` opens and cuts); what libav probes as sound, or as
/// pictures of no codec it knows, is an `.mp4`'s pictures written in as they
/// were, in lengths, with the parameter sets left behind in the `.mp4`'s
/// header -- nothing can decode them. See [`ps_pictures_in_lengths`].
fn in_lengths(path: &str) -> anyhow::Error {
    anyhow!(
        "no video stream in {path}: it is a program stream whose pictures were written into it \
         as an .mp4 or .mkv holds them (NAL units with lengths, not start codes, and the \
         parameter sets left in that file's header), so no decoder can read them. This is what \
         `ffmpeg -c copy -f vob` (or -f mpeg) does to an .mp4's H.264 or HEVC without \
         `-bsf:v h264_mp4toannexb` (or hevc_mp4toannexb). The recording it was made from can be \
         cut, or the .mpg made again with that option"
    )
}

/// Whether the first video PES of the program stream at `path` (stream id
/// 0xE0..0xEF, in its first megabyte) carries NAL units with lengths in
/// front of them rather than start codes: an `.mp4`'s H.264 or HEVC copied
/// into a `.mpg` or `.vob` without being put into start codes.
fn ps_pictures_in_lengths(path: &str) -> bool {
    use std::io::Read;
    let mut head = Vec::new();
    let Ok(file) = std::fs::File::open(path) else { return false };
    if file.take(1 << 20).read_to_end(&mut head).is_err() {
        return false;
    }
    let mut i = 0;
    while i + 9 <= head.len() {
        if head[i..i + 3] != [0, 0, 1] || !(0xE0..=0xEF).contains(&head[i + 3]) {
            i += 1;
            continue;
        }
        // An MPEG-2 PES header (flags at +6, its length at +8), or an
        // MPEG-1 one: stuffing, the buffer size, then the times.
        let start = if head[i + 6] & 0xC0 == 0x80 {
            i + 9 + usize::from(head[i + 8])
        } else {
            let mut at = i + 6;
            while head.get(at) == Some(&0xFF) {
                at += 1;
            }
            if head.get(at).is_some_and(|b| b & 0xC0 == 0x40) {
                at += 2;
            }
            match head.get(at).map(|b| b & 0xF0) {
                Some(0x20) => at + 5,
                Some(0x30) => at + 10,
                _ => at + 1,
            }
        };
        let Some(payload) = head.get(start..start + 5) else { return false };
        if payload[..3] == [0, 0, 1] || payload[..4] == [0, 0, 0, 1] {
            return false;
        }
        let length = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
        // A length a PES could hold, then a NAL header with its forbidden
        // bit clear.
        return length > 0 && length < (1 << 24) && payload[4] & 0x80 == 0;
    }
    false
}

/// The container's own answer about a recording. See [`Outline`].
pub fn outline(path: &str) -> Result<Outline> {
    outline_of(path).map(|(o, _)| o)
}

/// The same, and with the first picture found as well.
///
/// The demuxer is read a little further before it is let go, for the one
/// thing the probe does not say and a reader can. See [`first_picture`].
///
/// **Apart from [`outline`] because most callers want nothing of it.** The
/// clip list sweeps `outline` over every file dropped on it, and a folder of
/// broadcast recordings on a share is thousands of them; the head is the cut
/// editor's question and nobody else's, so nobody else pays a read for it.
pub fn outline_with_head(path: &str) -> Result<Outline> {
    let (mut o, mut ictx) = outline_of(path)?;
    // Not a key picture an edit list hides ahead of the first one shown: the
    // walk's first point stands at that one, where [`assemble`] puts it.
    // By the same half of a picture as there.
    let half = hidden_ahead(o.video.frame_duration(), o.video.base_rate, o.video.closest);
    let opens = o.opens.as_ref().map(|o| o.0).filter(|&at| at > half);
    o.head = first_picture(&mut ictx, &o.video, o.start_time)
        .map(|t| opens.filter(|&at| t < at - half).unwrap_or(t));
    Ok(o)
}

/// The most chapters a container's own list is read for. See [`outline_of`].
const MAX_CHAPTERS: usize = 10_000;

/// As [`outline`], handing back the demuxer it opened along with it.
///
/// [`scan_reporting`] wants both: the answer, and the open file to walk. An
/// index source takes the demuxer, so it has to come out of here rather than
/// be opened a second time.
fn outline_of(path: &str) -> Result<(Outline, input::Demux)> {
    init()?;
    let input = input::Input::parse(path)?;
    // **Transport streams joined end to end** are read one after another on
    // one clock ([`restamp::cat_of`]); where the two sides of a join cannot be
    // told apart, the recording is refused here, before anything is written,
    // rather than cut with one side quietly left out.
    if let Some(why) = input.tangled() {
        return Err(anyhow!(
            "{path}: {why}. It holds more than one recording one after another -- files joined \
             end to end (cat, copy /b) -- and cannot be cut as one. Open each recording on its \
             own: the files as they were before they were joined."
        ));
    }
    if let Some(n) = input.found_joined() {
        note_once(format!(
            "note: {path} holds {n} recordings joined end to end, each with a clock of its \
             own; they are read one after another, on one clock."
        ));
    }
    // What libavformat says when it is handed encrypted bytes -- "Invalid
    // data found when processing input" -- describes them accurately and
    // says nothing about what is wrong. A recorder's own disc does: it
    // writes its index in the clear and encrypts every stream beside it, so
    // such a disc lists its recordings perfectly and opens none of them.
    // Said here rather than in either front end, because both reach it.
    let ictx = crate::input::demux(&input.url).map_err(|e| {
        if crate::disc::encrypted(path) {
            anyhow!(
                "{path}: this recording is encrypted with AACS, which this program does not \
                 decrypt. The disc's index is not encrypted, which is why its recordings \
                 could be listed at all; an image made with the encryption taken off opens \
                 as any other disc does. ({e})"
            )
        } else {
            anyhow!("cannot open {path}: {e}")
        }
    })?;
    // Read before the demuxer is handed to the index source, which takes it.
    let byte_seekable = ictx
        .format()
        .name()
        .split(',')
        .any(|n| BYTE_SEEKABLE.contains(&n.trim()));
    // **A bare video elementary stream carries no times of its own**, and
    // what libavformat makes up for one is not a recording's clock: an MPEG-1
    // stream (`.m1v`, or the same bytes saved as `.mpg`, which libav reads by
    // its contents) came out with times on its B pictures only, was cut with
    // every I and P picture missing, and checked as right. The others of the
    // kind (`.m2v`, `.h264`) were already refused by the walk for having no
    // entry point with a time; all of them are now, before anything is
    // planned, saying what they are.
    if ictx
        .format()
        .name()
        .split(',')
        .any(|n| RAW_VIDEO.contains(&n.trim()))
    {
        // Said with what it is and the way out: the words alone ("no random
        // access points found") named no cause. Matched whole by the GUI's
        // i18n.js `engine.bareStream`, `engine.bareStreamAvi` and
        // `engine.bareStreamPlain`, one for each way out below.
        let format = ictx.format();
        let first = format.name().split(',').next().unwrap_or("").trim();
        let kind = match first {
            "mpegvideo" => "MPEG-1/MPEG-2 video",
            "h264" => "H.264",
            "hevc" => "HEVC",
            "m4v" => "MPEG-4 Part 2",
            "cavsvideo" => "AVS",
            "vc1" => "VC-1",
            "h261" => "H.261",
            "h263" => "H.263",
            other => other,
        };
        // **The way out named is one that works for that kind.** mkvmerge
        // reads a bare H.264, HEVC or MPEG-1/2 stream and the file it makes
        // cuts; it does not read a bare MPEG-4 Part 2 stream at all ("could not
        // be recognized"), which ffmpeg puts into an AVI -- a container that
        // needs no times, cut since 0.8.52 -- and a bare VC-1 it puts into a
        // Matroska file, which is refused for having no times either. For
        // those and the rest no tool is named rather than one that fails.
        let way = match first {
            "mpegvideo" | "h264" | "hevc" => {
                "Put it into a container first (.mkv, .mp4 or .ts) with a tool that works the \
                 times out of the stream, such as mkvmerge: mkvmerge -o out.mkv <this file>"
            }
            "m4v" => "Put it into an AVI first, which needs no times: ffmpeg -i <this file> -c copy out.avi",
            _ => "Put it into a container first with a tool that works the times out of the stream.",
        };
        return Err(anyhow!(
            "{path}: a bare {kind} stream, with no container around it, carries no times of its \
             own, so no picture can be found to start a cut from. {way}"
        ));
    }
    if let Some(why) = avi_refusal(&ictx) {
        return Err(anyhow!("{path}: {why}"));
    }
    // The container's own chapter list, where it has one. Only the starts:
    // they become marks, and a mark is an instant.
    let mut chapters: Vec<f64> = ictx
        .chapters()
        .map(|c| c.start() as f64 * f64::from(c.time_base()))
        .filter(|t| t.is_finite())
        .collect();
    chapters.sort_by(f64::total_cmp);
    chapters.dedup();
    // Held to a number no recording has a use for. Each one is a mark, and a
    // mark a card on the editor's line: a crafted file with a hundred
    // thousand of them froze the editor on its first visit.
    chapters.truncate(MAX_CHAPTERS);
    // Whether a stream's id is a PID. See [`one_track_per_pid`].
    let on_a_ts = ictx
        .format()
        .name()
        .split(',')
        .any(|n| n.trim() == "mpegts");

    // What the disc's index says this clip carries that a demuxer cannot
    // name. Read before anything the probe said is believed, because for
    // these two the probe is guessing: see [`disc::unreadable_streams`].
    let unreadable = disc::unreadable_streams(path);
    let indexed = |pid: i32| unreadable.iter().any(|(on, _)| *on == pid);

    let stream = crate::input::main_pictures(&ictx)
        .ok_or_else(|| {
            // A disc's menu clips are files of exactly this shape: graphics
            // and nothing else, no pictures at all. Worth saying, because
            // "no video stream" reads like a fault in a file that is doing
            // precisely what it was written to do.
            // A program stream names its pictures by the stream id alone
            // (0xE0..0xEF), and libavformat guesses the codec from the bytes: an
            // H.264 written into a .mpg or .vob (`ffmpeg -f vob -c:v copy`)
            // is probed as MP3 sound, and "no video stream" sounds like a
            // file with none.
            let unseen = ictx.format().name().split(',').any(|n| n.trim() == "mpeg")
                && ictx.streams().any(|s| {
                    (0x1E0..=0x1EF).contains(&s.id())
                        && s.parameters().medium() != ff::media::Type::Video
                });
            if unreadable.iter().any(|(_, what)| *what == "menu") {
                anyhow!("{path} is one of the disc's menus: it carries a menu's graphics and no pictures, so there is nothing here to cut")
            } else if unseen && ps_pictures_in_lengths(path) {
                in_lengths(path)
            } else if unseen {
                anyhow!(
                    "no video stream in {path}: it is a program stream whose pictures are in a \
                     codec libav does not recognise there (H.264 or HEVC put into a .mpg or .vob \
                     reads as sound), so there are no pictures this program can read. The \
                     recording it was made from, or the same pictures in a .ts or .mkv, can be cut"
                )
            } else {
                anyhow!("no video stream in {path}")
            }
        })?;
    // **A cover and no pictures**: an audiobook (.m4b) or a music file whose
    // only picture is the attached cover. libavformat offers the cover as
    // the best picture track there is, and a cut then looked for entry
    // points in one picture and said there were none -- true, and no help.
    // Where there is a track of pictures as well, it is the one picked.
    if stream.disposition().contains(ff::format::stream::Disposition::ATTACHED_PIC) {
        return Err(anyhow!(
            "{path} carries no pictures to cut: its only picture is an attached cover (an \
             audiobook or a music file), and this program cuts recordings by their pictures. \
             Cut its sound with a tool for sound files"
        ));
    }
    // The same pictures, probed as pictures of no codec it knows (HEVC):
    // see [`in_lengths`].
    if ictx.format().name().split(',').any(|n| n.trim() == "mpeg")
        && stream.parameters().id() == ff::codec::Id::None
        && ps_pictures_in_lengths(path)
    {
        return Err(in_lengths(path));
    }
    let stream_index = stream.index();
    // The PID the pictures arrive on, which is how the recording's own
    // service is told from the others its map may name.
    let video_id = stream.id();
    let time_base = f64::from(stream.time_base());
    // Where the pictures' own clock starts, on the demuxer's clock: what a
    // TTML document is counted from where no disc says otherwise. See the
    // captions below.
    let video_start = Some(stream.start_time())
        .filter(|&at| at != ff::ffi::AV_NOPTS_VALUE)
        .map(|at| at as f64 * time_base)
        .filter(|at| at.is_finite());
    let params = stream.parameters();
    let codec = format!("{:?}", params.id()).to_lowercase();
    let (width, height, has_b_frames, field_order, sample_aspect_ratio, shape, extradata) = unsafe {
        let p = params.as_ptr();
        let extra = if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize).to_vec()
        };
        // Container-only display aspect (notably AV1) can live on AVStream
        // without a corresponding SAR in codecpar.
        let sar = ff::ffi::av_guess_sample_aspect_ratio(
            ictx.as_ptr() as *mut _, stream.as_ptr() as *mut _, std::ptr::null_mut(),
        );
        let sar = if sar.num > 0 && sar.den > 0 { sar } else { (*p).sample_aspect_ratio };
        (
            (*p).width as u32,
            (*p).height as u32,
            (*p).video_delay,
            (*p).field_order as i32,
            if sar.num > 0 && sar.den > 0 {
                sar.num as f64 / sar.den as f64
            } else {
                1.0
            },
            // codecpar carries the pixel format as a plain int, and the
            // three colour fields beside it as their own enums. Read here
            // with the rest of what the container states, rather than by
            // opening a decoder: nothing below needs a picture to have been
            // decoded to know what shape the pictures are.
            PictureShape {
                pix_fmt: (*p).format,
                primaries: raw_enum(std::ptr::addr_of!((*p).color_primaries)),
                transfer: raw_enum(std::ptr::addr_of!((*p).color_trc)),
                matrix: raw_enum(std::ptr::addr_of!((*p).color_space)),
                range: raw_enum(std::ptr::addr_of!((*p).color_range)),
                turn: blend::Turn::stated(&params),
            },
            extra,
        )
    };
    let framing = bitstream::framing_from_extradata(&codec, &extradata);
    // And what the container says its pictures are *meant* to come at, which
    // is a different question and on a variable-rate recording a different
    // number. See [`VideoInfo::base_rate`].
    //
    // **Not where it is the clock turned over.** Where libavformat finds no
    // rate at all it answers with the stream's tick inverted -- a thousand a
    // second on a Matroska -- and that is what a .mkv written from a phone's
    // variable-rate recording states, having nothing true to state. Taken
    // for the rate, a cut of it was planned at 1000 frames a second and the
    // encoder told so: each re-encoded picture got a thousandth of the
    // bit rate's second, 28 dB against 39, and verify failed it. A tick of a
    // millisecond only: an MP4 counting thirtieths of a second can mean
    // thirty a second by it, and a finer tick turned over is past the
    // ceiling below already. And only where there is no average either,
    // which is the one case it decided anything: beside an average it is
    // kept as it was.
    let turned_over = {
        let (rate, tick) = (stream.rate(), stream.time_base());
        tick.numerator() == 1
            && tick.denominator() == 1000
            && rate.numerator() == tick.denominator()
            && rate.denominator() == 1
    };
    let base_rate = {
        let avg = stream.avg_frame_rate();
        if turned_over && !(avg.numerator() > 0 && avg.denominator() > 0) {
            0.0
        } else {
            f64::from(stream.rate())
        }
    };
    // Whether the container is one that can keep a seek table of its own:
    // anything but MPEG's program and transport streams. See
    // `variable_rate`, which asks.
    let kept_table = !ictx
        .format()
        .name()
        .split(',')
        .any(|n| matches!(n.trim(), "mpeg" | "mpegts"));
    // The average, where libavformat worked one out. Where it did not -- 0/0
    // or 0/1 -- the stated rate stands in: left as it was, the cut was
    // planned on a grid of one picture a second and all but one picture in
    // each second was left out, with only a note to say so.
    //
    // **Not for MPEG-1 and MPEG-2, which state their rate outright.** The
    // sequence header names one of the few rates the standard lists, and
    // every picture sits on that grid: `repeat_first_field` only lengthens
    // how long one is shown, it does not move the grid. The average is the
    // container's arithmetic -- MP4 divides its sample count by its length --
    // and on a soft-telecine stream remuxed into an MP4 that came to 25.46
    // for a stream at 29.97, where the transport stream, the program stream
    // and Matroska all say 29.97. The editor's grid was a fifth out, and the
    // fields were woven in pairs of the wrong length. The decoder's reading
    // of the header is kept in the stream's parameters, so it costs nothing.
    //
    // **But not off a header the damage made.** The decoder's reading is of
    // the last sequence header the open met, and a damaged packet that reads
    // as one -- with no sequence extension after it -- names an MPEG-2
    // broadcast `mpeg1video` and can carry a frame rate code of its own: a
    // 29.97 recording read at 20 fps, called "the pictures vary", every cut
    // that re-encodes refused. The header the open kept (the extradata) is
    // the recording's first, and a sequence extension in it is MPEG-2's
    // alone, so there its rate is the one taken. A real MPEG-1 recording has
    // no extension, and an MPEG-2 one named `mpeg2video` is read as before.
    let damaged_mpeg1 = codec == "mpeg1video"
        && bitstream::mpeg2_interlaced_sequence(&extradata).is_some();
    let kept_rate = damaged_mpeg1
        .then(|| bitstream::mpeg2_frame_rate(&extradata))
        .flatten()
        .map(|(num, den)| f64::from(num) / f64::from(den));
    let stated = matches!(codec.as_str(), "mpeg1video" | "mpeg2video")
        .then(|| unsafe { (*params.as_ptr()).framerate })
        .filter(|r| r.num > 0 && r.den > 0)
        .map(|r| f64::from(r.num) / f64::from(r.den))
        .filter(|r| r.is_finite() && *r > 0.0 && *r <= 1000.0);
    let stated = kept_rate.or(stated);
    let frame_rate = match (stated, f64::from(stream.avg_frame_rate())) {
        (Some(r), _) => r,
        // Held to the same ceiling as the other two: the average is the
        // container's arithmetic, and a Matroska that states a default
        // duration of a nanosecond comes out at a billion a second.
        (None, r) if r.is_finite() && r > 0.0 && r <= 1000.0 => r,
        // **A slide show remuxed into a transport stream** states no average,
        // and libavformat's guess at a rate there is twice the true one or
        // more (a picture every five seconds read as 0.4 a second): every
        // picture spanned two frames of the editor's grid. Below two a
        // second, measured off the pictures instead. Every ordinary transport
        // stream has an average, or a rate of its own (MPEG-2), or is faster.
        _ if !kept_table
            && ictx.format().name().split(',').any(|n| n.trim() == "mpegts")
            && base_rate > 0.0
            && base_rate < 2.0 =>
        {
            slow_rate(&input.url, stream_index).filter(|r| *r < base_rate).unwrap_or(base_rate)
        }
        _ if base_rate.is_finite() && base_rate > 0.0 && base_rate <= 1000.0 => base_rate,
        // Neither: what the first pictures come at, measured; and only where
        // even that cannot be had, the thirty a second
        // `VideoInfo::frame_duration` already assumes, rather than a nought
        // the grid would round to one. Not thirty first: a constant sixty
        // read at thirty is gridded at half its pictures, and the walk,
        // holding each gap to half of a thirtieth, calls it variable.
        _ => measured_rate(&input.url, stream_index).unwrap_or(30.0),
    };

    // Read before the sound is described rather than with the rest of the
    // file's own numbers below, because describing the sound needs them: see
    // [`audio::settled_shape`], which is told where the middle of the
    // recording is.
    let (stated, start_time) = (container_duration(&ictx), container_start(&ictx));
    // A Matroska's stated length can be where it ends: see
    // [`stated_end_length`].
    let read_as_end = stated_end_length(&ictx, &input.url, stated, start_time);
    let duration = read_as_end.unwrap_or(stated);
    // Nor is one libavformat guessed a length: see [`Outline::guessed`]. Not
    // of an MPEG program or transport stream, whose walk does not follow the
    // sound past the pictures: the longer of the two stands there.
    let mpeg = ictx.format().name().split(',').any(|n| matches!(n.trim(), "mpeg" | "mpegts"));
    let guessed = (duration > 0.0 && !mpeg && index::length_guessed(&ictx)).then_some(duration);

    let read_audio = |a: &ff::format::stream::Stream| {
        let p = a.parameters();
        let (sample_rate, channels, bit_rate) = unsafe {
            let raw = p.as_ptr();
            (
                (*raw).sample_rate as u32,
                (*raw).ch_layout.nb_channels as u16,
                if (*raw).bit_rate > 0 {
                    Some((*raw).bit_rate as usize)
                } else {
                    None
                },
            )
        };
        AudioInfo {
            stream_index: a.index(),
            pid: a.id(),
            language: tag(&a.metadata(), "language"),
            codec: format!("{:?}", p.id()).to_lowercase(),
            sample_rate,
            channels,
            bits: audio::pcm_bits(&p),
            time_base: f64::from(a.time_base()),
            bit_rate,
            said: None,
        }
    };
    let audios: Vec<AudioInfo> = ictx
        .streams()
        .filter(|s| s.parameters().medium() == ff::media::Type::Audio)
        .filter(|s| !indexed(s.id()))
        // **Nor is one in a codec libav has no name for**: an iPhone's
        // spatial sound (`apac`), which its .mov carries beside the AAC. No
        // muxer takes it and nothing decodes it, and every cut stopped on it
        // with "Invalid argument". Listed with what is left behind, below.
        .filter(|s| {
            let known = s.parameters().id() != ff::codec::Id::None;
            if !known {
                note_once(format!(
                    "note: the sound on {} of {path}{} is in a codec this program does not know. \
                     It is left out; the rest of the recording is unaffected.",
                    track_name(on_a_ts, s.id(), s.index()),
                    codec_tag(&s.parameters(), on_a_ts).map(|t| format!(" ({t})")).unwrap_or_default(),
                ));
            }
            known
        })
        .map(|s| read_audio(&s))
        .collect();
    let heard: Vec<i32> = (audios.iter())
        .filter(|a| a.sample_rate > 0 && a.channels > 0)
        .map(|a| a.pid)
        .collect();
    let audios: Vec<AudioInfo> = audios
        .into_iter()
        // A track the container never managed to describe is not a track
        // this program can carry. It happens on a broadcast recording whose
        // service changes its map part-way through: the map names a second
        // set of PIDs, the probe at the head of the file finds no frame on
        // them, and what comes back is a stream with no sample rate and no
        // channels. Nothing can be done with one -- the muxer refuses to
        // declare it ("sample rate not set"), and there is no rate to
        // re-encode it at either -- so it is left out here rather than
        // carried as far as the write and failing the whole cut there.
        .filter(|a| {
            let described = a.sample_rate > 0 && a.channels > 0;
            // Nor is anything missing where the sound is there under the same
            // PID: a Blu-ray's TrueHD is listed twice, itself and the AC-3
            // core inside it, and a cut writes it without the core.
            if !described && !(on_a_ts && heard.contains(&a.pid)) {
                crate::say!(
                    "note: the sound on {} is named by this recording's map but never \
                     appears in it, so there is nothing to describe it with. It is left \
                     out; the rest of the recording is unaffected.",
                    track_name(on_a_ts, a.pid, a.stream_index),
                );
            }
            described
        })
        .collect();
    let (mut audios, folded) = one_track_per_pid(audios, on_a_ts);
    // What the probe described is the head of the file, and the head of a
    // broadcast recording is the end of the programme before it. Where that
    // programme's sound was a different shape from this one's -- mono read
    // ahead of a stereo programme, which is an ordinary evening -- the
    // description is corrected to the recording's own. See
    // [`audio::settled_shape`].
    //
    // Asked of a recording made off the air and of nothing else. A disc's
    // clip is a transport stream too, and is one programme from its first
    // frame: nothing in it can disagree with its own opening, and the seeks
    // this costs are not free enough to spend on finding that out -- least
    // of all inside an image, where every one of them is a walk of the
    // volume as well.
    if on_a_ts && disc::clip_on_a_disc(path).is_none() {
        for a in audios.iter_mut() {
            let Some((channels, sample_rate)) =
                audio::settled_shape(&input.url, a, start_time, duration)
            else {
                continue;
            };
            // Named: the note is said once a line, and two recordings off
            // the same channel open the same way on the same PIDs -- the
            // second, under a name-less line, was never said at all, in
            // the terminal or in the run's log.
            note_once(format!(
                "note: the sound on {} of {path} is {} channel(s) at {} Hz where this \
                 recording opens, and {channels} at {sample_rate} Hz through the rest of it \
                 -- the opening belongs to the programme before this one, which a tuner told \
                 to start early records the end of. The recording's own is followed.",
                track_name(on_a_ts, a.pid, a.stream_index),
                a.channels,
                a.sample_rate,
            ));
            a.channels = channels;
            a.sample_rate = sample_rate;
            // And the rate the container stated, which was read off the same
            // frames and describes the same wrong programme: 208 kbit/s for a
            // stereo opening in front of a 5.1 programme carried at 386. Left
            // in, it is what a whole-track re-encode would spend on six
            // channels. There is no measuring the real one here without
            // reading a second of sound at each place looked at, which is a
            // hundred times what this check costs, so it is given up rather
            // than guessed at: what a codec is worth at this many channels
            // stands in for it. See `derived_bit_rate` in [`cut`].
            a.bit_rate = None;
        }
    }
    // What the recording's own map calls its streams. Only a transport
    // stream has one, and it is asked about the text streams below and about
    // the sound above: everything else here the demuxer already named well
    // enough.
    //
    // The sound's PIDs are handed over so that a map which does not name
    // them all is a map to keep reading past. A broadcast announces a
    // second sound track when the programme starts, and a recorder starts
    // before that: the first copy of the map describes whatever was on
    // before. See [`si::stream_tags`].
    let described = if on_a_ts {
        let pids: Vec<u16> = audios
            .iter()
            .filter_map(|a| u16::try_from(a.pid).ok())
            .collect();
        si::stream_tags(&input, u16::try_from(video_id).unwrap_or(0), &pids)
    } else {
        None
    };
    let streams: &[si::ElementaryStream] = described.as_ref().map_or(&[], |s| &s.streams);
    // What the broadcast says about each of its sound tracks.
    //
    // **More than one sound track means one of two things and the sound
    // cannot say which.** A programme sent in two languages carries the
    // original and the dub; a programme sent with commentary for a viewer
    // who cannot see the picture carries the programme and the commentary.
    // Both arrive as two stereo AAC tracks at the same rate, described
    // identically by the demuxer -- of 37 such recordings in a corpus of
    // 400, 34 name Japanese on both tracks. What separates them is the name
    // the broadcaster writes beside each one, 英語 against 音声解説, and
    // that is in the programme description and nowhere else.
    //
    // Asked only where there is more than one track. On the other 363
    // recordings there is a single track, it is the main sound whatever any
    // table says, and the read this costs would buy nothing.
    if audios.len() > 1 {
        if let Some(service) = &described {
            let tag_of = |a: &AudioInfo| {
                u16::try_from(a.pid)
                    .ok()
                    .and_then(|pid| service.stream(pid))
                    .and_then(si::ElementaryStream::component_tag)
            };
            let tags: Vec<u8> = audios.iter().filter_map(tag_of).collect();
            let said = si::sound_tracks(&input, service.service_id, &tags);
            for a in audios.iter_mut() {
                let Some(tag) = tag_of(a) else { continue };
                let Some(track) = said.iter().find(|s| s.component_tag == tag) else {
                    continue;
                };
                // The map is allowed to have said it first: a language in
                // the map is about the stream, where this one is about the
                // programme being carried on it.
                if a.language.is_none() {
                    a.language.clone_from(&track.language);
                }
                a.said = Some(track.clone());
            }
        }
    }
    // Which of them is the main sound. The broadcast's own answer where it
    // gave one -- it is the only party here that knows whether the second
    // track is a language or a commentary, and a player that opens on the
    // commentary has opened on the wrong one.
    //
    // Where a transport stream's recording says nothing about its sound --
    // a recorder's BD-RE clip carries no programme description at all -- its
    // own map still names each track: ARIB tags the main sound 0x10 and the
    // second 0x11, so the lowest tag is the main one, and the first sound the
    // map lists where none is tagged. libav's tie-break between two stereo
    // AAC tracks is the bit rate, and on 5 of the 10 titles with commentary
    // on two recorder discs it named the commentary (tag 0x11): the editor
    // played it and the detections read it.
    //
    // Otherwise libav's, since it weighs the disposition flags a container
    // may carry; and the first track where it has no opinion. libav's answer
    // is the widest track, which on a disc is right and on a broadcast is a
    // coin toss: on a two-track recording measured here it named the second.
    let by_map = || -> Option<AudioInfo> {
        if !on_a_ts || audios.len() < 2 || audios.iter().any(|a| a.said.is_some()) {
            return None;
        }
        let service = described.as_ref()?;
        let told = |a: &AudioInfo| u16::try_from(a.pid).ok().and_then(|pid| service.stream(pid));
        let tagged = audios
            .iter()
            .filter_map(|a| told(a).and_then(si::ElementaryStream::component_tag).map(|t| (t, a)))
            .min_by_key(|(t, _)| *t);
        if let Some((_, a)) = tagged {
            return Some(a.clone());
        }
        // Not a track the map says is for a viewer who cannot see or hear
        // the programme: a DVB broadcast marks its audio description so
        // (ISO 639 audio type 3), and one that lists it first had it named
        // the main sound, where libav's answer, which weighs that, had not.
        let impaired = |a: &AudioInfo| {
            use ff::format::stream::Disposition;
            ictx.stream(a.stream_index).is_some_and(|s| {
                s.disposition().intersects(Disposition::HEARING_IMPAIRED | Disposition::VISUAL_IMPAIRED)
            })
        };
        audios
            .iter()
            .filter(|a| !impaired(a))
            .filter_map(|a| {
                let pid = u16::try_from(a.pid).ok()?;
                service.streams.iter().position(|e| e.pid == pid).map(|n| (n, a))
            })
            .min_by_key(|(n, _)| *n)
            .map(|(_, a)| a.clone())
    };
    let audio = audios
        .iter()
        .find(|a| a.said.as_ref().is_some_and(|s| s.main))
        .cloned()
        .or_else(by_map)
        .or_else(|| {
            ictx.streams()
                .best(ff::media::Type::Audio)
                .map(|a| a.index())
                .and_then(|i| audios.iter().find(|a| a.stream_index == i).cloned())
        })
        .or_else(|| audios.first().cloned());
    // Which of the three text streams a stream is, where it is one at all.
    //
    // **libav names one of them and lumps the other two together.** The
    // captions of a high definition broadcast come back as `arib_caption`;
    // its crawl and a 4K recording's subtitles both come back as `bin_data`,
    // which is to say as bytes of no stated kind. What tells those apart is
    // the component tag in the recording's own map -- 0x30..0x37 the
    // captions, 0x38..0x3F the crawl -- and whether the map also carries the
    // data component descriptor that says the text is ARIB's.
    let text_of = |pid: i32, id: ff::codec::Id| -> Option<(TextKind, TextFormat)> {
        let told = streams.iter().find(|e| i32::from(e.pid) == pid);
        text_stream(
            told.and_then(si::ElementaryStream::component_tag),
            told.and_then(si::ElementaryStream::data_component_id),
            id == ff::codec::Id::ARIB_CAPTION,
        )
    };
    // Captions are subtitles here only in the sense libav means it: neither
    // an ARIB caption stream nor a 4K recording's TTML is decoded to be
    // carried, they are copied. A disc's subtitles are the other kind and
    // are gathered separately, just below.
    let mut captions: Vec<CaptionInfo> = ictx
        .streams()
        .filter(|s| !indexed(s.id()))
        .filter(|s| {
            matches!(
                s.parameters().id(),
                ff::codec::Id::ARIB_CAPTION | ff::codec::Id::BIN_DATA
            )
        })
        .filter_map(|s| {
            let (kind, format) = text_of(s.id(), s.parameters().id())?;
            Some(CaptionInfo {
                stream_index: s.index(),
                pid: s.id(),
                language: tag(&s.metadata(), "language"),
                time_base: f64::from(s.time_base()),
                kind,
                format,
                // On the demuxer's own clock for the moment; rebased below,
                // where the file's own beginning is worked out.
                // **Without the disc's index, from the first picture.** A
                // document is never timed on the stream's raw clock: on a
                // disc it counts from where the clip begins to present, and
                // a cut written here counts it from the cut's first picture
                // (see `write_ttml` in [`cut`]). Read as raw times, a clip
                // taken off a disc had every line its presentation start
                // early -- 2.3 s on a recorder's 4K clip -- and each re-cut
                // of a cut moved them by the cut's own start, 75 ms a time.
                // The first picture is that start exactly for a cut, and the
                // nearest thing to it the file says for a bare clip.
                base: match format {
                    TextFormat::Arib => 0.0,
                    TextFormat::Ttml => disc::clip_presentation_start(path)
                        .or(video_start)
                        .unwrap_or(0.0),
                },
            })
        })
        .collect();
    // The caption before the superimpose, as a broadcast's own map lists
    // them: libavformat makes a stream in the order it first meets a packet,
    // and a caption PID silent through the probe came after the crawl, which
    // then went first in the cut's map and took the first caption PID on a
    // .m2ts. Stable, so the order within one kind -- what a join matches
    // reels by -- is as it was.
    captions.sort_by_key(|c| c.kind == TextKind::Superimpose);

    // The disc's own subtitles, which are drawn rather than written. Kept
    // apart from the captions above for the one reason [`GraphicsInfo`]
    // gives: their packets come in groups, and a group is what a cut has to
    // move. Menus (IGS) and the text format are not here -- a menu is a
    // thing to press rather than a thing to show, and nothing has ever been
    // seen to carry the text one.
    let graphics: Vec<GraphicsInfo> = ictx
        .streams()
        .filter(|s| s.parameters().id() == ff::codec::Id::HDMV_PGS_SUBTITLE)
        .filter(|s| !indexed(s.id()))
        .map(|s| GraphicsInfo {
            stream_index: s.index(),
            pid: s.id(),
            language: tag(&s.metadata(), "language"),
            time_base: f64::from(s.time_base()),
        })
        .collect();

    // A DVD's subtitles, which are not asked of the container at all: the
    // disc's own index names them, and it names them before libavformat has
    // met one. See [`SubpictureInfo`].
    let subpictures: Vec<SubpictureInfo> = dvd::subtitles_of(path)
        .map(|s| {
            s.streams
                .into_iter()
                .map(|(id, language)| SubpictureInfo {
                    id: id as i32,
                    language,
                })
                .collect()
        })
        .unwrap_or_default();

    // **Bytes of no stated kind are a crawl only on an ARIB broadcast.**
    // Beside the captions above, a `bin_data` stream the map said nothing of
    // was always called superimposed text -- of a .mkv's PGS remuxed by
    // ffmpeg into a .ts as well (private data, no descriptor). It is that
    // only where the recording is a Japanese broadcast's: an ARIB caption
    // stream, or a stream with the data component descriptor (0xFD), which
    // only ARIB writes. Anywhere else it is a data stream.
    let arib = on_a_ts
        && (captions.iter().any(|c| c.format == TextFormat::Arib)
            || ictx.streams().any(|s| s.parameters().id() == ff::codec::Id::ARIB_CAPTION)
            || streams.iter().any(|e| e.data_component_id().is_some()));

    // What is being left behind, so it can be said out loud. See
    // [`DroppedStream`].
    let mut dropped: Vec<DroppedStream> = ictx
        .streams()
        .filter_map(|s| {
            let p = s.parameters();
            // Named by the disc rather than by the probe, above.
            if let Some((pid, what)) = unreadable.iter().find(|(on, _)| *on == s.id()) {
                return Some(DroppedStream {
                    pid: *pid,
                    stream_index: s.index(),
                    what,
                });
            }
            // Nor is a text stream this cut carries -- the captions, and
            // the crawl beside them. What is left here is the `bin_data`
            // the map had nothing to say about.
            if captions.iter().any(|c| c.stream_index == s.index()) {
                return None;
            }
            // Nor an MP4's chapter track: libavformat reads it into the
            // file's chapters (see `chapters` above) and switches the text
            // track off itself. Every .mp4 cut written with chapters has
            // one, and reopened it said its chapters were left behind.
            if p.medium() == ff::media::Type::Data && s.discard() == ff::Discard::All {
                return None;
            }
            match (p.medium(), p.id()) {
                // Not dropped at all: this is the event information table,
                // and where it belongs is not in a stream. See [`si`], which
                // puts it back on the PID a broadcast keeps it on.
                (_, ff::codec::Id::EPG) => None,
                (ff::media::Type::Data, ff::codec::Id::BIN_DATA) => Some(DroppedStream {
                    pid: s.id(),
                    stream_index: s.index(),
                    what: if arib { "superimpose" } else { "data stream" },
                }),
                // A data broadcast is a transport stream's. Anywhere else
                // this is a timecode or metadata track, and it is named so:
                // called "data", a .mov's timecode was listed as a data
                // broadcast the output settings would answer for.
                //
                // Nor on a transport stream, where the map names it as
                // anything but DSM-CC sections, the one kind [`cut`] carries
                // as a data broadcast: a drone's KLV, SCTE-35, timed ID3 were
                // listed as a carousel going into a .ts that held none of
                // them. One the map does not name is still asked about there.
                (ff::media::Type::Unknown, _) | (ff::media::Type::Data, _) => {
                    let other = streams
                        .iter()
                        .find(|e| i32::from(e.pid) == s.id())
                        .is_some_and(|e| e.stream_type != carousel::DSMCC_SECTIONS);
                    Some(DroppedStream {
                        pid: s.id(),
                        stream_index: s.index(),
                        what: if on_a_ts && !other { "data" } else { "data stream" },
                    })
                }
                // A second picture track, as an .mp4 or .mkv with two video
                // tracks has. The cut writes the one it chose and nothing
                // else, and this said nothing about it
                // while a timecode track beside it was named. An attached
                // cover picture is not a track of pictures, and is not named.
                (ff::media::Type::Video, _)
                    if s.index() != stream_index
                        && !s
                            .disposition()
                            .contains(ff::format::stream::Disposition::ATTACHED_PIC) =>
                {
                    Some(DroppedStream {
                        pid: s.id(),
                        stream_index: s.index(),
                        what: "video stream",
                    })
                }
                // Sound of no codec libav knows: see `audios` above.
                (ff::media::Type::Audio, ff::codec::Id::None) => Some(DroppedStream {
                    pid: s.id(),
                    stream_index: s.index(),
                    what: "sound stream",
                }),
                // A subtitle stream none of the readers above takes: SubRip,
                // ASS, mov_text or WebVTT, a DVD's subpictures where there is
                // no DVD to name them (a .mkv, a loose .vob), a DVB
                // broadcast's. None of them is carried, and until it was
                // said here a cut left them behind without a word -- the run
                // said "0 of 0 caption stream(s)" and the subtitles were gone.
                // A Blu-ray's PGS is carried (see `graphics`), and so is a
                // DVD's own (see `subpictures`); an ARIB caption is above.
                (ff::media::Type::Subtitle, id)
                    if !graphics.iter().any(|g| g.stream_index == s.index())
                        && !(id == ff::codec::Id::DVD_SUBTITLE && !subpictures.is_empty()) =>
                {
                    Some(DroppedStream {
                        pid: s.id(),
                        stream_index: s.index(),
                        what: "subtitle stream",
                    })
                }
                _ => None,
            }
        })
        .collect();
    dropped.extend(folded);

    // Everything else here is counted from where the file begins, so the
    // clock a TTML document's times are counted from is put on the same
    // footing now that that is known.
    for c in captions.iter_mut() {
        if c.format == TextFormat::Ttml {
            c.base -= start_time;
        }
    }

    // Read once, for both: whether two pictures of the table come too close
    // for the average's timeline, and how close they come.
    let (crowded, table_closest) = if kept_table && has_b_frames == 0 {
        crowded_in_table(&stream, frame_rate, base_rate)
    } else {
        (false, None)
    };
    // Nor where the rate the cut goes by is the declared one already, as an
    // MPEG-2 stream's is (`frame_rate`, above): a frame of it is what its
    // pictures come apart at, held ones or none.
    let holds = kept_table
        && has_b_frames > 0
        && base_rate > frame_rate * 1.0005
        && held_in_table(&stream, base_rate);
    let video = VideoInfo {
        chosen_by_size: input::pictures_chosen_by_size(&ictx),
        among_sizes: input::pictures_chosen_by_size(&ictx) || input::pictures_among_sizes(&ictx),
        stream_index,
        codec: codec.clone(),
        width,
        height,
        frame_rate,
        base_rate,
        has_b_frames,
        time_base,
        sample_aspect_ratio,
        framing,
        field_order,
        shape,
        pulldown: false, // the index source reports this, when it can
        // **The container can see one half of this for itself.** A recording
        // whose pictures average out faster than the rate it declares has
        // some of them closer together than that rate allows -- there is no
        // other way to arrive at the average -- and that is the half which
        // has to be known before a frame of the output is written, because it
        // decides how finely the output timeline is divided. The other half,
        // a recording that holds a picture longer than it says, only the walk
        // sees, and it says so when it has.
        //
        // **The margin is a hundredth of a percent, and it has to be.** A
        // recording of twenty-five minutes with ten fast pictures in it
        // averages 23.980 against a declared 23.976, which is two parts in
        // ten thousand; anything looser lets those ten pictures through, and
        // ten pictures with nowhere to go are ten pictures dropped. What a
        // margin that tight costs is a constant-rate recording whose two
        // figures disagree in the last place being called variable -- and
        // that costs nothing at all, because the timeline it then gets is
        // the same rate divided more finely, which lands every picture in
        // exactly the same place. The one answer that would be wrong is
        // taking an interlaced recording's field rate for its frame rate,
        // and that cannot arrive here: there the declared rate is twice the
        // average, not below it.
        //
        // **Nor is the other half always out of its reach.** A screen
        // recording holds a picture for as long as nothing on the screen
        // moved and sends thirty a second while something does: one made
        // here declares 30 and averages 4.7. Opened off an MP4's own table,
        // which never reads the pictures, it was not called variable, and
        // the output was divided into fields of the average -- 106 ms --
        // so the pictures of every stretch where the screen moved, 33 ms
        // apart, fell three to a field: 17 of 42 written, the rest "could
        // not be placed". Where the declared rate is more than twice the
        // average, some picture is closer to the next than a field of the
        // average, so that is called variable too. Not at twice: there the
        // declared rate is an interlaced recording's fields, and the margin
        // covers an average a container worked out a little short. Not where
        // the declared rate is the Matroska clock turned over (see
        // `base_rate`), which is a thousand whatever the pictures do. And
        // not on a program or transport stream: off the air one is walked,
        // which asks the pictures themselves, a disc's clip does not hold
        // pictures for seconds, and there a stream with 2:3 pulldown can
        // declare its fields beside an average of its film frames.
        //
        // **And where the table holds every picture, it can be asked
        // outright.** A phone's recording declares 60 and averages 57, so
        // neither rule above calls it variable, and here and there two of
        // its pictures are closer than a field of the average: see
        // [`crowded_in_table`].
        variable_rate: (base_rate > 0.0
            && (frame_rate > base_rate * 1.0001
                || (kept_table && !turned_over && base_rate > frame_rate * 2.02)))
            || crowded,
        closest: table_closest.unwrap_or(0.0),
        bit_rate: None,       // and this, when it read the pictures to find out
        // Read once, here, rather than hunted for in every packet: a
        // transport stream restates these in front of each entry point, so
        // libavformat has them before a packet has been asked for.
        vc1: matches!(codec.as_str(), "vc1" | "wmv3")
            .then(|| smartcut_vc1::Shape::read(&extradata))
            .flatten(),
        // Likewise, and for the same reason: whether a picture is a field is
        // one bit of it, and where that bit sits is in here.
        field_shape: bitstream::field_shape(&codec, &extradata, framing),
    };

    // Fields are not frames held for two.
    let holds = holds && !video.interlaced();
    let edit_keys = EditKeys::of(&ictx, &stream, start_time);
    let opens = opens_hidden(&ictx, &stream, start_time);
    let outline = Outline {
        path: path.to_string(),
        // On the same clock as everything else here. [`input::joins`] answers
        // on the demuxer's own, which a recording that does not begin at zero
        // -- a transport stream almost never does -- reads seconds later than
        // the times a cut is asked for. Left uncorrected, a seam was planned
        // that far into the stretch *after* it: the range before it asked to
        // re-encode pictures that belong to the next recording and cannot be
        // decoded from this one, so the last seconds of every stretch were
        // quietly lost, and where nothing at all in that window would decode
        // the cut stopped with "no pictures decoded". On one clip the error
        // was five seconds.
        //
        // **And on the same turn of the clock.** A table read from the bytes
        // decides for itself whether libavformat took 2^33 off a recording
        // that opens within its last minute before the clock turns over, and
        // where the first picture and the first unit libavformat met sit on
        // either side of that minute, the two disagreed: every seam was 26.5
        // hours away, and a file joined end to end whose first recording
        // began exactly a minute before the wrap could not be cut at all, not
        // even inside its first part. A seam a whole turn out is brought
        // back; see [`on_one_turn`] for the ones that are left alone.
        joins: input::joins(&input)
            .into_iter()
            .map(|s| restamp::Seam {
                time: on_one_turn(s.time - start_time),
                ends: on_one_turn(s.ends - start_time),
                ..s
            })
            .collect(),
        input,
        video,
        audio,
        audios,
        captions,
        graphics,
        subpictures,
        dropped,
        duration: if guessed.is_some() { 0.0 } else { duration },
        holds,
        edit_keys,
        opens,
        guessed,
        stated_end: read_as_end.map(|_| stated),
        start_time,
        chapters,
        byte_seekable,
        on_a_ts,
        // Filled by [`outline_with_head`] alone. See [`first_picture`].
        head: None,
    };
    Ok((outline, ictx))
}

/// A time from the start of a recording, `t`, brought onto the turn of the
/// 33-bit clock the start is on. See the joins in [`outline_of`].
///
/// **Only a time that cannot be on it is moved**: one before the start by
/// more than an hour, or within an hour of a whole turn after it -- where a
/// table and libavformat took the turn differently, the seam is a whole turn
/// out, and it is always after the start. A seam half a turn and more on is
/// an ordinary one: recordings joined end to end whose clocks leapt forwards
/// between them (kept, held) put their later seams 13 hours and more from
/// the start, and folded back by half a turn every cut of such a file before
/// that seam failed, the whole file with it.
fn on_one_turn(t: f64) -> f64 {
    const TURN: f64 = (1u64 << 33) as f64 / 90_000.0;
    const HOUR: f64 = 3600.0;
    if t > TURN - HOUR {
        t - TURN
    } else if t < -HOUR {
        t + TURN
    } else {
        t
    }
}

/// Where the material begins, read off the front of the file.
///
/// The walk's answer to this is `points[0]`, and this is the same picture;
/// what it saves is the walk. Everything the editor counts from the first
/// picture is out by the second or so a broadcast recording opens with until
/// somebody knows where that picture is -- the frame counter, the length of
/// the timeline, and the numbers in a mark file above all, which count
/// pictures from it. The walk is tens of seconds over a share; this is a
/// megabyte or two.
///
/// **The smallest presentation time among the key pictures at the front**,
/// rather than the first key picture to arrive: the list the walk builds is
/// sorted by presentation time, and on an open GOP the two are not always the
/// same packet. A second past the first of them is further than any reorder
/// goes.
///
/// Bounded at both ends, because the point of it is to be cheap: a stream
/// whose first key picture is further in than the limit says nothing rather
/// than reading on, and the window waits for the walk as it did before.
fn first_picture(ictx: &mut input::Demux, video: &VideoInfo, start_time: f64) -> Option<f64> {
    /// How far into the file to look for the first of them. Room for a
    /// Blu-ray's pictures, which are a megabyte apiece, where a broadcast
    /// recording opens on a sequence header inside the first one.
    const LIMIT: isize = 32 << 20;
    /// And how much further to read once one has been found, for the reorder.
    const REORDER: f64 = 1.0;
    /// What bounds it where the demuxer will not say which byte a packet came
    /// from -- a pipe, a stream.
    const PACKETS: u64 = 200_000;
    // From the head the walk reads ([`index`]'s own rule): a Matroska file
    // whose open lost the first cluster to a WebVTT block it could not parse
    // has its zero there now (see [`input::demux`]), and read on from the
    // open, the head was the next cluster's key picture -- two seconds in,
    // where the walk's first point is at 0.
    let url = unsafe {
        let u = (*ictx.as_ptr()).url;
        (!u.is_null()).then(|| std::ffi::CStr::from_ptr(u).to_string_lossy().into_owned())
    };
    //
    // And read so with the pictures alone, as the walk reads it: with the
    // WebVTT left on, its block in the first cluster threw that cluster away
    // again on the read after the seek, and where the cluster held the first
    // key picture (a cue opening it, the sound and an open GOP behind) the
    // head came out a GOP late -- 1.322 s where the walk says 0.321 -- and
    // the editor counted its frames and a mark file's numbers from there
    // until the walk landed. Only on that branch: the demuxer is dropped
    // after this, and every other recording is read as before.
    if url.is_some_and(|u| crate::sound::sought_at_head(ictx, &u)) {
        let target = crate::input::head_seek(ictx);
        ictx.seek(target, ..target).ok()?;
        input::keep_only(ictx, &[video.stream_index]);
    }
    let mut head: Option<f64> = None;
    let mut seen: u64 = 0;
    for (s, p) in ictx.read_packets() {
        seen += 1;
        if p.position() > LIMIT || seen > PACKETS {
            break;
        }
        if s.index() != video.stream_index || !p.is_key() {
            continue;
        }
        let Some(pts) = p
            .pts()
            .map(|t| t as f64 * video.time_base - start_time)
            .filter(|t| t.is_finite())
        else {
            continue;
        };
        match head {
            Some(t) if pts >= t + REORDER => break,
            Some(t) => head = Some(t.min(pts)),
            None => head = Some(pts),
        }
    }
    // The same floor the walk's points are given, and for the same reason:
    // rebasing by the container's start time puts the first picture a
    // fraction of a microsecond below zero where the two disagree in the last
    // bit. Left off, the head read as -3.3e-7 where the walk said 0, and a
    // mark put down on it was a mark the timeline had already closed over --
    // which is a keyframe list that reads five marks and shows four. See
    // [`scan_with`].
    head.map(|t| t.max(0.0))
}

/// How long the container says the recording is, in seconds; nought where
/// it will not say.
///
/// And nought where what it says is less than nothing. The figure is the
/// file's own word -- a Matroska `Duration` is a float the file writes, an
/// MP4's is a 64-bit count read as signed -- and a Matroska written with
/// -5000 there was handed on as a recording minus five seconds long.
pub(crate) fn container_duration(ictx: &input::Demux) -> f64 {
    let d = unsafe { (*ictx.as_ptr()).duration };
    if d == ff::ffi::AV_NOPTS_VALUE || d < 0 {
        0.0
    } else {
        d as f64 / ff::ffi::AV_TIME_BASE as f64
    }
}

/// [`container_duration`] as the outline takes it: less the start, where a
/// Matroska states where it ends rather than how long it lasts
/// ([`stated_end_length`]). For the readers that open a recording without
/// its outline -- a glimpse placed at a fraction of the length, the media
/// information -- so that they and the list agree on how long it is. Read
/// before `keep_only`, as [`container_start`] is.
pub(crate) fn container_length(ictx: &input::Demux, url: &str) -> f64 {
    let (stated, start) = (container_duration(ictx), container_start(ictx));
    stated_end_length(ictx, url, stated, start).unwrap_or(stated)
}

/// How long a Matroska file lasts where the `Duration` it states is where its
/// last block ends rather than a length -- `None` where it is a length, or
/// cannot be shown not to be.
///
/// **Two writers, two meanings, one element.** libavformat's muxer (ffmpeg,
/// and OBS and HandBrake through it) writes the largest end of a block, on
/// the file's own clock; mkvmerge writes the last block's end less the first
/// block's time. Opened, both are read as a length from the start. A file
/// whose clock starts at nought cannot tell them apart and needs nothing; one
/// that does not -- `ffmpeg -copyts -i rec.ts -c copy rec.mkv` keeps a
/// broadcast's clock, hours in -- was read as long again as its start: joined
/// whole, the reel ran that far past its last picture, a hole or a frozen
/// picture before the next one.
///
/// So the file is asked: where do the blocks at its end end? Where that is
/// the stated figure, the figure is an end, and the length is it less the
/// start; where it is the start plus the figure (mkvmerge, a linked part
/// whose clock goes on from the one before), it is a length and stands.
/// Asked only of a Matroska starting half a second or more in, which no
/// ordinary encode or remux does; nothing else pays the open and the read.
pub(crate) fn stated_end_length(ictx: &input::Demux, url: &str, stated: f64, start: f64) -> Option<f64> {
    /// A start below this is an encoder's delay, a frame or two, and the
    /// length is as near right either way as it always was.
    const LEAST_START: f64 = 0.5;
    if !(start >= LEAST_START && stated > start)
        || index::length_guessed(ictx)
        || !ictx.format().name().split(',').any(|n| n.trim() == "matroska")
    {
        return None;
    }
    // **Asked once a file, not once an open.** One open of a recording asks
    // this more than once (the outline, the scan), and where the last
    // cluster cannot be read the answer is a read of the whole file: a
    // 12.7 MB `-copyts` file with a damaged tail was read three times over
    // by one `--analyze`. The answer is the file's, so it is kept for as
    // long as the file is the same size and age -- and only where the read
    // came to an answer: one cut short (a share that went away, a stop) is
    // asked again next time.
    type Key = (String, u64, std::time::SystemTime, u64, u64);
    static ASKED: std::sync::Mutex<Vec<(Key, Option<f64>)>> = std::sync::Mutex::new(Vec::new());
    let key = std::fs::metadata(url)
        .ok()
        .and_then(|m| Some((url.to_string(), m.len(), m.modified().ok()?, stated.to_bits(), start.to_bits())));
    if let Some(key) = &key {
        if let Some(said) = ASKED.lock().ok().and_then(|a| a.iter().find(|(k, _)| k == key).map(|(_, s)| *s)) {
            return said;
        }
    }
    let said = stated_end_read(url, stated, start)?;
    if let (Some(key), Ok(mut asked)) = (key, ASKED.lock()) {
        // A few dozen files a session at most; the oldest go first.
        if asked.len() >= 64 {
            asked.remove(0);
        }
        asked.push((key, said));
    }
    said
}

/// [`stated_end_length`]'s read: `Some(answer)` where the file was read to
/// one, `None` where it could not be (not opened, the reads cut short).
fn stated_end_read(url: &str, stated: f64, start: f64) -> Option<Option<f64>> {
    let mut tail = input::demux(url).ok()?;
    // **Sought by time, past either end, and not by byte.** The last cue
    // at or before the later of the two ends is the last GOP whichever it
    // is, and the demuxer reads on from its cluster. A byte seek leaves the
    // Matroska demuxer resyncing from the last place it knew, the head:
    // the "tail" was the whole file, twice per open of a 47 MB recording.
    let past = ((start + stated) * ff::ffi::AV_TIME_BASE as f64).round() as i64;
    // SAFETY: the context is open and owned here; a sought read of it.
    let sought = unsafe { ff::ffi::av_seek_frame(tail.as_mut_ptr(), -1, past, ff::ffi::AVSEEK_FLAG_BACKWARD) >= 0 };
    /// Where the blocks read from here on end, on the file's own clock;
    /// `None` where none is read or the read fails.
    fn ends(ictx: &mut input::Demux) -> Option<f64> {
        let mut end = f64::NEG_INFINITY;
        let mut reading = ictx.read_packets();
        for (s, p) in reading.by_ref() {
            let Some(at) = p.pts().or(p.dts()) else { continue };
            end = end.max((at + p.duration().max(0)) as f64 * f64::from(s.time_base()));
        }
        (reading.finished().is_ok() && end.is_finite()).then_some(end)
    }
    // **Or from the head, where the last GOP gives nothing.** A last cue
    // whose cluster cannot be read -- one damaged sector over its start, or
    // a file with its cues in front cut short before it -- reads no block,
    // and the stated end was taken for a length again: a 24 s recording
    // called 7.5 hours, the next one joined that far on. Read whole, as
    // 0.9.12 did, only there.
    let end = match sought.then(|| ends(&mut tail)).flatten() {
        Some(end) => end,
        None => {
            drop(tail);
            ends(&mut input::demux(url).ok()?)?
        }
    };
    // Nearer the stated figure than the start plus it: an end.
    Some(((end - stated).abs() < start / 2.0).then_some(stated - start))
}

/// Where the pictures that are cut run, from the first to the end of the
/// last, in seconds rebased like [`AccessPoint::time`]: only where they are
/// the larger of a recording's video tracks ([`input::main_pictures`]'s
/// choice by size, or libav's where it ranked the larger first, as in every
/// fragmented `.mp4`: [`VideoInfo::among_sizes`]), which need not run as
/// long as the file. A screen share
/// that joins a webcam's recording at 8 seconds, or stops at 12 of 20: a
/// range asked for before it is written from its first picture, the sound
/// with it; one asked for past it has its sound written on with the last
/// picture held; and nothing said so. `None` for every other recording, and
/// where the end cannot be read.
///
/// The end is read: from the last entry point on, packets of that track,
/// which on a track that runs to the end is the last GOP, and where it
/// stopped early, until the other streams are ten seconds past it.
pub fn chosen_pictures_span(src: &Source) -> Option<(f64, f64)> {
    // Known from the open: every other recording is spared opening again.
    if !src.video.among_sizes {
        return None;
    }
    let key = src.points.first()?.time;
    let last = src.points.last()?.time;
    let mut ictx = input::demux(&src.input.url).ok()?;
    if !(input::pictures_chosen_by_size(&ictx) || input::pictures_among_sizes(&ictx)) {
        return None;
    }
    let index = src.video.stream_index;
    let tb = f64::from(ictx.stream(index)?.time_base());
    if !tb.is_finite() || tb <= 0.0 {
        return None;
    }
    // The first picture of the track, not its first entry point: every
    // broadcast opens on the tail of a GOP whose key went out before the
    // recording began, and that is no track starting late. Read from the
    // head up to the first entry point.
    let matroska = ictx.format().name().split(',').any(|n| n.trim() == "matroska");
    let mut first = key;
    {
        let mut reading = ictx.read_packets();
        for (s, p) in reading.by_ref() {
            if s.index() != index {
                continue;
            }
            let Some(at) = p.pts().or(p.dts()) else { continue };
            let t = at as f64 * tb - src.start_time;
            first = first.min(t);
            if t >= key {
                break;
            }
        }
    }
    // **A Matroska by the stream its cues are for**, which is the first
    // video and seldom the larger: sought by a track with no cue of its own
    // the demuxer read every cluster from the head to build one (9.5 MB of a
    // 160 MB file a run). A second before the last entry point is before
    // every packet of its GOP.
    let own = (index as i32, ((last + src.start_time) / tb).floor() as i64);
    let (by, from) = if matroska {
        // ...unless the first track's cues stop before that: where it is the
        // smaller and stops early, its last cue is its stop, and the demuxer
        // parsed every cluster from there to the end for a later one, then
        // read them again. There by the track's own cues (ffmpeg and mkvmerge
        // cue every video track), at its last entry point: what it parses on
        // is its last GOP. The cues are parsed by a first seek, to the head,
        // which costs only them.
        let near = ((last - 1.0 + src.start_time).max(0.0) * ff::ffi::AV_TIME_BASE as f64).floor() as i64;
        // SAFETY: the context is open and owned here; its streams are read.
        let own_cued = unsafe {
            let ctx = ictx.as_mut_ptr();
            let st = *(*ctx).streams.add(index);
            // Always: the read up to the first entry point has put that
            // stretch's keys in the index already, and those are no cues.
            let head = (src.start_time.max(0.0) * ff::ffi::AV_TIME_BASE as f64).floor() as i64;
            ff::ffi::av_seek_frame(ctx, -1, head, ff::ffi::AVSEEK_FLAG_BACKWARD);
            let d = ff::ffi::av_find_default_stream_index(ctx);
            let first_short = d >= 0 && d as usize != index && {
                let ds = *(*ctx).streams.add(d as usize);
                let n = ff::ffi::avformat_index_get_entries_count(ds);
                let e = if n > 0 { ff::ffi::avformat_index_get_entry(ds, n - 1) } else { std::ptr::null() };
                let dtb = f64::from((*ds).time_base.num) / f64::from((*ds).time_base.den.max(1));
                // Its last cue at or before where it is sought: parsed on.
                !e.is_null() && ((*e).timestamp as f64 * dtb) <= near as f64 / ff::ffi::AV_TIME_BASE as f64
            };
            first_short && ff::ffi::avformat_index_get_entries_count(st) > 0
        };
        if own_cued {
            own
        } else {
            (-1, near)
        }
    } else {
        own
    };
    // SAFETY: the context is open and owned here; a sought read of it.
    unsafe {
        if ff::ffi::av_seek_frame(ictx.as_mut_ptr(), by, from, ff::ffi::AVSEEK_FLAG_BACKWARD) < 0 {
            return None;
        }
    }
    /// How far the other streams are read past the track's last packet
    /// before it is taken to have stopped: far past any muxer's
    /// interleaving, and short of the rest of a file whose larger track
    /// stops minutes before its end (read to the end, a 155 MB recording
    /// whose screen share stopped at 400 of 600 s cost 38 MB a run).
    const STOPPED: f64 = 10.0;
    let mut end = f64::NEG_INFINITY;
    let mut stopped = false;
    // **Come there step by step, not leapt to.** A sound packet whose PES
    // time alone was hit by the reception reads 23 s on (one bit), and the
    // frames libav times from it after it with it; taken for the sound
    // having gone on, it said the pictures had stopped at the last one
    // read: a note on a recording that runs to its end. So each stream's
    // run of packets no more than a second apart, and where it began: a
    // stream counts only where its run began by the track's last packet.
    const STEP: f64 = 1.0;
    // **Unless the file says the track runs on.** A screen share captured
    // only where it changes holds one picture as long as nothing moves: a
    // gap of fifteen seconds after its last key read as a stop, and every
    // whole cut of a file whose pictures run to its end was said to keep
    // only sound after 105 s of 130. Where the track's own length
    // ([`input::lasts`]: a Matroska's DURATION tag, an MP4's track
    // duration) runs more than a second past what was read, the read goes on
    // to the end, as 0.9.12's did. The figure is taken as it is, not
    // rebased: a `-copyts` file's is an end on its own clock, too long here,
    // and only costs that read. Read to the end, a track that did stop is
    // found to all the same: the stop only spares the rest of the file.
    // A transport stream states no length of its own (libav fills one in
    // from the file's) and is read as before; so is every other container.
    let stated_run = if matroska || ictx.format().name().split(',').any(|n| n.trim() == "mp4") {
        input::lasts(&ictx, &ictx.stream(index)?)
    } else {
        None
    };
    let runs_on = |end: f64| stated_run.is_some_and(|run| run > end + STEP);
    let mut runs: Vec<Option<(f64, f64)>> = vec![None; ictx.nb_streams() as usize];
    let mut reading = ictx.read_packets();
    for (s, p) in reading.by_ref() {
        if s.index() != index {
            let Some(at) = p.dts().or(p.pts()) else { continue };
            let t = at as f64 * f64::from(s.time_base()) - src.start_time;
            let Some(run) = runs.get_mut(s.index()) else { continue };
            let from = match *run {
                Some((from, was)) if (t - was).abs() <= STEP => from,
                _ => t,
            };
            *run = Some((from, t));
            if end.is_finite() && t > end + STOPPED && from <= end + STEP && !runs_on(end) {
                stopped = true;
                break;
            }
            continue;
        }
        let Some(at) = p.pts().or(p.dts()) else { continue };
        end = end.max((at + p.duration().max(0)) as f64 * tb - src.start_time);
    }
    if (!stopped && reading.finished().is_err()) || !end.is_finite() || end <= first {
        return None;
    }
    Some((first, end))
}

/// A time as the notes below write it.
fn hms(t: f64) -> String {
    let ms = (t.max(0.0) * 1000.0).round() as i64;
    format!("{:02}:{:02}:{:02}.{:03}", ms / 3_600_000, (ms / 60_000) % 60, (ms / 1000) % 60, ms % 1000)
}

/// What to say of a file of sound alone whose `range`, the first of its
/// recording, opens well ahead of the recording's first picture: the sound is
/// written from that picture, as the cut with pictures has it
/// (`primed_from` and `joined_lead` in [`crate::sound`]). Every
/// broadcast sends up to a second and a bit of sound first, which is not worth
/// a line; a recorded call whose camera came on after five minutes lost those
/// five without one. `None` for a range that ends before the first picture,
/// whose sound is kept. Handed to the window too, which reads it back as it
/// does the one below.
pub fn sound_ahead_left_out(src: &Source, range: (f64, f64)) -> Option<String> {
    const WORTH_A_LINE: f64 = 2.0;
    let first = src.points.first()?.time;
    let (from, to) = range;
    if first - from <= WORTH_A_LINE || first >= to {
        return None;
    }
    // Only where there is sound to leave out: a recording that begins in the
    // middle of a long GOP and whose sound starts late as well was said to
    // have lost some, and so was a silent one joined on. A track whose start
    // libavformat does not state keeps its range as asked (`primed_from`).
    let starts = |ictx: &input::Demux| {
        let opens = |a: &AudioInfo| {
            let at = ictx.stream(a.stream_index)?.start_time();
            (at != ff::ffi::AV_NOPTS_VALUE).then_some(at as f64 * a.time_base - src.start_time)
        };
        src.audios.iter().filter_map(opens).reduce(f64::min)
    };
    let sound = input::demux(&src.input.url).ok().as_ref().and_then(starts);
    sound.is_some_and(|at| first - at > WORTH_A_LINE).then(|| {
        format!(
            "note: the recording's pictures begin at {}, so the sound of range {}-{} is written \
             from there, as a cut with pictures has it; the sound before it is left out",
            hms(first),
            hms(from),
            hms(to)
        )
    })
}

/// What to say of `ranges` that reach outside [`chosen_pictures_span`]: one
/// line for each, naming what it keeps. Empty where the pictures cut run
/// the whole file, or are not the larger of two tracks. Said by the CLI and handed to
/// the window with the run's other notes (`gui/src/i18n.js` reads it back).
pub fn ranges_past_the_pictures(src: &Source, ranges: &[(f64, f64)]) -> Vec<String> {
    let Some((first, last)) = chosen_pictures_span(src) else {
        return Vec::new();
    };
    // A GOP's worth of slack is too much (a range asked for to the end of a
    // file with seconds of sound after the pictures is an ordinary one); a
    // frame's too little for a clock a container rounds to the millisecond.
    const SLACK: f64 = 0.5;
    ranges
        .iter()
        .filter_map(|&(start, end)| {
            let end = if src.duration > 0.0 { end.min(src.duration) } else { end };
            if !(start < first - SLACK || end > last + SLACK) {
                return None;
            }
            let (from, to) = (start.max(first), end.min(last));
            // **Only the head is cut to the pictures.** Before them the sound
            // goes with them; after the last one the cut writes the sound on
            // to the range's end, the last picture held, as at the end of
            // any recording whose sound outlasts its pictures. Said as
            // "keeps 9-12" of a range 9-16 of a screen share that stopped at
            // 12, a file of seven seconds of sound was called three.
            let kept = if end > last + SLACK && !src.audios.is_empty() {
                if to > from {
                    format!("keeps pictures {}-{} and sound {}-{}", hms(from), hms(to), hms(from), hms(end))
                } else {
                    format!("keeps no pictures of its own, only sound {}-{}", hms(from), hms(end))
                }
            } else if to > from && end > last + SLACK {
                // Past the last picture with no sound kept: those pictures,
                // and how long the last stays up is not said, as below -- a
                // cut of its own ends on it, a join reel holds it to the
                // range's end before the next recording (a range 0-20 of a
                // share that stopped at 12, joined, is 20 s long).
                format!("keeps pictures {}-{}", hms(from), hms(to))
            } else if to > from {
                format!("keeps {}-{}", hms(from), hms(to))
            } else if start >= last {
                // Wholly past the last picture with no sound kept: the cut
                // still writes that picture, once (a range 15-18 of a share
                // that stopped at 12, its sound off). Not nothing. How long
                // it stays up is not said: a frame in a cut of its own, until
                // the next recording where one is joined after it.
                "keeps only the last picture".to_string()
            } else {
                "keeps nothing".to_string()
            };
            Some(format!(
                "note: the pictures cut ({}x{}, the larger of the recording's video tracks) run only from {} to {}, so range {}-{} {kept}",
                src.video.width,
                src.video.height,
                hms(first),
                hms(last),
                hms(start),
                hms(end)
            ))
        })
        .collect()
}

/// Where the container's clock starts, in seconds: what every time in the
/// program is rebased by.
///
/// libav says it as its earliest stream's start rounded to the microsecond.
/// Where that stream's own start is a picture's -- a Blu-ray's clips open on
/// one -- the rounding put the first picture a fraction of a microsecond
/// below zero: -4.4e-7 on a 90 kHz clock starting at 76505. The editor took a
/// picture there for one outside the timeline, and one frame back from the
/// first frame went forward a GOP. So the stream's own figure, where it is
/// the one that was rounded.
pub(crate) fn container_start(ictx: &input::Demux) -> f64 {
    let s = unsafe { (*ictx.as_ptr()).start_time };
    if s == ff::ffi::AV_NOPTS_VALUE {
        return 0.0;
    }
    let rounded = s as f64 / ff::ffi::AV_TIME_BASE as f64;
    ictx.streams()
        .filter_map(|st| {
            let at = st.start_time();
            (at != ff::ffi::AV_NOPTS_VALUE).then(|| at as f64 * f64::from(st.time_base()))
        })
        // Half a microsecond is the most the rounding moves a start, and it
        // moves one that far exactly: a 48 kHz or 12800 Hz clock can start on
        // the half, and the sum above lands a hair past it as often as not.
        // Missed there, a picture came out at -5e-7 as before. Any window
        // holding the earliest stream gives the same answer.
        .filter(|at| at.is_finite() && (at - rounded).abs() <= 0.5e-6 + 1e-9)
        .min_by(f64::total_cmp)
        .unwrap_or(rounded)
}

/// Whether a container's own table of its pictures puts any two of them
/// closer together than half a frame of `frame_rate`, the average.
///
/// **That is the one gap the constant-rate timeline cannot hold.** It is
/// divided into fields of the average, and each picture goes to the field
/// nearest its own time; two pictures less than a field apart can round to
/// the same one, and the second is then left out. A phone records at the
/// rate the light allows and stamps each picture when it came, so one that
/// declares 60 and averages 57 has here and there two pictures 8.3 ms
/// apart against fields of 8.8: measured on an Android recording with two
/// such gaps in fifteen minutes, `--keep 449.22-456` copied 391 of its 392
/// pictures and verify failed it. Neither of the other two answers sees
/// that recording: its declared rate is above the average by 5% rather
/// than twice, and a table is not walked. The walk asks the same question
/// of the pictures it reads (see [`index::varies`]).
///
/// One gap is enough, where the walk wants four. A gap that short is not a
/// fault a constant-rate recording has -- the walk measured none in 47,971
/// broadcast and disc pictures -- and what a false answer costs is a finer
/// division of the same timeline, which places every picture where it was;
/// a true one missed costs the picture.
///
/// Read off the table libavformat already holds, which for an MP4 or a
/// QuickTime file is every sample, in decode order. So only where nothing is
/// reordered: with B pictures the decode times are spaced however the muxer
/// liked, and say nothing about when the pictures are shown. A container
/// whose table holds only its key pictures -- Matroska's cues, an FLV's --
/// has no gap that short to find, and answers no.
///
/// **Nor is a phone that holds its pictures, declaring the rate they come
/// at.** An Android phone declares 60 and records at it while the light
/// allows, holding a picture for a thirtieth now and then where it does
/// not, so it averages 56.5: no two of its pictures are closer than a
/// field of that, and its declared rate is not twice its average. Taken at
/// the average's rate, a frame of it is 17.7 ms where its pictures are
/// 16.7 apart, so a bound a frame past OUT took the picture after OUT as
/// well -- キープ kept one picture more than was selected, ✂ took one more
/// out. So the table is asked that too: its pictures come at the declared
/// rate (the closest two no further apart than a frame of it, give or take
/// a muxer's rounding), one of them is up for more than one and a half of
/// that rate's frames, and on the whole they come further apart than it by
/// more than a thousandth -- the share of a frame a bound is rounded to,
/// so that past it, the average's frame reaches the next picture. A
/// constant-rate recording is none of these: its gaps are the declared
/// rate's, and so is their mean; a dashcam whose clock runs a little slow
/// of the rate it declares comes further apart on the whole, but never
/// holds a picture; and the last sample's length, the one a muxer guesses,
/// is not a gap between two pictures and is not counted. Measured on 2,746
/// MP4 recordings here (broadcast remuxes, dashcams, cameras, edits,
/// phones), this calls 24 more variable, every one a phone's with pictures
/// held for two to six frames.
///
/// Answers how close the two closest came as well, where it counted enough
/// gaps to answer at all: see [`VideoInfo::closest`].
fn crowded_in_table(stream: &ff::format::stream::Stream, frame_rate: f64, base_rate: f64) -> (bool, Option<f64>) {
    /// As many gaps as the walk wants before it asks at all.
    const ENOUGH: usize = 32;
    let tick = f64::from(stream.time_base());
    if !(frame_rate.is_finite() && frame_rate > 0.0 && tick.is_finite() && tick > 0.0) {
        return (false, None);
    }
    let half = 0.5 / frame_rate;
    let (mut counted, mut crowded, mut last) = (0usize, false, None::<i64>);
    let mut closest = f64::INFINITY;
    let (mut spanned, mut longest) = (0.0, 0.0_f64);
    unsafe {
        let st = stream.as_ptr() as *mut ff::ffi::AVStream;
        let n = ff::ffi::avformat_index_get_entries_count(st);
        for i in 0..n {
            let e = ff::ffi::avformat_index_get_entry(st, i);
            // A picture an edit list hides is not shown, so not placed.
            if e.is_null() || (*e).flags() & ff::ffi::AVINDEX_DISCARD_FRAME != 0 {
                continue;
            }
            let at = (*e).timestamp;
            if let Some(before) = last {
                let gap = at.saturating_sub(before) as f64 * tick;
                if gap > 0.0 {
                    counted += 1;
                    crowded |= gap < half;
                    closest = closest.min(gap);
                    spanned += gap;
                    longest = longest.max(gap);
                }
            }
            last = Some(at);
        }
    }
    let enough = counted >= ENOUGH;
    // Held: at the declared rate where they come, one of them up for more
    // than one and a half of its frames, and further apart than it on the
    // whole by more than the thousandth of a frame the cut rounds a bound
    // to. See above.
    let held = base_rate.is_finite()
        && base_rate > 0.0
        && base_rate < 1000.0
        && closest < 1.03 / base_rate
        && longest > 1.5 / base_rate
        && spanned / counted.max(1) as f64 > 1.001 / base_rate;
    ((crowded || held) && enough, (enough && closest.is_finite()).then_some(closest))
}

/// [`crowded_in_table`]'s second question, of a recording with B pictures:
/// whether its table shows pictures held at a declared rate they otherwise
/// keep to.
///
/// **Only that question.** The table's times are decode times, and how close
/// two of those come says nothing about the pictures. But an encoder's decode
/// times are its pictures' own times a few places late, so a hold is in them
/// as it is in the pictures: of a 30p `.mp4` with two long holds, 26.1 on the
/// average, the walk found 2 long gaps in 207, under the share it wants, and
/// each cut in the editor ran a frame of the average past OUT and took the
/// next picture too. And one that averages less than a hundredth under its
/// declared rate is not walked at all.
///
/// A muxer that makes its decode times up spaces them evenly, and answers no.
/// So the bar is higher than there: nearly every gap is the declared rate's
/// frame, none is shorter than half of it, and the longest is past
/// [`index`]'s own 1.75, so that no pulldown is a hold.
fn held_in_table(stream: &ff::format::stream::Stream, base_rate: f64) -> bool {
    let tick = f64::from(stream.time_base());
    let mut gaps = Vec::new();
    let mut last = None::<i64>;
    unsafe {
        let st = stream.as_ptr() as *mut ff::ffi::AVStream;
        for i in 0..ff::ffi::avformat_index_get_entries_count(st) {
            let e = ff::ffi::avformat_index_get_entry(st, i);
            // Nor across a picture an edit list hides: in decode order those
            // stand in among the shown ones, and passed over, a constant
            // recording trimmed without re-encoding looked held there.
            if e.is_null() || (*e).flags() & ff::ffi::AVINDEX_DISCARD_FRAME != 0 {
                last = None;
                continue;
            }
            let at = (*e).timestamp;
            if let Some(before) = last {
                gaps.push(at.saturating_sub(before) as f64 * tick);
            }
            last = Some(at);
        }
    }
    holds_at(&gaps, base_rate)
}

/// [`held_in_table`]'s rule, on the gaps between decode times in seconds.
fn holds_at(gaps: &[f64], base_rate: f64) -> bool {
    const ENOUGH: usize = 32;
    if gaps.len() < ENOUGH || !(base_rate.is_finite() && base_rate > 0.0 && base_rate < 1000.0) {
        return false;
    }
    let of = |g: f64| g * base_rate;
    let even = gaps.iter().filter(|&&g| (of(g) - 1.0).abs() < 0.05).count();
    even * 4 >= gaps.len() * 3
        && gaps.iter().all(|&g| of(g) > 0.5)
        && gaps.iter().any(|&g| of(g) > 1.75)
        && of(gaps.iter().sum::<f64>()) / gaps.len() as f64 > 1.001
}

/// How far ahead of the first picture an MP4 shows a key picture stands that
/// its edit list hides, at the least: half the shortest a picture is up, by
/// the average's frame `fd`, the declared rate, and the `closest` two pictures
/// measured (nought where none were).
fn hidden_ahead(fd: f64, base_rate: f64, closest: f64) -> f64 {
    let declared = if base_rate > 0.0 && base_rate <= 240.0 { 1.0 / base_rate } else { fd };
    let closest = if closest > 0.0 { closest } else { fd };
    (fd.min(declared).min(closest) / 2.0).max(1e-3)
}

/// Whether an MP4's edit list says this picture is decoded and not shown.
pub(crate) fn hidden_by_edit(packet: &ff::Packet) -> bool {
    use ff::packet::Ref;
    unsafe { (*packet.as_ptr()).flags & ff::ffi::AV_PKT_FLAG_DISCARD != 0 }
}

/// When the first picture shown is, from the start of the recording, of an MP4
/// whose edit list hides the ones its table begins with, and the bytes of the
/// key pictures among those. `None` of any other.
fn opens_hidden(
    ictx: &ff::format::context::Input,
    stream: &ff::format::stream::Stream,
    start_time: f64,
) -> Option<(f64, Vec<i64>)> {
    if !ictx.format().name().split(',').any(|n| n.trim() == "mov") {
        return None;
    }
    let (mut hidden, mut keys) = (0, Vec::new());
    unsafe {
        let st = stream.as_ptr() as *mut ff::ffi::AVStream;
        loop {
            let e = ff::ffi::avformat_index_get_entry(st, hidden);
            if e.is_null() || (*e).flags() & ff::ffi::AVINDEX_DISCARD_FRAME == 0 {
                break;
            }
            if (*e).flags() & ff::ffi::AVINDEX_KEYFRAME != 0 {
                keys.push((*e).pos);
            }
            hidden += 1;
        }
    }
    // libavformat's own, which it takes off the edits.
    let at = stream.start_time();
    (hidden > 0 && at != ff::ffi::AV_NOPTS_VALUE)
        .then(|| (at as f64 * f64::from(stream.time_base()) - start_time, keys))
}

/// The key pictures of an MP4 whose edit list hides pictures between shown
/// ones or after them, in the order of its table.
///
/// **Two pieces of a recording put together without re-encoding** -- a clip
/// trimmed in the middle by a program that leaves the pictures alone -- are
/// one track and two edits. libavformat hands over the pictures of the first
/// up to the key picture after its end, then those of the second from the key
/// picture before its start, and flags the ones neither shows. Their times run
/// over the shown ones': the first's hidden tail is stamped into the second,
/// the second's hidden head into the first. Taken for the recording's own, a
/// hidden key picture was an entry point where none is, and a copy across the
/// edit wrote every hidden picture (218 written for 172 of a whole file, 81 of
/// them out of place), or stopped at "passed without being met".
///
/// **And of one that hides its last pictures**, a clip trimmed at its end the
/// same way: a copy to the end of the file wrote them all. One picture there
/// is left as it always was: a muxer that gives the last picture no length
/// hides it by accident.
///
/// Pictures hidden only at the head are not this: see the pre-roll in
/// [`assemble`].
pub(crate) struct EditKeys {
    keys: Vec<EditKey>,
    /// How many edits follow a hidden stretch.
    count: usize,
    /// Whether the file ends in hidden pictures.
    ends_hidden: bool,
    /// The most pictures hidden in a row between shown ones, over which the
    /// table's times go back.
    longest: usize,
}

struct EditKey {
    /// Decode time, from the start of the recording.
    at: f64,
    pos: i64,
    /// How many hidden stretches come before it.
    part: usize,
    /// In one.
    hidden: bool,
}

impl EditKeys {
    fn of(
        ictx: &ff::format::context::Input,
        stream: &ff::format::stream::Stream,
        start_time: f64,
    ) -> Option<EditKeys> {
        if !ictx.format().name().split(',').any(|n| n.trim() == "mov") {
            return None;
        }
        let tick = f64::from(stream.time_base());
        let mut found = EditKeys { keys: Vec::new(), count: 0, ends_hidden: false, longest: 0 };
        // Since the last shown picture: how many, and from which key on.
        let (mut run, mut from) = (0, 0);
        let mut last = i64::MIN;
        let mut shown = false;
        // Hidden since the last key picture, once one was shown, and shown
        // since the last hidden one.
        let (mut late, mut on) = (0, 0);
        unsafe {
            let st = stream.as_ptr() as *mut ff::ffi::AVStream;
            for i in 0..ff::ffi::avformat_index_get_entries_count(st) {
                let e = ff::ffi::avformat_index_get_entry(st, i);
                if e.is_null() {
                    continue;
                }
                if (*e).flags() & ff::ffi::AVINDEX_DISCARD_FRAME != 0 {
                    if run == 0 {
                        from = found.keys.len();
                    }
                    run += 1;
                    late += usize::from(shown);
                    on = 0;
                } else {
                    // More than any stream shows ahead of one decoded before
                    // them: what was hidden was among the first pictures of
                    // the edit, not its last. A clip that opens on an open
                    // GOP's key picture hides its leading ones, and one no
                    // longer than that GOP was taken to end hidden.
                    on += 1;
                    if on > 16 {
                        late = 0;
                    }
                    // Among an edit's first pictures and its last ones a few
                    // are hidden for the order they are decoded in, with no
                    // key picture of theirs: no edit begins there, unless the
                    // file ended in them, and the times go back.
                    if shown && run > 0 && (found.keys.len() > from || (*e).timestamp <= last) {
                        found.keys[from..].iter_mut().for_each(|k| k.hidden = true);
                        found.count += 1;
                        found.longest = found.longest.max(run);
                    }
                    run = 0;
                    shown = true;
                }
                last = (*e).timestamp;
                if (*e).flags() & ff::ffi::AVINDEX_KEYFRAME != 0 {
                    late = usize::from(run > 0 && shown);
                    found.keys.push(EditKey {
                        at: (*e).timestamp as f64 * tick - start_time,
                        pos: (*e).pos,
                        part: found.count,
                        hidden: false,
                    });
                }
            }
        }
        if shown && run > 1 {
            found.keys[from..].iter_mut().for_each(|k| k.hidden = true);
        }
        found.ends_hidden = shown && (run > 1 || late > 1);
        (found.count > 0 || found.ends_hidden).then_some(found)
    }

    /// Takes away the points no copy can start on -- the hidden key pictures,
    /// and those of an edit that come before the last of the hidden ones ahead
    /// of it, which a copy reads past on its way there and takes for having
    /// missed its own -- and answers, for each edit that is left, how many
    /// points stand from it on.
    fn take_hidden(&self, points: &mut Vec<AccessPoint>, fd: f64) -> Vec<usize> {
        // By the byte, which is the same picture's however it is timed; one
        // shown in one edit and hidden in the next has two points there, in
        // the same order as the table's.
        let mut of: std::collections::HashMap<i64, Vec<&EditKey>> = Default::default();
        for k in &self.keys {
            of.entry(k.pos).or_default().push(k);
        }
        of.values_mut().for_each(|v| v.sort_by(|a, b| a.at.total_cmp(&b.at)));
        let mut held: std::collections::HashMap<i64, usize> = Default::default();
        for p in points.iter() {
            *held.entry(p.pos).or_default() += 1;
        }
        let mut met: std::collections::HashMap<i64, usize> = Default::default();
        let nearest = |keys: &mut dyn Iterator<Item = &EditKey>, t: f64| {
            keys.min_by(|a, b| (a.at - t).abs().total_cmp(&(b.at - t).abs()))
                .map(|k| (k.part, k.hidden))
        };
        let placed: Vec<Option<(usize, bool)>> = points
            .iter()
            .map(|p| match of.get(&p.pos) {
                Some(same) if same.len() == held[&p.pos] => {
                    let n = met.entry(p.pos).or_default();
                    *n += 1;
                    same.get(*n - 1).map(|k| (k.part, k.hidden))
                }
                Some(same) => nearest(&mut same.iter().copied(), p.time),
                None => nearest(&mut self.keys.iter(), p.time),
            })
            .collect();
        // The latest a hidden key picture is stamped, up to each edit.
        let mut latest = vec![f64::NEG_INFINITY; self.count + 2];
        for (p, at) in points.iter().zip(&placed) {
            if let Some((part, true)) = at {
                latest[part + 1] = latest[part + 1].max(p.time);
            }
        }
        for n in 1..latest.len() {
            latest[n] = latest[n].max(latest[n - 1]);
        }
        let mut parts = Vec::new();
        let mut at = placed.iter();
        points.retain(|p| {
            let Some(&(part, hidden)) = at.next().and_then(|a| a.as_ref()) else {
                return true;
            };
            // Nor one stamped as the last of them is, to the frame: a clip
            // split in two with nothing taken out has the key picture after
            // the split in both edits, hidden in the first, and the copy
            // began on that one (89 pictures out of place, the sound 0.7 s).
            let keep = !hidden && p.time > latest[part] + fd / 2.0;
            if keep {
                parts.push(part);
            }
            keep
        });
        let mut after: Vec<usize> =
            (1..=self.count).map(|n| parts.iter().filter(|&&p| p >= n).count()).collect();
        if self.ends_hidden {
            after.push(0);
        }
        after.dedup();
        after
    }
}

/// How fast the first pictures of a recording come, for one that states no
/// rate at all: their count over the time they span, presentation order.
///
/// Asked only where neither the average nor the declared rate could be had
/// (see `frame_rate` in [`outline_of`]): a Matroska or WebM written with no
/// default duration whose clock is too coarse for libavformat to settle on a
/// rate -- a phone's variable-rate recording cut to .mkv here, or a constant
/// 90 or 144 a second. Read on a demuxer of its own, so the one the index is
/// handed starts where it did. `None` where too little arrives to divide.
fn measured_rate(url: &str, stream_index: usize) -> Option<f64> {
    /// A few seconds of anything: enough that a held picture or two moves
    /// the answer by a percent, not by half.
    const PICTURES: usize = 240;
    /// And no further in than this, whatever arrives: a stream whose
    /// pictures are few and far between is not to be read to its end.
    const PACKETS: usize = 20_000;
    let mut ictx = crate::input::demux(url).ok()?;
    // From the head as the cut reads it, sought only where the open has lost
    // some of it (a Matroska file with a WebVTT block libavformat cannot
    // parse); see [`crate::sound::sought_at_head`]. Before the discards, as
    // there.
    if crate::sound::sought_at_head(&ictx, url) {
        let target = crate::input::head_seek(&ictx);
        let _ = ictx.seek(target, ..target);
    }
    crate::input::keep_only(&mut ictx, &[stream_index]);
    let mut shown: Vec<i64> = Vec::with_capacity(PICTURES);
    let mut tick = 0.0;
    for (n, (s, p)) in ictx.read_packets().enumerate() {
        if n >= PACKETS || shown.len() >= PICTURES {
            break;
        }
        if s.index() != stream_index {
            continue;
        }
        tick = f64::from(s.time_base());
        if let Some(at) = p.pts() {
            shown.push(at);
        }
    }
    shown.sort_unstable();
    shown.dedup();
    let rate = rate_of(&shown, tick)?;
    (rate.is_finite() && rate > 0.0 && rate <= 1000.0).then_some(rate)
}

/// How fast the pictures of a slow transport stream come: one over the usual
/// gap between the first few shown. For a slide show, whose few pictures
/// [`measured_rate`] cannot divide (it leaves out the last ones read, which
/// may not be the last shown); a gap is a gap, wherever it falls in the
/// order. `None` where fewer than three pictures arrive.
fn slow_rate(url: &str, stream_index: usize) -> Option<f64> {
    const PACKETS: usize = 20_000;
    let mut ictx = crate::input::demux(url).ok()?;
    crate::input::keep_only(&mut ictx, &[stream_index]);
    let mut shown: Vec<i64> = Vec::new();
    let mut tick = 0.0;
    for (n, (s, p)) in ictx.read_packets().enumerate() {
        if n >= PACKETS || shown.len() >= 64 {
            break;
        }
        if s.index() == stream_index {
            tick = f64::from(s.time_base());
            shown.extend(p.pts());
        }
    }
    shown.sort_unstable();
    shown.dedup();
    let mut gaps: Vec<i64> = shown.windows(2).map(|w| w[1] - w[0]).collect();
    if gaps.len() < 2 || !tick.is_finite() || tick <= 0.0 {
        return None;
    }
    gaps.sort_unstable();
    let rate = 1.0 / (gaps[gaps.len() / 2] as f64 * tick);
    (rate.is_finite() && rate > 0.0).then_some(rate)
}

/// The rate of pictures shown at `shown` (sorted, in ticks of `tick`
/// seconds), as [`measured_rate`] reads it.
///
/// **The last few read are not the last few shown.** Packets arrive in the
/// order they are decoded, so where the reading stopped a picture shown
/// before the last one read may not have arrived yet, and the span counted
/// over them has a hole in it: a constant 90 a second came to 87. The
/// pictures within reordering distance of the end are left out.
///
/// **And a rate a clock this coarse cannot tell from a round one is the
/// round one.** Each end is rounded to the tick, so the span is good to a
/// tick and a half and no better; 144 a second measured over a millisecond
/// clock came to 144.07, and a timeline on that slid a picture's width in
/// a few seconds. Where a whole rate, or a whole one over 1.001, is inside
/// what the rounding allows, that is the rate.
fn rate_of(shown: &[i64], tick: f64) -> Option<f64> {
    /// Further than any decoder reorders.
    const REORDER: usize = 16;
    let shown = &shown[..shown.len().saturating_sub(REORDER)];
    if shown.len() < 3 || !tick.is_finite() || tick <= 0.0 {
        return None;
    }
    let span = (shown[shown.len() - 1] - shown[0]) as f64 * tick;
    let rate = (shown.len() - 1) as f64 / span;
    if !rate.is_finite() || rate <= 0.0 {
        return None;
    }
    let slack = 1.5 * tick / span;
    [rate.round(), (rate * 1.001).round() / 1.001]
        .into_iter()
        .filter(|r| *r > 0.0 && ((rate - r) / r).abs() <= slack)
        .min_by(|a, b| (rate - a).abs().total_cmp(&(rate - b).abs()))
        .or(Some(rate))
}

/// What the container calls a stream's codec, for one libav has no name for:
/// a four-character code, or on a transport stream (`on_a_ts`) the stream
/// type its map states. `None` where it says neither (a Matroska).
fn codec_tag(params: &ff::codec::Parameters, on_a_ts: bool) -> Option<String> {
    // SAFETY: the parameters belong to a stream still open.
    let tag = unsafe { (*params.as_ptr()).codec_tag };
    let code = tag.to_le_bytes();
    if tag == 0 {
        None
    } else if on_a_ts {
        Some(format!("stream type 0x{tag:02x}"))
    } else if code.iter().all(|b| b.is_ascii_graphic() || *b == b' ') {
        Some(String::from_utf8_lossy(&code).trim_end().to_string())
    } else {
        Some(format!("0x{tag:08x}"))
    }
}

/// One of libav's colour enums read as the int it is. The three colour fields
/// come from the stream as it was written -- an MPEG-2 sequence display
/// extension's 8-bit values are stored unchecked -- and a Rust enum holding a
/// value it has no variant for is undefined behaviour, even just to copy.
///
/// # Safety
/// `field` must point to a readable C enum field, which is an `int`.
pub(crate) unsafe fn raw_enum<T>(field: *const T) -> i32 {
    debug_assert_eq!(std::mem::size_of::<T>(), 4);
    unsafe { field.cast::<i32>().read() }
}

/// A tag's value as text. Not `DictionaryRef::get`, which hands the bytes
/// back as a `str` without checking them: a tag holds whatever the file
/// wrote -- an ISO 639 descriptor's three bytes are copied as they are, an
/// AVI's title is in the writer's own code page -- and a `str` that is not
/// UTF-8 is undefined behaviour the moment it is looked at.
pub(crate) fn tag(dict: &ff::DictionaryRef, key: &str) -> Option<String> {
    let key = std::ffi::CString::new(key).ok()?;
    unsafe {
        let e = ff::ffi::av_dict_get(dict.as_ptr(), key.as_ptr(), std::ptr::null(), 0);
        if e.is_null() || (*e).value.is_null() {
            return None;
        }
        Some(String::from_utf8_lossy(std::ffi::CStr::from_ptr((*e).value).to_bytes()).into_owned())
    }
}

/// [`raw_enum`]'s other half: set one of those fields to an int as it is.
///
/// # Safety
/// `field` must point to a writable C enum field, which is an `int`.
pub(crate) unsafe fn set_raw_enum<T>(field: *mut T, value: i32) {
    debug_assert_eq!(std::mem::size_of::<T>(), 4);
    unsafe { field.cast::<i32>().write(value) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// DivX's user data says packed B pictures with a `p` after the build,
    /// in either of the two spellings libavcodec reads; nothing else does.
    #[test]
    fn packed_b_pictures_are_read_off_the_user_data() {
        let vol = b"\0\0\x01\xb0\xf5\0\0\x01\xb2";
        assert!(packed_b(&[&vol[..], b"DivX503b1393p"].concat()));
        assert!(packed_b(&[&vol[..], b"DivX999Build123p\0\0\x01\xb2XviD0069"].concat()));
        assert!(!packed_b(&[&vol[..], b"DivX503b1393"].concat()));
        assert!(!packed_b(&[&vol[..], b"DivX503b1393\0\0\x01\xb2XviD0069"].concat()));
        assert!(!packed_b(&[&vol[..], b"XviD0069"].concat()));
        assert!(!packed_b(b"DivXbp DivX5bp DivX"));
    }

    /// A constant rate on a millisecond clock is read as that rate: 90, 144
    /// and 59.94 a second, each timestamp rounded to the millisecond as a
    /// Matroska writes it.
    #[test]
    fn a_rate_measured_on_a_millisecond_clock_is_the_round_one() {
        let ms = |rate: f64, n: usize| -> Vec<i64> {
            (0..n).map(|i| (i as f64 * 1000.0 / rate).round() as i64).collect()
        };
        assert_eq!(rate_of(&ms(90.0, 240), 0.001), Some(90.0));
        assert_eq!(rate_of(&ms(144.0, 240), 0.001), Some(144.0));
        let r = rate_of(&ms(60000.0 / 1001.0, 240), 0.001).unwrap();
        assert!((r - 60000.0 / 1001.0).abs() < 1e-9, "{r}");
        // A rate that is nothing round is left as it was measured.
        let r = rate_of(&ms(56.29, 240), 0.001).unwrap();
        assert!((r - 56.29).abs() < 0.05 && r != 56.0, "{r}");
        // Too few to divide.
        assert_eq!(rate_of(&ms(30.0, 18), 0.001), None);
    }

    /// The three text streams, told apart by what a recording's own map says
    /// about them -- the tags and descriptors here are the ones read off a
    /// high definition broadcast and a 4K recorder's disc.
    #[test]
    fn tells_the_text_streams_apart() {
        // A high definition broadcast: captions and crawl, both ARIB.
        assert_eq!(
            text_stream(Some(0x30), Some(0x0008), true),
            Some((TextKind::Caption, TextFormat::Arib))
        );
        assert_eq!(
            text_stream(Some(0x38), Some(0x0008), false),
            Some((TextKind::Superimpose, TextFormat::Arib))
        );
        // A 4K recording: the captions' own tag, no data component
        // descriptor, and libav with no name for it.
        assert_eq!(
            text_stream(Some(0x30), None, false),
            Some((TextKind::Caption, TextFormat::Ttml))
        );
        // A recording that adds its caption stream to the map after the
        // opening, which libav finds for itself.
        assert_eq!(
            text_stream(None, None, true),
            Some((TextKind::Caption, TextFormat::Arib))
        );
        // The data broadcast, which is neither and is not carried.
        assert_eq!(text_stream(Some(0x40), None, false), None);
        assert_eq!(text_stream(None, None, false), None);
    }

    fn sound(stream_index: usize, pid: i32, codec: &str, channels: u16) -> AudioInfo {
        AudioInfo {
            stream_index,
            pid,
            language: None,
            codec: codec.to_string(),
            sample_rate: 48_000,
            channels,
            bits: 16,
            time_base: 1.0 / 90_000.0,
            bit_rate: None,
            said: None,
        }
    }

    #[test]
    fn a_blu_rays_lossless_sound_is_one_track_and_not_two() {
        // What libavformat hands over for a disc with a 5.1 and a stereo
        // TrueHD track: each is the MLP itself and the AC-3 core folded
        // inside it, split into two streams carrying the one PID.
        let handed = vec![
            sound(1, 0x1100, "truehd", 6),
            sound(2, 0x1100, "ac3", 6),
            sound(3, 0x1101, "truehd", 2),
            sound(4, 0x1101, "ac3", 2),
        ];
        let (kept, folded) = one_track_per_pid(handed.clone(), true);
        // The track the programme map named, which is the one the disc
        // advertises and the one worth keeping.
        assert_eq!(
            kept.iter().map(|a| a.stream_index).collect::<Vec<_>>(),
            [1, 3]
        );
        assert!(kept.iter().all(|a| a.codec == "truehd"));
        // And what went, said out loud rather than dropped in silence.
        assert_eq!(
            folded.iter().map(|d| d.pid).collect::<Vec<_>>(),
            [0x1100, 0x1101]
        );
        assert!(folded.iter().all(|d| d.what == "substream"));

        // A broadcast's two sound tracks are two PIDs and stay two tracks.
        let bilingual = vec![sound(1, 0x0110, "aac", 2), sound(2, 0x0111, "aac", 2)];
        let (kept, folded) = one_track_per_pid(bilingual.clone(), true);
        assert_eq!(kept.len(), 2);
        assert!(folded.is_empty());

        // Off a transport stream a stream's id is not a PID, and more than
        // one container numbers every stream the same. Folding there would
        // throw away a recording's sound.
        let (kept, folded) = one_track_per_pid(handed, false);
        assert_eq!(kept.len(), 4);
        assert!(folded.is_empty());
    }

    /// A seam is timed from the start on the start's turn of the 33-bit
    /// clock: unchanged within half a turn, and brought back where the table
    /// and libavformat took the turn differently.
    #[test]
    fn a_seam_is_on_the_turn_of_the_start() {
        let turn = (1u64 << 33) as f64 / 90_000.0;
        for t in [0.0, 80.0, 3600.0, -0.5, 47_000.0, 72_010.658, 90_000.0] {
            assert_eq!(on_one_turn(t), t);
            assert!((on_one_turn(t - turn) - t).abs() < 1e-6);
            assert!((on_one_turn(t + turn) - t).abs() < 1e-6);
        }
    }

    /// Two edits of one track, the first's hidden tail and the second's hidden
    /// head stamped over what is shown, and a tail hidden at the end: only
    /// what a copy can start on is left, and how many stand from each edit on.
    #[test]
    fn hidden_key_pictures_are_no_entry_points() {
        let key = |at: f64, part: usize, hidden: bool| EditKey { at, pos: -1, part, hidden };
        let point = |time: f64, pos: i64| AccessPoint {
            time,
            lead_start: time,
            lead_indices: Vec::new(),
            droppable: true,
            pos,
            measured: false,
        };
        let mut keys = vec![
            key(0.0, 0, false),
            key(2.0, 0, false),
            key(4.0, 0, true), // the tail of the first
            key(3.0, 0, true), // the head of the second
            key(3.9, 1, false), // before the last hidden one
            key(5.0, 1, false),
            key(7.0, 1, false),
            key(9.0, 1, true),
        ];
        keys.iter_mut().enumerate().for_each(|(i, k)| k.pos = 1000 * i as i64);
        let mut points: Vec<_> = keys.iter().map(|k| point(k.at + 0.07, k.pos)).collect();
        points.sort_by(|a, b| a.time.total_cmp(&b.time));
        // Without a byte they are told apart by the time.
        let mut nameless: Vec<_> = points.iter().map(|p| point(p.time - 0.05, -1)).collect();
        let edits = EditKeys { keys, count: 1, ends_hidden: true, longest: 60 };
        for points in [&mut points, &mut nameless] {
            assert_eq!(edits.take_hidden(points, 1.0 / 30.0), [2, 0]);
            assert_eq!(points.iter().map(|p| p.time.floor()).collect::<Vec<_>>(), [0.0, 2.0, 5.0, 7.0]);
        }
        // Split at 4 with nothing taken out: the key picture at 5 is in both,
        // a rounding apart, and hidden in the first.
        let mut keys = vec![
            key(0.0, 0, false),
            key(5.0, 0, true),
            key(3.0, 0, true),
            key(4.998, 1, false),
            key(7.0, 1, false),
        ];
        for (k, pos) in keys.iter_mut().zip([0, 2000, 1000, 2000, 3000]) {
            k.pos = pos;
        }
        let mut points: Vec<_> = keys.iter().map(|k| point(k.at, k.pos)).collect();
        points.sort_by(|a, b| a.time.total_cmp(&b.time));
        let edits = EditKeys { keys, count: 1, ends_hidden: false, longest: 60 };
        assert_eq!(edits.take_hidden(&mut points, 1.0 / 30.0), [1]);
        assert_eq!(points.iter().map(|p| p.time).collect::<Vec<_>>(), [0.0, 7.0]);
    }

    /// The gaps between decode times of made clips and real tables.
    #[test]
    fn a_hold_among_b_pictures_is_read_off_the_decode_times() {
        let at = |rate: f64, n: usize, odd: &[f64]| {
            let mut g = vec![1.0 / rate; n];
            for (k, o) in odd.iter().enumerate() {
                g[20 + 40 * k] = o / rate;
            }
            g
        };
        // Two long holds in 207 pictures; a phone's, one in 280.
        assert!(holds_at(&at(30.0, 207, &[26.0, 8.0]), 30.0));
        assert!(holds_at(&at(60.0, 2800, &[2.0; 10]), 60.0));
        // Constant, on the declared rate or a hair slow of it.
        assert!(!holds_at(&at(30_000.0 / 1001.0, 300, &[]), 30_000.0 / 1001.0));
        assert!(!holds_at(&at(29.9, 300, &[]), 30.0));
        // One missed picture in an hour moves no bound.
        assert!(!holds_at(&at(30.0, 100_000, &[2.0]), 30.0));
        // A pulldown, stated as frames or as fields; fields; made-up times.
        let film: Vec<f64> = (0..300).map(|k| if k % 2 == 0 { 2.0 } else { 3.0 } / 59.94).collect();
        assert!(!holds_at(&film, 29.97) && !holds_at(&film, 59.94));
        assert!(!holds_at(&at(29.97, 300, &[2.0]), 59.94));
        assert!(!holds_at(&at(30.0, 207, &[26.0, 0.01]), 30.0));
        assert!(!holds_at(&at(30.0, 20, &[]), 30.0));
    }

    #[test]
    fn a_key_hidden_a_picture_ahead_is_hidden() {
        // 9.8 a second on the average, 30 where it moves: measured or stated.
        assert!(1.0 / 30.0 > hidden_ahead(1.0 / 9.8, 30.0, 0.0));
        assert!(1.0 / 30.0 > hidden_ahead(1.0 / 9.8, 90_000.0, 1.0 / 30.0));
        // A constant recording's is half its frame, as it was.
        assert_eq!(hidden_ahead(0.04, 25.0, 0.0), 0.02);
        assert_eq!(hidden_ahead(0.04, 25.0, 0.04), 0.02);
    }
}
