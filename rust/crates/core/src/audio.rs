//! Audio that is cut where the video is, without re-encoding all of it.
//!
//! Copying audio frames leaves each range's boundary on a whole-frame edge --
//! about half a frame out, 10.7 ms for AAC at 48 kHz. That cannot be trimmed
//! away in the container: this MP4 muxer honours neither
//! `AV_PKT_DATA_SKIP_SAMPLES` nor a stream's `initial_padding`, both of which
//! were tried and measured.
//!
//! Two ways out, and they are the two modes below.
//!
//! [`Reencoder`] decodes the whole track, trims to the sample and encodes it
//! again. Sample-exact everywhere, and lossy everywhere.
//!
//! [`boundary_patches`] does to audio what the rest of this tool does to
//! video: it re-encodes the frames the cut lands *inside* -- two per range
//! edge -- and leaves every other frame the recording's own bytes. The
//! straddling frame is encoded from the recording's own samples with the far
//! side of the cut faded to silence.
//!
//! That does not move the boundary: a range still occupies a whole number of
//! frames, because two frames cannot share an instant in any container this
//! writes. What it removes is what fills the rest of the straddling frame.
//! Copied, that frame carries up to 21 ms of the material the cut was made to
//! get rid of -- the last syllable of a commercial, arriving after the
//! picture has already moved on, at every seam. Patched, it carries silence.
//!
//! The second emitted frame is a guard. AAC frames overlap by half a window,
//! so the decoder rebuilds each frame from that frame and its neighbour: a
//! re-encoded frame sitting directly against a copied one is the one place
//! the two halves can disagree. Silencing part of a frame is a transient, and
//! a transient is what makes the encoder switch to short windows -- which is
//! exactly the disagreement that would be audible. The guard frame carries
//! the recording's own samples, unmasked, and keeps the switch one frame away
//! from the copied material.

use anyhow::{anyhow, Result};
use ffmpeg_next as ff;
use crate::input::ReadPackets;
use std::collections::HashMap;

use crate::aac::Framing;
use crate::{AudioInfo, Source};

/// How long the fade into and out of a silenced stretch is, in samples.
///
/// A hard step in the middle of a frame is a transient, and the encoder
/// answers a transient with short windows; a millisecond of raised cosine
/// costs nothing anyone can hear and keeps the frame long.
const FADE: usize = 48;

/// The sample format a set of stream parameters names.
///
/// `AVCodecParameters` keeps it as a plain integer rather than as the enum,
/// so it is matched against the formats rather than cast into one.
pub fn sample_format(params: &ff::codec::Parameters) -> ff::format::Sample {
    use ff::format::sample::Type::{Packed, Planar};
    use ff::format::Sample::{F32, F64, I16, I32, I64, U8};
    let raw = unsafe { (*params.as_ptr()).format };
    [
        U8(Packed),
        U8(Planar),
        I16(Packed),
        I16(Planar),
        I32(Packed),
        I32(Planar),
        I64(Packed),
        I64(Planar),
        F32(Packed),
        F32(Planar),
        F64(Packed),
        F64(Planar),
    ]
    .into_iter()
    .find(|f| ff::ffi::AVSampleFormat::from(*f) as i32 == raw)
    .unwrap_or(ff::format::Sample::None)
}

/// The sample format to hand an encoder, given what the recording's own
/// samples are.
///
/// Planar float is what everything here holds and what the AAC and AC-3
/// encoders want, so for a broadcast recording this answers itself. Not every
/// encoder takes it: Blu-ray LPCM wants 16 or 32 bit integers, MP2 wants 16.
/// Handed a format it does not list, `avcodec_open2` refuses to open at all --
/// which is the whole reason an LPCM track used to come out of a cut copied,
/// boundaries and all.
///
/// So ask the encoder, and ask for the recording's own width first. That is
/// not only about keeping the samples: an encoder's *frame* can hang off it.
/// The Blu-ray LPCM encoder frames 16 bit sound 240 samples at a time and
/// 24 bit sound 360, so a 16 bit recording asked for as 24 comes back framed
/// differently from itself -- and a frame that does not line up with the
/// recording's own is a frame that cannot stand in for one.
fn encoder_format(codec: &ff::codec::codec::Codec, like: ff::format::Sample) -> ff::format::Sample {
    let Ok(audio) = codec.audio() else {
        return PLANAR_F32;
    };
    let Some(listed) = audio.formats() else {
        return PLANAR_F32;
    };
    let listed: Vec<ff::format::Sample> = listed.collect();
    if listed.is_empty() {
        return PLANAR_F32;
    }
    let offered = |f: ff::format::Sample| listed.contains(&f);
    // The recording's own, laid out either way; then planar float, which is
    // what these buffers hold; then the widest on the list, because narrowing
    // is the one conversion that costs the recording something.
    [
        like,
        like.planar(),
        like.packed(),
        PLANAR_F32,
        PLANAR_F32.packed(),
    ]
    .into_iter()
    .find(|f| *f != ff::format::Sample::None && offered(*f))
    .or_else(|| {
        listed
            .iter()
            .copied()
            .max_by_key(|f| f.bytes() * 2 + usize::from(f.is_planar()))
    })
    .unwrap_or(PLANAR_F32)
}

/// The channel layout to open an encoder with, given how many channels the
/// output is to have.
///
/// Six channels are not one arrangement but several, and an encoder that
/// takes 5.1 need not take the one libav hands back as the default for six:
/// the DTS encoder wants the surrounds at the sides and the Blu-ray LPCM
/// encoder has a list of its own. Handed a layout it does not list,
/// `avcodec_open2` refuses to open -- the same failure as a sample format it
/// does not list, and answered the same way, by asking the encoder.
///
/// The default is preferred where it is on the list, because it is the
/// arrangement the rest of libav assumes; otherwise the first the encoder
/// names with the right number of channels. An encoder that lists nothing
/// takes anything.
///
/// `None` where the encoder lists layouts and not one of them has this many
/// channels at all: DTS is written mono, stereo, quad, 5.0 or 5.1 and in no
/// other count, so a three channel recording asked for as DTS has no answer
/// here. That is not a layout to guess at -- a guess is a refusal from
/// `avcodec_open2` a moment later, with nothing in it about channels -- so
/// it is said here instead, and [`opens_at`] is how the window asks the
/// question before anyone chooses.
///
/// `keep` is the arrangement the track already has, where the channels are
/// not being folded. It comes first wherever the encoder takes it, because
/// two arrangements of the same count are not the same channels: a 7.1 with
/// its extra pair at the front (`7.1(wide)`) handed to an encoder opened as
/// plain 7.1 is either remixed into it -- the front pair spread over the
/// fronts and the sides left silent -- or, where the samples are copied
/// across by position, played out of the wrong speakers.
fn encoder_layout(
    codec: &ff::codec::codec::Codec,
    channels: u16,
    keep: Option<&ff::channel_layout::ChannelLayout>,
) -> Option<ff::channel_layout::ChannelLayout> {
    let want = ff::channel_layout::ChannelLayout::default(channels as i32);
    let keep = keep.filter(|l| l.channels() == channels as i32);
    let Some(listed) = codec.audio().ok().and_then(|a| a.channel_layouts()) else {
        return Some(keep.cloned().unwrap_or(want));
    };
    let listed: Vec<ff::channel_layout::ChannelLayout> = listed.collect();
    if listed.is_empty() {
        return Some(keep.cloned().unwrap_or(want));
    }
    if let Some(keep) = keep.filter(|l| listed.contains(l)) {
        return Some(*keep);
    }
    if listed.contains(&want) {
        return Some(want);
    }
    listed.into_iter().find(|l| l.channels() == channels as i32)
}

/// A channel count by the name a track goes by: 5.1ch rather than 6ch, and
/// 7.1ch rather than 8ch, because that is what the recording calls itself
/// and what a player will call it back. The window's own `chLabel` says the
/// same.
pub fn channels_named(n: u16) -> String {
    match n {
        6 => "5.1ch".into(),
        8 => "7.1ch".into(),
        n => format!("{n}ch"),
    }
}

/// The arrangement a track's parameters name, where they name one.
///
/// Only a native order is worth keeping: a track whose channels are in no
/// stated order gives the encoder nothing to go on, and one with a custom
/// map is not an arrangement an encoder can be opened with.
pub(crate) fn layout_of(params: &ff::codec::Parameters) -> Option<ff::channel_layout::ChannelLayout> {
    let layout = unsafe { ff::channel_layout::ChannelLayout::from((*params.as_ptr()).ch_layout) };
    (layout.0.order == ff::ffi::AVChannelOrder::AV_CHANNEL_ORDER_NATIVE && layout.channels() > 0)
        .then_some(layout)
}

/// The sample rate to open an encoder with, given the rate the output is to
/// run at.
///
/// An encoder need not take every rate. AC-3 has three -- 32, 44.1 and
/// 48 kHz -- and MP2 those three and their halves; handed anything else,
/// `avcodec_open2` refuses to open. That is the same failure as a sample
/// format or a channel layout it does not list, and it is answered the same
/// way, by asking the encoder.
///
/// The nearest rate it does list, and the higher of two equally near, since
/// coming down is the direction that costs the recording its top octave.
/// An encoder that lists nothing takes anything.
fn encoder_rate(codec: &ff::codec::codec::Codec, want: u32) -> u32 {
    let Ok(audio) = codec.audio() else {
        return want;
    };
    let Some(listed) = audio.rates() else {
        return want;
    };
    let listed: Vec<i32> = listed.filter(|&r| r > 0).collect();
    if listed.is_empty() || listed.contains(&(want as i32)) {
        return want;
    }
    listed
        .into_iter()
        .min_by_key(|&r| ((i64::from(r) - i64::from(want)).abs(), -i64::from(r)))
        .map_or(want, |r| r as u32)
}

/// The rate a track will actually be written at, given the rate that was
/// asked for and the codec it is going into.
///
/// The same answer [`open_encoder`] arrives at, asked before anything is
/// opened -- which is what lets the cut settle the output's rate once, say
/// so where it is not what was asked for, and then declare a stream that
/// matches the packets it will be fed. A codec with no encoder here answers
/// with the rate it was given; opening one is where that is complained
/// about, and this is not that place.
pub fn writable_rate(id: ff::codec::Id, want: u32) -> u32 {
    ff::encoder::find(encoder_for(id)).map_or(want, |codec| encoder_rate(&codec, want))
}

/// The encoder that writes frames a recording's own decoder would take.
///
/// The recording's own codec, with one exception: **LATM is a framing rather
/// than a codec of its own.** A 4K broadcast's sound is the same AAC an HD
/// broadcast sends, wrapped the other way the standard allows, and libav
/// gives the wrapper its own codec id -- `aac_latm` -- which no encoder
/// answers to. What writes a frame for such a track is the AAC encoder, and
/// what puts the wrapper back on is [`crate::latm`].
pub(crate) fn encoder_for(id: ff::codec::Id) -> ff::codec::Id {
    match id {
        ff::codec::Id::AAC_LATM => ff::codec::Id::AAC,
        other => other,
    }
}

/// Build the encoder that stands in for the recording's own.
///
/// Perceptual noise substitution is off: it is an MPEG-4 tool, and a stream
/// that announces itself as MPEG-2 AAC must not contain one. It is on by
/// default in this encoder, so a frame written into an ARIB recording without
/// this is a frame an MPEG-2 decoder is entitled to refuse.
///
/// `channels` is what comes *out*, which is the recording's own count except
/// where a downmix was asked for. `rate` is likewise the recording's own
/// unless a rate was asked for. `id` is what is written, which is the
/// recording's own codec except where the container has no box for it -- see
/// [`crate::cut`] and Blu-ray LPCM. `like` is the width the samples are
/// wanted at, which is where the encoder's format is picked from -- the
/// recording's own unless a width was asked for.
///
/// `keep` is the arrangement to keep where the encoder takes it; see
/// [`encoder_layout`]. An encoder that lists no arrangements can still turn
/// one down when it is opened -- AAC writes the ones it has a channel
/// configuration or a program config for, and no others -- so a refusal of
/// the one kept is answered by opening with the default for the count.
fn open_encoder(
    id: ff::codec::Id,
    like: ff::format::Sample,
    rate: u32,
    channels: u16,
    keep: Option<&ff::channel_layout::ChannelLayout>,
    bit_rate: usize,
    quiet: bool,
) -> Result<ff::encoder::Audio> {
    open_encoder_saying(id, like, rate, channels, keep, bit_rate, quiet, None, None)
}

/// What a frame that is to be read by itself takes from the recording's own.
#[derive(Clone, Copy)]
struct Alone {
    /// Whether the recording's MP3 is joint stereo: the frames stand among its
    /// own, and are coded as they are (see [`crate::mp3_seam::says_as`]).
    joint: bool,
    /// How many samples its frames hold, which an Opus encoder is told.
    size: usize,
}

/// [`open_encoder`], for frames that go in among the recording's own and are
/// to say what those say about their level (see [`Ac3Said`]) -- `alone`: each
/// is to be read by itself, whatever stands in front of it. See [`Alone`].
#[allow(clippy::too_many_arguments)]
fn open_encoder_saying(
    id: ff::codec::Id,
    like: ff::format::Sample,
    rate: u32,
    channels: u16,
    keep: Option<&ff::channel_layout::ChannelLayout>,
    bit_rate: usize,
    quiet: bool,
    said: Option<Ac3Said>,
    alone: Option<Alone>,
) -> Result<ff::encoder::Audio> {
    let plain = ff::channel_layout::ChannelLayout::default(channels as i32);
    if let Some(keep) = keep.filter(|l| **l != plain && l.channels() == channels as i32) {
        if let Ok(enc) = open_encoder_as(id, like, rate, channels, Some(keep), bit_rate, true, said, alone) {
            return Ok(enc);
        }
    }
    open_encoder_as(id, like, rate, channels, None, bit_rate, quiet, said, alone)
}

#[allow(clippy::too_many_arguments)]
fn open_encoder_as(
    id: ff::codec::Id,
    like: ff::format::Sample,
    rate: u32,
    channels: u16,
    keep: Option<&ff::channel_layout::ChannelLayout>,
    bit_rate: usize,
    quiet: bool,
    said: Option<Ac3Said>,
    alone: Option<Alone>,
) -> Result<ff::encoder::Audio> {
    // Every caller, not only the patches: a whole-track re-encode of a 4K
    // recording's LATM track, and the window asking whether one can be
    // folded to stereo, both arrived here as `aac_latm` and were told there
    // was no encoder.
    let id = encoder_for(id);
    let codec = ff::encoder::find(id).ok_or_else(|| anyhow!("no encoder for {id:?}"))?;
    let mut enc = ff::codec::context::Context::new_with_codec(codec)
        .encoder()
        .audio()?;
    // An encoder opened to be looked at rather than fed says a word about
    // itself on the way out -- "Qavg: nan", the average of the frames it was
    // never given -- and a probe that says it every time a control is
    // touched buries whatever the log was being kept for. The offset moves
    // what this one context logs a step up the scale, which leaves nothing
    // below `error` audible and `error` itself where it was.
    if quiet {
        unsafe {
            (*enc.as_mut_ptr()).log_level_offset = ff::ffi::AV_LOG_ERROR;
        }
    }
    let rate = encoder_rate(&codec, rate);
    enc.set_rate(rate as i32);
    enc.set_channel_layout(encoder_layout(&codec, channels, keep).ok_or_else(|| {
        anyhow!("{id:?} is not written with {channels} channels, whichever way they are arranged")
    })?);
    enc.set_format(encoder_format(&codec, like));
    // Nothing for LPCM to spend: its size is the samples' own, and a figure
    // handed to it is a figure the encoder throws away.
    if bit_rate > 0 && !uncompressed(id) {
        enc.set_bit_rate(bit_rate);
    }
    enc.set_time_base(ff::Rational::new(1, rate as i32));
    let mut eopts = ff::Dictionary::new();
    if id == ff::codec::Id::AAC {
        eopts.set("aac_pns", "0");
        eopts.set("aac_ltp", "0");
        eopts.set("aac_pred", "0");
    }
    // libavcodec's DTS encoder is marked experimental and refuses to open
    // without being told that is understood. It is the only encoder here
    // that does, and what it produces is a DTS stream a receiver decodes;
    // "experimental" is libav's account of how much attention the encoder
    // has had, not of whether its output is DTS.
    if id == ff::codec::Id::DTS {
        eopts.set("strict", "experimental");
    }
    // An MP3 frame keeps part of its sound in the frames before it, and before
    // the first of a run stands a copied frame, not the encoder's own: 25 ms
    // of silence at full level where a fade-out began. As [`crate::sound`]
    // writes its silence.
    if let Some(alone) = alone.filter(|_| id == ff::codec::Id::MP3) {
        eopts.set("reservoir", "0");
        if !alone.joint {
            eopts.set("joint_stereo", "0");
        }
    }
    // **Nor is an Opus frame to be coded as what changed since the one
    // before**, which here is not the encoder's own either: played on from a
    // loud end of a range, the first frame after a seam came out up to 37
    // times too loud, and the end of a range of speech at half its level. Told
    // that every packet may be lost, libopus codes each frame's levels
    // outright; and `lowdelay` keeps it to the one coding that can be.
    if let Some(alone) = alone.filter(|_| id == ff::codec::Id::OPUS) {
        eopts.set("packet_loss", "100");
        eopts.set("application", "lowdelay");
        // In packets as long as the recording's, which are 20 ms unless a call
        // (10, 40 or more) or an encoder told to be quick (2.5, 5) wrote them.
        let ms = alone.size as f64 * 1000.0 / rate as f64;
        if [2.5, 5.0, 10.0, 40.0, 60.0, 80.0, 100.0, 120.0].contains(&ms) {
            eopts.set("frame_duration", &ms.to_string());
        }
    }
    if let Some(said) = said.filter(|_| matches!(id, ff::codec::Id::AC3 | ff::codec::Id::EAC3)) {
        said.onto(&mut eopts);
    }
    enc.open_as_with(codec, eopts)
        .map_err(|e| anyhow!("cannot open audio encoder: {e}"))
}

/// What an AC-3 or E-AC-3 frame says about how loud it is to be played.
///
/// **A receiver turns each frame down by what the frame itself says.** The
/// dialogue level is in every frame, and a Dolby decoder plays one saying
/// -27 dB 4 dB quieter than one saying -31. Discs and broadcasts say -27 as
/// often as not, and the encoder here says -31 unless told: the two frames
/// written at each edge of a cut were 4 dB louder than the recording around
/// them on anything that decodes the bitstream. libavcodec's decoder leaves
/// the level alone, so nothing here heard it. The levels a decoder folds the
/// centre and the surrounds down at, and whether a stereo track is Dolby
/// Surround, are the frame's own in the same way.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Ac3Said {
    /// The dialogue level, 1 to 31 dB below full scale.
    dialogue: u32,
    centre: Option<&'static str>,
    surround: Option<&'static str>,
    /// `dsurmod`, of a stereo frame.
    dolby: Option<u32>,
}

impl Ac3Said {
    /// Off the frame's header (ATSC A/52, 5.3 and E.2.2). `None` for any
    /// other codec and for a frame that is not one.
    ///
    /// Which of the two headers it is, the frame says (`bsid`, in the same
    /// place in both) and not the track: an E-AC-3 track may hold AC-3 frames.
    fn of(id: ff::codec::Id, data: &[u8]) -> Option<Self> {
        if data.len() < 8 || data[..2] != [0x0B, 0x77] {
            return None;
        }
        let head = data[..8].iter().fold(0u64, |v, &b| (v << 8) | u64::from(b));
        let mut at = 16;
        let mut take = |n: u32| {
            at += n;
            ((head >> (64 - at)) & ((1 << n) - 1)) as u32
        };
        let (mut centre, mut surround, mut dolby) = (None, None, None);
        if !matches!(id, ff::codec::Id::AC3 | ff::codec::Id::EAC3) {
            return None;
        }
        // AC-3: crc1, fscod, frmsizecod. E-AC-3: strmtyp, substreamid,
        // frmsiz, fscod, numblkscod, acmod, lfeon.
        take(24);
        match take(5) {
            0..=10 => {
                // bsmod.
                take(3);
                let mode = take(3);
                if mode & 1 != 0 && mode != 1 {
                    centre = ["0.707", "0.595", "0.5"].get(take(2) as usize).copied();
                }
                if mode & 4 != 0 {
                    surround = ["0.707", "0.5", "0"].get(take(2) as usize).copied();
                }
                if mode == 2 {
                    dolby = Some(take(2)).filter(|&d| d < 3);
                }
                take(1);
            }
            11..=16 => {}
            _ => return None,
        }
        // Nought is reserved, and read as 31.
        let dialogue = match take(5) {
            0 => 31,
            d => d,
        };
        Some(Self { dialogue, centre, surround, dolby })
    }

    fn onto(self, opts: &mut ff::Dictionary) {
        opts.set("dialnorm", &format!("-{}", self.dialogue));
        if let Some(v) = self.centre {
            opts.set("center_mixlev", v);
        }
        if let Some(v) = self.surround {
            opts.set("surround_mixlev", v);
        }
        if let Some(v) = self.dolby {
            opts.set("dsur_mode", &v.to_string());
        }
    }
}

/// Whether a track can be written this way at all.
///
/// Everything an encoder can refuse over is asked of the encoder itself
/// before it is opened -- the rate in [`encoder_rate`], the arrangement of
/// the channels in [`encoder_layout`], the width of the samples in
/// [`encoder_format`] -- and each of those either finds an answer the
/// encoder listed or has none to find. What is left after all three is the
/// bitrate, which no encoder lists at all and which DTS has a floor for:
/// its frame carries a fixed number of samples, a frame has to be long
/// enough to describe every channel in it, and below that length
/// `avcodec_open2` refuses. The floor moves with the channel count and with
/// the sample rate -- 5.1 at 48 kHz cannot be written under about
/// 670 kbit/s, and the same track at 32 kHz can -- so it is not a number to
/// keep a table of. It is asked for by opening an encoder and seeing.
///
/// Which is what this is for: the window greys out an answer the cut could
/// not have given rather than letting it be discovered when the cut is run,
/// and the cut raises a bitrate rather than failing on one. A rate the codec
/// does not speak is *not* refused here -- [`open_encoder`] takes it to the
/// nearest the encoder lists, as [`writable_rate`] says it will -- so that
/// question is asked separately, by comparing the two.
///
/// `bit_rate` of 0 asks about the encoder's own default, which is what a
/// codec with nothing to spend gets.
pub fn opens_at(id: ff::codec::Id, rate: u32, channels: u16, bit_rate: usize) -> bool {
    open_encoder(id, PLANAR_F32, rate, channels, None, bit_rate, true).is_ok()
}

/// Where a packet's samples begin, relative to the first sample fed in.
///
/// The encoder says so itself: it declares a delay -- one frame, for AAC --
/// and then stamps its output accordingly, so its opening packet, the one
/// covering the window that reaches back before anything was fed, comes out
/// at -1024, and the packet covering the first frame fed comes out at 0.
/// Counting the delay off separately as well, as an `initial_padding`
/// divided into frames, takes it off twice and lands a frame early.
///
/// `None` for the packet that is all priming.
fn at_sample(packet: &ff::Packet) -> Option<i64> {
    packet.pts().filter(|&pts| pts >= 0)
}

fn frame_size_of(encoder: &ff::encoder::Audio) -> usize {
    if encoder.frame_size() > 0 {
        encoder.frame_size() as usize
    } else {
        1024
    }
}

/// Planar float, one buffer per channel.
type Pcm = Vec<Vec<f32>>;

/// What the encoder is fed and what the buffers below hold.
const PLANAR_F32: ff::format::Sample = ff::format::Sample::F32(ff::format::sample::Type::Planar);

/// Give a decoded frame whose channels are in no stated order the ordinary
/// layout for its count.
///
/// A frame that is to be converted has to say where its channels are,
/// because swresample holds it to the layout it was built for and a frame
/// whose order is "unspecified" never matches one: "Input changed", on the
/// first frame. Matroska stores no layout for PCM, so every recording with
/// PCM in an .mkv came to this. The frame is the caller's own, fresh out of
/// the decoder, which is why writing to it through a shared reference is
/// sound here.
pub(crate) fn name_layout(frame: &ff::frame::Audio) {
    unsafe {
        let raw = frame.as_ptr() as *mut ff::ffi::AVFrame;
        if (*raw).ch_layout.order == ff::ffi::AVChannelOrder::AV_CHANNEL_ORDER_UNSPEC
            && (*raw).ch_layout.nb_channels > 0
        {
            let n = (*raw).ch_layout.nb_channels;
            ff::ffi::av_channel_layout_uninit(&mut (*raw).ch_layout);
            ff::ffi::av_channel_layout_default(&mut (*raw).ch_layout, n);
        }
    }
}

/// Give a decoded frame whose channels are in a custom order a layout that
/// owns nothing.
///
/// ffmpeg-next's `ChannelLayout` is a bitwise copy of the C struct, and a
/// layout in custom order points at a channel map the frame owns. Handed to
/// `Audio::new` it is copied into the new frame as it stands, and the two
/// frames then free one map between them; kept in a resampler's note of what
/// it was built for, it is read after the decoder has freed it. A MOV whose
/// channel descriptions are not in libav's order -- front right before front
/// left -- decodes to such frames, and cutting one aborted on a corrupted
/// heap.
///
/// So the frame's own layout is rewritten before anything copies it: as the
/// same channels in native order where that is the order they are already
/// in, and otherwise as the plain layout for the count, which is what a frame
/// in no stated order gets from [`name_layout`]. The samples are not moved.
pub(crate) fn unmap_layout(frame: &ff::frame::Audio) {
    unsafe {
        let raw = frame.as_ptr() as *mut ff::ffi::AVFrame;
        if (*raw).ch_layout.order != ff::ffi::AVChannelOrder::AV_CHANNEL_ORDER_CUSTOM {
            return;
        }
        if ff::ffi::av_channel_layout_retype(
            &mut (*raw).ch_layout,
            ff::ffi::AVChannelOrder::AV_CHANNEL_ORDER_NATIVE,
            ff::ffi::AV_CHANNEL_LAYOUT_RETYPE_FLAG_LOSSLESS,
        ) >= 0
        {
            return;
        }
        let n = (*raw).ch_layout.nb_channels;
        ff::ffi::av_channel_layout_uninit(&mut (*raw).ch_layout);
        if n > 0 {
            ff::ffi::av_channel_layout_default(&mut (*raw).ch_layout, n);
        }
    }
}

/// A frame in the shape it is wanted in: the given sample format, with the
/// channels the output is to have.
///
/// The frame is handed straight back when it is already that, which is the
/// ordinary case -- an AAC recording re-encoded to its own channel count.
/// Otherwise swresample does the work: the rematrixing coefficients for 5.1
/// into stereo are libav's own, so what comes out is what a player downmixing
/// the recording would have produced.
///
/// In and out at the same rate, which is what makes this a per-frame
/// operation: swresample returns a frame's samples one for one and holds
/// nothing back between frames, so the sample window the caller trims
/// against still means what it meant on the source's own clock.
///
/// **The shape converted from is the frame's, and it is asked again of every
/// frame.** A broadcast recording hands over more than one: a tuner told to
/// start early opens on the end of the programme before, and a bulletin read
/// in mono ahead of a documentary in stereo is an ordinary evening's
/// television -- see [`settled_shape`]. Where the output's layout is neither
/// of those, both of them have to be converted, and swresample will not take
/// a frame that is not the shape its context was built for: it answers
/// "Input changed", which arrived here as a cut that failed outright at the
/// instant the programme began. A fresh context at the change costs one
/// allocation. The same fact the playback side answers in
/// [`crate::playback_audio`].
pub(crate) fn conform<'a>(
    resampler: &mut Option<ff::software::resampling::Context>,
    out: &'a mut ff::frame::Audio,
    frame: &'a ff::frame::Audio,
    layout: ff::channel_layout::ChannelLayout,
    format: ff::format::Sample,
) -> Result<&'a ff::frame::Audio> {
    unmap_layout(frame);
    // A decoder that names no layout at all is not a frame to rematrix --
    // swresample cannot be told where its channels are, and with the right
    // number of them there is nothing to move anyway.
    let same = frame.channel_layout() == layout
        || (frame.channel_layout().is_empty() && frame.channels() as i32 == layout.channels());
    if same && frame.format() == format {
        return Ok(frame);
    }
    // The layout asked for can be as silent as the frame -- it is read off
    // the same stream -- and swresample will not write into a frame whose
    // channels are in no stated order.
    let layout = if layout.0.order == ff::ffi::AVChannelOrder::AV_CHANNEL_ORDER_UNSPEC
        || layout.channels() <= 0
    {
        let n = if layout.channels() > 0 { layout.channels() } else { frame.channels() as i32 };
        ff::channel_layout::ChannelLayout::default(n)
    } else {
        layout
    };
    name_layout(frame);
    let arriving = ff::software::resampling::context::Definition {
        format: frame.format(),
        channel_layout: frame.channel_layout(),
        rate: frame.rate(),
    };
    // And the shape asked for, which is not always the same either: the
    // preview's fold is changed from the list while it plays, and a context
    // built for two channels out handed a frame for one answers "Output
    // changed" -- which ended the playback thread with the picture playing on.
    if resampler.as_ref().is_some_and(|ctx| {
        *ctx.input() != arriving
            || ctx.output().channel_layout != layout
            || ctx.output().format != format
    }) {
        *resampler = None;
    }
    let ctx = match resampler {
        Some(ctx) => ctx,
        None => resampler.insert(ff::software::resampling::Context::get(
            frame.format(),
            frame.channel_layout(),
            frame.rate(),
            format,
            layout,
            frame.rate(),
        )?),
    };
    *out = ff::frame::Audio::new(format, frame.samples().max(1), layout);
    ctx.run(frame, out)?;
    // Carried across rather than left to swresample: an encoder reads the
    // frame's own timestamp, and a frame that arrives without one is a frame
    // it has to guess at.
    out.set_pts(frame.pts());
    out.set_rate(frame.rate());
    Ok(out)
}

/// Whether a decoded frame says it runs at a rate no sound is sampled at.
///
/// A frame can state its own rate -- FLAC's header can name any rate in
/// hertz, frame by frame -- and a decoder hands it over as stated. Brought to
/// the track's rate, or to the sound card's, a frame of 4096 samples at 10 Hz
/// is twenty million samples a channel, allocated at once: three such frames
/// in a crafted .mkv took a cut to 830 MB, and a 65535 sample block of eight
/// channels is past what the machine has. Nothing recorded runs under a
/// kilohertz, so such a frame is passed over as a hole in the track.
///
/// Nor at a small fraction of the rate it is brought to, `to`: the track's
/// own rate is what its header says, and a FLAC track declared at 655350 Hz
/// with frames of 1 kHz multiplied each by 655 all the same -- over a
/// gigabyte a frame. Eight kilohertz played on a card at 192 is 24 times.
pub(crate) fn implausible_rate(rate: u32, to: u32) -> bool {
    rate > 0 && (rate < 1000 || u64::from(to) > 64 * u64::from(rate))
}

/// A frame that arrived at another rate than the track's, brought to the
/// track's: the same format and channels, `rate` samples a second.
///
/// Stateful across frames, as the resampler inside [`Reencoder`] is and for
/// the same reason -- a context rebuilt per frame drops what it was holding
/// back at every one. Rebuilt only where what arrives changes.
fn rerate<'a>(
    resampler: &mut Option<ff::software::resampling::Context>,
    out: &'a mut ff::frame::Audio,
    frame: &ff::frame::Audio,
    rate: u32,
) -> Result<&'a ff::frame::Audio> {
    let arriving = ff::software::resampling::context::Definition {
        format: frame.format(),
        channel_layout: frame.channel_layout(),
        rate: frame.rate(),
    };
    if resampler
        .as_ref()
        .is_some_and(|ctx| *ctx.input() != arriving || ctx.output().rate != rate)
    {
        *resampler = None;
    }
    let ctx = match resampler {
        Some(ctx) => ctx,
        None => resampler.insert(ff::software::resampling::Context::get(
            frame.format(),
            frame.channel_layout(),
            frame.rate(),
            frame.format(),
            frame.channel_layout(),
            rate,
        )?),
    };
    let held = unsafe { ff::ffi::swr_get_delay(ctx.as_mut_ptr(), i64::from(rate)) };
    let room = held.max(0) as usize
        + (frame.samples() as u64 * u64::from(rate) / u64::from(frame.rate().max(1))) as usize
        + 32;
    *out = ff::frame::Audio::new(frame.format(), room, frame.channel_layout());
    ctx.run(frame, out)?;
    out.set_pts(frame.pts());
    out.set_rate(rate);
    Ok(out)
}

/// Copy a decoded frame's samples out, whatever layout it arrived in.
fn take_samples(frame: &ff::frame::Audio, channels: usize, into: &mut Pcm, range: (usize, usize)) {
    let (a, b) = range;
    for (ch, buf) in into.iter_mut().enumerate().take(channels) {
        if frame.is_planar() {
            buf.extend_from_slice(&channel(frame, ch)[a..b]);
        } else {
            let data: &[f32] = frame.plane(0);
            buf.extend((a..b).map(|i| data[i * channels + ch]));
        }
    }
}

/// One channel of a planar float frame, whatever its count.
///
/// Not ffmpeg-next's `plane`, which reads the frame's `data` -- eight
/// pointers, and a frame with more channels than that keeps the rest in
/// `extended_data` alone. A ten channel PCM track in an .mkv panicked on the
/// ninth, at the first boundary a smart cut decoded.
fn channel(frame: &ff::frame::Audio, ch: usize) -> &[f32] {
    assert!(ch < frame.planes() && frame.format() == PLANAR_F32);
    unsafe {
        let data = *(*frame.as_ptr()).extended_data.add(ch);
        std::slice::from_raw_parts(data as *const f32, frame.samples())
    }
}

/// ...and to be written into.
fn channel_mut(frame: &mut ff::frame::Audio, ch: usize) -> &mut [f32] {
    assert!(ch < frame.planes() && frame.format() == PLANAR_F32);
    unsafe {
        let data = *(*frame.as_mut_ptr()).extended_data.add(ch);
        std::slice::from_raw_parts_mut(data as *mut f32, frame.samples())
    }
}

/// Thirty-two bit integer PCM, the one sound these planar float buffers
/// cannot hold sample for sample: a float keeps 24 bits of it.
///
/// **What it costs where nothing about the sound changes.** A 32-bit track
/// written the other way round (an `.mov`'s little-endian samples into an
/// `.aiff` or a `.caf`), and the frames a smart cut rewrites at a boundary of
/// one, went through the float buffers and came out with the bottom eight
/// bits rounded off while still saying 32 bit: not one sample of a two range
/// `.aiff` the same as the recording's. So the samples are carried beside the
/// float ones as integers ([`Wide`]) and the encoder is fed those, wherever
/// the track is read and written as 32-bit PCM at its own rate and in its own
/// channels.
fn int32_pcm(id: ff::codec::Id) -> bool {
    matches!(id, ff::codec::Id::PCM_S32LE | ff::codec::Id::PCM_S32BE)
}

/// One plane per channel of 32-bit samples, beside a [`Pcm`] of the same
/// samples as floats. See [`int32_pcm`].
type Ints = Vec<Vec<i32>>;

/// `[a, b)` of a decoded frame's samples as integers, onto `into`, where the
/// frame holds them as 32-bit integers in `into`'s channels -- and where they
/// are the same samples as `floats` holds from `at` on (which is what makes
/// sure no channel was moved on the way into those): false and nothing taken
/// otherwise.
fn take_ints(
    frame: &ff::frame::Audio,
    into: &mut Ints,
    range: (usize, usize),
    floats: &Pcm,
    at: usize,
) -> bool {
    let channels = into.len();
    let (a, b) = range;
    if !matches!(frame.format(), ff::format::Sample::I32(_))
        || frame.channels() as usize != channels
        || b > frame.samples()
        || floats.len() < channels
    {
        return false;
    }
    let planar = frame.is_planar();
    let value = |ch: usize, i: usize| unsafe {
        if planar {
            *(*(*frame.as_ptr()).extended_data.add(ch) as *const i32).add(i)
        } else {
            *((*frame.as_ptr()).data[0] as *const i32).add(i * channels + ch)
        }
    };
    // As swresample turns them into floats.
    let same = (0..channels).all(|ch| {
        floats[ch].len() >= at + (b - a)
            && (a..b).all(|i| value(ch, i) as f32 * (1.0 / 2_147_483_648.0) == floats[ch][at + i - a])
    });
    if !same {
        return false;
    }
    for (ch, buf) in into.iter_mut().enumerate() {
        buf.extend((a..b).map(|i| value(ch, i)));
    }
    true
}

/// A sample at a fade's gain, as the float buffers ride it.
fn scaled(v: i32, gain: f32) -> i32 {
    if gain >= 1.0 {
        v
    } else if gain <= 0.0 {
        0
    } else {
        (f64::from(v) * f64::from(gain)).round() as i32
    }
}

/// A frame of `n` integer samples from `at` in each of `planes`, in the
/// 32-bit format `format` names; `None` for any other format.
fn int_frame(
    planes: &Ints,
    at: usize,
    n: usize,
    layout: ff::channel_layout::ChannelLayout,
    format: ff::format::Sample,
    rate: u32,
) -> Option<ff::frame::Audio> {
    if !matches!(format, ff::format::Sample::I32(_)) {
        return None;
    }
    let channels = planes.len();
    let mut frame = ff::frame::Audio::new(format, n, layout);
    frame.set_rate(rate);
    unsafe {
        if frame.is_planar() {
            for (ch, plane) in planes.iter().enumerate() {
                let data = *(*frame.as_mut_ptr()).extended_data.add(ch) as *mut i32;
                std::slice::from_raw_parts_mut(data, n).copy_from_slice(&plane[at..at + n]);
            }
        } else {
            let data = std::slice::from_raw_parts_mut((*frame.as_mut_ptr()).data[0] as *mut i32, n * channels);
            for (ch, plane) in planes.iter().enumerate() {
                for i in 0..n {
                    data[i * channels + ch] = plane[at + i];
                }
            }
        }
    }
    Some(frame)
}

/// The integers a [`Reencoder`] carries beside its float buffers, one for
/// each of them. See [`int32_pcm`].
struct Wide {
    stage: Ints,
    pending: Ints,
    ready: Ints,
}

/// Whether an AAC encoder describes its frames by a program config element
/// (its AudioSpecificConfig says `channel_config` 0 and carries one).
fn encoder_names_by_pce(encoder: &ff::encoder::Audio) -> bool {
    // SAFETY: the encoder is open; its context is read, not kept.
    unsafe {
        let c = encoder.as_ptr();
        (*c).extradata_size > 0
            && crate::adts::pce_in_asc(std::slice::from_raw_parts((*c).extradata, (*c).extradata_size as usize))
                .is_some()
    }
}

/// The decoder a [`Reencoder`] reads a track with, told the time base its
/// packets are stamped in.
///
/// Without that, libavcodec drops the samples a packet asks to have skipped
/// -- an Opus track's pre-skip in Matroska or WebM, the part of a frame an
/// MP4 edit list starts inside -- and leaves the frame's stamp where the
/// packet's was ("Could not update timestamps for skipped samples"). Laid by
/// that stamp, everything after came out early by the skip: a .webm's Opus
/// re-encoded from its head (to .wav, or joined onto an AAC recording) ran
/// 6.5 ms ahead of its pictures. The packets are read in the stream's own
/// time base, which is what `audio.time_base` is.
fn track_decoder(params: ff::codec::Parameters, audio: &AudioInfo) -> Result<ff::decoder::Audio> {
    let mut decoder = ff::codec::context::Context::from_parameters(params)?.decoder();
    if audio.time_base > 0.0 && audio.time_base.is_finite() {
        decoder.set_packet_time_base(ff::Rational::from(audio.time_base));
    }
    Ok(decoder.audio()?)
}

/// Whether the frame at `first` comes after a dropout that `edge`, where a
/// range opens, is in: the sound before it ended at `heard_to`, no later.
///
/// **It is decoded over the frame before the hole then**, half of whose sound
/// these codecs keep for the next one, and that is sound from before the cut:
/// some 20 ms of it was heard where the range's own came back. The decoder
/// starts afresh there ([`forget_the_sound_before`]), as at the head of a
/// file. Not for Vorbis, whose first packet after that gives nothing.
fn after_a_hole(decoder: &ff::decoder::Audio, heard_to: Option<i64>, first: i64, edge: i64) -> bool {
    use ff::codec::Id;
    let hole = i64::from(decoder.rate()) / 100;
    first > edge
        && heard_to.is_some_and(|to| to <= edge && first - to >= hole)
        && matches!(
            decoder.id(),
            Id::AAC | Id::AAC_LATM | Id::AC3 | Id::EAC3 | Id::MP1 | Id::MP2 | Id::MP3 | Id::OPUS
        )
}

/// See [`after_a_hole`]. libavcodec's AC-3 decoders have nothing to flush
/// with and keep the half they hold, so a new one is opened.
fn forget_the_sound_before(decoder: &mut ff::decoder::Audio, audio: &AudioInfo) {
    if !matches!(decoder.id(), ff::codec::Id::AC3 | ff::codec::Id::EAC3) {
        decoder.flush();
        return;
    }
    let mut params = ff::codec::Parameters::new();
    // SAFETY: the decoder is open; its context is read into parameters of ours.
    let read = unsafe { ff::ffi::avcodec_parameters_from_context(params.as_mut_ptr(), decoder.as_ptr()) };
    if read >= 0 {
        if let Ok(fresh) = track_decoder(params, audio) {
            *decoder = fresh;
        }
    }
}

pub struct Reencoder {
    decoder: ff::decoder::Audio,
    encoder: ff::encoder::Audio,
    pending: Pcm,
    frame_size: usize,
    /// Channels written out, which is the source's own unless a downmix was
    /// asked for.
    channels: usize,
    /// Built on the first frame, and only when the decoded frames are not
    /// already the shape the encoder wants.
    resampler: Option<ff::software::resampling::Context>,
    remixed: ff::frame::Audio,
    /// Built only for a frame that arrives at another rate than the
    /// recording's: see `take`, and [`rerate`].
    rerate: Option<ff::software::resampling::Context>,
    rerated: ff::frame::Audio,
    /// The recording's own rate. The window a range is trimmed against is
    /// counted in the recording's samples, so this is what `take` measures
    /// with, whatever rate the track is written at.
    sample_rate: u32,
    /// The rate the track is written at, which is the encoder's own -- the
    /// recording's unless a rate was asked for, and then the nearest the
    /// codec can speak. Everything after the resampler is counted in these
    /// samples, `fed` included.
    out_rate: u32,
    /// Set only when those two differ: the samples kept at the recording's
    /// rate, on their way to the output's.
    ///
    /// Stateful, and deliberately one context for the whole track rather
    /// than one per frame like the two above. A resampler holds part of a
    /// sample back between calls -- the output grid does not land on the
    /// input grid -- and a context rebuilt per frame would drop that
    /// remainder every time, which is a click at every frame boundary
    /// instead of a track.
    resample: Option<ff::software::resampling::Context>,
    /// Samples waiting at the *output's* rate, which is what `drain` frames
    /// from. The same buffer as `pending` where nothing is resampled.
    ready: Pcm,
    /// Samples handed to the encoder so far -- the output timeline.
    fed: i64,
    /// Last source packet consumed, so a frame offered twice is ignored:
    /// its time stamp, and where in the file it was read from.
    last_pts: Option<i64>,
    last_pos: i64,
    /// What that packet decoded to, held for a window that opens inside it.
    /// See `take`.
    last_frames: Vec<ff::frame::Audio>,
    /// The window being taken from, and the recording's sample the next one
    /// taken should be. See `take`, where a hole in the sound is filled.
    window: Option<(i64, i64)>,
    next: i64,
    /// Where the window's sound really opens: its own start, or later where
    /// the sound laid down before it already runs past the place its
    /// pictures begin. See `align`.
    opens: i64,
    /// The end of the window being taken, held back from the encoder until
    /// the window closes. See `close_window`.
    stage: Pcm,
    /// How long the fade-out at the end of that window is, in samples.
    stage_tail: i64,
    /// And how long the fade-in at its start, which is on it already.
    stage_head: i64,
    /// Silence fed ahead of the track, so that a packet boundary falls on
    /// its first sample. See [`lead_in`], and `collect`, which takes it off
    /// the stamps again.
    lead: i64,
    /// Set when the frames are to leave here already framed, which is what
    /// keeps a re-encoded transport stream MPEG-2 AAC throughout -- and what
    /// gives a 4K recording's LATM frames their sync word.
    framing: Option<Framing>,
    /// What the encoder takes, and the conversion into it -- both idle when
    /// that is the planar float these buffers already hold, which is AAC's
    /// and AC-3's; LPCM, MP2 and DTS all want integers.
    enc_format: ff::format::Sample,
    to_encoder: Option<ff::software::resampling::Context>,
    feeding: ff::frame::Audio,
    /// Whether the encoder has a frame length of its own. LPCM has none: it
    /// writes back whatever it is handed, whole frames or not.
    fixed: bool,
    /// Whether the last frame may be short of the rest. A lossless encoder's
    /// may (FLAC's, ALAC's), and a lossless track padded up to a whole block
    /// ended in up to 4096 samples of silence the recording never had: a
    /// `.flac` up to 0.09 s too long.
    short_last: bool,
    /// How the encoder wants its channels arranged, which is not always the
    /// arrangement libav hands back as the default for that many. See
    /// [`encoder_layout`].
    layout: ff::channel_layout::ChannelLayout,
    /// The delay the encoder has and does not declare. See
    /// [`undeclared_delay`].
    hidden: i64,
    /// The last packet the encoder gave, kept back until the next one comes
    /// or the encoder is flushed, for an encoder that restates its stream
    /// header on an empty packet at the end (FLAC's). See `collect`.
    held: Option<(ff::Packet, i64)>,
    restates: bool,
    /// The same samples as integers, where the track is 32-bit PCM written as
    /// 32-bit PCM. Given up (and the floats used from there on, which hold
    /// the same samples) the moment anything would change them other than a
    /// fade. See [`int32_pcm`].
    wide: Option<Wide>,
    /// A packet stamped well past where the sound has reached, held until
    /// the packet after it says whether it is a hole in the sound or one
    /// frame whose stamp alone is out of place. See `take`.
    ahead: Option<Ahead>,
    /// How long the last frame taken was, in the recording's samples: what
    /// "well past" is measured by.
    last_n: i64,
    /// Where the packet being decoded belongs, in the recording's samples,
    /// where its stamp alone is out of place: its first frame goes there and
    /// any more follow on. See `take`.
    place_at: Option<i64>,
    /// How far the sound taken runs past `next`, after a frame stamped
    /// more than the slack behind it; and where, in the recording's
    /// samples, the sound taken in this window really reaches, which that
    /// is measured from. See `take_frame`.
    over: i64,
    reach: i64,
    /// Where the last frame taken really ends, in the recording's samples:
    /// `next`, but not held to the window's end. See `take_frame`.
    ran_to: i64,
    /// Where the last packet decoded really ends, inside a window or not.
    /// See `opens_after_a_hole`.
    heard_to: Option<i64>,
}

/// A packet [`Reencoder::take`] has not decoded yet, with what it was
/// offered with.
struct Ahead {
    packet: ff::Packet,
    audio: AudioInfo,
    start_time: f64,
    window: (i64, i64),
    fades: Fades,
}

/// How many samples late an encoder's output is beyond the delay it declares.
///
/// libavcodec's DTS encoder (`dca`) runs its input through a 512-sample
/// analysis bank and says its delay is nought: every packet it hands back
/// holds the frame fed one before it, stamped as though it held its own.
/// Laid by those stamps, a track re-encoded as DTS (`--audio-codec dts`, a
/// `.dts` written from AAC) was 10.7 ms behind its pictures from end to end
/// and lost its last frame of sound. Every other encoder here declares its
/// delay exactly (measured with an impulse at 48 and 44.1 kHz).
fn undeclared_delay(id: ff::codec::Id) -> i64 {
    if encoder_for(id) == ff::codec::Id::DTS {
        512
    } else {
        0
    }
}

impl Reencoder {
    /// `channels` is what the track is written with: `audio.channels` to
    /// follow the recording, fewer to downmix it. `rate` is likewise what it
    /// is written at: `audio.sample_rate` to follow the recording, anything
    /// else to resample it -- and the encoder has the last word, since not
    /// every codec speaks every rate. `like` is the sample format to ask the
    /// encoder for; `None` asks for the recording's own, which is right
    /// wherever the codec is also the recording's.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        params: ff::codec::Parameters,
        target: ff::codec::Id,
        like: Option<ff::format::Sample>,
        audio: &AudioInfo,
        channels: u16,
        rate: u32,
        bit_rate: usize,
        framing: Option<Framing>,
    ) -> Result<Self> {
        let decoder = track_decoder(params.clone(), audio)?;
        let like = like.unwrap_or_else(|| sample_format(&params));
        // The track's own arrangement where it keeps its count; a fold
        // goes to the plain one for the count it folds to.
        let keep = layout_of(&params).filter(|l| l.channels() == channels as i32);
        let encoder = open_encoder(target, like, rate, channels, keep.as_ref(), bit_rate, false)?;
        // A header saying `channel_config` 0 says the frames name their
        // channels in a program config element. Where the encoder writes
        // none -- a layout with a configuration of its own -- the header
        // names that configuration, or the frames are read against nothing.
        // See `frame_as` in [`crate::cut`].
        let framing = match framing {
            Some(Framing::Adts(f)) if f.channel_config == 0 && !encoder_names_by_pce(&encoder) => {
                Some(Framing::Adts(f.with_channels(channels)))
            }
            other => other,
        };
        let frame_size = frame_size_of(&encoder);
        let enc_format = encoder.format();
        let fixed = encoder.frame_size() > 0;
        // Every lossless encoder that takes a short last frame, not FLAC's
        // alone: ALAC frames 4096 samples at a time, and a re-encoded .mov
        // ended in up to 85 ms of silence the recording never had.
        let short_last = unsafe {
            let codec = (*encoder.as_ptr()).codec;
            let desc = ff::ffi::avcodec_descriptor_get(target.into());
            !codec.is_null()
                && (*codec).capabilities & ff::ffi::AV_CODEC_CAP_SMALL_LAST_FRAME as i32 != 0
                && !desc.is_null()
                && (*desc).props & ff::ffi::AV_CODEC_PROP_LOSSLESS != 0
        };
        let layout = encoder.channel_layout();
        // What the encoder settled on, which is the rate asked for wherever
        // the codec has it and the nearest it does have otherwise.
        let out_rate = encoder.rate();
        // The encoder's delay as a lead of silence: see [`lead_in`]. Without
        // it, AC-3's first packet covered 256 samples of priming and 1280 of
        // the recording and was thrown away whole for the priming in it --
        // the first 27 ms of every re-encoded AC-3 track, 14 ms of MP2's.
        // Zero for AAC, whose delay is a whole frame.
        let lead = if fixed {
            let delay = unsafe { (*encoder.as_ptr()).initial_padding.max(0) as usize };
            lead_in(delay, frame_size) as i64
        } else {
            0
        };
        let wide = (int32_pcm(params.id())
            && int32_pcm(encoder_for(target))
            && matches!(enc_format, ff::format::Sample::I32(_))
            && out_rate == audio.sample_rate
            && channels == audio.channels
            && framing.is_none())
        .then(|| Wide {
            stage: vec![Vec::new(); channels as usize],
            pending: vec![Vec::new(); channels as usize],
            ready: vec![vec![0; lead as usize]; channels as usize],
        });
        // Planar float in and planar float out: the resampler is here to
        // change the rate and nothing else, because the channels have
        // already been put right per frame on the way in and the encoder's
        // own format is put on at the other end.
        let resample = (out_rate != audio.sample_rate)
            .then(|| {
                ff::software::resampling::Context::get(
                    PLANAR_F32,
                    layout,
                    audio.sample_rate,
                    PLANAR_F32,
                    layout,
                    out_rate,
                )
            })
            .transpose()?;
        Ok(Self {
            decoder,
            encoder,
            pending: vec![Vec::new(); channels as usize],
            frame_size,
            channels: channels as usize,
            resampler: None,
            remixed: ff::frame::Audio::empty(),
            rerate: None,
            rerated: ff::frame::Audio::empty(),
            sample_rate: audio.sample_rate,
            out_rate,
            resample,
            ready: vec![vec![0.0; lead as usize]; channels as usize],
            fed: 0,
            last_pts: None,
            last_pos: -1,
            last_frames: Vec::new(),
            window: None,
            next: 0,
            opens: 0,
            stage: vec![Vec::new(); channels as usize],
            stage_tail: 0,
            stage_head: 0,
            lead,
            framing,
            enc_format,
            to_encoder: None,
            feeding: ff::frame::Audio::empty(),
            fixed,
            short_last,
            layout,
            hidden: undeclared_delay(target),
            held: None,
            restates: encoder_for(target) == ff::codec::Id::FLAC,
            wide,
            ahead: None,
            last_n: 0,
            place_at: None,
            over: 0,
            reach: 0,
            ran_to: 0,
            heard_to: None,
        })
    }

    /// Pad the track's last frame out to a whole one, for a file that cannot
    /// say how long a short one is.
    ///
    /// A TTA frame does not state its length, and Matroska has nowhere for
    /// it either: libavformat works the last one's out from the file's
    /// duration, in milliseconds and over every track. A sample out, and the
    /// decoder turns the frame away -- up to 1.04 s of the end of a TTA
    /// track re-encoded into an `.mkv`. A `.tta` states its length to the
    /// sample, and every other lossless codec's frames state their own.
    pub fn whole_frames_only(&mut self) {
        // SAFETY: the encoder is open; its context is read, not kept.
        if unsafe { (*self.encoder.as_ptr()).codec_id } == ff::ffi::AVCodecID::AV_CODEC_ID_TTA {
            self.short_last = false;
        }
    }

    /// Point this at another recording's track, keeping everything it has
    /// written so far.
    ///
    /// **What crosses a join is the encoder; what changes is the decoder in
    /// front of it.** Several recordings can be written into one file, and
    /// where one of them does not carry the sound the file is declared as,
    /// its track is decoded and written afresh. The output track is still
    /// one track: the samples are laid end to end, `fed` counts them from
    /// the file's own beginning, and a second encoder started at the join
    /// would number its frames from nought and write the rest of the file
    /// on top of what is already there.
    ///
    /// What is dropped is everything that describes the recording being
    /// read: the decoder, the rate its samples arrive at, the resampler
    /// built between that rate and the output's, and the last timestamp
    /// seen -- which belongs to another file's clock, and against which the
    /// next recording's opening frames would look like frames already
    /// taken.
    ///
    /// What is kept is everything that describes the output -- the encoder,
    /// the count, and the samples already decoded and not yet framed.
    pub fn retune(&mut self, params: ff::codec::Parameters, audio: &AudioInfo) -> Result<()> {
        // A packet held back belongs to the recording before, and is read
        // by its decoder.
        self.settle_ahead()?;
        if !int32_pcm(params.id()) || audio.sample_rate != self.sample_rate {
            self.wide = None;
        }
        self.decoder = track_decoder(params, audio)?;
        self.last_pts = None;
        self.last_pos = -1;
        self.heard_to = None;
        self.last_frames.clear();
        // The next recording's windows are counted on its own clock, and can
        // be the same numbers as the last one's.
        self.close_window();
        self.window = None;
        // Built per frame from the shape the decoder hands over, so it
        // would rebuild itself -- but only when the shape changes, and the
        // shape can be the same one while the recording behind it is not.
        self.resampler = None;
        self.rerate = None;
        if self.sample_rate != audio.sample_rate {
            // What is waiting was read at the last recording's rate, and the
            // resampler built for it is still holding that recording's last
            // few milliseconds. Both go over to the output's rate now, while
            // the rate they are counted at is still theirs: left for the next
            // `drain`, the fade-out held back at the end of the last range was
            // converted as though it were the next recording's, and came out
            // at the wrong pitch and the wrong length.
            self.convert()?;
            self.flush_resampler()?;
            self.sample_rate = audio.sample_rate;
            self.resample = (self.out_rate != audio.sample_rate)
                .then(|| {
                    ff::software::resampling::Context::get(
                        PLANAR_F32,
                        self.layout,
                        audio.sample_rate,
                        PLANAR_F32,
                        self.layout,
                        self.out_rate,
                    )
                })
                .transpose()?;
        }
        Ok(())
    }

    /// What the output stream has to say about itself once this encoder is
    /// the one producing the packets.
    ///
    /// Not the source stream's parameters: they describe a different
    /// bitstream. MPEG-TS in particular reframes raw AAC into ADTS using the
    /// stream's own extradata, and given the wrong extradata it writes a PID
    /// full of bytes no decoder can find a sync word in.
    ///
    /// Moot when the frames leave here framed already and carry the source's
    /// own channels -- then the source's parameters are the true ones,
    /// because the frames are the same shape as the source's were. A downmix
    /// makes them a different shape, and these the true ones again.
    pub fn parameters(&self) -> ff::codec::Parameters {
        let mut par = ff::codec::Parameters::new();
        unsafe {
            ff::ffi::avcodec_parameters_from_context(par.as_mut_ptr(), self.encoder.as_ptr());
            // The encoder is AAC's either way, and what leaves here in LATM
            // framing is a LATM stream. Declared as the encoder's, a
            // transport stream took the frames for raw AAC and put an ADTS
            // header in front of each LATM one: a folded 4K recording's
            // sound came out as nothing a decoder could read.
            if matches!(self.framing, Some(Framing::Latm(_))) {
                (*par.as_mut_ptr()).codec_id = ff::codec::Id::AAC_LATM.into();
            }
            // An Opus encoder states its delay as the stream's pre-skip, in
            // its OpusHead, for a player to drop off the head. The packet
            // that delay sits in is never written (see `collect`): the first
            // one written already opens on the track's first sample. Left
            // stated, a player dropped 6.5 ms of the sound itself, and a
            // `.opus` or `.mka` re-encoded whole played that much early.
            let raw = &mut *par.as_mut_ptr();
            if raw.codec_id == ff::ffi::AVCodecID::AV_CODEC_ID_OPUS {
                raw.initial_padding = 0;
                if !raw.extradata.is_null() && raw.extradata_size >= 12 {
                    let head = std::slice::from_raw_parts_mut(raw.extradata, 12);
                    if &head[..8] == b"OpusHead" {
                        head[10] = 0;
                        head[11] = 0;
                    }
                }
            }
        }
        par
    }

    /// Decode a packet and keep whatever falls inside `[from, to)` samples of
    /// the source timeline.
    ///
    /// `at_out` is where on the output the window's first sample belongs, in
    /// seconds, where the caller knows. **The sound is kept on the pictures'
    /// clock rather than laid end to end.** Counted only by what was fed,
    /// every stretch the track was missing -- a dropout in a broadcast, a
    /// track that starts after the pictures or stops before them, a joined
    /// recording without it -- moved everything after it earlier by as much,
    /// and the sound ran ahead of the pictures from there to the end.
    pub fn take(
        &mut self,
        packet: &ff::Packet,
        audio: &AudioInfo,
        start_time: f64,
        window: (i64, i64),
        fades: Fades,
        at_out: Option<f64>,
    ) -> Result<()> {
        let fresh = self.window != Some(window);
        if fresh {
            // What was held back belongs to the window before.
            self.settle_ahead()?;
            self.close_window();
            self.window = Some(window);
            self.next = window.0;
            self.reach = window.0;
            self.ran_to = window.0;
            self.over = 0;
            self.opens = window.0;
            self.stage_tail = fades.tail;
            self.stage_head = fades.head;
            if let Some(at) = at_out {
                self.align(at);
            }
        }
        // **The same stamp is not always the same packet.** A Matroska
        // file keeps milliseconds and a TrueHD access unit lasts 0.83 of
        // one, so one in six of them shares its stamp with the one before
        // (and a TrueHD track stored without durations is read that way).
        // Taken for the one before offered again, each was never decoded:
        // re-encoded -- joined onto an AAC recording, or asked for as AAC
        // -- 100 s of such a track came out as 88 s of sound laid end to
        // end, drifting 12 s ahead of its pictures. A packet offered again
        // is read again from the same place in the file, or from before it
        // (the one ahead of it with the same stamp); one read from further
        // on is a packet of its own.
        let pos = packet.position() as i64;
        let again = |pts: i64, last: i64| {
            pts < last || (pts == last && (pos < 0 || self.last_pos < 0 || pos <= self.last_pos))
        };
        if let (Some(pts), Some(last)) = (packet.pts(), self.last_pts) {
            if again(pts, last) {
                // Decoded already, for the window before this one -- but a
                // window that opens inside the last frame decoded, less than
                // a frame after the one before closed, has its opening in
                // that frame and nowhere else. Taken only for that window,
                // its opening was never taken at all: up to a frame of sound
                // missing at every such seam, and in a file laid end to end
                // everything after it that much early.
                if fresh {
                    let held = std::mem::take(&mut self.last_frames);
                    for frame in &held {
                        self.take_frame(frame, audio, start_time, window, fades)?;
                    }
                    self.last_frames = held;
                }
                return Ok(());
            }
        }
        // **One frame stamped seconds ahead is not a hole.** A damaged PES
        // header knocks a frame's stamp ahead while the frame itself sits
        // where it always was. Taken at its stamp, the stretch up to it was
        // laid down as silence and every frame after it, stamped behind it,
        // was passed over as one offered again: `--audio-mode reencode` of
        // a broadcast with one sound frame 0.73 s ahead lost 0.73 s of the
        // range's sound to silence (seconds, for a stamp further on). So a
        // packet stamped more than half a frame past where the sound has
        // reached waits for the next one: back where the sound goes on, the
        // held one is passed over, a frame's hole as the copy leaves it
        // (see `end_doubted` in [`crate::cut`]); anything else, a real hole
        // in the sound, and it is taken first, as it always was. Every frame
        // of an ordinary recording comes after the one before it, so what is
        // taken and in what order is unchanged.
        if let Some(first) = self.stamped_at(packet, audio, start_time) {
            let slack = (self.last_n / 2).max(i64::from(self.sample_rate) / 100);
            if let Some(held) = self.ahead.take() {
                // Carrying on from where the held one belongs: a frame after
                // the sound reached, the held one's own place. Or stamped
                // behind the held one at all -- frames lost right after it,
                // so that this one does not carry on from the sound either:
                // taken at its stamp, the held one laid its silence down,
                // and this frame and every one after it, no longer offered
                // again, went out behind it, the rest of the range (all the
                // rest, sound-only) as late as the stamp was wrong. Its own
                // hole is this frame's to fill, below. The copy reads it
                // the same way (`next` in `take_audio`, [`crate::cut`]).
                //
                // **Laid where it belongs, not passed over.** Its sound is
                // the recording's own, only its stamp is wrong: a whole
                // frame before this one, or end to end where this one
                // carries on from the sound, as the copy and `sound` lay it.
                // Passed over, its place was laid as silence, and the
                // decoder, handed the frame after it with the one before,
                // made a click of the seam. An Ogg Vorbis track (.ogv) has
                // one at every change from long blocks to short:
                // libavformat stamps one packet 448 samples late and the
                // next where it belongs, and at 44.1 kHz that is past the
                // slack.
                let behind = self.stamped_at(&held.packet, &held.audio, held.start_time).is_some_and(|h| first < h);
                // **Unless it was read from before what has been taken since.**
                // A frame stamped ahead out of the stretch before this window
                // (a re-encoded head of a range, refusing it there) is handed
                // on to the window its stamp falls in, after the frames that
                // really followed it went out in the stretch before. Its own
                // place has gone by: laid end to end here it was its sound
                // twice and the rest of the range a frame late. Passed over,
                // as it was before frames were laid where they belong. A
                // frame read in file order -- the Ogg one, the one before
                // frames lost -- is from no earlier than the last taken.
                //
                // **Nor where the frame taken last had no place in the file.**
                // That is a frame libavformat pieced together from a PES
                // whose head was not there, carrying the stamp of the frame
                // read after it -- this one, before its own stamp was knocked
                // ahead. It already stands in the held one's place (read in
                // order, the held one is its twin, offered again), and laid
                // there as well it was one frame too many: the rest of the
                // range, all of a sound-only file, a frame late. Only where
                // this one carries on from the sound with no room left for
                // the held one: no place in the file is also every frame of
                // a PES after its first (an MP2 or AAC broadcast that packs
                // two or more frames to a PES, a DVD's AC-3), and there the
                // frame after one stamped ahead of a PES of its own leaves
                // its place open, where the copy lays it. Passed over, that
                // frame was silence.
                let held_at = held.packet.position() as i64;
                let pieced = self.last_pts.is_some() && self.last_pos < 0 && first - self.next <= slack;
                let gone_by = pieced || (held_at >= 0 && self.last_pos >= 0 && held_at < self.last_pos);
                if gone_by && (behind || first - self.next <= self.last_n + slack) {
                    if std::env::var("SMARTCUT_DEBUG").is_ok() {
                        crate::say!("  sound frame stamped ahead of the sound around it passed over (re-encoded; read before the frames taken)");
                    }
                } else if behind || first - self.next <= self.last_n + slack {
                    if std::env::var("SMARTCUT_DEBUG").is_ok() {
                        crate::say!("  sound frame stamped ahead of the sound around it laid where it belongs (re-encoded)");
                    }
                    // End to end where this one carries on; after frames
                    // lost, a whole frame before this one. Not by the held
                    // packet's own length where it carries on: an Ogg Vorbis
                    // packet's says the block's, and the frame it decodes to
                    // is the overlap with the block before.
                    let at = if behind && first - self.next > self.last_n + slack {
                        let own = self.own_samples(&held.packet, &held.audio).unwrap_or(self.last_n);
                        (first - own).max(self.next)
                    } else {
                        self.next
                    };
                    self.place_at = Some(at);
                    let done = self.decode(&held.packet, &held.audio, held.start_time, held.window, held.fades);
                    self.place_at = None;
                    done?;
                } else {
                    self.decode(&held.packet, &held.audio, held.start_time, held.window, held.fades)?;
                }
                // **Offered again after the held one, as above.** The test
                // above ran before the held one was taken, against the
                // packet before it. A broadcast's lost TS packets leave
                // libavformat a frame pieced from what was left, with no
                // place in the file and the next frame's stamp, and then
                // that frame: read with the held one taken first, as it was
                // before anything was held, it is the one offered again. Taken
                // as well, both went down, and the rest of the range's sound
                // (all the rest, sound-only) was a frame late.
                if let (Some(pts), Some(h)) = (packet.pts(), held.packet.pts()) {
                    let at = held.packet.position() as i64;
                    if pts == h && (pos < 0 || at < 0 || pos <= at) {
                        return Ok(());
                    }
                }
            }
            // Held at the slack a hole before this frame is filled at (see
            // `take_frame`), where its own length is shorter than the last
            // frame's: a short Vorbis block after a long one, stamped 448
            // samples late, went down after 10 ms of silence at 44.1 kHz,
            // and an Ogg Vorbis track re-encoded (a `.wav` of it, a fade, an
            // `--audio-mode reencode` cut) ran 2.6 % long, half a second late
            // after twenty. Frames of one length are held as they were.
            let own_slack = self
                .own_samples(packet, audio)
                .map_or(slack, |n| slack.min((n / 2).max(i64::from(self.sample_rate) / 100)));
            if self.last_n > 0
                && self.next > self.opens.max(window.0)
                && first - self.next > own_slack
            {
                self.ahead = Some(Ahead { packet: packet.clone(), audio: audio.clone(), start_time, window, fades });
                return Ok(());
            }
        }
        self.decode(packet, audio, start_time, window, fades)
    }

    /// The recording's sample a packet's stamp puts it at, as `take_frame`
    /// reads a frame's.
    fn stamped_at(&self, packet: &ff::Packet, audio: &AudioInfo, start_time: f64) -> Option<i64> {
        let t = packet.pts()? as f64 * audio.time_base - start_time;
        t.is_finite()
            .then(|| ((t * self.sample_rate as f64).round() as i64).clamp(i64::MIN / 4, i64::MAX / 4))
    }

    /// How long a packet says it lasts, in the recording's samples, where it
    /// says. See `take`.
    fn own_samples(&self, packet: &ff::Packet, audio: &AudioInfo) -> Option<i64> {
        let n = packet.duration() as f64 * audio.time_base * self.sample_rate as f64;
        (packet.duration() > 0 && n.is_finite() && n >= 1.0).then(|| (n.round() as i64).min(i64::MAX / 4))
    }

    /// Take a packet held back by `take`, where nothing came after it to say
    /// what it was: as it always was taken.
    fn settle_ahead(&mut self) -> Result<()> {
        match self.ahead.take() {
            Some(held) => self.decode(&held.packet, &held.audio, held.start_time, held.window, held.fades),
            None => Ok(()),
        }
    }

    /// Decode a packet `take` has passed and keep what falls in `window`.
    fn decode(
        &mut self,
        packet: &ff::Packet,
        audio: &AudioInfo,
        start_time: f64,
        window: (i64, i64),
        fades: Fades,
    ) -> Result<()> {
        let pos = packet.position() as i64;
        if packet.pts().is_some() {
            self.last_pos = pos;
        }
        self.last_pts = packet.pts().or(self.last_pts);
        self.last_frames.clear();
        let first = self.place_at.or_else(|| self.stamped_at(packet, audio, start_time));
        if first.is_some_and(|first| self.opens_after_a_hole(first, window)) {
            forget_the_sound_before(&mut self.decoder, audio);
        }
        if self.decoder.send_packet(packet).is_err() {
            return Ok(());
        }
        let mut frame = ff::frame::Audio::empty();
        let mut n = 0;
        while self.decoder.receive_frame(&mut frame).is_ok() {
            n += frame.samples() as i64;
            self.heard_to = first.map(|first| first + n);
            self.take_frame(&frame, audio, start_time, window, fades)?;
            // A reference, not a copy: the decoder hands its next frame over
            // in a buffer of its own.
            let mut held = ff::frame::Audio::empty();
            if unsafe { ff::ffi::av_frame_ref(held.as_mut_ptr(), frame.as_ptr()) } >= 0 {
                self.last_frames.push(held);
            }
        }
        Ok(())
    }

    /// Whether the frame at `first` is the first this window has, after a
    /// dropout that the window opens in. See [`after_a_hole`].
    fn opens_after_a_hole(&self, first: i64, window: (i64, i64)) -> bool {
        let opens = self.opens.max(window.0);
        self.next == opens && first < window.1 && after_a_hole(&self.decoder, self.heard_to, first, opens)
    }

    /// Keep whatever of one decoded frame falls inside `window`. See `take`.
    fn take_frame(
        &mut self,
        frame: &ff::frame::Audio,
        audio: &AudioInfo,
        start_time: f64,
        window: (i64, i64),
        fades: Fades,
    ) -> Result<()> {
        let Some(pts) = frame.pts() else { return Ok(()) };
        // Left as a hole, which the next frame fills with silence. See
        // [`implausible_rate`]: brought to the track's rate, one such
        // frame was hundreds of megabytes a channel.
        if implausible_rate(frame.rate(), self.sample_rate) {
            return Ok(());
        }
        let t = pts as f64 * audio.time_base - start_time;
        // Held well inside i64: a crafted time stamp saturates the cast,
        // and the frame's length added to it then overflowed.
        let mut first = ((t * self.sample_rate as f64).round() as i64).clamp(i64::MIN / 4, i64::MAX / 4);
        let placed = self.place_at.is_some();
        if let Some(at) = self.place_at {
            first = at;
        }
        // On a clock coarser than a sample -- a Matroska track keeps
        // milliseconds, 44 or 48 samples -- a frame's stamp is its start
        // rounded, and a frame that follows on within that rounding does
        // follow on: it opens where the one before stopped. Placed by its
        // stamp, the window's end was read against the last frame's
        // rounding, and every range came out up to half a millisecond longer
        // or shorter than it was asked to be (a ten second `.flac` of a
        // 44.1 kHz FLAC Matroska one sample short, a one second `.wav` five).
        let tick = audio.time_base * f64::from(self.sample_rate);
        if tick > 1.0 && self.next > self.opens.max(window.0) && (first - self.next).abs() as f64 <= tick {
            first = self.next;
        }
        // How long the frame lasts, in the recording's samples. Not its
        // own count where it arrived at another rate -- the programme
        // before this one, at the head of a broadcast recording -- or
        // its samples were laid down as though they were the track's,
        // and that stretch played fast and pulled the rest of the range
        // ahead of its pictures.
        let n = match frame.rate() {
            r if r > 0 && r != self.sample_rate => {
                frame.samples() as i64 * i64::from(self.sample_rate) / i64::from(r)
            }
            _ => frame.samples() as i64,
        };
        if placed {
            self.place_at = Some(first + n);
        }
        let opens = self.opens.max(window.0);
        let lo = opens.max(first);
        let hi = window.1.min(first + n);
        if hi <= lo {
            return Ok(());
        }
        self.last_n = n;
        // A hole in the track: silence for it, so that what follows
        // stays where it was. Under half a frame is the timestamps'
        // own rounding -- a Matroska track keeps milliseconds, a few
        // dozen samples either way -- and is read past, as it always was.
        //
        // Half a frame and not a whole one: a hole of exactly one frame is
        // what a broadcast's single damaged frame leaves (the decoder
        // refuses it, or the demuxer never hands it over), and it was read
        // past as well. Every such frame moved the rest of the range a
        // frame earlier: a recording with one AAC frame dropped, cut with
        // its sound re-encoded, came out 1024 samples short and 21 ms ahead
        // of its pictures from the drop on, and a frame further at each
        // drop after that.
        let slack = (n / 2).max(i64::from(self.sample_rate) / 100);
        // **Less the sound already laid down past `next`.** A frame whose
        // stamp alone was knocked back by less than a frame (more and it is
        // one offered again) is laid whole where the sound had reached, yet
        // moved `next` only to where its stamp says it ends: the frame after
        // it, carrying on where it belongs, looked like a hole that long and
        // got silence for it. A broadcast's AC-3 or MP2 frame 22.8 ms back
        // (a whole PES of them, MP2) put the rest of the range that much
        // late, re-encoded; 11.4 ms for AAC. How far the sound laid down
        // runs past `next` is measured at such a frame, and a hole of just
        // that length after it, to the stamps' own rounding, is no hole.
        // Any other hole is filled as it always was: lost TS packets leave
        // frames pieced from a false sync, decoded at another rate and
        // running on over the next one, and a frame lost after it -- a hole
        // a few milliseconds off what ran past -- is a hole of its own.
        // A frame in order is never stamped a quarter of a frame behind
        // `next`, so for every other one nothing changes.
        let gap = lo - self.next;
        let close = (tick.ceil() as i64).max(2);
        let ran_past = self.over > 0 && (gap - self.over).abs() <= close;
        // **And where whole frames were lost right after such a frame**, the
        // hole is those frames and no more: what ran past is taken off it.
        // Filled whole, the frame after the knocked one lost as well (a
        // burst of damage takes both), the rest of the range was late by the
        // knock, 11.4 ms for AAC and 22.8 for AC-3 or MP2, as before what ran
        // past was measured. Only where what is left is whole frames, to
        // the stamps' rounding: the run-on of a frame pieced from a false
        // sync is no such length, and those holes are filled as they were.
        let rest = gap - self.over;
        let whole = self.over > 0 && n > 0 && rest > slack && (rest % n <= close || n - rest % n <= close);
        if gap > slack && !ran_past {
            let lay = if whole { rest } else { gap };
            self.silence(lay as usize);
            self.reach += lay;
        }
        if ran_past || gap.abs() > close {
            self.over = 0;
        }
        // Inside the slack as well, from a quarter of a frame back to under a
        // whole one, where the sound laid down stands exactly at `next`: an
        // MP2 frame 11.4 ms back with the PES after it lost left the rest of
        // the range that much late. Clear of the stamps' own rounding
        // (`close`) and of the few samples a phone's clock wanders either way.
        //
        // **Neither that, nor the end drawn in below, for Vorbis.** Its frames
        // are as long as the blocks they overlap, and libav stamps them from
        // the block sizes: at 16-32 kHz a clean `.ogv` has short blocks half
        // a block behind a `next` the sound stands at, and blocks 448 samples
        // back past the slack, with the frames after them carrying on from
        // there -- and the end drawn in by what that left in `over` cut the
        // range short, by up to 14 ms, and the next range that much early,
        // where 0.9.13 laid it right. Nothing knocks a Vorbis stamp (no
        // broadcast carries it), so it is taken as 0.9.13 took it.
        //
        // **Measured from where the frame before really ended**, past the
        // window's end as well: `next` is held to it. A frame knocked back
        // across a range's end -- an MP2 frame of a .ts 11.4 ms back, from
        // just after the end to 6 ms before it -- stood 11.4 ms behind the
        // sound, but only 6 ms (under a quarter of its 26 ms) behind a `next`
        // held at the end, so it was laid there: the range 6 ms long, and the
        // next one that much late to its own end (44.1 kHz). Everywhere else
        // the two are the same.
        let blocks = audio.codec == "vorbis";
        let back = self.next - lo;
        let back_run = self.ran_to.max(self.next) - lo;
        let knocked = back > slack
            || (!blocks && back_run > close && 4 * back_run > n && back_run < n && self.reach == self.next);
        self.next = self.next.max(hi);
        self.ran_to = self.ran_to.max(first + n).max(self.next);
        // A damaged frame decoded as some other number of channels than the
        // track has, in no order swresample can rematrix -- 53 of them, at a
        // broadcast's join into a commercial -- is silence for its length,
        // rather than the EINVAL that ended the cut. See `decode_on`.
        let src = match conform(&mut self.resampler, &mut self.remixed, frame, self.layout, PLANAR_F32) {
            Ok(src) => src,
            Err(_) if frame.channels() != audio.channels => {
                self.silence((hi - lo) as usize);
                self.reach += hi - lo;
                if knocked {
                    self.over = (self.reach - self.next).max(0);
                }
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let rerated = src.rate() > 0 && src.rate() != self.sample_rate;
        let src = if rerated {
            rerate(&mut self.rerate, &mut self.rerated, src, self.sample_rate)?
        } else {
            src
        };
        // At the recording's rate now, so the window counts in the
        // frame's own samples; clamped all the same, so a shorter frame
        // than was asked for cannot index past its buffers.
        let have = src.samples();
        let a = ((lo - first) as usize).min(have);
        let mut b = ((hi - first) as usize).min(have);
        // **Not past the window's end where the sound runs past `next`.**
        // The frame is clamped to the window by its stamp, but a knocked one
        // (and the frames after it in the same PES) is laid at `reach`: the
        // MP2 of a .ts knocked 22.8 ms back in the last frames of a range
        // ran up to that far past its end, and under the 20 ms `align`
        // takes back, the next range was that much late to its own end.
        if !blocks && (knocked || self.over > 0) {
            b = b.min(a + (window.1 - self.reach).max(0) as usize);
        }
        take_samples(src, self.channels, &mut self.stage, (a, b));
        self.reach += (b - a) as i64;
        if knocked {
            self.over = (self.reach - self.next).max(0);
        }
        // And as integers, from the frame as it was decoded.
        if let Some(w) = self.wide.as_mut() {
            let at = self.stage[0].len() - (b - a);
            if rerated || !take_ints(frame, &mut w.stage, (a, b), &self.stage, at) {
                self.wide = None;
            }
        }
        // The fade rides on the samples as they are taken, before the
        // resampler and before the encoder: what is asked for is a shape
        // on the recording's sound, and this is the last place the sound
        // is still the recording's. The fade-in only: the fade-out is
        // put on when the window closes, where the sound really ended.
        let head = Fades { head: fades.head, tail: 0 };
        if head.any() && b > a {
            let added = b - a;
            for ch in self.stage.iter_mut().take(self.channels) {
                let held = ch.len();
                fade_run(&mut ch[held - added..], first + a as i64, (opens, window.1), head);
            }
            if let Some(w) = self.wide.as_mut() {
                for ch in w.stage.iter_mut() {
                    let held = ch.len();
                    for (i, v) in ch[held - added..].iter_mut().enumerate() {
                        *v = scaled(*v, fade_gain(first + (a + i) as i64, (opens, window.1), head));
                    }
                }
            }
        }
        self.spill();
        Ok(())
    }

    /// Silence, at the recording's rate, after what is waiting.
    fn silence(&mut self, samples: usize) {
        for ch in self.stage.iter_mut().take(self.channels) {
            ch.extend(std::iter::repeat_n(0.0, samples));
        }
        if let Some(w) = self.wide.as_mut() {
            for ch in w.stage.iter_mut() {
                ch.extend(std::iter::repeat_n(0, samples));
            }
        }
        self.spill();
    }

    /// Hand on everything but what the fade-out may yet fall on.
    fn spill(&mut self) {
        let keep = self.stage_tail.max(0) as usize;
        let len = self.stage[0].len();
        if len <= keep {
            return;
        }
        for ch in 0..self.channels {
            let out: Vec<f32> = self.stage[ch].drain(..len - keep).collect();
            self.pending[ch].extend(out);
        }
        if let Some(w) = self.wide.as_mut() {
            for ch in 0..self.channels {
                let out: Vec<i32> = w.stage[ch].drain(..len - keep).collect();
                w.pending[ch].extend(out);
            }
        }
    }

    /// The window is over: put the fade-out on and hand the rest on.
    ///
    /// **Aimed at the last sample there was, not at the window's end.** A
    /// range cut to the pictures at the end of a recording runs on past the
    /// sound -- a broadcast's audio stops a little before its pictures do --
    /// and a ramp aimed at the range's end was still a fifth of the way up
    /// when the sound ran out: the fade-out stopped dead at a quarter of its
    /// level. The patched frames of a spliced track were put right the same
    /// way; see `ends` in [`boundary_patches`].
    fn close_window(&mut self) {
        let len = self.stage[0].len();
        if len > 0 && self.stage_tail > 0 {
            if let Some((from, _)) = self.window {
                let fades = Fades { head: 0, tail: self.stage_tail };
                let first = self.next - len as i64;
                // Where the sound stopped short of the window and the fade-in
                // reaches into this, the quieter of the two and not both, as
                // [`fade_gain`] has it for the frames of a smart cut.
                let (opens, head) = (self.opens.max(from), Fades { head: self.stage_head, tail: 0 });
                let end = self.next;
                let gain = |at: i64| {
                    let tail = fade_gain(at, (from, end), fades);
                    let on = fade_gain(at, (opens, end), head);
                    if tail < on { tail / on } else { 1.0 }
                };
                for ch in self.stage.iter_mut().take(self.channels) {
                    for (i, s) in ch.iter_mut().enumerate() {
                        *s *= gain(first + i as i64);
                    }
                }
                if let Some(w) = self.wide.as_mut() {
                    for ch in w.stage.iter_mut() {
                        for (i, v) in ch.iter_mut().enumerate() {
                            *v = scaled(*v, gain(first + i as i64));
                        }
                    }
                }
            }
        }
        for ch in 0..self.channels {
            let out = std::mem::take(&mut self.stage[ch]);
            self.pending[ch].extend(out);
        }
        if let Some(w) = self.wide.as_mut() {
            for ch in 0..self.channels {
                let out = std::mem::take(&mut w.stage[ch]);
                w.pending[ch].extend(out);
            }
        }
    }

    /// Fill up to `at` seconds of the output with silence, where the sound
    /// laid down so far falls short of it.
    ///
    /// **And where it runs past it, open this window that much later.**
    /// Sound already written is not taken back; what is given up instead is
    /// the same length off the head of this window, which is what the copied
    /// sound of a smart cut does at the same place (it opens on a later
    /// frame -- `pick_from` in [`crate::cut`]). A window is the range's two
    /// times, and the pictures written for it can be fewer: a range that
    /// ends at a recorder BD-RE seam wrote a picture's worth less than its
    /// window. Left to run on, every such seam put the rest of the sound a
    /// picture later than its pictures, and nothing ever brought it back --
    /// a recorder title cut across three seams with its sound re-encoded
    /// was 26-73 ms late after each of them, where the same cut's copied
    /// sound was on time.
    fn align(&mut self, at: f64) {
        let out = f64::from(self.out_rate.max(1));
        let laid = (self.fed - self.lead) as f64
            + self.ready[0].len() as f64
            + self.pending[0].len() as f64 * out / f64::from(self.sample_rate.max(1));
        let short = at * out - laid;
        // Twenty milliseconds, under which the frames at a seam decide.
        if short > out / 50.0 {
            let samples = short * f64::from(self.sample_rate) / out;
            self.silence(samples.round() as usize);
        } else if -short > out / 50.0 {
            if let Some((from, to)) = self.window {
                let skip = (-short * f64::from(self.sample_rate) / out).round() as i64;
                self.opens = from.saturating_add(skip).min(to);
                self.next = self.opens;
                self.reach = self.opens;
                self.ran_to = self.opens;
                self.over = 0;
            }
        }
    }

    /// The rate the track is written at, which is not always the rate it was
    /// asked for: the encoder has the last word. What the output stream says
    /// about itself, and what its packets are timed against, both come from
    /// here.
    pub fn rate(&self) -> u32 {
        self.out_rate
    }

    /// Where the sound laid down so far reaches on the output, in seconds:
    /// what [`Reencoder::align`] counts, and the fade-out the window taken
    /// last still holds back (see `spill`), none of which is written until
    /// the next window opens. Not what has come out of the encoder, which
    /// holds a frame or two back.
    ///
    /// **And a packet still held to see what follows it** (`ahead` in
    /// `take`), which the next window takes, with the silence before it,
    /// before it is aligned. One frame back after a dropout of more than half
    /// a second, right at a range's end, is held there: uncounted, the
    /// dropout looked like a track that had run out, and the caller moved
    /// every range after the next that much early, over sound already laid.
    pub fn laid_secs(&self) -> f64 {
        let out = f64::from(self.out_rate.max(1));
        let rate = f64::from(self.sample_rate.max(1));
        let held = self
            .ahead
            .as_ref()
            .and_then(|h| Some((self.stamped_at(&h.packet, &h.audio, h.start_time)?, h.window.1)))
            .map_or(0, |(first, end)| (end.min(first + self.last_n) - self.next).max(0));
        ((self.fed - self.lead) as f64 + self.ready[0].len() as f64) / out
            + (self.pending[0].len() + self.stage[0].len()) as f64 / rate
            + held as f64 / rate
    }

    /// Move what is waiting at the recording's rate over to the output's.
    ///
    /// A no-op but a move where the two rates agree, which is the ordinary
    /// case: `ready` is then simply where `pending` ends up.
    fn convert(&mut self) -> Result<()> {
        if self.pending[0].is_empty() {
            return Ok(());
        }
        let Some(ctx) = self.resample.as_mut() else {
            for ch in 0..self.channels {
                let taken = std::mem::take(&mut self.pending[ch]);
                self.ready[ch].extend(taken);
            }
            if let Some(w) = self.wide.as_mut() {
                for ch in 0..self.channels {
                    let taken = std::mem::take(&mut w.pending[ch]);
                    w.ready[ch].extend(taken);
                }
            }
            return Ok(());
        };
        // Resampled, the samples are no longer the recording's.
        self.wide = None;
        let n = self.pending[0].len();
        let mut input = ff::frame::Audio::new(PLANAR_F32, n, self.layout);
        input.set_rate(self.sample_rate);
        for ch in 0..self.channels {
            let taken = std::mem::take(&mut self.pending[ch]);
            channel_mut(&mut input, ch)[..n].copy_from_slice(&taken);
        }
        // Room for everything the resampler is still holding as well as
        // everything it is about to be handed. Asked for less it keeps the
        // remainder rather than losing it, but keeping it is a buffer that
        // only grows, so the sum is done properly: the delay is asked for in
        // output samples, and the input is scaled into them.
        let held = unsafe { ff::ffi::swr_get_delay(ctx.as_mut_ptr(), i64::from(self.out_rate)) };
        let room = held.max(0) as usize
            + (n as u64 * u64::from(self.out_rate) / u64::from(self.sample_rate).max(1)) as usize
            + 32;
        let mut resampled = ff::frame::Audio::new(PLANAR_F32, room, self.layout);
        ctx.run(&input, &mut resampled)?;
        let made = resampled.samples();
        if made > 0 {
            take_samples(&resampled, self.channels, &mut self.ready, (0, made));
        }
        Ok(())
    }

    /// Push the resampler's own tail out, once nothing more is coming.
    ///
    /// A resampler runs a filter over its input and so is always a little
    /// behind it; what that filter still holds is the last few milliseconds
    /// of the track, and without this they are simply missing from the end.
    fn flush_resampler(&mut self) -> Result<()> {
        let Some(ctx) = self.resample.as_mut() else {
            return Ok(());
        };
        loop {
            let held =
                unsafe { ff::ffi::swr_get_delay(ctx.as_mut_ptr(), i64::from(self.out_rate)) };
            if held <= 0 {
                return Ok(());
            }
            let mut resampled = ff::frame::Audio::new(PLANAR_F32, held as usize + 32, self.layout);
            ctx.flush(&mut resampled)?;
            let made = resampled.samples();
            if made == 0 {
                return Ok(());
            }
            take_samples(&resampled, self.channels, &mut self.ready, (0, made));
        }
    }

    /// Hand the encoder every full frame that has accumulated.
    pub fn drain(&mut self, out: &mut Vec<(ff::Packet, i64)>) -> Result<()> {
        self.convert()?;
        // Read through by position and taken off the front once at the end.
        // Drained a frame at a time, every frame moved the whole of what was
        // behind it: a stretch of silence laid down in one go -- a joined
        // recording with no sound, a long dropout -- is millions of samples,
        // and framing it cost the square of that.
        let size = self.frame_size;
        let whole = self.ready[0].len() / size.max(1);
        for k in 0..whole {
            let at = k * size;
            let mut frame = ff::frame::Audio::new(PLANAR_F32, size, self.layout);
            frame.set_rate(self.out_rate);
            for ch in 0..self.channels {
                channel_mut(&mut frame, ch)[..size].copy_from_slice(&self.ready[ch][at..at + size]);
            }
            frame.set_pts(Some(self.fed));
            let ints = self
                .wide
                .as_ref()
                .and_then(|w| int_frame(&w.ready, at, size, self.layout, self.enc_format, self.out_rate));
            if let Some(mut ints) = ints {
                ints.set_pts(Some(self.fed));
                self.fed += self.frame_size as i64;
                self.encoder.send_frame(&ints)?;
                self.collect(out)?;
                continue;
            }
            self.fed += self.frame_size as i64;
            let feed = conform(
                &mut self.to_encoder,
                &mut self.feeding,
                &frame,
                self.layout,
                self.enc_format,
            )?;
            self.encoder.send_frame(feed)?;
            self.collect(out)?;
        }
        for ch in 0..self.channels {
            self.ready[ch].drain(..whole * size);
        }
        if let Some(w) = self.wide.as_mut() {
            for ch in w.ready.iter_mut() {
                ch.drain(..whole * size);
            }
        }
        Ok(())
    }

    /// Finish: pad the tail to a whole frame and flush the encoder.
    pub fn finish(&mut self, out: &mut Vec<(ff::Packet, i64)>) -> Result<()> {
        // Everything still on the input side, and then the resampler's own
        // tail after it -- in that order, or the last few milliseconds of
        // the track arrive in front of the samples they follow.
        self.settle_ahead()?;
        self.close_window();
        self.convert()?;
        self.flush_resampler()?;
        self.drain(out)?;
        let mut pad = 0;
        if !self.ready[0].is_empty() {
            if self.fixed && !self.short_last {
                let short = self.frame_size - self.ready[0].len();
                pad = short;
                for ch in 0..self.channels {
                    self.ready[ch].extend(std::iter::repeat_n(0.0, short));
                }
                if let Some(w) = self.wide.as_mut() {
                    for ch in w.ready.iter_mut() {
                        ch.extend(std::iter::repeat_n(0, short));
                    }
                }
            } else {
                // Nothing to pad up to. The tail goes out at its own length,
                // so the track ends where the recording did rather than up to
                // a frame of silence later.
                self.frame_size = self.ready[0].len();
            }
            self.drain(out)?;
        }
        // **An encoder with a delay and no flush keeps the last of the track.**
        // AC-3's, E-AC-3's and MP2's packets reach their delay (256 and 481
        // samples) short of what they were fed, and end of stream gives no
        // more. The padding covers that where it is long enough; where not,
        // up to 5 ms (MP2 10 ms) of the last sound was missing. One more
        // frame of silence brings it out.
        // SAFETY: the encoder is open; its context is read, not kept.
        let kept_back = unsafe {
            let c = &*self.encoder.as_ptr();
            let flushes = c.codec.is_null()
                || (*c.codec).capabilities & ff::ffi::AV_CODEC_CAP_DELAY as i32 != 0;
            if self.fixed && !self.short_last && !flushes { c.initial_padding.max(0) as usize } else { 0 }
        };
        if kept_back > pad {
            for ch in 0..self.channels {
                self.ready[ch].extend(std::iter::repeat_n(0.0, self.frame_size));
            }
            self.drain(out)?;
        }
        // An encoder holding back more than it declared holds the last of
        // the track as well, and has no flush to give it back: a frame of
        // silence after it pushes it out. The packet that held only priming
        // was not written (see `collect`), so the track keeps its length.
        if self.hidden > 0 {
            for ch in 0..self.channels {
                self.ready[ch].extend(std::iter::repeat_n(0.0, self.hidden as usize));
            }
            if let Some(w) = self.wide.as_mut() {
                for ch in w.ready.iter_mut() {
                    ch.extend(std::iter::repeat_n(0, self.hidden as usize));
                }
            }
            self.drain(out)?;
        }
        self.encoder.send_eof()?;
        self.collect(out)?;
        out.extend(self.held.take());
        Ok(())
    }

    fn collect(&mut self, out: &mut Vec<(ff::Packet, i64)>) -> Result<()> {
        loop {
            let mut packet = ff::Packet::empty();
            if self.encoder.receive_packet(&mut packet).is_err() {
                return Ok(());
            }
            // The priming packet holds the encoder's warm-up and the lead of
            // silence, and nothing of the audio, so there is nothing in it to
            // write. The rest are stamped from the first sample of the track.
            let Some(pts) = at_sample(&packet).map(|p| p - self.lead - self.hidden).filter(|&p| p >= 0)
            else {
                continue;
            };
            // Nothing to write, and nothing that can be: FLAC's encoder ends
            // on a packet of no bytes that only restates its STREAMINFO, and
            // ffmpeg-next refuses to write an empty packet with "Invalid
            // data found when processing input" -- which was the whole of
            // every FLAC track re-encoded, failed at its last packet. What it
            // restates goes with the frame before it, which is not written
            // yet: it arrives in the same flush, and the muxer reads it off
            // whichever packet carries it (the total length and the checksum
            // a .flac states in its header).
            //
            // Not yet written only because it is held back here: where the
            // track is a whole number of frames long, the last of them is
            // drained and handed out (and written) before the flush, and the
            // restated header had no packet left to go with. The `.flac`
            // then stated no length and no checksum.
            if packet.size() == 0 {
                if let Some((last, _)) = self.held.as_mut().or(out.last_mut()) {
                    carry_extradata(&packet, last);
                }
                continue;
            }
            let packet = match &self.framing {
                Some(f) => {
                    let mut framed = ff::Packet::copy(&f.wrap(packet.data().unwrap_or(&[])));
                    framed.set_flags(ff::packet::Flags::KEY);
                    framed
                }
                None => packet,
            };
            if self.restates {
                out.extend(self.held.replace((packet, pts)));
            } else {
                out.push((packet, pts));
            }
        }
    }
}

/// Put `from`'s restated stream header, where it has one, on `onto`.
fn carry_extradata(from: &ff::Packet, onto: &mut ff::Packet) {
    use ff::ffi::AVPacketSideDataType::AV_PKT_DATA_NEW_EXTRADATA;
    use ff::packet::{Mut, Ref};
    unsafe {
        let mut size = 0usize;
        let data = ff::ffi::av_packet_get_side_data(from.as_ptr(), AV_PKT_DATA_NEW_EXTRADATA, &mut size);
        if data.is_null() || size == 0 {
            return;
        }
        let dst = ff::ffi::av_packet_new_side_data(onto.as_mut_ptr(), AV_PKT_DATA_NEW_EXTRADATA, size);
        if !dst.is_null() {
            std::ptr::copy_nonoverlapping(data, dst, size);
        }
    }
}

/// The codecs a cut carries through byte for byte rather than re-encoding a
/// frame of.
///
/// DTS-HD and TrueHD are lossless extensions wrapped around a lossy core, and
/// libavformat's encoders for them write something else: `dca` writes the
/// core alone, `truehd` and `mlp` are experimental. A frame from either in
/// the middle of a lossless track is a hole in it, not a trim. So a boundary
/// on one of these lands on a whole frame -- about 20 ms out -- and the
/// recording's own bytes reach the output unaltered, which for lossless sound
/// is the answer that matters.
pub fn carried_whole(id: ff::codec::Id) -> bool {
    matches!(
        id,
        ff::codec::Id::DTS | ff::codec::Id::TRUEHD | ff::codec::Id::MLP
    )
}

/// How many bits a track's samples really have, as the stream says it:
/// FLAC and ALAC decode 24 and 32 bit sound alike into 32 bit samples.
fn depth_of(params: &ff::codec::Parameters) -> i32 {
    let raw = unsafe { &*params.as_ptr() };
    raw.bits_per_raw_sample.max(raw.bits_per_coded_sample)
}

/// A FLAC or ALAC track whose width is not the one its encoder here writes,
/// so that a frame rewritten at a boundary would not be one of the track's
/// own kind. See [`boundary_patches`].
///
/// The encoders are handed the decoder's own samples and write sixteen bit
/// frames of sixteen bit samples and 24 bit frames of 32 bit ones, whatever
/// the track was: 32 bit FLAC is the wider case, and 20 bit FLAC -- what
/// 20 bit LPCM from a disc comes to -- was the other, 24 bit frames among 20
/// bit ones, refused by the decoder alike and 0.76 s of sound gone over three
/// ranges. A width the stream does not state is left as it always was.
fn width_not_written(params: &ff::codec::Parameters) -> bool {
    use ff::format::Sample::{I16, I32};
    if !matches!(params.id(), ff::codec::Id::FLAC | ff::codec::Id::ALAC) {
        return false;
    }
    let written = match sample_format(params) {
        I16(_) => 16,
        I32(_) => 24,
        // Samples of a kind libavformat did not settle: wider than either
        // width is still wider than what is written.
        _ => return depth_of(params) > 24,
    };
    let depth = depth_of(params);
    depth > 0 && depth != written
}

/// How wide a track's samples are once they are written as linear PCM.
///
/// 24 bits only where the recording has more than 16 bits in it, which is
/// two questions and not one. The codec has to be one that carries samples
/// rather than a description of them -- everything lossy decodes to a 32 bit
/// float, and a float is a wide number holding a narrow recording, so a
/// broadcast written out at 24 bits would be half again the size and not one
/// sample better. And the recording itself has to be the wide kind: Blu-ray
/// LPCM is 16, 20 or 24 bit, and libavformat hands the widest two over as 32
/// bit samples and the narrowest as 16.
///
/// This is the one place that decides it. The window multiplies it out to
/// say what an uncompressed track will cost, and the cut asks the encoder
/// for exactly this width -- which matters beyond the size, because the
/// Blu-ray LPCM encoder frames 16 bit sound 240 samples at a time and 24 bit
/// sound 360.
pub fn pcm_bits(params: &ff::codec::Parameters) -> u8 {
    use ff::codec::Id::*;
    let carries_samples = matches!(
        params.id(),
        PCM_BLURAY
            | PCM_DVD
            | PCM_S16BE
            | PCM_S16LE
            | PCM_S24BE
            | PCM_S24LE
            | PCM_S32BE
            | PCM_S32LE
            | PCM_F32BE
            | PCM_F32LE
            | FLAC
            | ALAC
            | TRUEHD
            | MLP
            | DTS
    );
    let wide = !matches!(
        sample_format(params),
        ff::format::Sample::I16(_) | ff::format::Sample::U8(_)
    );
    if carries_samples && wide {
        24
    } else {
        16
    }
}

/// How far into the recording the reading has got, said by a packet of
/// another stream than the track being read (the pictures): its decode time
/// where it has one, its presentation time where not. Seconds from
/// `start_time`.
///
/// The reads of a track that stop once the pictures are well past where
/// they are going ask this, and a picture's presentation time is not where
/// the file stands. A recording with B pictures stores the picture shown
/// after a still before the pictures that are shown before it: a screen
/// recording holding one picture for twelve seconds stores the next one,
/// shown twelve seconds on, just after the still -- and among the sound of
/// the still's first second. Asked of its presentation time, every read
/// that crossed it stopped there: a sound-only file of `--keep 1-5` of such
/// a recording held 1.1 s of sound. The decode time is the file's own
/// order, and runs ahead of the sound by no more than the pictures held
/// back for reordering.
pub(crate) fn read_reached(
    stream: &ff::format::stream::Stream,
    packet: &ff::Packet,
    start_time: f64,
) -> Option<f64> {
    packet
        .dts()
        .or(packet.pts())
        .map(|p| p as f64 * f64::from(stream.time_base()) - start_time)
}

/// Whether a codec writes the samples down rather than describing them.
///
/// What this decides is whether a bit rate means anything: LPCM's size is
/// the arithmetic of the recording -- channels times bits times the sample
/// rate -- and the encoder ignores the figure it is handed. Everything else
/// here spends what it is given.
pub fn uncompressed(id: ff::codec::Id) -> bool {
    use ff::codec::Id::*;
    matches!(
        id,
        PCM_BLURAY
            | PCM_DVD
            | PCM_S16BE
            | PCM_S16LE
            | PCM_S24BE
            | PCM_S24LE
            | PCM_S32BE
            | PCM_S32LE
            | PCM_F32BE
            | PCM_F32LE
            | PCM_U8
            | PCM_S8
    )
}

/// Frames of another channel count than the track's, met in the middle of a
/// range that is copied into a container which describes its track once.
///
/// A broadcast changes the shape of its sound where the programme does: a
/// film in 5.1 with the channel's trailers in stereo either side of it, a
/// stereo programme with a 5.1 stretch. Each ADTS frame says what it is, so
/// a transport stream carries the change as it came. An MP4 or a Matroska
/// file does not: the muxer turns the first frame's header into the one
/// AudioSpecificConfig the whole track is decoded by, and every frame of the
/// other shape was copied under it -- stereo frames read as 5.1 do not
/// decode, so a kept 2.0 stretch of a 5.1 film came out silent (305 of 492
/// frames decoded, and nothing said). [`foreign_reach`] puts the head of a
/// range into the track's shape; this is the same for the rest of it.
///
/// Each run of such frames is decoded, brought to the track's channels by
/// `conform` (libav's own rematrixing, as a whole-track re-encode does) and
/// encoded again, one packet standing in for each frame -- the frame before
/// the run, where there is one, priming the encoder, and the frame after
/// flushing it, as [`patch_run`] does at a boundary. Held only as long as
/// the encoder holds them: a frame or two.
///
/// Only AAC in ADTS, which is the only sound that changes shape mid-track
/// in anything recorded; and only frames whose header names a channel count
/// other than the track's at the track's own rate. A header naming half the
/// rate is SBR (HE-AAC, and parametric stereo, whose header says mono for a
/// track that decodes as stereo): those are never taken. Where anything
/// fails, the run's frames are handed back as the recording has them, which
/// is what was always written.
pub(crate) struct Mender<T> {
    /// Whether the frames are written again at all. Not where the sound is
    /// copied by request (`--audio-mode copy`): they are only counted, for
    /// the note.
    mend: bool,
    audio: AudioInfo,
    bit_rate: usize,
    framing: Framing,
    /// The `channel_config` and sampling index of the track's own frames.
    own: (u8, u8),
    /// The recording the decoder is opened on, and its stream.
    source: Option<(String, usize, ff::codec::Parameters)>,
    /// The last two of the track's own frames passed through, with where
    /// each starts and how long it is (seconds): the lead a run opens on.
    last: std::collections::VecDeque<(Vec<u8>, f64, f64)>,
    run: Option<Run<T>>,
    /// Whether a frame of the track's own shape has been written, and
    /// whether the decode at the kept ranges' edges found one in what the
    /// cut keeps (see [`Mender::keeps_own`]).
    seen_own: bool,
    kept_own: bool,
    /// Settled at the first frame of another shape: whether this file's
    /// frames of another shape are written again. **Not where nothing the
    /// cut keeps is in the track's own shape** -- a range wholly inside the
    /// 5.1 half of a recording whose track is called stereo by its head.
    /// The file's one description is then the one its first frame gives,
    /// the frames are all of that shape and play as they are, and written
    /// again they were folded to stereo for nothing (858 frames of a 20 s
    /// range). Left as they are, as they always were.
    decided: Option<bool>,
    /// Where that was so: the file's track is the shape of that first frame
    /// rather than the track's, and `own`, `audio` and `framing` have been
    /// moved to it -- so that a frame of a third shape (a mono break inside
    /// a 5.1 film of a stereo recording), or of the track's own shape where
    /// a later piece brings some, is written again in the file's shape
    /// rather than copied under a description it does not fit. And the
    /// frames prepared for the ranges' edges, which are in the track's
    /// shape, do not fit either (see [`Mender::fits_patch`]).
    retargeted: bool,
    /// Whether that shape was settled before anything was written, as the
    /// one most of the sound the cut keeps is in (see [`Mender::settle`]),
    /// rather than taken from the first frame.
    by_majority: bool,
    /// Patches turned down for that, for the note.
    misfits: std::cell::Cell<usize>,
    /// Frames written again, frames left as they were where that failed or
    /// was not asked for, and frames kept as they are because nothing kept
    /// is of the track's shape.
    pub mended: usize,
    pub left: usize,
    pub kept: usize,
    /// The seconds each of those covers.
    pub secs: f64,
    pub left_secs: f64,
    pub kept_secs: f64,
    /// Frames of another shape met one at a time, the file's own shape on
    /// both sides of each with nothing between, and copied as they are: see
    /// [`Mender::finish`].
    pub lone: usize,
    pub lone_secs: f64,
}

struct Run<T> {
    decoder: ff::decoder::Audio,
    /// `None` once the run cannot be mended: its frames go out as they are.
    encoder: Option<ff::encoder::Audio>,
    to_encoder: Option<ff::software::resampling::Context>,
    frame: ff::frame::Audio,
    converted: ff::frame::Audio,
    /// What the encoder has given and nothing has matched yet, labelled with
    /// where in what was fed each packet's samples begin.
    got: Vec<(i64, Vec<u8>)>,
    size: usize,
    /// Samples fed to the encoder so far, and where the run's first frame
    /// was fed (after the lead).
    fed: i64,
    first: i64,
    /// The run's frames not yet written: their place in the run, the
    /// recording's bytes, the caller's own note of where each goes, and its
    /// length in seconds.
    slots: std::collections::VecDeque<(i64, Vec<u8>, T, f64)>,
    taken: i64,
    /// Where the frame after the run's last would start, in seconds.
    next: f64,
    /// Whether the run follows on from a frame of the file's own shape.
    led: bool,
}

impl<T> Mender<T> {
    /// A mender for a track, where its frames can be mended at all: AAC in
    /// ADTS whose own frames have a `channel_config` for its channel count.
    pub(crate) fn new(audio: &AudioInfo, bit_rate: usize, framing: Option<Framing>, mend: bool) -> Option<Self> {
        let Some(Framing::Adts(f)) = framing else { return None };
        let own = (
            crate::adts::channel_config(audio.channels)?,
            crate::adts::sampling_index(audio.sample_rate)?,
        );
        Some(Self {
            mend,
            audio: audio.clone(),
            bit_rate,
            framing: Framing::Adts(f.with_channels(audio.channels)),
            own,
            source: None,
            last: Default::default(),
            run: None,
            seen_own: false,
            kept_own: false,
            decided: None,
            retargeted: false,
            by_majority: false,
            misfits: Default::default(),
            mended: 0,
            left: 0,
            kept: 0,
            secs: 0.0,
            left_secs: 0.0,
            kept_secs: 0.0,
            lone: 0,
            lone_secs: 0.0,
        })
    }

    /// That the cut keeps frames of the track's own shape: the decode at a
    /// kept range's edge found one inside it. See `decided`.
    pub(crate) fn keeps_own(&mut self) {
        self.kept_own = true;
    }

    /// The shape most of the sound the cut keeps is in, counted over every
    /// kept range before anything is written ([`kept_shapes`]): `config` is
    /// its `channel_config`. The track's own is the rule as it was. Another is
    /// what the file's track is from its first frame, and what is not of it
    /// -- the track's own shape among them -- is written again in it: a 5.1
    /// film kept with a few seconds of stereo either side was folded to
    /// stereo whole for the few seconds' sake.
    ///
    /// Copied by request (`--audio-mode copy`), `config` is the shape of the
    /// first frame the cut keeps instead ([`first_kept_shape`]): what the
    /// file's track is described by, so what the frames counted for the note
    /// are counted against.
    pub(crate) fn settle(&mut self, config: u8) {
        if !self.mend {
            if config != self.own.0 {
                self.retarget_to(config);
            }
            return;
        }
        if config == self.own.0 {
            self.kept_own = true;
            return;
        }
        if self.retarget_to(config) {
            self.decided = Some(true);
            self.by_majority = true;
        }
    }

    /// Whether a frame prepared for a range's edge (in the track's shape)
    /// may stand in for the recording's frame `raw`: not where the file's
    /// track is, or is about to be, the shape of frames other than the
    /// track's. Its first frame is what the file is described by, and a
    /// patch in the track's shape written first had the whole of a range
    /// kept from inside the 5.1 half of a stereo recording folded to stereo
    /// by `--sound-only` (where the cut kept 5.1), and written among them
    /// two frames at every edge that did not decode. The recording's own
    /// frame goes instead, as a copy without smart rendering would have it.
    pub(crate) fn fits_patch(&self, raw: &[u8]) -> bool {
        if !self.mend {
            return true;
        }
        let fits = !self.retargeted
            && !(self.decided.is_none() && !(self.seen_own || self.kept_own) && self.off_shape(raw));
        if !fits {
            self.misfits.set(self.misfits.get() + 1);
        }
        fits
    }

    /// Whether a frame of the recording is one of another channel count, at
    /// the track's own rate.
    pub(crate) fn off_shape(&self, data: &[u8]) -> bool {
        crate::adts::AdtsFormat::parse(data).is_some_and(|h| {
            h.channel_config != 0 && h.channel_config != self.own.0 && h.sampling_index == self.own.1
        })
    }

    /// One of the track's own frames, about to be written as it is: the run
    /// before it, if one is open, is finished first -- with this frame to
    /// flush the encoder where it follows on -- and what that gives back is
    /// written before it.
    pub(crate) fn through(&mut self, data: &[u8], at: f64, dur: f64) -> Vec<(Vec<u8>, T)> {
        self.seen_own = true;
        if self.retargeted
            && crate::adts::AdtsFormat::parse(data).is_some_and(|h| h.channel_config == self.own.0)
        {
            self.kept += 1;
            self.kept_secs += dur.max(0.0);
        }
        let out = self.finish(Some((data, at)));
        let follows = self.last.back().is_some_and(|&(_, t, d)| (t + d - at).abs() < dur / 2.0);
        if !follows {
            self.last.clear();
        }
        self.last.push_back((data.to_vec(), at, dur));
        while self.last.len() > 2 {
            self.last.pop_front();
        }
        out
    }

    /// A frame of another shape. What is ready to be written comes back, in
    /// order: this frame's stand-in, or earlier ones', or nothing yet.
    pub(crate) fn take(
        &mut self,
        url: &str,
        stream: usize,
        data: &[u8],
        at: f64,
        dur: f64,
        tag: T,
    ) -> Vec<(Vec<u8>, T)> {
        if !self.mend {
            self.left += 1;
            self.left_secs += dur.max(0.0);
            return vec![(data.to_vec(), tag)];
        }
        if self.decided.is_none() {
            let kept_own = self.seen_own || self.kept_own;
            self.decided = Some(kept_own);
            if !kept_own {
                // The frame the file's track takes its shape from: kept as
                // it is, and what is mended from here on is mended into it.
                self.retarget(data);
                self.last.clear();
                self.last.push_back((data.to_vec(), at, dur));
                self.kept += 1;
                self.kept_secs += dur.max(0.0);
                return vec![(data.to_vec(), tag)];
            }
        }
        if self.decided == Some(false) && !self.retargeted {
            self.kept += 1;
            self.kept_secs += dur.max(0.0);
            return vec![(data.to_vec(), tag)];
        }
        let mut out = Vec::new();
        if self.run.as_ref().is_some_and(|r| (r.next - at).abs() >= dur / 2.0) {
            out = self.finish(None);
        }
        if self.run.is_none() {
            let lead: Vec<Vec<u8>> = match self.last.back() {
                Some(&(_, t, d)) if (t + d - at).abs() < dur / 2.0 => {
                    self.last.iter().map(|(b, _, _)| b.clone()).collect()
                }
                _ => Vec::new(),
            };
            self.last.clear();
            self.run = self.open(url, stream, &lead);
        }
        let Some(run) = self.run.as_mut() else {
            self.left += 1;
            self.left_secs += dur.max(0.0);
            out.push((data.to_vec(), tag));
            return out;
        };
        run.next = at + dur;
        let index = run.taken;
        run.taken += 1;
        run.slots.push_back((index, data.to_vec(), tag, dur.max(0.0)));
        if run.encoder.is_some() && run.feed(Some(data), &self.audio).is_err() {
            run.encoder = None;
        }
        out.extend(self.collect(false));
        out
    }

    /// The file's track takes the shape of `data`, the first frame of
    /// another shape when nothing the cut keeps is of the track's own:
    /// what is mended from here on is mended into that. See `retargeted`.
    fn retarget(&mut self, data: &[u8]) {
        if let Some(h) = crate::adts::AdtsFormat::parse(data) {
            self.retarget_to(h.channel_config);
        }
    }

    /// The file's track is `config`'s shape from here on; whether it could be.
    fn retarget_to(&mut self, config: u8) -> bool {
        let channels = match config {
            c @ 1..=6 => u16::from(c),
            7 => 8,
            _ => return false,
        };
        let Framing::Adts(f) = self.framing else { return false };
        self.own.0 = config;
        self.audio.channels = channels;
        self.framing = Framing::Adts(f.with_channels(channels));
        self.retargeted = true;
        true
    }

    /// Finish whatever run is open, with nothing after it: the end of a
    /// reel, the end of the cut.
    pub(crate) fn close(&mut self) -> Vec<(Vec<u8>, T)> {
        self.last.clear();
        self.finish(None)
    }

    fn finish(&mut self, after: Option<(&[u8], f64)>) -> Vec<(Vec<u8>, T)> {
        // **One frame of another shape, with frames of the file's own shape
        // right before and right after it, is a damaged header, not another
        // programme.** A broadcast changes shape where its programme does
        // and stays changed; a lone frame whose header alone says otherwise
        // carries the sound of the frames around it, and copied it plays as
        // it always did (as before there was a mender, too). Its
        // header read as 5.1 by a decoder written again into stereo was
        // noise -- two frames of it, the one after being copied against an
        // encode it does not follow (25 headers of a stereo broadcast with
        // their channel bits flipped: 0 decode errors copied, 2-3 dB from
        // the sound written again).
        let lone = self.run.as_ref().is_some_and(|run| {
            run.led
                && run.taken == 1
                && run.slots.len() == 1
                && after.is_some_and(|(_, at)| (run.next - at).abs() < 0.01)
        });
        if lone {
            let run = self.run.take().expect("checked above");
            let mut out = Vec::with_capacity(1);
            for (_, bytes, tag, dur) in run.slots {
                self.lone += 1;
                self.lone_secs += dur;
                out.push((bytes, tag));
            }
            return out;
        }
        let Some(run) = self.run.as_mut() else { return Vec::new() };
        if run.encoder.is_some() {
            let trail = after.filter(|&(_, at)| (run.next - at).abs() < 0.01).map(|(d, _)| d);
            let flushed = (|| -> Result<()> {
                if trail.is_some() {
                    run.feed(trail, &self.audio)?;
                }
                let encoder = run.encoder.as_mut().expect("checked above");
                encoder.send_eof()?;
                collect_patch(encoder, &mut run.got)?;
                Ok(())
            })();
            if flushed.is_err() {
                run.encoder = None;
            }
        }
        let out = self.collect(true);
        self.run = None;
        out
    }

    /// The decoder and encoder for a run, primed with the frames before it.
    /// `None` where there is no decoder to be had.
    fn open(&mut self, url: &str, stream: usize, lead: &[Vec<u8>]) -> Option<Run<T>> {
        let same = self.source.as_ref().is_some_and(|(u, s, _)| u == url && *s == stream);
        if !same {
            self.source = crate::input::demux(url)
                .ok()
                .and_then(|probe| probe.stream(stream).map(|s| s.parameters()))
                .map(|p| (url.to_string(), stream, p));
        }
        let (_, _, params) = self.source.as_ref()?;
        let decoder = track_decoder(params.clone(), &self.audio).ok()?;
        let encoder = open_encoder(
            encoder_for(params.id()),
            sample_format(params),
            self.audio.sample_rate,
            self.audio.channels,
            layout_of(params).as_ref(),
            self.bit_rate,
            false,
        )
        .ok()
        .filter(|e| e.frame_size() == 1024);
        let mut run = Run {
            decoder,
            encoder,
            to_encoder: None,
            frame: ff::frame::Audio::empty(),
            converted: ff::frame::Audio::empty(),
            got: Vec::new(),
            size: 1024,
            fed: 0,
            first: 0,
            slots: Default::default(),
            taken: 0,
            next: 0.0,
            led: !lead.is_empty(),
        };
        if run.encoder.is_some() {
            // The frame before the lead only brings the decoder up to the
            // lead; the lead itself is fed, so the encoder's packet for the
            // run's first frame is built on what came before it, as the
            // recording's was.
            if let Some((last, before)) = lead.split_last() {
                for b in before {
                    run.decode(b);
                }
                if run.feed(Some(last), &self.audio).is_err() {
                    run.encoder = None;
                }
            }
            run.first = run.fed;
        }
        Some(run)
    }

    /// The stand-ins the encoder has given, matched to the frames they
    /// stand in for; at the end of a run, every frame still waiting goes
    /// out, as it is where nothing stands in for it.
    fn collect(&mut self, at_end: bool) -> Vec<(Vec<u8>, T)> {
        let Some(run) = self.run.as_mut() else { return Vec::new() };
        let mut out = Vec::new();
        let size = run.size as i64;
        for (offset, data) in std::mem::take(&mut run.got) {
            let k = offset - run.first;
            if k < 0 || k % size != 0 {
                continue;
            }
            let j = k / size;
            // Counted and drained rather than VecDeque::pop_front_if, which
            // is newer than the toolchain the workspace declares (1.82).
            let before = run.slots.iter().take_while(|s| s.0 < j).count();
            for (_, bytes, tag, dur) in run.slots.drain(..before) {
                self.left += 1;
                self.left_secs += dur;
                out.push((bytes, tag));
            }
            let here = usize::from(run.slots.front().is_some_and(|s| s.0 == j));
            for (_, _, tag, dur) in run.slots.drain(..here) {
                self.mended += 1;
                self.secs += dur;
                out.push((self.framing.wrap(&data), tag));
            }
        }
        if at_end || run.encoder.is_none() {
            for (_, bytes, tag, dur) in run.slots.drain(..) {
                self.left += 1;
                self.left_secs += dur;
                out.push((bytes, tag));
            }
        }
        out
    }
}

impl<T> Run<T> {
    /// One frame decoded into `frame`, and whether there is one.
    fn decode(&mut self, data: &[u8]) -> bool {
        if self.decoder.send_packet(&ff::Packet::copy(data)).is_err() {
            return false;
        }
        // Into a frame of its own: a receive that finds nothing more empties
        // the frame it was handed.
        let mut any = false;
        let mut next = ff::frame::Audio::empty();
        while self.decoder.receive_frame(&mut next).is_ok() {
            std::mem::swap(&mut self.frame, &mut next);
            any = true;
        }
        any
    }

    /// One frame fed to the encoder in the track's shape -- or, where it
    /// will not decode into that, a frame of silence, so that every frame of
    /// the run keeps its place.
    fn feed(&mut self, data: Option<&[u8]>, audio: &AudioInfo) -> Result<()> {
        let size = self.size;
        let have = data.is_some_and(|d| self.decode(d))
            && self.frame.samples() == size
            && self.frame.rate() == audio.sample_rate;
        let encoder = self.encoder.as_mut().ok_or_else(|| anyhow!("no encoder"))?;
        let (layout, format) = (encoder.channel_layout(), encoder.format());
        let pts = Some(self.fed);
        let mut sent = false;
        if have {
            self.frame.set_pts(pts);
            if let Ok(f) = conform(&mut self.to_encoder, &mut self.converted, &self.frame, layout, format) {
                encoder.send_frame(f)?;
                sent = true;
            }
        }
        if !sent {
            let mut silent = ff::frame::Audio::new(PLANAR_F32, size, layout);
            silent.set_rate(audio.sample_rate);
            for ch in 0..silent.planes() {
                channel_mut(&mut silent, ch).fill(0.0);
            }
            silent.set_pts(pts);
            let (mut to, mut converted) = (None, ff::frame::Audio::empty());
            encoder.send_frame(conform(&mut to, &mut converted, &silent, layout, format)?)?;
        }
        collect_patch(encoder, &mut self.got)?;
        self.fed += size as i64;
        Ok(())
    }
}

/// What a [`Mender`] did, said once the file is written. `named` is the
/// track, as the recording names it.
pub(crate) fn mender_notes<T>(m: &Mender<T>, named: &str, channels: u16) {
    // Where the file's track took the shape of its first frame instead of
    // the track's (see `retargeted` in [`Mender`]), what is mended is
    // mended into that.
    let file = m.audio.channels;
    if m.mended > 0 && m.by_majority {
        crate::say!(
            "note: {} frame(s) of the sound on {named} ({:.1}s) are in another channel count than \
             the {file} this file's track is in (most of the sound this cut keeps is in that \
             shape, not the track's own {channels}). This file holds a track in one shape, so \
             they were written again in it; a .ts keeps them as they are.",
            m.mended,
            m.secs,
        );
    } else if m.mended > 0 && m.retargeted {
        crate::say!(
            "note: {} frame(s) of the sound on {named} ({:.1}s) are in another channel count than \
             the {file} this file's track is in (it opens on sound that is not the track's own \
             {channels}, and takes that sound's shape). This file holds a track in one shape, so \
             they were written again in it; a .ts keeps them as they are.",
            m.mended,
            m.secs,
        );
    } else if m.mended > 0 {
        crate::say!(
            "note: {} frame(s) of the sound on {named} ({:.1}s) are in another channel count than \
             the track's {channels}. This file holds a track in one shape, so they were written \
             again in it; a .ts keeps them as they are.",
            m.mended,
            m.secs,
        );
    }
    if m.left > 0 {
        crate::say!(
            "note: {} frame(s) of the sound on {named} ({:.1}s) are in another channel count than \
             the {}{} and were copied as they are{}. This file holds a track in one \
             shape, so those frames will not play from it; a .ts keeps them{}.",
            m.left,
            m.left_secs,
            if m.retargeted { "file's " } else { "track's " },
            if m.retargeted { file } else { channels },
            if m.mend { " (they could not be written again)" } else { " (--audio-mode copy)" },
            // Not "smart audio writes them again" where it is smart audio
            // that could not.
            if m.mend { "" } else { ", and smart audio, the default, writes them again in one shape" },
        );
    }
    if m.lone > 0 {
        crate::say!(
            "note: {} frame(s) of the sound on {named} ({:.1}s) have a header naming another channel \
             count, one frame at a time between frames that do not -- a damaged header rather than \
             another programme -- and were copied as they are.",
            m.lone,
            m.lone_secs,
        );
    }
    if m.misfits.get() > 0 {
        crate::say!(
            "note: {} frame(s) at the kept ranges' edges on {named} were copied as they are \
             rather than written again for the cut, which would have put them in the track's \
             {channels} channel(s) where this file's track is {file}: those edges land on whole \
             frames, and a fade asked for there is not on them.",
            m.misfits.get(),
        );
    }
    if m.kept > 0 && m.by_majority {
        crate::say!(
            "note: {} frame(s) of the sound on {named} ({:.1}s) are in another channel count than \
             the track's {channels}; most of the sound this cut keeps is in their shape, so they \
             were copied as they are and this file's track is theirs.",
            m.kept,
            m.kept_secs,
        );
    } else if m.kept > 0 {
        crate::say!(
            "note: {} frame(s) of the sound on {named} ({:.1}s) are in another channel count than \
             the track's {channels}, and none of the sound this file opens with is in the track's \
             own shape, so they were copied as they are and this file's track is theirs.",
            m.kept,
            m.kept_secs,
        );
    }
}

/// A frame to write in place of one of the recording's own.
pub struct Patch {
    /// The frame, framed as the recording's frames are.
    pub bytes: Vec<u8>,
    /// A guard is only worth its re-encode if the frame it guards is written
    /// at all: this is that frame's `pts`, and the guard is to be used only
    /// when it is what came immediately before. A head boundary's straddling
    /// frame reaches back before the range and is not always the frame the
    /// range opens on -- when it is not, the guard has nothing to guard and
    /// the recording's own bytes are the better answer.
    pub after: Option<i64>,
    /// The same frame of MP3 at a lower rate, for where the bytes the next
    /// frame points back at have no room behind this one. See
    /// [`crate::mp3_seam`].
    pub lean: Option<Vec<u8>>,
}

/// What [`boundary_patches`] has for a track's seams, each by the source
/// packet's `pts`.
#[derive(Default)]
pub struct Patches {
    /// The frames written in place of the recording's.
    pub frames: HashMap<i64, Patch>,
    /// What an MP3 frame just after a seam points back at, the recording's
    /// own bytes from in front of it. See [`crate::mp3_seam`].
    pub owed: crate::mp3_seam::Owing,
}

/// A frame of the recording, decoded, with where it sits.
struct Decoded {
    /// The source packet this frame arrived in, which is the key a
    /// replacement is looked up by.
    pts: i64,
    /// How many samples the packets since the frame before, or the track
    /// before its first one, say are not to be played: what the decoder can
    /// have left out in front of `pcm`. See [`whole_head`], which holds it to
    /// the frame's length.
    skipped: usize,
    /// How many samples at its end its packet says are not to be played,
    /// which the decoder left out of `pcm`. See [`whole_tail`].
    dropped: usize,
    /// First sample, on the source's own sample clock.
    first: i64,
    /// How many bytes that packet was. What a constant-rate codec spends on
    /// a frame is what its rate *is* -- see [`own_bit_rate`].
    bytes: usize,
    /// The shape the frame itself arrived in: its channel count and its
    /// rate, read off the frame before anything conformed it to the track's.
    ///
    /// Kept because a broadcast recording's frames do not all agree. The
    /// end of the programme before this one is in the file too, and it can
    /// be mono where the programme is stereo -- see [`foreign_reach`].
    shape: (u16, u32),
    /// Whether the frame could not be brought to the track's channels at
    /// all -- a damaged one, decoded as 53 channels in no order -- and `pcm`
    /// is silence for its length. See `decode_on`.
    unread: bool,
    pcm: Pcm,
    /// The same samples as integers, for 32-bit PCM. See [`int32_pcm`].
    wide: Option<Ints>,
    /// Whether the frame's packet names its channels in a program config
    /// element ([`crate::adts::pce_of`]), and whether it is one read against
    /// such an element sent before it (`channel_config` 0 with none of its
    /// own). See [`boundary_patches`].
    names: bool,
    bare: bool,
    /// What the packet says of its own level. See [`Ac3Said`].
    said: Option<Ac3Said>,
    /// An MP3 packet's fourth byte, and all of it summed. See
    /// [`crate::mp3_seam::says_as`] and [`crate::mp3_seam::Owing::instead`].
    mp3: Option<(u8, u64)>,
    /// Whether it is an Opus packet of the CELT kind (see [`celt`]), or one of 40
    /// ms or more, no frame of which is written again for the cut's own sake.
    celt: bool,
}

/// Whether an Opus packet is coded as music is (RFC 6716, 3.1: configurations
/// 16 to 31), and not in the speech coding or the two together. A speech frame
/// copied after a cut comes right by itself, and is thrown out by one of the
/// other kind in front of it: with both together opened on frames written here
/// as well, a third of the seams in speech came out further from the recording.
fn celt(id: ff::codec::Id, data: &[u8]) -> bool {
    id == ff::codec::Id::OPUS && data.first().is_some_and(|toc| toc & 0x80 != 0)
}

impl Decoded {
    fn len(&self) -> usize {
        self.pcm[0].len()
    }
}

/// **A track's first frame, whole again where the decoder trimmed it.** An
/// `.mp4`'s edit list and a Matroska file's codec delay name samples at the
/// head of the track that are not to be played, and libavcodec hands that
/// frame over without them -- 1280 samples of an AC-3 frame's 1536 -- under
/// the stamp of the whole one. [`patch_run`] stands whole frames in for
/// whole frames, so the fade-in of a recording joined on from its head was
/// left off, for AC-3, E-AC-3, MP2 and Opus alike. What was left out is
/// before the range and silenced there anyway, so silence stands in for it.
fn whole_head(frames: &mut [Decoded]) {
    let [f, next, ..] = frames else { return };
    // What is left of it past the frames it took whole, which never came out.
    let missing = f.skipped.checked_rem(next.len()).unwrap_or(0);
    if missing == 0 || f.len() + missing != next.len() {
        return;
    }
    for ch in f.pcm.iter_mut() {
        ch.splice(0..0, std::iter::repeat_n(0.0, missing));
    }
    for ch in f.wide.iter_mut().flatten() {
        ch.splice(0..0, std::iter::repeat_n(0, missing));
    }
    f.skipped = 0;
}

/// **And its last one, for a fade-out that ends on it.** A Matroska file's
/// Opus or MP3 says how much of the last frame is only there to fill it, and
/// the decoder hands the frame over that much short: `--join-fade-out` was
/// left off at the end of every such recording. Silence stands in for it.
fn whole_tail(frames: &mut [Decoded]) {
    let [.., before, f] = frames else { return };
    if f.dropped == 0 || f.len() + f.dropped != before.len() {
        return;
    }
    let size = before.len();
    for ch in f.pcm.iter_mut() {
        ch.resize(size, 0.0);
    }
    for ch in f.wide.iter_mut().flatten() {
        ch.resize(size, 0);
    }
    f.dropped = 0;
}

/// The samples at its head and at its end a packet says are not to be
/// played: the two counts in its `AV_PKT_DATA_SKIP_SAMPLES`.
fn skipped_by(packet: &ff::Packet) -> (usize, usize) {
    let count = |d: &[u8], at: usize| {
        d.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
    };
    packet
        .side_data()
        .find(|d| d.kind() == ff::packet::side_data::Type::SkipSamples)
        .map_or((0, 0), |d| (count(d.data(), 0), count(d.data(), 4)))
}

/// What a track's frames really are, past the head of the recording.
///
/// libavformat describes a track from the first frames it meets, a few
/// megabytes into the file, and on a broadcast recording those frames are
/// regularly not the programme's. A tuner is told to start early, so the
/// recording opens on the end of whatever was on before it -- and the sound of
/// that can be a different shape. A bulletin read in mono ahead of a
/// documentary in stereo is an ordinary evening's television, and three
/// seconds of it at the head of a fifty minute recording was enough to have
/// the whole track called mono.
///
/// Everything downstream believes the probe. The encoder opened for the frames
/// at a seam was opened mono, so two frames of every boundary came back with
/// one channel among the stereo ones around them; the ADTS header written in
/// front of them said mono as well; and a whole-track re-encode folded the
/// programme's two channels into one from beginning to end.
///
/// So the frames are asked again, at a few places spread through the
/// recording, and what most of them say is what the track is. Sampled rather
/// than read whole: the answer wanted here is the one that describes most of
/// the recording, since a cut writes one track of one shape whichever way this
/// goes, and reading fifty minutes of sound to settle a question about two
/// numbers is not a price a list of files can pay.
///
/// **The opening is read as a frame too, rather than taken from the probe.**
/// A description and a frame can disagree for reasons that have nothing to do
/// with a change of programme -- parametric stereo is declared as one channel
/// and decodes as two -- and what is being looked for here is a recording
/// disagreeing with itself. Frame against frame is the only comparison that
/// says that.
///
/// `None` where there is nothing to correct: the recording agrees with its own
/// opening, it is too short to have a middle, its frames are carried through
/// byte for byte, or none of them would decode.
pub fn settled_shape(
    url: &str,
    audio: &AudioInfo,
    start_time: f64,
    duration: f64,
) -> Option<(u16, u32)> {
    /// Where to look, as fractions of the recording. Four of them, spread so
    /// that no two land in the same programme's worth of a recording that
    /// holds more than one.
    const AT: [f64; 4] = [0.125, 0.375, 0.625, 0.875];
    /// Under this there is no middle to sample: the head is the recording.
    const SHORTEST: f64 = 30.0;

    if duration < SHORTEST {
        return None;
    }
    let mut ictx = crate::input::demux(url).ok()?;
    // This track and the pictures: the reads below are bounded at a few
    // thousand packets, and a count of this track's alone never runs out
    // where the track has stopped. See [`crate::input::keep_with_pictures`].
    crate::input::keep_with_pictures(&mut ictx, &[audio.stream_index]);
    let params = ictx.stream(audio.stream_index)?.parameters();
    // Sound that is carried through byte for byte is described by the
    // container and by nothing this could decode. Asking its decoder would be
    // a worse answer rather than a better one -- DTS-HD hands back the core
    // it can decode, six channels of an eight channel track -- and none of
    // these changes shape part-way through anyway. That is a broadcast's
    // habit, not a disc's.
    if carried_whole(params.id()) {
        return None;
    }
    // Read from where the context stands, which is the beginning.
    let opening = frame_shape(&mut ictx, &params, audio.stream_index, start_time, 0.0)?;
    let mut seen: Vec<(u16, u32)> = Vec::new();
    for fraction in AT {
        let at = ((start_time + duration * fraction) * ff::ffi::AV_TIME_BASE as f64) as i64;
        if ictx.seek(at, ..at).is_err() {
            continue;
        }
        let from = duration * fraction;
        if let Some(shape) = frame_shape(&mut ictx, &params, audio.stream_index, start_time, from) {
            seen.push(shape);
        }
    }
    // A majority, rather than whichever shape happened to be sampled last.
    // Where the places looked at do not agree among themselves the recording
    // holds more than one programme and there is no such thing as its own
    // shape; the probe's answer is as good as any other and is the one every
    // other part of this already has.
    let settled = *seen
        .iter()
        .max_by_key(|shape| seen.iter().filter(|other| other == shape).count())?;
    let agreed = seen.iter().filter(|shape| **shape == settled).count();
    if agreed * 2 <= seen.len() || settled == opening {
        return None;
    }
    (settled != (audio.channels, audio.sample_rate)).then_some(settled)
}

/// The shape of the first frame that decodes from where the context stands.
///
/// A frame rather than a packet, because this has to hold for every codec a
/// recording carries and only the decoder knows where each one keeps the
/// answer. The samples are thrown away -- the frame straight after a seek is
/// missing half its window and is wrong for any other purpose -- but what it
/// says about itself is read off its header and is right.
///
/// Given up ten seconds of pictures past `from` with no frame of the track:
/// the track is not there, and counting packets to four thousand was two
/// minutes of pictures read at each place asked about.
fn frame_shape(
    ictx: &mut ff::format::context::Input,
    params: &ff::codec::Parameters,
    stream_index: usize,
    start_time: f64,
    from: f64,
) -> Option<(u16, u32)> {
    let mut decoder = ff::codec::context::Context::from_parameters(params.clone())
        .ok()?
        .decoder()
        .audio()
        .ok()?;
    let mut frame = ff::frame::Audio::empty();
    for (stream, packet) in ictx.read_packets().take(4096) {
        if stream.index() != stream_index {
            if read_reached(&stream, &packet, start_time).is_some_and(|t| t > from + 10.0)
            {
                return None;
            }
            continue;
        }
        if decoder.send_packet(&packet).is_err() {
            continue;
        }
        while decoder.receive_frame(&mut frame).is_ok() {
            let channels = unsafe { (*frame.as_ptr()).ch_layout.nb_channels } as u16;
            let rate = frame.rate();
            if channels > 0 && rate > 0 {
                return Some((channels, rate));
            }
        }
    }
    None
}

/// Re-encode the frames a keep-range's edges fall inside.
///
/// The result maps a source packet's `pts` to the bytes that should be
/// written in its place. Anything not in the map is copied.
///
/// One encoder per run of replaced frames, primed with the frame before and
/// flushed through the frame after, so that the frames handed back cover
/// exactly the samples the frames they replace covered. Runs from different
/// edges may overlap on a very short range; they agree where they do, because
/// the mask both are built against is the whole range.
///
/// `framing` is how the frames written here are to be framed, which is the
/// cut's answer rather than the recording's first frames': see `frame_as` in
/// [`crate::cut`]. A header that disagreed with the frame behind it was the
/// whole of the fault [`settled_shape`] describes -- stereo samples under a
/// header announcing one channel, twice per seam.
///
/// `nth_base` is where this recording's ranges sit in the whole job, and
/// `of_all` how many there are in it. They are not always `0` and
/// `windows.len()`: several recordings can be written into one file, and a
/// fade belongs at a seam -- which the last range of the first recording has
/// and the last range of the file has not. See [`crate::cut::Reel`].
///
/// `fades` is the whole job's table of fade lengths, one pair per range in
/// that same order, so this recording's are at `nth_base..`. The job's and
/// not this recording's, because the pair at the end of a recording is the
/// join's answer rather than the recording's -- see `fade_lengths` in
/// [`crate::cut`].
///
/// `one_shape` is whether the file describes its track once (an MP4, a
/// Matroska file), so that frames of another channel count past what is
/// patched here are written again by the copy ([`Mender`]); where it is not,
/// an edge in another channel count is left as the recording has it.
/// `own_kept` is set where a frame of the track's own shape is found inside a
/// range, which is what the [`Mender`] asks before it writes
/// anything again -- where the count of every kept frame's header
/// ([`kept_shapes`]) found none to go by.
#[allow(clippy::too_many_arguments)]
pub fn boundary_patches(
    src: &Source,
    audio: &AudioInfo,
    windows: &[(i64, i64)],
    bit_rate: usize,
    framing: Option<Framing>,
    fades: &[(f64, f64)],
    nth_base: usize,
    of_all: usize,
    one_shape: bool,
    own_kept: &mut bool,
) -> Result<Patches> {
    let mut owed = crate::mp3_seam::Owing::default();
    let frames = edge_frames(
        src, audio, windows, bit_rate, framing, fades, nth_base, of_all, one_shape, own_kept, &mut owed,
    )?;
    Ok(Patches { frames, owed })
}

/// The frames of [`boundary_patches`], and what the copied ones after them
/// point back at into `owed`.
#[allow(clippy::too_many_arguments)]
fn edge_frames(
    src: &Source,
    audio: &AudioInfo,
    windows: &[(i64, i64)],
    bit_rate: usize,
    framing: Option<Framing>,
    fades: &[(f64, f64)],
    nth_base: usize,
    of_all: usize,
    one_shape: bool,
    own_kept: &mut bool,
    owed: &mut crate::mp3_seam::Owing,
) -> Result<HashMap<i64, Patch>> {
    let mut out = HashMap::new();
    if windows.is_empty() {
        return Ok(out);
    }
    let mut ictx = crate::input::demux(&src.input.url)?;
    // This track, and the pictures to know when it has stopped. See
    // [`crate::input::keep_with_pictures`] and [`decode_around`].
    crate::input::keep_with_pictures(&mut ictx, &[audio.stream_index]);
    let stream = ictx
        .stream(audio.stream_index)
        .ok_or_else(|| anyhow!("audio stream {} vanished", audio.stream_index))?;
    // With the track's channels where its frames name them only now and
    // then: decoded from the middle, every frame failed and nothing at the
    // edges was written again. See [`crate::aac::decodable`].
    let params = crate::aac::decodable(stream.parameters(), framing, &src.input.url, audio.stream_index);
    let rate = audio.sample_rate as f64;

    // Two ways a track can turn out not to be one whose frames this
    // rewrites, and both end the same way: say so and copy. Smart rendering
    // is an improvement on copying, not a condition of it, and neither is
    // worth failing a cut over.
    //
    // The first is that re-encoding the codec at all would be the wrong
    // thing -- lossless sound, below.
    //
    // The second is that there is no encoder for it, or none that will open.
    //
    // What is *not* one of them any more is a delay that is not a whole
    // frame. See [`lead_in`]: the encoder is fed the samples before the run
    // that bring its packets back onto the recording's own grid, so AC-3's
    // 256 samples and MP2's 481 are answered rather than refused.
    if carried_whole(params.id()) {
        crate::say!(
            "note: {:?} is lossless sound and is carried through byte for byte -- no encoder \
             here writes it without losing what makes it lossless, so a re-encoded frame \
             would be worse than the one it replaced. The cut's boundaries land on whole \
             frames of it.{}",
            params.id(),
            // A fade is a rewrite of the frames it runs over, so it cannot
            // happen on a track nothing rewrites. Said here rather than left
            // to be noticed in the output.
            if fades.iter().any(|(a, b)| *a > 0.0 || *b > 0.0) {
                " The fade asked for at the seams is not on it either."
            } else {
                ""
            },
        );
        return Ok(out);
    }
    // FLAC or ALAC of a width the encoders here do not write: 16 and 24 bit
    // are what they write, and a frame of one width among frames of another
    // is one the decoder will not read ("switching bps mid-stream"): two
    // frames, a fifth of a second of sound, went missing at every boundary
    // of a 32 bit or a 20 bit FLAC track. ALAC's frames do not state their
    // width at all, so there it would decode as noise. Carried whole
    // instead, as DTS and TrueHD are.
    if width_not_written(&params) {
        crate::say!(
            "note: {:?} at {} bit is carried through byte for byte -- the encoder here writes \
             it at 16 or 24 bit only, and a frame of another width does not decode among the \
             track's own. The cut's boundaries land on whole frames of it.{}",
            params.id(),
            depth_of(&params),
            if fades.iter().any(|(a, b)| *a > 0.0 || *b > 0.0) {
                " The fade asked for at the seams is not on it either."
            } else {
                ""
            },
        );
        return Ok(out);
    }
    // **Nor Vorbis, though its encoder opens.** Its frames are blocks of two
    // lengths overlapping the frames either side, and the encoder here takes
    // its sound 64 samples at a time and blocks it as it likes: no frame it
    // writes stands in for one of the recording's (`patch_run` never finds a
    // run of the encoder's length), so the boundaries land on whole frames,
    // as they always did. Said where a fade was asked for: the note below
    // said so only while the encoder did not open (8-24 kHz in a .mkv or
    // .webm, 88.2/96 kHz), and once it opened at its own default (see
    // `plan_audio` in [`crate::cut`]) the fade was left off without a word.
    if params.id() == ff::codec::Id::VORBIS {
        if fades.iter().any(|(a, b)| *a > 0.0 || *b > 0.0) {
            crate::note_once(
                "note: VORBIS audio is copied, boundaries and all: a frame the encoder here \
                 writes cannot stand in for one of the recording's. The fade asked for at the \
                 seams is not on it either."
                    .to_string(),
            );
        }
        return Ok(out);
    }
    // Said with the two notes below as with the two above: a track nothing
    // rewrites takes no fade, and a cut asked for one with nothing saying it
    // was left off -- a dual-mono or 5.1 track whose frames name their
    // channels in a program config element.
    let unfaded = |fades: &[(f64, f64)]| {
        if fades.iter().any(|(a, b)| *a > 0.0 || *b > 0.0) {
            " The fade asked for at the seams is not on it either."
        } else {
            ""
        }
    };
    let probe = match open_encoder(
        encoder_for(params.id()),
        sample_format(&params),
        audio.sample_rate,
        audio.channels,
        layout_of(&params).as_ref(),
        bit_rate,
        true,
    ) {
        Ok(e) => e,
        Err(e) => {
            crate::say!(
                "note: {:?} audio cannot be re-encoded here ({e}), so it was copied, \
                 boundaries and all.{}",
                params.id(),
                unfaded(fades),
            );
            return Ok(out);
        }
    };
    // A track whose frames name their channels in a program config element
    // is decoded against the recording's element, and a frame written here
    // has to be read against it too: its elements numbered as the
    // recording's are. Where the encoder numbers them otherwise -- it writes
    // a configuration of its own for a layout that has one -- its frames at
    // the edges did not decode among the recording's ("channel element 3.0
    // is not allocated"), and the edges are copied instead.
    //
    // Not only in ADTS: an .mp4 or .mkv whose AudioSpecificConfig names the
    // channels that way (FFmpeg's `-aac_pce`) is the same track, its frames
    // raw. There the frames written at the edges went in unframed against the
    // recording's element, and a 5.1 such track cut into ranges gave "channel
    // element 3.0 is not allocated" at every re-encoded edge, where the same
    // stream from a .ts had its edges copied.
    let element = |p: *const ff::ffi::AVCodecParameters| unsafe {
        ((*p).extradata_size > 0)
            .then(|| std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize))
            .and_then(crate::adts::pce_in_asc)
    };
    // SAFETY: the parameters are this function's, read here.
    let theirs = element(unsafe { params.as_ptr() });
    if matches!(framing, Some(Framing::Adts(f)) if f.channel_config == 0)
        || (framing.is_none() && params.id() == ff::codec::Id::AAC && theirs.is_some())
    {
        // An encoder that writes a mono or stereo configuration writes the
        // one element such an element names (see
        // [`crate::adts::pce_for_config`]): a stereo .mp4 made with
        // `-aac_pce` had its edges copied and its fade left off for want of
        // this, where 0.9.6 rewrote them right. Not in ADTS, whose edges
        // 0.9.6 copied for a configuration-0 stereo track as well, and still
        // does: the output stays the one it was.
        let raw = framing.is_none();
        // SAFETY: the encoder is open and its context is read, not kept.
        let ours = unsafe {
            let c = probe.as_ptr();
            ((*c).extradata_size > 0)
                .then(|| std::slice::from_raw_parts((*c).extradata, (*c).extradata_size as usize))
                .and_then(|asc| {
                    crate::adts::pce_in_asc(asc).or_else(|| raw.then(|| crate::adts::pce_for_config(asc)).flatten())
                })
        };
        let same = matches!((&theirs, &ours), (Some(a), Some(b)) if crate::adts::same_pce(a, b));
        if !same {
            crate::say!(
                "note: this AAC names its channels in a program config element that the encoder \
                 here does not write as it does, so its frames are copied, boundaries and all.{}",
                unfaded(fades),
            );
            return Ok(out);
        }
    }
    drop(probe);

    // How far a range may open on the programme before it and still be put
    // back into the track's own shape: ten seconds, which is more than a
    // tuner's overrun and far less than a range that is the other programme
    // rather than this one. See [`foreign_reach`].
    const FOREIGN_CAP: f64 = 10.0;

    // Whether a fade was asked for over sound this track has.
    let mut fade_wanted = false;
    for (nth, &(w0, w1)) in windows.iter().enumerate() {
        let at = nth_base + nth;
        let fades = fades_for(
            fades.get(at).copied().unwrap_or((0.0, 0.0)),
            audio.sample_rate,
            at,
            of_all,
            (w0, w1),
        );
        for (edge, is_head) in [(w0, true), (w1, false)] {
            let fade_reach = if is_head { fades.head } else { fades.tail };
            let at = edge as f64 / rate;
            // A range edge that already sits on a frame boundary needs no
            // patch at all, unless a fade reaches in from it -- and neither
            // is known until the frames are in hand, so the decode happens
            // first and the work is skipped after.
            let mut frames =
                decode_around(&mut ictx, &params, src, audio, at, fade_reach, is_head)?;
            // **A fade-out ends where the sound does.** Where the track stops
            // before the range does -- a recording joined on whole, its sound
            // ending a little before its pictures -- the fade is aimed at the
            // last sample there is (`ends`, below), and the frames it runs
            // over are counted back from there too. Counted back from the
            // range's own end they were the last of them only: a half second
            // fade over sound stopping 0.3 s short came down from full level
            // to a third between two frames.
            //
            // **Or where the range ends inside a dropout** (a frame or more
            // lost to reception, right at a seam): the sound goes on past it,
            // in the next range or in none, and a second's fade-out was left
            // off whole for a tenth of a second missing where it would have
            // ended. It ends where the sound breaks off, as a track encoded
            // whole has it ([`Reencoder::close_window`]).
            //
            // Looked for further back where nothing before the edge is in
            // hand, its sound ending more than a second or so before the
            // range does: the fade was left off there.
            for back in [4, 16, 60].map(|s| s * i64::from(audio.sample_rate)) {
                if is_head || fade_reach == 0 || frames.iter().any(|f| f.first < edge) || edge - w0 <= back / 4 {
                    break;
                }
                frames = decode_around(&mut ictx, &params, src, audio, at, fade_reach + back, false)?;
            }
            let stop = breaks_off(&frames, edge).filter(|&(_, stop)| !is_head && fade_reach > 0 && w0 < stop);
            let edge = match stop {
                Some((i, mut stop)) => {
                    let size = frames[i].len() as i64;
                    let ends = i + 1 == frames.len();
                    // A whole frame's length, which the last one's need not
                    // be: an Opus track in a .webm ends on a trimmed one, and
                    // by its 312 samples the frames in hand passed for enough
                    // where they were one short of priming the encoder, and
                    // the fade was left off (sound ending 0.1 s early).
                    let whole = frames.iter().map(|f| f.len() as i64).max().unwrap_or(size);
                    if frames[0].first > stop - fade_reach - 3 * whole {
                        let further =
                            decode_around(&mut ictx, &params, src, audio, stop as f64 / rate, fade_reach, false)?;
                        // The same end, or it is not the same sound. To within
                        // the milliseconds Matroska stamps a frame in, which a
                        // read begun elsewhere counts on from.
                        let mut end = further.iter().rev().map(|f| f.first + f.len() as i64);
                        let same = |end: &i64| (end - stop).abs() <= size / 2;
                        let end = if ends { end.next().filter(same) } else { end.find(same) };
                        if let Some(end) = end {
                            frames = further;
                            stop = end;
                        }
                    }
                    stop
                }
                None => edge,
            };
            // Whether this edge opens on a frame that is not the track's
            // shape, which is what says whether the run of them is worth
            // looking for. Asked of the frame the edge is in rather than
            // measured outright, because the measurement means decoding
            // seconds rather than frames and nearly every edge of nearly
            // every recording is the programme's own sound.
            let mut reach = fade_reach;
            // Whether the run opens on the programme before this one (or on
            // damaged frames), measured and put into the track's shape on
            // purpose below -- however long a fade asked for at the same
            // edge is.
            let mut foreign = false;
            let shape = (audio.channels, audio.sample_rate);
            let opens_on = frames
                .iter()
                .find(|f| f.first + f.len() as i64 > edge)
                .map(|f| f.shape);
            if is_head && opens_on.is_some_and(|it| it != shape) {
                let cap = (FOREIGN_CAP * audio.sample_rate as f64) as i64;
                frames = decode_around(&mut ictx, &params, src, audio, at, cap, true)?;
                let said = opens_on.map_or(0, |it| it.0);
                // Not the programme before when every frame of the run is
                // one the decoder read as channels in no order: a damaged
                // frame, which is written again as silence, and was called
                // "the end of the programme before it, in 53 channel(s)".
                let damaged = frames
                    .iter()
                    .filter(|f| f.first + f.len() as i64 > edge)
                    .take_while(|f| f.shape != shape)
                    .all(|f| f.unread);
                match foreign_reach(&frames, edge, shape, cap) {
                    Some(n) if n > 0 && damaged => {
                        reach = reach.max(n);
                        foreign = true;
                        crate::note_once(format!(
                            "note: this range opens on {:.2}s of damaged sound -- frames the decoder \
                             read as {said} channel(s) where this track is {}. They are written \
                             again as silence in the track's shape.",
                            n as f64 / audio.sample_rate as f64,
                            audio.channels,
                        ));
                    }
                    Some(n) if n > 0 => {
                        reach = reach.max(n);
                        foreign = true;
                        // The programme before's own count, not a damaged
                        // frame's 53 where one opens the run.
                        let said = frames
                            .iter()
                            .filter(|f| f.first + f.len() as i64 > edge)
                            .take_while(|f| f.shape != shape)
                            .find(|f| !f.unread)
                            .map_or(said, |f| f.shape.0);
                        crate::note_once(format!(
                            "note: this range opens {:.2}s before the programme's own sound \
                             does -- what is there is the end of the programme before it, in \
                             {said} channel(s) where this track is {}. Those frames are \
                             written again in the track's shape instead of copied, so the \
                             track is one shape from its first frame; the rest of the range \
                             is the recording's own bytes.{}",
                            n as f64 / audio.sample_rate as f64,
                            audio.channels,
                            // Not where most of what a file of one shape keeps is
                            // in theirs: see [`Mender::settle`].
                            if one_shape {
                                " (Unless most of the sound this cut keeps is in their shape: \
                                 then the file's track is in that one, as is said once the file \
                                 is written.)"
                            } else {
                                ""
                            },
                        ));
                    }
                    Some(_) => {}
                    // Frames of other channels at the track's rate, in a file
                    // that describes its track once: the copy writes them
                    // again in the track's shape (see [`Mender`]), and "carried
                    // through as it is" was not what the file holds.
                    None if one_shape
                        && !frames
                            .iter()
                            .filter(|f| f.first + f.len() as i64 > edge)
                            .take_while(|f| f.shape != shape)
                            .any(|f| f.shape.1 != shape.1) =>
                    {
                        crate::note_once(format!(
                            "note: the sound this range opens on is not the shape the rest of \
                             the track is, and there is more of it than a recording that began \
                             a moment early accounts for -- over {:.0} seconds. This file holds \
                             a track in one shape; what became of those frames is said once the \
                             file is written.",
                            FOREIGN_CAP,
                        ))
                    }
                    None => crate::note_once(format!(
                        "note: the sound this range opens on is not the shape the rest of \
                         the track is, and there is more of it than a recording that began \
                         a moment early accounts for -- over {:.0} seconds, or at another \
                         rate. It is carried through as it is, so the track changes shape \
                         where the programme does.",
                        FOREIGN_CAP,
                    )),
                }
            }
            // Past everything written again here, the programme before put
            // into the track's shape included.
            if is_head && params.id() == ff::codec::Id::MP3 {
                owed_after(&mut ictx, src, audio, at, reach as f64 / rate, owed)?;
            }
            // Whether the cut keeps any of the track's own shape, as far as
            // the frames at its edges say. See `decided` in [`Mender`].
            if frames.iter().any(|f| {
                f.shape == shape && !f.unread && f.first < w1 && f.first + f.len() as i64 > w0
            }) {
                *own_kept = true;
            }
            // Either fade can run over the whole of a short sound, from its
            // first frame to its last: see `opens_short` in [`patch_run`].
            // **A CELT range (Opus) opens on frames written here, wherever it
            // opens.** A copied one is coded as what changed since the frame
            // before it in the recording, and after a cut that is the end of
            // the range before: from quiet to loud there, with a loud end in
            // front of it, 40 ms came out at up to nine times the level, one
            // seam in ten of ordinary sound. Not the recording's own first
            // frame at the head of the file, which follows nothing.
            let mut opening = frames.iter().filter(|f| f.first + f.len() as i64 > edge).take(3).peekable();
            let settles = is_head
                && opening.peek().is_some()
                && opening.all(|f| f.celt)
                && (nth_base + nth > 0 || frames.first().is_some_and(|f| f.first + f.len() as i64 <= edge));
            // Its frames' length, which is 20 ms in nearly every recording.
            // Short ones are written again for 25 ms: a copied one's pitch
            // filter reads back over 21 ms of what was played before it.
            let long = frames.iter().map(|f| f.len() as i64).max().unwrap_or(0);
            const SETTLED: i64 = 1200;
            if settles && fade_reach == 0 && long < 480 {
                frames = decode_around(&mut ictx, &params, src, audio, at, SETTLED, true)?;
            }
            // **In packets of 40 ms or more (calls) only the frames a range
            // opens on**, and with all their sound: silence for the part past
            // the cut was a gap of up to 50 ms at a seam, where they were
            // copied before.
            let packed = params.id() == ff::codec::Id::OPUS && long > 960 && fade_reach == 0;
            if packed && !settles {
                continue;
            }
            if fade_reach > 0 || settles {
                whole_head(&mut frames);
            }
            // Where the fade should land. A range that runs to the end of a
            // recording has a tail the sound does not reach: a broadcast's
            // audio stops a little before its pictures do, and the range was
            // cut to the pictures. A ramp aimed at the range's own end would
            // still be a fifth of the way up when the sound ran out -- the
            // fade-out at the end of a clip would stop dead at a quarter
            // level. Aimed at the last sample there is, it arrives at
            // silence. Anywhere else this is the range's own end: the frames
            // in hand reach past it, and the smaller of the two is it. Or
            // where the sound breaks off before it, which `edge` is by now.
            let ends = frames
                .last()
                .map_or(w1, |f| w1.min(f.first + f.len() as i64));
            let ends = if is_head { ends } else { ends.min(edge) };
            if fade_reach > 0 {
                whole_tail(&mut frames);
            }
            // A range opening inside a dropout fades in from there all the
            // same: over the frames after it, at the level the fade has come
            // to by then (the ramp still counts from the range's start).
            let (edge, reach) = match resumes(&frames, edge).filter(|&on| is_head && on - edge < fade_reach) {
                Some(on) => (on, reach - (on - edge)),
                None => (edge, reach),
            };
            // **The file's first MP3 frame is written again wherever it points
            // back**, though the range opens right on it, or on silence: there
            // is no frame before it to lay the bytes in ([`crate::mp3_seam`]),
            // and it was 24 ms of silence.
            let opens_file = is_head && nth_base + nth == 0 && params.id() == ff::codec::Id::MP3;
            let first = frames.iter().find(|f| f.first + f.len() as i64 > edge);
            let first = first.filter(|f| settles || (opens_file && owed.points_back(f.pts)));
            let (edge, reach) = match first {
                Some(f) if fade_reach == 0 || f.first - edge >= fade_reach => {
                    // A writer whose sound is behind opens up to a frame late.
                    let least = match settles {
                        true if long < 960 => SETTLED,
                        true => f.len() as i64,
                        false => 1,
                    };
                    (f.first.max(edge), reach.max(least))
                }
                _ => (edge, reach),
            };
            if is_head && fade_reach == 0 && params.id() == ff::codec::Id::MP3 {
                mp3_afresh(&frames, (w0, w1), fades, &params, audio, bit_rate, owed)?;
            }
            let Some(emit) = run_range(&frames, edge, is_head, reach) else {
                continue;
            };
            fade_wanted |= fade_reach > 0;
            // **Not written in the track's shape over frames of another**,
            // into a file that keeps every frame's own shape (a .ts, an
            // .aac: nothing mends there). A range ending -- or opening more
            // than [`FOREIGN_CAP`] -- inside the 5.1 stretch of a recording
            // whose track is stereo had its edge frames folded to stereo,
            // two frames each side among the 5.1 ones the copy keeps: the
            // track went 5.1, stereo, 5.1 inside 43 ms, which a receiver
            // decoding the bitstream hears as a relock. They are the
            // recording's own instead, as the note above says the run is;
            // the edge lands on whole frames there. A damaged frame read as
            // some other count is not one of them (it is written again as
            // silence, as before), nor is a run put into the track's shape
            // on purpose (`foreign`). Where a mender writes the file's one
            // shape, it decides (see [`Mender::fits_patch`]).
            //
            // **Asked of the edge's own frames, not of the whole run a fade
            // makes.** A fade of a second at a seam whose edge is in the
            // track's shape, reaching a few frames into a stretch of another
            // -- a 5.1 film's stereo break a moment after the edge -- was
            // left off altogether, and the seam cut hard; and a range opening
            // a moment before its programme, inside such a fade, had the
            // programme before copied in its own shape under a note saying it
            // was written again in the track's. The frames past the edge's
            // own are rewritten in the track's shape with the fade on them,
            // as they were before this test.
            // An edge on a frame's own boundary has no frame of its own to
            // patch (`run_range` with no reach answers nothing there): the
            // first two kept frames from it are asked instead (the frame that
            // begins or ends on it and the guard beside that one), as a reach
            // of one sample finds them. Unasked, such an edge with a fade had its
            // frames of the other shape rewritten in the track's after all.
            let at_edge = run_range(&frames, edge, is_head, 0).or_else(|| run_range(&frames, edge, is_head, 1));
            if !one_shape
                && !foreign
                && at_edge.is_some_and(|(a, b)| {
                    frames[a..=b].iter().any(|f| !f.unread && f.shape.0 != audio.channels)
                })
            {
                continue;
            }
            // **Nor over the frame that names a stretch's channels**, on a
            // track whose own frames name theirs in the header. A stretch of
            // another shape described by a program config element can say so
            // in its first frame only (FFmpeg's encoder does), and every frame
            // after it is read against that one. A fade reaching into such a
            // stretch wrote its first frame again in the track's shape, the
            // element went with it, and the 30 s of 5.1 after it did not
            // decode at all. Left as the recording has it, as an edge in
            // another shape is above, where a frame past the run is one read
            // against the element; a stretch that names its channels in every
            // frame (dual mono, say) loses nothing and is written as before.
            // A run put into the track's shape on purpose (`foreign`)
            // replaces every frame of the stretch it covers.
            //
            // At a range's END the frames past the run are not this range's:
            // the element is kept only where the next range opens on a frame
            // read against it. Kept regardless, a range ending a frame into
            // such a stretch, with the next one back in the track's shape,
            // left the element in an .mp4/.mkv -- where nothing after it says
            // the channels went back -- and the whole of the next range
            // decoded as six channels, the stereo in the front pair.
            if !foreign
                && matches!(framing, Some(Framing::Adts(f)) if f.channel_config != 0)
                && frames[emit.0..=emit.1].iter().any(|f| f.names)
                && frames[emit.1 + 1..].iter().any(|f| f.bare)
                && (is_head
                    || windows
                        .get(nth + 1)
                        .is_some_and(|&(n0, _)| opens_bare(&mut ictx, src, audio, n0 as f64 / rate)))
            {
                continue;
            }
            // Where the sound stops before the range and both fades are on it,
            // the two can meet (they are held to half the *range* each), and
            // the frames written for the head took the fade-out for one that
            // ends with the range: 0.6 s of sound at the end of a one second
            // range came up to full level and fell to a fifth of it between
            // two frames. The tail's frames have both right, and stand in.
            let mut written = HashMap::new();
            let moved = edge < w1;
            // The frame before the head's own, silent in what is written, is
            // the end of the range before where the two are that close.
            let early = emit.0.checked_sub(1).map(|i| &frames[i]).filter(|f| settles && !out.contains_key(&f.pts));
            patch_run(
                &frames,
                emit,
                is_head,
                (if packed { w0.min(frames[emit.0.saturating_sub(1)].first) } else { w0 }, if is_head { w1 } else { ends }),
                fades,
                reach > fade_reach,
                &params,
                audio,
                bit_rate,
                framing.as_ref(),
                if moved && !is_head { &mut written } else { &mut out },
            )?;
            out.extend(written);
            if let Some(f) = early {
                let shared = |&(k, w): &(usize, &(i64, i64))| k != nth && w.0 < f.first + f.len() as i64 && f.first < w.1;
                if windows.iter().enumerate().any(|w| shared(&w)) {
                    out.remove(&f.pts);
                }
            }
            // **Not a frame in the middle of another range**, which would play
            // it there with the part past this edge taken out of it: in a slide
            // show the picture held at the end of one range runs on past where
            // the next one opens, and both have the sound between. A fade
            // asked for stays, and so do the frames a CELT range opens on.
            if fade_reach == 0 && !foreign && !settles {
                for f in &frames[emit.0..=emit.1] {
                    let inside = |&(k, w): &(usize, &(i64, i64))| {
                        k != nth && w.0 <= f.first && f.first + f.len() as i64 <= w.1
                    };
                    if windows.iter().enumerate().any(|w| inside(&w)) {
                        out.remove(&f.pts);
                    }
                }
            }
        }
    }
    // The encoder opened and still wrote nothing that could go in: its
    // frames are not the recording's length (HE-AAC's 2048 samples, 960-sample
    // AAC), which only [`patch_run`] finds out. Copied is right; the fade
    // left off without a word was not.
    if fade_wanted && out.is_empty() {
        crate::note_once(format!(
            "note: {:?} audio is copied, boundaries and all: a frame the encoder here writes \
             cannot stand in for one of the recording's.{}",
            params.id(),
            unfaded(fades),
        ));
    }
    Ok(out)
}

/// The two frames an MP3 range can open on, written again for where the bytes
/// they point back at have nowhere to go: see
/// [`crate::mp3_seam::Owing::instead`]. Not one with a dropout just in front of
/// it, which no decoder has the bytes of: silence is right there.
fn mp3_afresh(
    frames: &[Decoded],
    window: (i64, i64),
    fades: Fades,
    params: &ff::codec::Parameters,
    audio: &AudioInfo,
    bit_rate: usize,
    owed: &mut crate::mp3_seam::Owing,
) -> Result<()> {
    let Some(first) = frames.iter().position(|f| f.first + f.len() as i64 > window.0) else { return Ok(()) };
    let last = (first + 1).min(frames.len() - 1);
    // As many as hold what a frame can point back at, at the rates that can
    // leave no room.
    let whole = frames[first.saturating_sub(4)..=last]
        .windows(2)
        .all(|w| w[1].first - (w[0].first + w[0].len() as i64) < w[0].len() as i64 / 2);
    if !whole {
        return Ok(());
    }
    let mut made = HashMap::new();
    patch_run(frames, (first, last), true, window, fades, true, params, audio, bit_rate, None, &mut made)?;
    for f in &frames[first..=last] {
        if let (Some((_, sum)), Some(patch)) = (f.mp3, made.remove(&f.pts)) {
            owed.instead(f.pts, sum, (patch.bytes, patch.lean));
        }
    }
    Ok(())
}

/// How many ADTS frames of each `channel_config` the track has over the kept
/// `windows` (samples of the track), at its own rate, added to `tally`. Read
/// off the frames' headers, without decoding, over the whole of every kept
/// range of a file that describes its track once: the edges are not all a
/// range holds -- a 5.1 film kept from a recording whose track is stereo,
/// with a stereo break inside it, a few seconds of stereo at one end, or a
/// minute of stereo at both, is mostly 5.1, and which shape the file's one
/// track is given is the one most of what it keeps is in; with both edges
/// in stereo nothing at them says so. See [`Mender::settle`].
pub(crate) fn kept_shapes(
    src: &Source,
    audio: &AudioInfo,
    windows: &[(i64, i64)],
    tally: &mut HashMap<u8, u64>,
) -> Result<()> {
    kept_shapes_of(src, &mut [(audio, windows, tally)])
}

/// One track [`kept_shapes_of`] counts: the track, its kept windows, and the
/// tally its headers are added to.
pub(crate) type Counted<'a> = (&'a AudioInfo, &'a [(i64, i64)], &'a mut HashMap<u8, u64>);

/// [`kept_shapes`] for several tracks of one recording in one read. Each
/// track counted on its own was a read of every kept range per track: a
/// broadcast with a commentary track (or two languages) read the kept part
/// of the file twice before writing anything, where one read holds every
/// track's headers. Each track's count is the one [`kept_shapes`] makes for
/// it alone: the read starts where the earliest of them starts (what it
/// sees before a track's own start is passed over, as there), and each
/// track stops where it would have stopped by itself.
pub(crate) fn kept_shapes_of(src: &Source, tracks: &mut [Counted<'_>]) -> Result<()> {
    // The tracks with a header to read at their rate and a range to read it in.
    let counted: Vec<usize> = (0..tracks.len())
        .filter(|&j| {
            crate::adts::sampling_index(tracks[j].0.sample_rate).is_some() && !tracks[j].1.is_empty()
        })
        .collect();
    if counted.is_empty() {
        return Ok(());
    }
    let mut ictx = crate::input::demux(&src.input.url)?;
    let streams: Vec<usize> = counted.iter().map(|&j| tracks[j].0.stream_index).collect();
    crate::input::keep_with_pictures(&mut ictx, &streams);
    let ranges = counted.iter().map(|&j| tracks[j].1.len()).max().unwrap_or(0);
    for r in 0..ranges {
        // Each track's own stretch of this range, in seconds; `None` once
        // the track has stopped reading it (or has no such range).
        let mut open: Vec<Option<(f64, f64)>> = counted
            .iter()
            .map(|&j| {
                let rate = tracks[j].0.sample_rate as f64;
                tracks[j].1.get(r).map(|&(w0, w1)| (w0 as f64 / rate, w1 as f64 / rate))
            })
            .collect();
        let Some(from) = open.iter().flatten().map(|&(f, _)| f).reduce(f64::min) else { continue };
        let target = ((from + src.start_time).max(0.0) * ff::ffi::AV_TIME_BASE as f64) as i64;
        seek_here(&mut ictx, src, target)?;
        for (stream, packet) in ictx.read_packets() {
            let Some(t) = read_reached(&stream, &packet, src.start_time) else { continue };
            match streams.iter().position(|&s| s == stream.index()) {
                None => {
                    // The pictures, well past the range with none of a
                    // track: that track has stopped.
                    for o in open.iter_mut() {
                        if o.is_some_and(|(_, to)| t > to + 10.0) {
                            *o = None;
                        }
                    }
                }
                Some(i) => {
                    let Some((from, to)) = open[i] else { continue };
                    if t >= to {
                        open[i] = None;
                    } else {
                        let audio = tracks[counted[i]].0;
                        let rate = audio.sample_rate as f64;
                        // Counted by where each frame's middle is, as the
                        // writers take a frame into a range.
                        let dur = 1024.0 / rate;
                        if t + dur / 2.0 > from {
                            let index = crate::adts::sampling_index(audio.sample_rate);
                            if let Some(h) = packet.data().and_then(crate::adts::AdtsFormat::parse) {
                                if Some(h.sampling_index) == index && h.channel_config != 0 {
                                    *tracks[counted[i]].2.entry(h.channel_config).or_default() += 1;
                                }
                            }
                        }
                    }
                }
            }
            if open.iter().all(Option::is_none) {
                break;
            }
        }
    }
    Ok(())
}

/// The `channel_config` of the first frame of the track `window` keeps (in
/// the track's samples), off its header: the frame whose middle is the
/// first past the window's start, as the writers take frames into a range.
///
/// **What a track copied by request is described by.** The MP4 and Matroska
/// muxers build the file's AudioSpecificConfig from the first frame they are
/// handed, and the stream's channel count was the track's head's: a range
/// kept from the 5.1 stretch of a recording that opens in stereo came out
/// with an MP4 channelcount (or a Matroska Channels) of 2 over a
/// configuration of 6. `None` where nothing is read at the track's rate.
pub(crate) fn first_kept_shape(src: &Source, audio: &AudioInfo, window: (i64, i64)) -> Result<Option<u8>> {
    let mut tally = HashMap::new();
    // Half a frame: only the one frame whose middle lies in it is counted.
    let window = (window.0, window.1.min(window.0 + 512));
    kept_shapes(src, audio, &[window], &mut tally)?;
    Ok(tally.into_iter().max_by_key(|&(c, n)| (n, std::cmp::Reverse(c))).map(|(c, _)| c))
}

/// The `channel_config` most of the counted frames have ([`kept_shapes`]);
/// the track's own where it has as many as any other.
pub(crate) fn kept_majority(tally: &HashMap<u8, u64>, audio: &AudioInfo) -> Option<u8> {
    let own = crate::adts::channel_config(audio.channels)?;
    let mine = tally.get(&own).copied().unwrap_or(0);
    let best = tally
        .iter()
        .filter(|&(&c, &n)| c != own && n > mine)
        .max_by_key(|&(&c, &n)| (n, std::cmp::Reverse(c)))
        .map(|(&c, _)| c);
    Some(best.unwrap_or(own))
}

/// Seek to `target` on the file's own clock, or by the entry point's byte
/// where a transport stream with holes in it cannot be sought by time: the
/// cut goes on there, and its sound has to. See [`crate::cut::seek_by_clock`].
fn seek_here(ictx: &mut crate::input::Demux, src: &Source, target: i64) -> Result<()> {
    if ictx.seek(target, ..target).is_ok() {
        return Ok(());
    }
    crate::cut::seek_by_clock(ictx, src, target as f64 / ff::ffi::AV_TIME_BASE as f64 - src.start_time)
}

/// How much further back than usual MPEG audio in a program stream is read
/// from, in seconds, for its frames to be stamped as they are in the file.
///
/// libavformat's parser passes over the first frames after a seek, and gives
/// the stamp of the pack they were in to the one it hands out first: up to
/// three frames too early, until the next pack with a stamp. A pack holds 2 KB,
/// which at 32 kb/s is half a second: a range of a `.mpg` opened on frames
/// 72 ms from where they belong, and had a hole of as much where the stamps
/// came right. So two packs, where those are more than what is read anyway;
/// a second at the least for MP3, whose rate can change.
pub(crate) fn settling(ictx: &ff::format::context::Input, codec: &str, bit_rate: Option<usize>) -> f64 {
    if !matches!(codec, "mp1" | "mp2" | "mp3") || ictx.format().name() != "mpeg" {
        return 0.0;
    }
    let packs = bit_rate.filter(|&r| r > 0).map_or(1.0, |r| (2.0 * 16_384.0 / r as f64).min(4.1));
    match codec {
        "mp3" => packs.max(1.0),
        _ if packs > 0.5 => packs,
        _ => 0.0,
    }
}

/// Decode the frames around `at`, with enough lead-in that their samples are
/// the ones the recording's own decoder would produce.
///
/// AAC frames overlap, so the frame decoded straight after a seek is missing
/// half its window and comes out wrong. Half a second of lead-in is some
/// twenty frames of it, which is more than enough and costs nothing.
fn decode_around(
    ictx: &mut crate::input::Demux,
    params: &ff::codec::Parameters,
    src: &Source,
    audio: &AudioInfo,
    at: f64,
    reach: i64,
    is_head: bool,
) -> Result<Vec<Decoded>> {
    let lead = 0.5 + settling(ictx, &audio.codec, audio.bit_rate);

    // A fade is rewritten frame by frame like the boundary itself, so every
    // frame it reaches has to be decoded. Taken on both sides of the edge
    // rather than only the side the fade is on: it costs a second or two of
    // sound either way, and the alternative is two reaches to keep in step
    // with each other for no gain anybody can hear.
    let landing = (at - lead - reach as f64 / audio.sample_rate as f64).max(0.0) + src.start_time;
    if landing > src.start_time {
        let target = (landing * ff::ffi::AV_TIME_BASE as f64) as i64;
        seek_here(ictx, src, target)?;
        let frames = decode_on(ictx, params, src, audio, at, reach, is_head)?;
        // **A slow recording can keep its sound far ahead of its pictures**,
        // where a seek by them lands past it (see `sound_stored_ahead` in
        // [`crate::cut`]): no edge of an ffmpeg slide show in `.mkv` was
        // written again, whatever the codec. Sought by the track then, and
        // taken only where that has the edge: a dropout has nothing at it.
        let edge = (at * audio.sample_rate as f64).round() as i64;
        let need = if is_head { edge } else { edge - reach };
        if frames.iter().all(|f| f.first > need)
            && may_store_ahead(src, !frames.is_empty())
            && seek_by_track(ictx, audio, landing)
        {
            // A read that fails keeps what the first one found.
            let again = decode_on(ictx, params, src, audio, at, reach, is_head).unwrap_or_default();
            if again.iter().any(|f| f.first <= need && need < f.first + f.len() as i64) {
                return Ok(again);
            }
        }
        return Ok(frames);
    }
    let target = crate::input::head_seek(ictx);
    seek_here(ictx, src, target)?;
    let frames = decode_on(ictx, params, src, audio, at, reach, is_head)?;
    // A seek to the head lands on a picture, and a broadcast's sound starts
    // before its first one does. Where the frames from there begin after the
    // edge itself, the edge is one the writers reach without a seek -- a
    // range kept from the head, read on from the open (`take_range` in
    // [`crate::sound`]) -- and its frames are read the way they read them,
    // on from a fresh open. Without, the fade-in of a joined recording kept
    // from its head was left off the sound-only file's first half second
    // (everything before the first picture was copied at full level), where
    // the cut with pictures, which starts on that picture, had it whole.
    //
    // A tail's fade runs back from its edge, so there it is where the fade
    // begins that the frames have to reach: a range kept from the head of a
    // broadcast and ending within a second of it, read from its first
    // picture, had no frame before the fade's to prime the encoder with, and
    // the fade-out was left off the sound-only file altogether.
    let edge = (at * audio.sample_rate as f64).round() as i64;
    let need = if is_head { edge } else { edge - reach };
    if frames.first().is_none_or(|f| f.first <= need) {
        return Ok(frames);
    }
    // A second look, so a read that fails keeps what the first one found.
    // Positioned as `take_range` positions the writers' own read of a head
    // range ([`crate::sound::sound_from_head`]): from the cluster the sound
    // starts in where an open that lost it to a WebVTT block libavformat
    // cannot parse would start later, or the fade-in of such a joined
    // Matroska file was left off the 0.85 s of sound the sound-only file
    // writes ahead of its first picture.
    let again = (|| -> Result<Vec<Decoded>> {
        let mut fresh = crate::input::demux(&src.input.url)?;
        crate::sound::sound_from_head(&mut fresh, &src.input.url, audio.stream_index)?;
        crate::input::keep_with_pictures(&mut fresh, &[audio.stream_index]);
        decode_on(&mut fresh, params, src, audio, at, reach, is_head)
    })();
    Ok(match again {
        Ok(again) if again.first().is_some_and(|f| f.first < frames[0].first) => again,
        _ => frames,
    })
}

/// How many bytes of pictures well past an edge are read on for its sound: a
/// slide show's can stand half a minute in front of the sound that goes with
/// them.
const AHEAD: usize = 8 << 20;

/// Whether sound missing where the pictures say it is can be stored ahead of
/// them: in a slow recording, or one that varies where the track is not over
/// (`more`; a Matroska file's reader looks for a track's next frame to the
/// end of the file).
fn may_store_ahead(src: &Source, more: bool) -> bool {
    src.video.frame_duration() >= crate::cut::SLOW || (more && src.video.variable_rate)
}

/// Put the read at or in front of `landing` (seconds, on the file's clock) by
/// the track's own frames; `false` where it cannot be.
fn seek_by_track(ictx: &mut crate::input::Demux, audio: &AudioInfo, landing: f64) -> bool {
    let index = std::os::raw::c_int::try_from(audio.stream_index).unwrap_or(-1);
    let ts = (landing / audio.time_base) as i64;
    // SAFETY: the context is open and nothing else is reading it.
    index >= 0 && unsafe { ff::ffi::av_seek_frame(ictx.as_mut_ptr(), index, ts, ff::ffi::AVSEEK_FLAG_BACKWARD) } >= 0
}

/// What each MP3 frame of the track points back at, from just before `at`
/// (seconds), where a range opens, to past the frames written again over the
/// `reach` seconds after it. Off the packets, without decoding. See
/// [`crate::mp3_seam`].
///
/// **And to past a dropout the range opens in.** The first frames copied are
/// then the ones after it, however far on: a range opening more than half a
/// second before the sound came back had four frames playing what stood at
/// the end of the range before.
fn owed_after(
    ictx: &mut crate::input::Demux,
    src: &Source,
    audio: &AudioInfo,
    at: f64,
    reach: f64,
    owed: &mut crate::mp3_seam::Owing,
) -> Result<()> {
    // How long before `at` a range can open.
    const EARLY: f64 = 0.6;
    // Five frames more at the least, and as many as hold what a frame can
    // point back at. **From further back where that does not reach**: a
    // program stream stamps its packs, and at 8 kb/s one holds two seconds of
    // frames; and a range opening in a dropout needs the frames before it,
    // where an .mp4's seek finds the last one alone.
    const LEADS: [f64; 3] = [1.5, 6.0, 30.0];
    // As many frames past `reach` as can be the first ones copied.
    const PAST: usize = 6;
    // How far past the range another stream says the reading is before its
    // bytes are counted, see [`AHEAD`].
    const FAR: f64 = 10.0;
    // The longest frame there is, 1152 samples, in the track's ticks.
    let step = 1152.0 / f64::from(audio.sample_rate.max(1)) / audio.time_base;
    let settling = settling(ictx, &audio.codec, audio.bit_rate);
    // Sought by the pictures, the read can land past sound stored ahead of
    // them: see `decode_around`.
    let mut by_track = false;
    'reads: for (n, lead) in LEADS.into_iter().enumerate() {
        let lead = lead + settling;
        // Near the head from the open: a seek lands on a picture, and sound
        // can start before the first one.
        let from_head = at <= lead;
        let mut fresh;
        let ictx = if from_head {
            fresh = crate::input::demux(&src.input.url)?;
            crate::input::keep_with_pictures(&mut fresh, &[audio.stream_index]);
            &mut fresh
        } else {
            let landing = at - lead + src.start_time;
            if !(by_track && seek_by_track(ictx, audio, landing)) {
                seek_here(ictx, src, (landing * ff::ffi::AV_TIME_BASE as f64) as i64)?;
            }
            &mut *ictx
        };
        let mut gone = crate::mp3_seam::Tail::default();
        let (mut past, mut ahead) = (0, 0);
        // Whether a frame before the first one wanted has been read, and
        // whether what that one points at has.
        let mut stamped = false;
        let mut settled = from_head || n + 1 == LEADS.len();
        for (stream, packet) in ictx.read_packets() {
            let t = read_reached(&stream, &packet, src.start_time);
            if stream.index() != audio.stream_index {
                if t.is_some_and(|t| t > at + reach + FAR) {
                    ahead += packet.size();
                    if ahead > AHEAD {
                        break;
                    }
                }
                continue;
            }
            let data = packet.data().unwrap_or(&[]);
            if let (Some(t), Some(pts)) = (t, packet.pts()) {
                if t > at + reach + 0.5 && past >= PAST {
                    break;
                }
                past += usize::from(t > at + reach);
                if t > at - EARLY {
                    if !settled && (gone.lacks(data) > 0 || (n == 0 && !stamped)) {
                        by_track |= !stamped && t > at && may_store_ahead(src, true);
                        continue 'reads;
                    }
                    settled = true;
                    owed.add(pts, data, &gone, from_head, step);
                }
                stamped = true;
            }
            gone.take(data);
        }
        break;
    }
    Ok(())
}

/// Whether the first frame a range opening at `at` (seconds) keeps is one
/// read against a program config element sent before it: `channel_config` 0
/// with no element of its own (`bare` in [`Decoded`]). Off the headers, as
/// the writers take a frame into a range (by its middle); such a frame does
/// not decode where nothing before it was read. `false` where the track is
/// not found near `at`. See [`boundary_patches`].
fn opens_bare(ictx: &mut crate::input::Demux, src: &Source, audio: &AudioInfo, at: f64) -> bool {
    let target = ((at - 1.0).max(0.0) + src.start_time) * ff::ffi::AV_TIME_BASE as f64;
    let target = target as i64;
    if seek_here(ictx, src, target).is_err() {
        return false;
    }
    let half = 512.0 / f64::from(audio.sample_rate.max(1));
    for (stream, packet) in ictx.read_packets().take(8192) {
        let Some(t) = read_reached(&stream, &packet, src.start_time) else { continue };
        if stream.index() != audio.stream_index {
            if t > at + 10.0 {
                return false;
            }
            continue;
        }
        if t + half <= at {
            continue;
        }
        let Some(data) = packet.data() else { return false };
        return crate::adts::AdtsFormat::parse(data).is_some_and(|h| h.channel_config == 0)
            && crate::adts::pce_of(data).is_none();
    }
    false
}

/// The track's parameters with an Opus header's output gain left at nothing.
///
/// A decoder applies that gain to what it hands back, and the frames written
/// from it go in among the recording's own under the recording's own header,
/// whose gain the player applies to them all. Decoded with it, a frame had it
/// twice: under a -8 dB header a fade dropped 8 dB where it began and came
/// back up where it ended, and the frame or two at every seam were as far out.
///
/// Only for frames that go back under that header. A track encoded whole gets
/// a header of its own, with no gain in it, and needs it in the samples.
fn ungained(params: &ff::codec::Parameters) -> ff::codec::Parameters {
    let mut params = params.clone();
    if params.id() == ff::codec::Id::OPUS {
        // SAFETY: the clone's own extradata, written within its size.
        let head = unsafe {
            let p = params.as_mut_ptr();
            match (*p).extradata.is_null() {
                true => &mut [][..],
                false => std::slice::from_raw_parts_mut((*p).extradata, (*p).extradata_size.max(0) as usize),
            }
        };
        if head.starts_with(b"OpusHead") {
            if let Some(gain) = head.get_mut(16..18) {
                gain.fill(0);
            }
        }
    }
    params
}

/// The frames around `at`, decoded from wherever `ictx` stands. See
/// [`decode_around`].
fn decode_on(
    ictx: &mut ff::format::context::Input,
    params: &ff::codec::Parameters,
    src: &Source,
    audio: &AudioInfo,
    at: f64,
    reach: i64,
    is_head: bool,
) -> Result<Vec<Decoded>> {
    /// Frames to keep either side of the edge: the straddler, its guard, and
    /// the lead-in and lead-out the encoder needs around both.
    const KEEP: usize = 6;
    /// How far past the edge the pictures may go with no frame of this
    /// track before it is taken to have stopped.
    const GIVE_UP: f64 = 10.0;

    let mut decoder = ff::codec::context::Context::from_parameters(ungained(params))?
        .decoder()
        .audio()?;
    let channels = audio.channels as usize;
    let rate = audio.sample_rate as f64;
    let mut frames: Vec<Decoded> = Vec::new();
    // The samples `frames` holds, kept as it changes rather than summed over
    // it at every frame. See the bound below.
    let mut held = 0i64;
    let mut frame = ff::frame::Audio::empty();
    let mut past = 0usize;
    let mut heard_to = None;
    let mut ahead = 0;
    // What comes out of the decoder is planar float for everything a
    // broadcast carries, and 16 or 32 bit integers for Blu-ray LPCM. What is
    // kept here is float either way, because that is what the mask and the
    // fade are written in.
    let mut resampler = None;
    let mut floated = ff::frame::Audio::empty();

    // The packets, and then end of stream. **The decoder is holding the last
    // frames of the track when the packets run out**, and nothing pushes them
    // out but being told there are no more -- so without this the track
    // appeared to stop a decoder's delay short of where it does. Anywhere but
    // the end of a recording that is invisible, the frames in hand reaching
    // well past the edge either way; at the end of one it is exactly the
    // frames a fade-out runs over.
    let mut ended = false;
    let mut last_bytes = 0;
    let mut last_names = false;
    let mut last_bare = false;
    let mut last_said = None;
    let mut last_celt = false;
    let mut last_mp3 = None;
    // An Opus decoder leaves the track's pre-skip out of the first frame it
    // is given with no packet saying so (a .mkv's, a .webm's).
    // SAFETY: a valid codec parameters struct, read.
    let mut own_skip = unsafe { usize::try_from((*params.as_ptr()).initial_padding).unwrap_or(0) };
    let mut skipped = 0usize;
    let mut dropped = 0usize;
    // The track's frames as the writers take them: a frame of a program
    // stream stamped with the next one's time is put back where it belongs
    // ([`crate::input::LateFrames`]), so a patch is keyed on the stamp the
    // writers look it up by. Read raw, an `ffmpeg -f vob` AC-3 range ending
    // on the frame after a late one had the late frame's sound re-encoded
    // into its place. What it hands on waits in `due`.
    let mut late = crate::input::LateFrames::new(ictx, 1);
    let mut due = std::collections::VecDeque::new();
    let mut packets = ictx.read_packets();
    loop {
        let next = match due.pop_front() {
            Some(packet) => Some((None, packet)),
            None => packets.next().map(|(stream, packet)| (Some(stream), packet)),
        };
        let bytes = match next {
            Some((Some(stream), packet)) if stream.index() != audio.stream_index => {
                // The pictures, which are kept to say where the reading has
                // got to. Well past the edge with nothing of this track is a
                // track that is not there -- the programme before this one's
                // second sound, say -- and is the end of what there is.
                // **A slow recording's can stand further in front of their
                // sound than that**, half a minute in a slide show `ffmpeg`
                // copied: there it goes by the bytes as well.
                let past_it = read_reached(&stream, &packet, src.start_time)
                    .is_some_and(|t| t > at + GIVE_UP + reach as f64 / rate);
                if past_it {
                    ahead += packet.size();
                }
                let gone = past_it && (ahead > AHEAD || !may_store_ahead(src, false));
                if !gone {
                    continue;
                }
                // A frame still held back goes in before the end.
                let rest = late.rest();
                if !rest.is_empty() {
                    due.extend(rest.into_iter().map(|(_, p)| p));
                    continue;
                }
                ended = true;
                let _ = decoder.send_eof();
                last_bytes
            }
            Some((Some(_), packet)) => {
                due.extend(late.pass(0, packet).into_iter().flatten());
                continue;
            }
            Some((None, packet)) => {
                // A range opening inside a dropout: see `after_a_hole`.
                let first = packet.pts().map(|pts| {
                    let t = pts as f64 * audio.time_base - src.start_time;
                    ((t * rate).round() as i64).clamp(i64::MIN / 4, i64::MAX / 4)
                });
                let edge = (at * rate).round() as i64;
                if is_head && first.is_some_and(|first| after_a_hole(&decoder, heard_to, first, edge)) {
                    forget_the_sound_before(&mut decoder, audio);
                }
                if decoder.send_packet(&packet).is_err() {
                    continue;
                }
                // One packet is one frame for everything here, so what the
                // packet cost is what this frame cost.
                last_bytes = packet.size();
                let pre = std::mem::take(&mut own_skip);
                // Kept until a frame comes out: a count longer than a frame
                // takes the first ones whole.
                let (head, tail) = skipped_by(&packet);
                skipped += if head > 0 { head } else { pre };
                dropped = tail;
                let header = packet.data().and_then(crate::adts::AdtsFormat::parse);
                last_names = packet.data().and_then(crate::adts::pce_of).is_some();
                last_bare = header.is_some_and(|h| h.channel_config == 0) && !last_names;
                last_said = packet.data().and_then(|d| Ac3Said::of(params.id(), d));
                last_celt = packet.data().is_some_and(|d| celt(params.id(), d));
                last_mp3 = packet
                    .data()
                    .filter(|d| params.id() == ff::codec::Id::MP3 && crate::mp3_seam::Layout::of(d).is_some())
                    .map(|d| (d[3], crate::mp3_seam::summed(d)));
                last_bytes
            }
            None => {
                let rest = late.rest();
                if !rest.is_empty() {
                    due.extend(rest.into_iter().map(|(_, p)| p));
                    continue;
                }
                ended = true;
                let _ = decoder.send_eof();
                // What the frames still inside it cost, as well as can be
                // said: they arrived in packets of their own and those are
                // behind us. The figure is only read as an average over a
                // run (`own_bit_rate`), where one frame's is a rounding.
                last_bytes
            }
        };
        while decoder.receive_frame(&mut frame).is_ok() {
            let Some(pts) = frame.pts() else { continue };
            let t = pts as f64 * audio.time_base - src.start_time;
            // Held inside i64, as in `Reencoder::take`.
            let first = ((t * rate).round() as i64).clamp(i64::MIN / 4, i64::MAX / 4);
            // These frames go back among the recording's own, so nothing
            // here may move a channel: the layout asked for is the layout
            // that arrived, and the only conversion is one of format. A
            // frame that names no layout falls back to the default for its
            // count, which is what swresample can be told about. A frame in
            // a custom order is relabelled first: its layout cannot be copied.
            unmap_layout(&frame);
            let want = if frame.channel_layout().channels() == channels as i32 {
                frame.channel_layout()
            } else {
                ff::channel_layout::ChannelLayout::default(channels as i32)
            };
            // Read before `conform` is asked for the track's shape, which
            // is the whole of what makes a disagreeing frame findable.
            let shape = (frame.channels(), frame.rate());
            // A damaged frame the decoder read as some other number of
            // channels -- a broadcast's AAC at the join into a commercial,
            // decoded as 53 channels with no order -- cannot be brought to
            // the track's: swresample has nothing to rematrix it by and
            // answers EINVAL, which ended the whole cut with "Invalid
            // argument". It is silence here, as the reencoder leaves it a
            // hole: its own shape is kept, so the runs read it as the
            // disagreeing frame it is.
            let (pcm, wide, unread) = match conform(&mut resampler, &mut floated, &frame, want, PLANAR_F32) {
                Ok(floats) => {
                    let n = floats.samples();
                    let mut pcm: Pcm = vec![Vec::with_capacity(n); channels];
                    take_samples(floats, channels, &mut pcm, (0, n));
                    let wide = int32_pcm(params.id())
                        .then(|| {
                            let mut ints: Ints = vec![Vec::with_capacity(n); channels];
                            (frame.samples() == n && take_ints(&frame, &mut ints, (0, n), &pcm, 0))
                                .then_some(ints)
                        })
                        .flatten();
                    (pcm, wide, false)
                }
                Err(_) if frame.channels() as usize != channels => {
                    resampler = None;
                    (vec![vec![0.0; frame.samples()]; channels], None, true)
                }
                Err(e) => return Err(e),
            };
            let len = pcm.first().map_or(0, Vec::len);
            held += len as i64;
            heard_to = Some(first + len as i64);
            frames.push(Decoded {
                pts,
                skipped: std::mem::take(&mut skipped),
                dropped: std::mem::take(&mut dropped),
                first,
                bytes,
                shape,
                unread,
                pcm,
                wide,
                names: last_names,
                bare: last_bare,
                said: last_said,
                mp3: last_mp3,
                celt: last_celt || (len > 960 && params.id() == ff::codec::Id::OPUS),
            });
            if t > at {
                past += 1;
            }
            // Only the frames around the edge are wanted; the rest was
            // lead-in for the decoder. What the edge wants is the straddler
            // and the guards either side of it, and, where a fade runs in,
            // every frame it touches as well.
            let edge = (at * rate).round() as i64;
            let size = frames[0].len() as i64;
            let from = edge - reach - KEEP as i64 * size;
            while frames.len() > 1 && frames[0].first + frames[0].len() as i64 <= from {
                held -= frames[0].len() as i64;
                frames.remove(0);
            }
            // A clock that does not move keeps every frame: none of them ends
            // before `from`, and none of them is ever far enough past the
            // edge to stop on. A track whose timestamps repeat, in a file
            // with no pictures to give up by, was decoded whole into memory
            // as float. Twenty seconds past what the edge can want is a track
            // that is not going to get there.
            let wanted = 2 * reach + 2 * KEEP as i64 * size + 20 * audio.sample_rate as i64;
            // Counted in samples held, not in frames times the first one's
            // length: a first frame of a sample or none made that product
            // small whatever was behind it, and the bound never came.
            if held > wanted {
                ended = true;
            }
        }
        if ended {
            break;
        }
        // Past the edge by the whole of the fade *and* the guard frames the
        // encoder needs beyond it. Stopping at the end of the fade leaves the
        // run with no frame to flush through, and the patch is dropped on the
        // floor -- which is what a fade that faded out and never came back in
        // turned out to be.
        let edge = (at * rate).round() as i64;
        let far = frames
            .last()
            .is_some_and(|f| f.first >= edge + reach + KEEP as i64 * f.len() as i64);
        if past > KEEP && far {
            break;
        }
    }
    put_back_strays(&mut frames);
    Ok(frames)
}

/// **One frame whose stamp alone is out of place goes where it belongs.** A
/// damaged PES header knocks a frame's stamp seconds ahead or behind, while
/// the frame sits where it always did: the frame after it carries on from
/// the frame before it as though it were in its place. Read at its stamp,
/// such a frame at a range's end was no frame the edge fell in -- the edge
/// looked like a hole, and the fade-out asked for there was left off
/// altogether -- and one inside a fade stopped the run there (stamped
/// behind), so the frames before it went out at full level. Put back, it is
/// patched like any other: the writers look the patch up by its stamp, and
/// [`crate::sound`] lays it where it belongs, as here; the cut leaves it out
/// (see `end_doubted` there). A hole in the sound -- the frame after
/// following on from this one, not from the one before -- is left as it is,
/// and so is every frame of an ordinary recording, each following on from
/// the one before it.
fn put_back_strays(frames: &mut [Decoded]) {
    for i in 1..frames.len().saturating_sub(1) {
        let end = frames[i - 1].first + frames[i - 1].len() as i64;
        let len = frames[i].len() as i64;
        let half = len / 2;
        if len > 0
            && (frames[i].first - end).abs() > half
            && (frames[i + 1].first - (end + len)).abs() <= half
        {
            frames[i].first = end;
        }
    }
}

/// Where the sound breaks off before `edge`, and the frame it does so after:
/// at the last frame in hand, or at a dropout of a frame or more that `edge`
/// is in. `None` where a frame reaches it (or all but, by a coarse clock's
/// rounding: see [`run_range`]).
///
/// By the frames' times and not their order: two frames of one damaged PES
/// stamped behind, after the edge, are not where the sound before it ends.
fn breaks_off(frames: &[Decoded], edge: i64) -> Option<(usize, i64)> {
    let (i, f) = frames.iter().enumerate().filter(|(_, f)| f.first < edge).max_by_key(|(_, f)| f.first)?;
    let len = f.len() as i64;
    let end = f.first + len;
    let on = goes_on(&frames[i + 1..], edge);
    (end < edge && on.is_none_or(|on| on - end >= len)).then_some((i, end))
}

/// The first of `frames` from `edge` on.
fn goes_on(frames: &[Decoded], edge: i64) -> Option<i64> {
    frames.iter().map(|f| f.first).filter(|&first| first >= edge).min()
}

/// Where the sound goes on after such a dropout, with `edge` inside it.
fn resumes(frames: &[Decoded], edge: i64) -> Option<i64> {
    let (i, _) = breaks_off(frames, edge + 1)?;
    goes_on(&frames[i + 1..], edge + 1)
}

/// Which of the decoded frames are to be written again.
///
/// The frame the edge falls inside, the guard beside it on the kept side,
/// and -- where a fade runs in from the edge -- every frame that fade
/// touches. `None` when there is nothing to do: an edge already sitting on a
/// frame boundary with no fade asked for has nothing to trim and nothing to
/// shape, and the recording's own frames are exact.
fn run_range(frames: &[Decoded], edge: i64, is_head: bool, reach: i64) -> Option<(usize, usize)> {
    let at = if is_head { edge } else { edge - 1 };
    let last = frames.last()?;
    let here = match frames
        .iter()
        .position(|f| f.first <= at && at < f.first + f.len() as i64)
    {
        Some(i) => i,
        // **No frame is sitting on the edge.** A range that runs to the end
        // of a recording has a tail the sound does not reach: a broadcast's
        // audio track stops a little before its pictures do, and the range
        // was cut to the pictures. There is nothing to trim there -- what is
        // past the last frame is past the end of the recording -- but a fade
        // running back from that edge has frames to ride over, and it was
        // silently doing nothing until this. The last frame stands in for the
        // frame the edge is in.
        //
        // The head has the same case at the other end and the same answer.
        // Anything further out than that is a range this track has no sound
        // for at all, and there is nothing to write.
        None if !is_head && at >= last.first + last.len() as i64 => frames.len() - 1,
        None if is_head && at < frames[0].first => 0,
        // **An edge between two frames, where a fade runs in from it.** A
        // clock in milliseconds (Matroska) rounds each frame's start, so
        // AAC's 21.33 ms frames leave a few samples between some of them, and
        // an edge on a whole millisecond can fall there: a join's fade-out
        // at `--keep 2-8` of an .mkv ended on nothing, and the fade was left
        // off. The frame beside the edge on the kept side stands in for the
        // one it is in; with no fade there is nothing to trim, as before.
        //
        // **Only a gap shorter than a frame**, which is what rounding
        // leaves. An edge inside a dropout (a call recording's sound gone
        // for a second and a half, a range ending in that stretch) is not
        // that: the frame before the hole lies wholly before the fade, and
        // standing it in for the edge's frame faded it to silence. The caller
        // brings such an edge to where the sound is ([`breaks_off`]).
        None if reach > 0 => {
            let after = frames.iter().position(|f| f.first > at)?;
            let before = after.checked_sub(1)?;
            let len = frames[before].len() as i64;
            if frames[after].first - (frames[before].first + len) >= len {
                return None;
            }
            if is_head {
                after
            } else {
                before
            }
        }
        None => return None,
    };
    if reach <= 0 && straddler(frames, edge, is_head).is_none() {
        return None;
    }
    if is_head {
        let upto = edge + reach;
        // One past the end of the fade, which is the guard when there is no
        // fade at all. A frame that only overlaps the end of the ramp is
        // rewritten whole; what it carries past the ramp is full level, and
        // full level is what it already was.
        let mut last = (here + 1).min(frames.len() - 1);
        while last + 1 < frames.len() && frames[last].first < upto {
            last += 1;
        }
        Some((here, last))
    } else {
        let from = edge - reach;
        // The guard beside the frame the edge is in. Where a fade runs back
        // from the edge there may not be one -- the edge's own frame can be
        // the first this pass decoded -- and the run is then that frame
        // alone, which is better than the fade not happening. Without a fade
        // the guard is the point of the run, so an edge with nothing before
        // it is left as it is: that is what it always did.
        let mut first = if reach > 0 {
            here.saturating_sub(1)
        } else {
            here.checked_sub(1)?
        };
        while first > 0 && frames[first].first + frames[first].len() as i64 > from {
            first -= 1;
        }
        Some((first, here))
    }
}

/// How far into a range the programme before it reaches, in samples from the
/// range's start.
///
/// A tuner told to start early records the end of whatever was on before, and
/// the sound of that can be a different shape: mono ahead of a stereo
/// programme is an ordinary evening's television. The track is described by
/// what the recording mostly is -- see [`settled_shape`] -- and a range that
/// begins before its programme did carries a few frames that are not that
/// shape at all. Copied through, they are what has the whole track called
/// mono again by everything that reads the file's opening rather than its
/// frames.
///
/// The frames themselves say which they are, so the run is measured rather
/// than assumed: from the range's start to the first frame that is the
/// track's own shape.
///
/// `Some(0)` where the range opens on the programme, which is nearly every
/// range of nearly every recording. `None` where the run cannot be covered:
/// past `cap`, which is a range that is not this programme at all rather
/// than one that opens a moment early, or at a change of *rate*, where the
/// samples the decoder hands back are on a grid these frames cannot be put
/// back onto. Both are left as they are.
fn foreign_reach(frames: &[Decoded], edge: i64, shape: (u16, u32), cap: i64) -> Option<i64> {
    let mut reach = 0;
    for f in frames.iter().filter(|f| f.first + f.len() as i64 > edge) {
        if f.shape == shape {
            break;
        }
        if f.shape.1 != shape.1 {
            return None;
        }
        reach = f.first + f.len() as i64 - edge;
        if reach > cap {
            return None;
        }
    }
    Some(reach)
}

/// The frame the edge falls inside, when it falls inside one at all.
///
/// A head edge is claimed by the frame containing it; a tail edge by the
/// frame containing the last sample before it. An edge already on a frame
/// boundary is claimed by neither -- there is nothing to trim.
fn straddler(frames: &[Decoded], edge: i64, is_head: bool) -> Option<usize> {
    let at = if is_head { edge } else { edge - 1 };
    let i = frames
        .iter()
        .position(|f| f.first <= at && at < f.first + f.len() as i64)?;
    let f = &frames[i];
    let aligned = if is_head {
        edge == f.first
    } else {
        edge == f.first + f.len() as i64
    };
    (!aligned).then_some(i)
}

/// Encode the run of frames a boundary or a fade replaces, and record what
/// each of them stands in for.
#[allow(clippy::too_many_arguments)]
fn patch_run(
    frames: &[Decoded],
    emit: (usize, usize),
    is_head: bool,
    window: (i64, i64),
    fades: Fades,
    // Whether this run is here because the frames are not the track's own
    // shape. Such a run is rewritten whether or not anything in it can be
    // heard, and every frame of it stands on its own: what it replaces is
    // not a frame that would have been fine either way. See
    // [`foreign_reach`].
    foreign: bool,
    params: &ff::codec::Parameters,
    audio: &AudioInfo,
    bit_rate: usize,
    framing: Option<&Framing>,
    out: &mut HashMap<i64, Patch>,
) -> Result<()> {
    // What [`run_range`] settled: the frame the edge is in, the guard on the
    // kept side, and whatever the fade reaches. The lead-in and lead-out are
    // one frame beyond each end of it.
    let (emit_first, emit_last) = emit;
    let straddle = if is_head { emit_first } else { emit_last };
    // The frame before the run, which primes the encoder. At the very start
    // of a track there is none, and there does not need to be: a decoder
    // opening a file is in the same position. That is where a fade in at the
    // head of a clip lands -- a range that begins at the recording's first
    // sample -- and it was doing nothing at all there.
    //
    // And where that first sample is stamped before the recording's zero, so
    // the range opens inside the track's first frame: Matroska keeps AAC's
    // priming as a frame at -21 ms (an `ffmpeg` or OBS .mkv), and the fade
    // in at the head of a recording joined on from its first picture was
    // left off, the frame the edge is in having none before it. **Only for a
    // fade in at that edge**: with none, that frame is the head of the whole
    // output (a range kept from a broadcast's first picture, its sound a few
    // milliseconds ahead of it), and a fade at the range's other end alone
    // had it written again from a cold encoder where 0.9.8 copied it.
    let starts_track = is_head
        && emit_first == 0
        && frames
            .first()
            // And wherever else a fade in opens on the first frame in hand:
            // the first of a track that starts late, or after a dropout. What
            // the frame before would have held is silenced either way.
            .is_some_and(|f| f.first >= window.0 || fades.head > 0);
    // **Or a fade-out longer than the sound there is**: a recording joined on
    // with 1.4 s of sound under 3 s of pictures and a fade of 1.5 s was left at
    // full level, its first frame having none before it. The first frame of a
    // track opens on nothing whoever wrote it.
    let opens_short = !is_head && fades.tail > 0;
    // **Or a CELT recording joined on**, whose first frame follows another
    // recording's last: see `settles` in [`edge_frames`].
    let settles = is_head && foreign && frames[emit_first..=emit_last].iter().all(|f| f.celt);
    let lead = match emit_first.checked_sub(1) {
        Some(lead) => lead,
        None if (starts_track && fades.any()) || opens_short || settles => 0,
        None => return Ok(()),
    };
    let trail = emit_last + 1;
    // A run that reaches the last frame the track has. There is nothing after
    // it to flush the encoder through and there does not need to be: the
    // encoder is flushed at end of stream, and what a trailing frame would
    // have primed it with is material the recording has not got. This is the
    // tail of a range that runs to the end of a recording, which is where a
    // fade at the end of a clip lands -- and where it was doing nothing at
    // all until this, the run being dropped on the floor here.
    //
    // **Or that ends inside that last frame**, where a fade runs out of it: a
    // recording joined on whole, whose last frame of sound runs a few
    // milliseconds past its last picture (most files an encoder writes).
    // `--join-fade-out` was left off there. The frame is silence past the
    // range's end and the fade has reached silence before it.
    //
    // **And a fade-in that is still rising where the sound stops**, which was
    // left off whole.
    let own_fade = if is_head { fades.head } else { fades.tail };
    let ends_track = trail >= frames.len()
        && (own_fade > 0 || (!is_head && frames.last().is_some_and(|f| f.first + f.len() as i64 <= window.1)));
    if trail >= frames.len() && !ends_track {
        // Not enough of the recording either side to prime the encoder with;
        // the frame stays the recording's own, boundary and all.
        return Ok(());
    }
    // Nothing to remove, nothing to re-encode. A commercial break is cut in
    // the silence the broadcaster leaves either side of it, and there the far
    // half of the straddling frame is already silent: replacing it would
    // spend one of the recording's own frames to change nothing anyone can
    // hear. TMPGEnc's smart renderer leans on this entirely -- measured
    // against its source, a 24-minute cut of a broadcast re-encodes not one
    // audio frame, because all three of its joins sit in digital silence.
    // A fade is a change to the kept side and is asked for outright, so it
    // is not subject to this: what it does is audible by definition.
    if !fades.any() && !foreign && !outside_is_audible(&frames[straddle], window) {
        return Ok(());
    }

    let run = &frames[lead..=trail.min(frames.len() - 1)];
    let size = run[0].len();
    // The track's last frame may be short of the rest, where a fade runs out
    // at it and the codec writes such a frame itself (below).
    let (last, whole) = run.split_last().expect("the run holds the edge's frame");
    let short_last = last.len() < size && !last.pcm[0].is_empty() && own_fade > 0 && trail + 1 >= frames.len();
    // **LPCM is written at whatever length it is handed** (below), so its
    // frames need not be of one length. A camera's or a QuickTime .mov lays
    // its LPCM in chunks -- half a second, a picture's worth -- and
    // libavformat hands each over 1024 samples at a time and then what is
    // left of it: every run a fade makes held such a frame, and the fade was
    // left off, with nothing said where another edge was written.
    let uneven = whole.iter().any(|f| f.len() != size) || (last.len() != size && !short_last);
    if uneven && (!audio.codec.starts_with("pcm") || run.iter().any(|f| f.len() == 0)) {
        return Ok(());
    }
    // A frame at another rate than the track's -- the programme before this
    // one, at the head of a broadcast recording -- holds samples on a grid
    // these cannot be put on: its `first` and its length are counted at the
    // track's rate, so the mask would land in the wrong place, and its
    // samples encoded as the track's would play at the wrong pitch under a
    // header saying the track's rate between copied frames saying their own.
    // Left as the recording has it, as [`foreign_reach`] leaves a run of them.
    if run.iter().any(|f| f.shape.1 != audio.sample_rate) {
        return Ok(());
    }

    // What the frames written here are worth, in bits per second. The
    // recording's own figure where its frames say what that is, and what
    // the caller was given where they do not -- and the caller's own if the
    // encoder will not open at the recording's, which is a question only
    // `avcodec_open2` can answer.
    //
    // And what they say of their level is what the frames they stand in for
    // say, and the frame the edge is in what the one beside it on the kept
    // side says. See [`Ac3Said`].
    let beside = if is_head { (emit_first + 1).min(emit_last) } else { emit_last.saturating_sub(1).max(emit_first) };
    let said = frames[beside].said.or(frames[straddle].said);
    let said_of = |i: usize| if i == straddle { said } else { frames[i].said.or(said) };
    // **An MP3 frame written here stands alone.** The frame in front of the
    // run is a copied one, with none of the encoder's sound in it; and the
    // bytes left over are where what the copied frame after the run points
    // back at is laid (see [`crate::mp3_seam`]).
    let alone = params.id() == ff::codec::Id::MP3;
    // What the recording's frames say of themselves, which these say too. A
    // frame that is damaged, or of other channels, goes by another of the run.
    let mono = |b: u8| b >> 6 == 3;
    let theirs = |i: usize| {
        let fits = |b: &u8| mono(*b) == (audio.channels == 1);
        let said = |f: &Decoded| f.mp3.map(|(said, _)| said).filter(fits);
        said(&frames[i]).or_else(|| run.iter().find_map(said))
    };
    let joint = (emit_first..=emit_last).all(|i| theirs(i).is_none_or(crate::mp3_seam::joint));
    let open = |rate, said| {
        open_encoder_saying(
            encoder_for(params.id()),
            sample_format(params),
            audio.sample_rate,
            audio.channels,
            layout_of(params).as_ref(),
            rate,
            false,
            said,
            Some(Alone { joint, size }),
        )
    };
    let own = own_bit_rate(params.id(), run, audio.sample_rate, size).filter(|&r| r != bit_rate);
    let opened = |said| match own.map(|rate| open(rate, said)) {
        Some(Ok(e)) => Ok(e),
        _ => open(bit_rate, said),
    };
    let mut encoder = opened(said)?;
    // A frame written here has to cover exactly the samples the frame it
    // replaces covered. Most encoders have a frame length of their own, and
    // it has to be the recording's; LPCM has none -- it writes back whatever
    // it is handed -- so it fits any recording's.
    let fixed = encoder.frame_size() as usize;
    if fixed != 0 && (fixed != size || uneven) {
        // The encoder frames the audio differently from the recording, so a
        // frame it produces cannot stand in for one of the recording's.
        return Ok(());
    }
    // LPCM's, FLAC's and ALAC's do: whatever is left is a frame.
    // SAFETY: the encoder is open; its context is read, not kept.
    let any_last = fixed == 0
        || unsafe {
            let codec = (*encoder.as_ptr()).codec;
            matches!(params.id(), ff::codec::Id::FLAC | ff::codec::Id::ALAC)
                && !codec.is_null()
                && (*codec).capabilities & ff::ffi::AV_CODEC_CAP_SMALL_LAST_FRAME as i32 != 0
        };
    if short_last && !any_last {
        return Ok(());
    }
    // And it has to *begin* where that frame began. See [`lead_in`]: an
    // encoder whose delay is not a whole frame is fed the tail of the frame
    // before the run to bring it onto the recording's grid, and without a
    // frame there to take it from there is nothing to feed.
    let delay = unsafe { (*encoder.as_ptr()).initial_padding.max(0) as usize };
    let lead_in = lead_in(delay, size);
    // **Except at a head the sound fades in from, where there is none**: the
    // first frames of a recording joined on. Everything before the range is
    // silenced (see [`mask`]), so the frame before the run is silence there
    // whether it is in hand or not. Without this the fade-in of an AC-3,
    // E-AC-3, MP2, MP3 or Opus recording joined on from its head was left off.
    // Nor is there one before a sound the fade-out takes in whole.
    let from_silence = lead == 0 && (own_fade > 0 || settles);
    // The frame the lead-in comes from is held to the same rule as the run.
    if lead_in > 0
        && !from_silence
        && (lead == 0
            || frames[lead - 1].len() < lead_in
            || frames[lead - 1].shape.1 != audio.sample_rate)
    {
        return Ok(());
    }
    let channels = audio.channels as usize;
    let enc_format = encoder.format();
    let enc_layout = encoder.channel_layout();
    let mut to_encoder = None;
    let mut feeding = ff::frame::Audio::empty();

    // The samples to feed, one buffer per channel and laid end to end: the
    // lead-in, and then the run with the far side of the cut silenced and
    // whatever fade was asked for ridden over the kept side.
    //
    // Laid out rather than fed frame by frame because the lead-in makes the
    // two disagree -- what the encoder is handed as a frame is no longer
    // what the recording had as one -- and it is the encoder's own framing
    // that has to be kept, since that is what decides where its packets
    // fall.
    let mut fed: Pcm = vec![Vec::with_capacity(lead_in + run.len() * size); channels];
    let shaped = |f: &Decoded, ch: usize| {
        let mut samples = f.pcm[ch].clone();
        mask(&mut samples, f.first, window);
        fade_run(&mut samples, f.first, window, fades);
        samples
    };
    if lead_in > 0 && from_silence {
        for buf in fed.iter_mut() {
            buf.resize(lead_in, 0.0);
        }
    } else if lead_in > 0 {
        let before = &frames[lead - 1];
        for (ch, buf) in fed.iter_mut().enumerate().take(channels) {
            let samples = shaped(before, ch);
            buf.extend_from_slice(&samples[samples.len() - lead_in..]);
        }
    }
    for f in run {
        for (ch, buf) in fed.iter_mut().enumerate().take(channels) {
            buf.extend_from_slice(&shaped(f, ch));
        }
    }

    // And as integers, where the run is 32-bit PCM: the same silence and the
    // same fades, on the recording's own samples. See [`int32_pcm`].
    let wide: Option<Ints> = (int32_pcm(params.id())
        && lead_in == 0
        && matches!(enc_format, ff::format::Sample::I32(_))
        && run.iter().all(|f| f.wide.as_ref().is_some_and(|w| w.len() == channels)))
    .then(|| {
        let mut planes: Ints = vec![Vec::with_capacity(run.len() * size); channels];
        for f in run {
            let mut gain = vec![1.0f32; f.len()];
            mask(&mut gain, f.first, window);
            fade_run(&mut gain, f.first, window, fades);
            let ints = f.wide.as_ref().expect("checked above");
            for (ch, buf) in planes.iter_mut().enumerate() {
                buf.extend(ints[ch].iter().zip(&gain).map(|(&v, &g)| scaled(v, g)));
            }
        }
        planes
    })
    .filter(|w| w[0].len() == fed[0].len());

    // Where each of the run's frames begins in what is fed.
    let starts: Vec<i64> = run
        .iter()
        .scan(lead_in as i64, |at, f| {
            let first = *at;
            *at += f.len() as i64;
            Some(first)
        })
        .collect();

    let total = fed[0].len();
    let mut encode = |encoder: &mut ff::encoder::Audio| -> Result<Vec<(i64, Vec<u8>)>> {
        let mut got: Vec<(i64, Vec<u8>)> = Vec::new();
        let mut at = 0usize;
        while at < total {
            // Whole frames while there are whole frames left. What is left over
            // at the end is the lead-in's own length, and it goes in as a short
            // final frame -- which libavcodec pads with silence, past everything
            // any kept packet is built from.
            // Frames of unlike lengths (LPCM, which has no lead-in) go in
            // each at its own.
            let n = match starts.binary_search(&(at as i64)) {
                Ok(j) if uneven => run[j].len(),
                _ => size.min(total - at),
            };
            let mut frame = ff::frame::Audio::new(PLANAR_F32, n, enc_layout);
            frame.set_rate(audio.sample_rate);
            for (ch, buf) in fed.iter().enumerate().take(channels) {
                channel_mut(&mut frame, ch)[..n].copy_from_slice(&buf[at..at + n]);
            }
            frame.set_pts(Some(at as i64));
            let ints = wide
                .as_ref()
                .and_then(|w| int_frame(w, at, n, enc_layout, enc_format, audio.sample_rate));
            at += n;
            if let Some(mut ints) = ints {
                ints.set_pts(frame.pts());
                encoder.send_frame(&ints)?;
                collect_patch(encoder, &mut got)?;
                continue;
            }
            let feed = conform(
                &mut to_encoder,
                &mut feeding,
                &frame,
                enc_layout,
                enc_format,
            )?;
            encoder.send_frame(feed)?;
            // Between sends, not only at the end: an encoder holding a full
            // output queue refuses the next frame outright.
            collect_patch(encoder, &mut got)?;
        }
        encoder.send_eof()?;
        collect_patch(encoder, &mut got)?;
        Ok(got)
    };
    let mut got = encode(&mut encoder)?;
    // **A level that changes inside the run is each frame's own.** A fade, or
    // a head put into the track's shape, can run over the place the programme
    // changes, and one encoder says one level: the frames past it said the
    // programme before's, up to the end of the fade. The level is no part of
    // how the sound is coded, so another pass gives the same frames saying it.
    let mut levels = vec![said];
    for i in emit_first..=emit_last {
        let other = said_of(i);
        // No recording says more than two or three inside one fade.
        if levels.contains(&other) || levels.len() >= 8 {
            continue;
        }
        levels.push(other);
        let Ok(theirs) = opened(other).and_then(|mut e| encode(&mut e)) else { continue };
        for (offset, data) in got.iter_mut() {
            let Ok(j) = starts.binary_search(offset) else { continue };
            let i = j + lead;
            if (emit_first..=emit_last).contains(&i) && said_of(i) == other {
                if let Some((_, d)) = theirs.iter().find(|(o, _)| o == offset) {
                    data.clone_from(d);
                }
            }
        }
    }

    // The run again at a rate that leaves room, where its own does not.
    let lean = match got.first().filter(|_| alone).and_then(|(_, d)| crate::mp3_seam::lean_rate(d)) {
        Some(rate) => open(rate, said).and_then(|mut e| encode(&mut e)).unwrap_or_default(),
        None => Vec::new(),
    };

    for (offset, data) in got {
        // Which of the run's frames this packet stands in for. The run
        // begins `lead_in` samples into what was fed, and its frames follow
        // one another from there (`starts`); a packet that lands anywhere
        // else is one of the encoder's own edges and stands in for nothing.
        let Ok(j) = starts.binary_search(&offset) else { continue };
        let i = j + lead;
        // **And the frame before a faded head**, which the run encodes as
        // the silence before the range anyway: a writer whose sound has
        // fallen behind by more than half a frame opens the range on it
        // (the sound of the recording before a join ending short of where
        // the next one's pictures begin), and copied it was 30 ms at full
        // level in front of the fade-in (a dissolve between two .mkv).
        // Looked up only where a range opens on it. And before a CELT head,
        // where it would be a copied one again.
        let opens_early = is_head && (fades.head > 0 || settles) && i == lead && lead + 1 == emit_first;
        if (i < emit_first && !opens_early) || i > emit_last {
            continue;
        }
        let mut bytes = match framing {
            Some(f) => f.wrap(&data),
            None => data,
        };
        let mut lean = lean.iter().find(|(at, _)| *at == offset).map(|(_, d)| d.clone());
        if alone {
            hush_mp3_spare(&mut bytes);
            if let Some(theirs) = theirs(i) {
                crate::mp3_seam::says_as(&mut bytes, theirs);
                if let Some(lean) = lean.as_mut() {
                    crate::mp3_seam::says_as(lean, theirs);
                }
            }
        }
        // At a head boundary the straddling frame comes first and the guard
        // second; at a tail boundary the guard comes first and the straddler
        // -- which the range always ends on -- second.
        //
        // A fade lifts the condition. What the guard holds then is not a
        // better-sounding version of a frame that would be fine either way,
        // it is the frame with the fade on it -- and the recording's own, put
        // in its place, is the one frame at the seam that the fade did not
        // reach. That is audible: it is a burst at full level exactly where
        // the fade was asked to take the level away.
        //
        // Nor is it fine either way in MP3: it points back into frames the
        // cut took away, and at the head of a file there is none before it
        // to lay their bytes in. It was 24 ms of silence there.
        let after = (is_head && i == straddle + 1 && fades.head == 0 && !foreign && !alone)
            .then(|| frames[straddle].pts);
        out.entry(frames[i].pts).or_insert(Patch { bytes, after, lean });
    }
    Ok(())
}

/// **What an MP3 frame leaves unused is read by the frame after it.** A
/// recording's own frame keeps the beginning of its sound in the frames
/// before it (`main_data_begin`), and the first ones copied after a frame of
/// ours find that frame's spare bytes there instead. Written with no
/// reservoir a frame has hundreds of them -- the encoder's name over and
/// over -- and FFmpeg's decoder, which finds as many bytes as it was told to
/// look for, played them: bursts of up to 60 times full scale, two frames
/// into the range after a cut. All ones is the codes for nothing in nearly
/// every table there is, under the lowest level there is: what was silence
/// there stays silence. No byte any frame's own sound is in is touched, and
/// `FF FF FF` is no frame's header.
pub(crate) fn hush_mp3_spare(d: &mut [u8]) {
    if let Some(spare) = mp3_sound_ends(d).and_then(|end| d.get_mut(end..)) {
        spare.fill(0xFF);
    }
}

/// Where an MP3 frame's own sound ends in it, all of it being in the frame
/// (`main_data_begin` 0). `None` for one that points back, or is no frame.
fn mp3_sound_ends(d: &[u8]) -> Option<usize> {
    crate::mp3_seam::Layout::of(d).filter(|at| at.back == 0).map(|at| at.ends())
}

/// **An MP3 frame of ours before a copied one, long enough that nothing after it
/// reaches its sound**: the silence laid in a hole.
/// A copied frame points up to 511 bytes back (255 at the lower rates), and a
/// frame of ours at the recording's rate often has fewer than that behind its
/// own sound. What was read then was ours as though it were the recording's
/// or, by mpg123 (GStreamer's, VLC's), the header and what was in memory in
/// front of it: bursts of up to 12 times full scale at a 128 kb/s seam, where
/// FFmpeg and libmad left it silent. A frame states its own rate, which says
/// how long it is and nothing of how it is coded, so this one is given a rate
/// that holds its sound and those bytes, all ones.
pub(crate) fn room_after_mp3(d: &mut Vec<u8>) {
    let Some(end) = mp3_sound_ends(d) else { return };
    let (mpeg1, rates): (bool, [usize; 14]) = match d[1] & 0x18 {
        0x18 => (true, [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320]),
        _ => (false, [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160]),
    };
    let rate = match (d[1] & 0x18, d[2] >> 2 & 3) {
        (_, 3) => return,
        (version, i) => {
            let full = [44_100, 48_000, 32_000][usize::from(i)];
            match version {
                0x18 => full,
                0x10 => full / 2,
                _ => full / 4,
            }
        }
    };
    // A checksum covers the rate; libmp3lame is not asked for one.
    if d[1] & 1 == 0 {
        return;
    }
    let want = end + if mpeg1 { 511 } else { 255 };
    let bytes = |kbps: usize| if mpeg1 { 144 } else { 72 } * kbps * 1000 / rate;
    // The highest there is where none is enough, of those an .avi counts as
    // one frame (its block of sound is a byte a sample).
    let most = if mpeg1 { 1152 } else { 576 };
    let fits = rates.iter().filter(|&&r| bytes(r) <= most).count().max(1);
    let at = rates[..fits].iter().position(|&r| bytes(r) >= want).unwrap_or(fits - 1);
    let len = bytes(rates[at]);
    if d.len() < want && len > d.len() {
        d.resize(len, 0xFF);
        // Its rate, and no padding byte.
        d[2] = (at as u8 + 1) << 4 | (d[2] & 0x0D);
    }
}

/// How many samples of the frame before a run the encoder has to be fed
/// before the run itself, for its packets to fall where the recording's
/// frames do.
///
/// An encoder announces a delay and then stamps its packets by it: fed
/// frames at 0, 1024, 2048 ..., libavcodec's AAC encoder answers with
/// packets at -1024, 0, 1024 ..., and each of those covers the samples from
/// its own stamp onwards. AAC's delay is a whole frame, so the packet
/// covering the first frame fed comes out at 0 and the two grids agree.
///
/// **Every other encoder here has a delay that is not a whole frame**, and
/// left alone their packets straddle the recording's frames rather than
/// standing in for them: AC-3 delays 256 samples of a 1536 sample frame and
/// answers at -256, 1280, 2816 ...; MP2 delays 481 of 1152 and answers at
/// -481, 671, 1823 ...; LAME delays 1105 of 1152 and answers at -1105, 47,
/// 1199 ... None of those lands on a multiple of the frame length, which is
/// what used to end smart rendering for all three -- the packets were
/// discarded and the boundary frames copied.
///
/// The answer is to move the grid rather than the packets. Feeding this
/// many samples of the recording *before* the run puts the next packet
/// boundary exactly on the run's first frame: the delay and the lead-in
/// together come to a whole frame, so 1280 samples ahead of an AC-3 run and
/// 671 ahead of an MP2 one. Everything after that follows a frame at a
/// time, and the packets stand in for the recording's frames one for one.
///
/// Zero where the delay is already a whole number of frames, which is AAC
/// and -- with no delay at all -- LPCM.
fn lead_in(delay: usize, size: usize) -> usize {
    if size == 0 {
        return 0;
    }
    (size - delay % size) % size
}

/// The rate the recording's own frames were written at, where the frames
/// themselves say what that is.
///
/// A constant-rate codec spends the same bytes on every frame, and those
/// bytes *are* the rate. Read off the run, it is exact where the container's
/// figure is an average or a guess -- and, because the encoder is then
/// asked for what the recording spent, the frame written here comes out the
/// length of the frame it replaces. A constant-rate track stays constant
/// across a patch, which is the one thing a receiver reading it as a
/// constant-rate track is entitled to.
///
/// Only for the codecs whose frames are that by construction. AAC's frames
/// are as long as the sound in them needs, so a run of four that happen to
/// agree says nothing -- and in near silence, where they most often do,
/// what they agree on is a few kilobits per second.
///
/// `None` where the frames disagree after all, which is a variable-rate
/// stream in a constant-rate codec's clothing.
fn own_bit_rate(id: ff::codec::Id, run: &[Decoded], rate: u32, size: usize) -> Option<usize> {
    use ff::codec::Id::{AC3, EAC3, MP1, MP2, MP3};
    if !matches!(id, AC3 | EAC3 | MP1 | MP2 | MP3) {
        return None;
    }
    let bytes = run.first()?.bytes;
    if bytes == 0 || size == 0 || run.iter().any(|f| f.bytes != bytes) {
        return None;
    }
    Some(bytes * 8 * rate as usize / size)
}

/// Take what the encoder is holding, labelled with where each packet's
/// samples begin in what was fed.
fn collect_patch(encoder: &mut ff::encoder::Audio, got: &mut Vec<(i64, Vec<u8>)>) -> Result<()> {
    loop {
        let mut packet = ff::Packet::empty();
        if encoder.receive_packet(&mut packet).is_err() {
            return Ok(());
        }
        let Some(offset) = at_sample(&packet) else {
            continue;
        };
        got.push((offset, packet.data().unwrap_or(&[]).to_vec()));
    }
}

/// Whether the part of a frame outside the keep-range can be heard at all.
///
/// -60 dBFS is the bar. Below it, what the far side of the cut leaves in this
/// frame is inaudible under the material either side of it, and the frame is
/// better left as the recording wrote it: a copied frame is exact, and a
/// re-encoded one is only ever as good as the encoder.
fn outside_is_audible(frame: &Decoded, window: (i64, i64)) -> bool {
    const FLOOR: f32 = 0.001;
    let n = frame.len() as i64;
    let head = (window.0 - frame.first).clamp(0, n) as usize;
    let tail = (window.1 - frame.first).clamp(0, n) as usize;
    frame.pcm.iter().any(|ch| {
        ch[..head]
            .iter()
            .chain(&ch[tail..])
            .any(|v| v.abs() > FLOOR)
    })
}

/// Fade to silence everything outside the keep-range.
///
/// `first` is where these samples start on the source's sample clock.
fn mask(samples: &mut [f32], first: i64, window: (i64, i64)) {
    let n = samples.len() as i64;
    let (w0, w1) = window;
    let head = (w0 - first).clamp(0, n) as usize;
    let tail = (w1 - first).clamp(0, n) as usize;
    samples[..head].fill(0.0);
    samples[tail..].fill(0.0);
    // Raised cosine into the kept side, so the step the encoder has to code
    // is a slope instead of a cliff.
    let fade = FADE.min(tail.saturating_sub(head));
    if head > 0 {
        for (k, s) in samples[head..head + fade].iter_mut().enumerate() {
            *s *= ramp(k, fade);
        }
    }
    if tail < samples.len() {
        for (k, s) in samples[tail - fade..tail].iter_mut().enumerate() {
            *s *= ramp(fade - 1 - k, fade);
        }
    }
}

/// How far a fade reaches into a kept range, at each end, in samples.
///
/// Zero at the two ends of the output. A fade is about a place where two
/// pieces of the recording meet, and the beginning and the end of the file
/// are not such places: fading a file up from nothing because its first
/// range happens to start at a cut would be this program deciding how the
/// recording opens.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Fades {
    pub head: i64,
    pub tail: i64,
}

impl Fades {
    pub const NONE: Fades = Fades { head: 0, tail: 0 };

    pub fn any(&self) -> bool {
        self.head > 0 || self.tail > 0
    }
}

/// The longest fade taken, in seconds. Six times what the windows offer.
const LONGEST_FADE: f64 = 60.0;

/// What one range's fades come to, from what was asked for and where the
/// range sits in the output.
///
/// `secs` is a pair: how long the sound takes to come *back* at this range's
/// head, and how long it takes to leave at its tail. Two numbers because the
/// two ends can be asked for apart -- a join between two recordings is two
/// questions, how the one that is ending should end and how the one that is
/// starting should start -- and a seam inside one recording simply gets the
/// same number twice. See [`crate::cut::CutOptions::audio_fade`] and
/// [`crate::transition::Transition::fade_out`].
///
/// Clamped to half the range, so that the two never cross: a two second fade
/// at both ends of a three second range would leave nothing at full level,
/// and what came out would be the shape of the fade rather than the sound.
///
/// And held to [`LONGEST_FADE`] whatever the range: every sample a fade
/// reaches is decoded and held at once around the edge (see
/// [`decode_around`]), so a project asking for a fade of hours -- the
/// windows offer ten seconds, a file can say anything -- would read half of
/// a long range into memory as float, gigabytes of it on a feature-length
/// 5.1 track.
///
/// Worked out in two places -- here for the frames a smart cut rewrites, and
/// again for a track being re-encoded whole -- so it is one function, and
/// both are handed the same range list in the same order.
pub fn fades_for(secs: (f64, f64), rate: u32, nth: usize, of: usize, window: (i64, i64)) -> Fades {
    if of == 0 {
        return Fades::NONE;
    }
    let half = ((window.1 - window.0) / 2).max(0);
    let n = |s: f64| {
        if !s.is_finite() || s <= 0.0 {
            0
        } else {
            ((s.min(LONGEST_FADE) * rate as f64).round() as i64).min(half)
        }
    };
    Fades {
        head: if nth > 0 { n(secs.0) } else { 0 },
        tail: if nth + 1 < of { n(secs.1) } else { 0 },
    }
}

/// The gain one sample carries, from where it sits in the range.
///
/// Raised cosine, the shape the de-click above uses and for the same reason:
/// it leaves silence and arrives at full level with no corner at either end,
/// which a straight line does not do.
///
/// The two ends are taken together and the quieter wins, so that a sample
/// inside both fades has one answer whoever asks. Two runs meet on a range
/// shorter than its two fades put together, and a sample that came out
/// differently depending on which edge's run wrote it would be a step in the
/// middle of the fade.
fn fade_gain(at: i64, window: (i64, i64), fades: Fades) -> f32 {
    let mut gain = 1.0f32;
    if fades.head > 0 {
        let k = at - window.0;
        if k < fades.head {
            gain = gain.min(if k < 0 { 0.0 } else { ramp(k as usize, fades.head as usize) });
        }
    }
    if fades.tail > 0 {
        let k = window.1 - 1 - at;
        if k < fades.tail {
            gain = gain.min(if k < 0 { 0.0 } else { ramp(k as usize, fades.tail as usize) });
        }
    }
    gain
}

/// Ride the fade over samples that begin at `first` on the source's clock.
fn fade_run(samples: &mut [f32], first: i64, window: (i64, i64), fades: Fades) {
    if !fades.any() {
        return;
    }
    for (i, s) in samples.iter_mut().enumerate() {
        *s *= fade_gain(first + i as i64, window, fades);
    }
}

/// The gain a raised-cosine fade gives `into` seconds after it begins, over
/// `secs`: nought at the start, full level at the end, and full level
/// wherever no fade was asked for.
///
/// The same curve [`fade_run`] rides over the frames a cut rewrites, in the
/// units the other caller has. That one counts samples because it is writing
/// them; this counts seconds because playback keeps a clock. **One shape, so
/// a fade heard in a preview is the fade written into the file.**
pub fn fade_shape(into: f64, secs: f64) -> f32 {
    if secs.is_nan() || secs <= 0.0 || into >= secs {
        return 1.0;
    }
    if into <= 0.0 {
        return 0.0;
    }
    let x = (into / secs).clamp(0.0, 1.0);
    (0.5 - 0.5 * (std::f64::consts::PI * x).cos()) as f32
}

fn ramp(k: usize, fade: usize) -> f32 {
    if fade == 0 {
        return 1.0;
    }
    let x = (k as f32 + 0.5) / fade as f32;
    0.5 - 0.5 * (std::f32::consts::PI * x).cos()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decoded(first: i64, n: usize) -> Decoded {
        shaped(first, n, (1, 48_000))
    }

    /// The same, for a frame that says what shape it arrived in.
    fn shaped(first: i64, n: usize, shape: (u16, u32)) -> Decoded {
        Decoded {
            pts: first,
            skipped: 0,
            dropped: 0,
            first,
            bytes: 0,
            shape,
            unread: false,
            pcm: vec![vec![1.0; n]],
            wide: None,
            names: false,
            bare: false,
            said: None,
            mp3: None,
            celt: false,
        }
    }

    /// A first frame the decoder trimmed by the file's own word is put back to
    /// its full length, before the range, and keyed by its packet; a frame
    /// that is short for any other reason is left alone.
    #[test]
    fn a_trimmed_first_frame_is_whole_again() {
        let mut frames = vec![decoded(-256, 1280), decoded(1280, 1536)];
        frames[0].skipped = 256;
        whole_head(&mut frames);
        assert_eq!((frames[0].pts, frames[0].first, frames[0].len()), (-256, -256, 1536));
        assert!(frames[0].pcm[0][..256].iter().all(|&s| s == 0.0) && frames[0].pcm[0][256] == 1.0);
        // A count longer than a frame: the first frame never came out.
        let mut long = vec![decoded(1536, 1280), decoded(3072, 1536)];
        long[0].skipped = 1536 + 256;
        whole_head(&mut long);
        assert_eq!(long[0].len(), 1536);
        let mut short = vec![decoded(-256, 1280), decoded(1280, 1536)];
        whole_head(&mut short);
        assert_eq!(short[0].len(), 1280);
    }

    /// An Opus header's gain is the player's to apply, once: not in the
    /// samples of a frame written back under it, and still in the header.
    #[test]
    fn an_opus_headers_gain_is_not_decoded_into_a_patch() {
        let mut head = b"OpusHead\x01\x02\x38\x01\x80\xbb\x00\x00".to_vec();
        head.extend((-2048i16).to_le_bytes());
        head.push(0);
        let with = |id, head: &[u8]| {
            let mut params = ff::codec::Parameters::new();
            // SAFETY: the parameters are this test's own; libav frees the
            // buffer, which is padded as it asks.
            unsafe {
                let p = &mut *params.as_mut_ptr();
                p.codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_AUDIO;
                p.codec_id = id;
                p.extradata = ff::ffi::av_mallocz(head.len() + 64).cast();
                std::ptr::copy_nonoverlapping(head.as_ptr(), p.extradata, head.len());
                p.extradata_size = head.len() as i32;
            }
            params
        };
        // SAFETY: read within its size.
        let read = |p: &ff::codec::Parameters| unsafe {
            let p = &*p.as_ptr();
            std::slice::from_raw_parts(p.extradata, p.extradata_size as usize).to_vec()
        };
        let theirs = with(ff::ffi::AVCodecID::AV_CODEC_ID_OPUS, &head);
        let mut none = head.clone();
        none[16..18].fill(0);
        assert_eq!(read(&ungained(&theirs)), none);
        assert_eq!(read(&theirs), head);
        // A header cut short, and another codec's bytes, are left as they are.
        let short = with(ff::ffi::AVCodecID::AV_CODEC_ID_OPUS, &head[..17]);
        assert_eq!(read(&ungained(&short)), head[..17]);
        let other = with(ff::ffi::AVCodecID::AV_CODEC_ID_AAC, &head);
        assert_eq!(read(&ungained(&other)), head);
    }

    /// A last frame the file says to stop inside is whole again too.
    #[test]
    fn a_trimmed_last_frame_is_whole_again() {
        let mut frames = vec![decoded(0, 960), decoded(960, 312)];
        whole_tail(&mut frames);
        assert_eq!(frames[1].len(), 312);
        frames[1].dropped = 648;
        whole_tail(&mut frames);
        assert_eq!((frames[1].first, frames[1].len()), (960, 960));
        assert!(frames[1].pcm[0][311] == 1.0 && frames[1].pcm[0][312..].iter().all(|&s| s == 0.0));
    }

    /// A fade-out at the end of a recording whose last frame of sound runs
    /// past the range, and one whose last frame of LPCM is a short one.
    #[test]
    fn a_fade_out_at_a_recordings_last_frame_is_written() {
        const SIZE: usize = 1024;
        for (codec, name, last, end) in [
            (ff::ffi::AVCodecID::AV_CODEC_ID_AAC, "aac", SIZE, 8 * SIZE as i64 - 200),
            (ff::ffi::AVCodecID::AV_CODEC_ID_PCM_S16LE, "pcm_s16le", 300, 7 * SIZE as i64 + 300),
        ] {
            let mut params = ff::codec::Parameters::new();
            // SAFETY: the parameters are this test's own.
            unsafe {
                let p = &mut *params.as_mut_ptr();
                p.codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_AUDIO;
                p.codec_id = codec;
                p.format = ff::ffi::AVSampleFormat::AV_SAMPLE_FMT_S16 as i32;
                p.sample_rate = 48000;
                ff::ffi::av_channel_layout_default(&mut p.ch_layout, 1);
            }
            let audio = AudioInfo {
                stream_index: 0,
                pid: 0,
                language: None,
                codec: name.into(),
                sample_rate: 48000,
                channels: 1,
                bits: 16,
                time_base: 1.0 / 48000.0,
                bit_rate: None,
                said: None,
            };
            let mut frames: Vec<Decoded> = (0..7).map(|i| decoded(i * SIZE as i64, SIZE)).collect();
            frames.push(decoded(7 * SIZE as i64, last));
            let fades = Fades { head: 0, tail: 3 * SIZE as i64 };
            let run = run_range(&frames, end, false, fades.tail).expect("a fade to ride");
            let mut out = HashMap::new();
            patch_run(&frames, run, false, (0, end), fades, false, &params, &audio, 96_000, None, &mut out).unwrap();
            for i in 5..8 {
                assert!(out.contains_key(&(i * SIZE as i64)), "{name} frame {i}");
            }
            if last < SIZE {
                assert_eq!(out[&(7 * SIZE as i64)].bytes.len(), last * 2);
            }
        }
    }

    /// LPCM in frames of unlike lengths, as a camera's .mov chunks leave it:
    /// a fade over them is written, each frame at its own length.
    #[test]
    fn a_fade_over_lpcm_of_unlike_frames_is_written() {
        let mut params = ff::codec::Parameters::new();
        // SAFETY: the parameters are this test's own.
        unsafe {
            let p = &mut *params.as_mut_ptr();
            p.codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_AUDIO;
            p.codec_id = ff::ffi::AVCodecID::AV_CODEC_ID_PCM_S16LE;
            p.format = ff::ffi::AVSampleFormat::AV_SAMPLE_FMT_S16 as i32;
            p.sample_rate = 48000;
            ff::ffi::av_channel_layout_default(&mut p.ch_layout, 1);
        }
        let audio = AudioInfo {
            stream_index: 0,
            pid: 0,
            language: None,
            codec: "pcm_s16le".into(),
            sample_rate: 48000,
            channels: 1,
            bits: 16,
            time_base: 1.0 / 48000.0,
            bit_rate: None,
            said: None,
        };
        let mut frames: Vec<Decoded> = Vec::new();
        for n in [1024, 1024, 448].into_iter().cycle().take(18) {
            let first = frames.last().map_or(0, |f| f.first + f.len() as i64);
            frames.push(decoded(first, n));
        }
        let (edge, fade) = (9000, 4000);
        for is_head in [false, true] {
            let fades = if is_head { Fades { head: fade, tail: 0 } } else { Fades { head: 0, tail: fade } };
            let window = if is_head { (edge, 17_000) } else { (0, edge) };
            let run = run_range(&frames, edge, is_head, fade).expect("a fade to ride");
            let mut out = HashMap::new();
            patch_run(&frames, run, is_head, window, fades, false, &params, &audio, 0, None, &mut out).unwrap();
            for f in &frames[run.0..=run.1] {
                let bytes = &out[&f.pts].bytes;
                assert_eq!(bytes.len(), f.len() * 2);
                for (i, b) in bytes.chunks(2).enumerate() {
                    let at = f.first + i as i64;
                    let mut want = [1.0];
                    mask(&mut want, at, window);
                    let want = if want[0] == 0.0 { 0.0 } else { fade_gain(at, window, fades) };
                    let got = f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0;
                    assert!((got - want).abs() < 0.01, "sample {at}: {got} for {want}");
                }
            }
        }
    }

    /// A fade longer than the sound there is runs over all of it, whichever
    /// end of the range it is on: every frame is written, the first with none
    /// before it and the last with none behind.
    #[test]
    fn a_fade_over_the_whole_of_a_short_sound_is_written() {
        for (codec, id, size) in [
            ("aac", ff::ffi::AVCodecID::AV_CODEC_ID_AAC, 1024),
            ("ac3", ff::ffi::AVCodecID::AV_CODEC_ID_AC3, 1536),
            ("mp3", ff::ffi::AVCodecID::AV_CODEC_ID_MP3, 1152),
        ] {
            let mut params = ff::codec::Parameters::new();
            // SAFETY: the parameters are this test's own.
            unsafe {
                let p = &mut *params.as_mut_ptr();
                p.codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_AUDIO;
                p.codec_id = id;
                p.format = ff::ffi::AVSampleFormat::AV_SAMPLE_FMT_FLTP as i32;
                p.sample_rate = 48000;
                ff::ffi::av_channel_layout_default(&mut p.ch_layout, 1);
            }
            let audio = AudioInfo {
                stream_index: 0,
                pid: 0,
                language: None,
                codec: codec.into(),
                sample_rate: 48000,
                channels: 1,
                bits: 16,
                time_base: 1.0 / 48000.0,
                bit_rate: None,
                said: None,
            };
            let frames: Vec<Decoded> = (0..10).map(|n| decoded(n * size, size as usize)).collect();
            let end = 10 * size;
            for is_head in [false, true] {
                let fades = if is_head { Fades { head: 2 * end, tail: 0 } } else { Fades { head: 0, tail: 2 * end } };
                let (edge, window) = if is_head { (0, (0, 4 * end)) } else { (end, (0, end)) };
                let run = run_range(&frames, edge, is_head, 2 * end).expect("a fade to ride");
                let mut out = HashMap::new();
                patch_run(&frames, run, is_head, window, fades, false, &params, &audio, 96_000, None, &mut out).unwrap();
                assert_eq!(out.len(), frames.len(), "{codec} head {is_head}");
            }
        }
    }

    /// Every MP3 frame of a fade holds all its sound: one that points back
    /// (`main_data_begin`) finds a copied frame's bytes there, and plays as
    /// silence.
    #[test]
    fn an_mp3_patch_owes_nothing_to_the_frame_before() {
        let mut enc = open_encoder_saying(ff::codec::Id::MP3, PLANAR_F32, 48_000, 2, None, 192_000, true, None, Some(Alone { joint: true, size: 1152 }))
            .unwrap();
        let mut got = Vec::new();
        for n in 0..20i64 {
            let mut frame = ff::frame::Audio::new(PLANAR_F32, 1152, enc.channel_layout());
            frame.set_rate(48_000);
            frame.set_pts(Some(n * 1152));
            for ch in 0..2 {
                for (i, s) in channel_mut(&mut frame, ch).iter_mut().enumerate() {
                    *s = ((n * 1152 + i as i64) as f32 * 0.13).sin() * 0.4;
                }
            }
            let (mut to, mut out) = (None, ff::frame::Audio::empty());
            let (layout, format) = (enc.channel_layout(), enc.format());
            enc.send_frame(conform(&mut to, &mut out, &frame, layout, format).unwrap()).unwrap();
            collect_patch(&mut enc, &mut got).unwrap();
        }
        assert!(got.len() > 10);
        let mut hushed = 0;
        for (at, d) in &got {
            assert_eq!((d[4], d[5] & 0x80), (0, 0), "the frame at {at} points back");
            // And nothing for the frame after it to find.
            let mut out = d.clone();
            hush_mp3_spare(&mut out);
            assert!(!out.windows(4).any(|w| w == b"LAME"), "the frame at {at}");
            assert_eq!(out[..36], d[..36]);
            hushed += usize::from(out != *d);
            // The last of a run: longer, the length its header says, and the
            // same sound with all that a frame can point back to behind it.
            let end = mp3_sound_ends(d).unwrap();
            let mut last = out.clone();
            room_after_mp3(&mut last);
            let kbps = [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320][usize::from(last[2] >> 4) - 1];
            assert_eq!(last.len(), 144 * kbps * 1000 / 48_000, "the frame at {at}");
            assert!(last.len() >= (end + 511).min(960), "the frame at {at}");
            assert!(last[end..].iter().all(|&b| b == 0xFF));
            assert_eq!((&last[3..end], last[2] & 0x0C), (&d[3..end], d[2] & 0x0C));
        }
        assert!(hushed > 5);
    }

    #[test]
    fn measures_how_far_the_programme_before_reaches() {
        const SIZE: usize = 1024;
        let stereo = (2u16, 48_000u32);
        // Two frames of the programme before this one, and then the
        // programme: the run ends where the track's own shape begins.
        let mut frames: Vec<Decoded> = (0..2)
            .map(|i| shaped(i * SIZE as i64, SIZE, (1, 48_000)))
            .collect();
        frames.extend((2..6).map(|i| shaped(i * SIZE as i64, SIZE, stereo)));
        assert_eq!(foreign_reach(&frames, 0, stereo, 48_000), Some(2048));
        // Measured from the range's start and not from the file's: a range
        // that opens inside the second of those frames has one to cover.
        assert_eq!(foreign_reach(&frames, 1500, stereo, 48_000), Some(548));
        // A range that opens on the programme has nothing to cover, which
        // is nearly every range of nearly every recording.
        assert_eq!(foreign_reach(&frames, 2048, stereo, 48_000), Some(0));
        // More of it than a recording that began a moment early accounts
        // for: this is not the programme, and nothing is rewritten.
        assert_eq!(foreign_reach(&frames, 0, stereo, 1024), None);
        // And a change of rate, where the samples cannot be put back onto
        // the track's own grid.
        let other: Vec<Decoded> = (0..4)
            .map(|i| shaped(i * SIZE as i64, SIZE, (2, 32_000)))
            .collect();
        assert_eq!(foreign_reach(&other, 0, stereo, 48_000), None);
    }

    #[test]
    fn a_frame_in_a_custom_order_is_left_owning_no_map() {
        use ff::ffi::AVChannelOrder::{AV_CHANNEL_ORDER_CUSTOM, AV_CHANNEL_ORDER_NATIVE};
        // Front right before front left is no order libav has a mask for;
        // front left before front right is stereo, written the long way.
        for (spec, mask) in [("FR+FL", 0x3u64), ("FL+FR", 0x3)] {
            let frame = ff::frame::Audio::empty();
            let name = std::ffi::CString::new(spec).unwrap();
            unsafe {
                let raw = frame.as_ptr() as *mut ff::ffi::AVFrame;
                if spec == "FL+FR" {
                    ff::ffi::av_channel_layout_custom_init(&mut (*raw).ch_layout, 2);
                    (*(*raw).ch_layout.u.map.add(0)).id = ff::ffi::AVChannel::AV_CHAN_FRONT_LEFT;
                    (*(*raw).ch_layout.u.map.add(1)).id = ff::ffi::AVChannel::AV_CHAN_FRONT_RIGHT;
                } else {
                    assert_eq!(ff::ffi::av_channel_layout_from_string(&mut (*raw).ch_layout, name.as_ptr()), 0);
                }
                assert_eq!((*raw).ch_layout.order, AV_CHANNEL_ORDER_CUSTOM);
                unmap_layout(&frame);
                assert_eq!((*raw).ch_layout.order, AV_CHANNEL_ORDER_NATIVE, "{spec}");
                assert_eq!((*raw).ch_layout.nb_channels, 2);
                assert_eq!((*raw).ch_layout.u.mask, mask);
            }
        }
    }

    #[test]
    fn a_frame_stamped_out_of_place_alone_is_put_back() {
        // Ahead and behind, the frame after it carrying on from the one
        // before as though it were in its place.
        for wild in [1024 * 1100, -1024 * 1100] {
            let mut frames = vec![decoded(0, 1024), decoded(wild, 1024), decoded(2048, 1024), decoded(3072, 1024)];
            put_back_strays(&mut frames);
            assert_eq!(frames.iter().map(|f| f.first).collect::<Vec<_>>(), vec![0, 1024, 2048, 3072]);
        }
        // A hole in the sound: the frame after the jump follows on from it.
        let mut frames = vec![decoded(0, 1024), decoded(48_000, 1024), decoded(49_024, 1024)];
        put_back_strays(&mut frames);
        assert_eq!(frames[1].first, 48_000);
        // A frame dropped: the next one is a frame late, and stays so.
        let mut frames = vec![decoded(0, 1024), decoded(2048, 1024), decoded(3072, 1024)];
        put_back_strays(&mut frames);
        assert_eq!(frames.iter().map(|f| f.first).collect::<Vec<_>>(), vec![0, 2048, 3072]);
        // A millisecond clock's rounding is not out of place.
        let mut frames = vec![decoded(0, 1024), decoded(1030, 1024), decoded(2045, 1024)];
        put_back_strays(&mut frames);
        assert_eq!(frames[1].first, 1030);
    }

    #[test]
    fn finds_the_frame_a_cut_lands_in() {
        let frames: Vec<Decoded> = (0..4).map(|i| decoded(i * 1024, 1024)).collect();
        assert_eq!(straddler(&frames, 1500, true), Some(1));
        assert_eq!(straddler(&frames, 1500, false), Some(1));
        // Already on a boundary: nothing to trim either way.
        assert_eq!(straddler(&frames, 1024, true), None);
        assert_eq!(straddler(&frames, 1024, false), None);
        assert_eq!(straddler(&frames, 99999, true), None);
    }

    #[test]
    fn a_fade_belongs_where_two_pieces_meet() {
        let window = (0, 48_000 * 10);
        // Three ranges: the first fades only out of its tail, the last only
        // into its head, and the middle one at both ends.
        assert_eq!(
            fades_for((1.0, 1.0), 48_000, 0, 3, window),
            Fades { head: 0, tail: 48_000 }
        );
        assert_eq!(
            fades_for((1.0, 1.0), 48_000, 1, 3, window),
            Fades { head: 48_000, tail: 48_000 }
        );
        assert_eq!(
            fades_for((1.0, 1.0), 48_000, 2, 3, window),
            Fades { head: 48_000, tail: 0 }
        );
        // One range is the whole output and meets nothing.
        assert_eq!(fades_for((1.0, 1.0), 48_000, 0, 1, window), Fades::NONE);
        // Nothing asked for is nothing done.
        assert_eq!(fades_for((0.0, 0.0), 48_000, 1, 3, window), Fades::NONE);
        // A fade of a day on a range of two is held to LONGEST_FADE, not to
        // half the range: every sample of it is decoded and held at once.
        assert_eq!(
            fades_for((86_400.0, 86_400.0), 48_000, 1, 3, (0, 48_000 * 7_200)),
            Fades { head: 48_000 * 60, tail: 48_000 * 60 }
        );
        // Half the range is the most either end may take, so the two never
        // cross: a two second fade on a three second range.
        let short = (0, 48_000 * 3);
        assert_eq!(
            fades_for((2.0, 2.0), 48_000, 1, 3, short),
            Fades { head: 72_000, tail: 72_000 }
        );
    }

    /// The curve the preview rides is the curve the cut writes. Sampled at
    /// the two ends and the middle, in the units each side counts in.
    #[test]
    fn the_two_fades_are_one_shape() {
        // Silent at the start, full at the end, half way up in the middle.
        assert!(fade_shape(0.0, 2.0) < 0.001);
        assert!(fade_shape(2.0, 2.0) > 0.999);
        assert!((fade_shape(1.0, 2.0) - 0.5).abs() < 0.001);
        // Nothing asked for changes nothing, at any distance.
        assert_eq!(fade_shape(0.0, 0.0), 1.0);
        assert_eq!(fade_shape(-1.0, 0.0), 1.0);
        // And it agrees with the one that counts samples. A quarter of the
        // way up a two second fade at 48 kHz is sample 24000 of 96000.
        let by_sample = ramp(24_000, 96_000);
        let by_clock = fade_shape(0.5, 2.0);
        assert!((by_sample - by_clock).abs() < 0.001);
    }

    /// The two ends are asked for apart. At a join between two recordings
    /// they are two questions -- how the one that is ending should end, and
    /// how the one that is starting should start -- and one of the answers
    /// is often nought.
    #[test]
    fn each_end_of_a_range_has_its_own_length() {
        let window = (0, 48_000 * 10);
        assert_eq!(
            fades_for((0.5, 2.0), 48_000, 1, 3, window),
            Fades { head: 24_000, tail: 96_000 }
        );
        // And the end that is not a seam stays nought whatever is asked.
        assert_eq!(
            fades_for((2.0, 2.0), 48_000, 2, 3, window),
            Fades { head: 96_000, tail: 0 }
        );
    }

    #[test]
    fn the_fade_leaves_silence_and_arrives_at_full_level() {
        let window = (1000, 5000);
        let fades = Fades { head: 400, tail: 400 };
        // The first sample of the range is silent and the last one is too.
        assert!(fade_gain(1000, window, fades) < 0.01);
        assert!(fade_gain(4999, window, fades) < 0.01);
        // Half way up each ramp is half the level, and the middle is whole.
        assert!((fade_gain(1200, window, fades) - 0.5).abs() < 0.02);
        assert!((fade_gain(4799, window, fades) - 0.5).abs() < 0.02);
        assert_eq!(fade_gain(3000, window, fades), 1.0);
        // It only ever rises, and it rises from where the range begins.
        let mut last = -1.0;
        for at in 1000..1400 {
            let g = fade_gain(at, window, fades);
            assert!(g >= last, "the ramp fell back at {at}");
            last = g;
        }
        // An end with no fade on it is left at full level.
        let head_only = Fades { head: 400, tail: 0 };
        assert_eq!(fade_gain(4999, window, head_only), 1.0);
    }

    #[test]
    fn overlapping_fades_agree_on_one_answer() {
        // A range shorter than its two fades put together: every sample is
        // inside both, and the quieter of the two is what it carries -- so
        // whichever edge's run writes the frame, it writes the same samples.
        let window = (0, 1000);
        let fades = Fades { head: 500, tail: 500 };
        for at in 0..1000 {
            let g = fade_gain(at, window, fades);
            let mirrored = fade_gain(999 - at, window, fades);
            assert!((g - mirrored).abs() < 1e-6, "not symmetrical at {at}");
            assert!(g <= 1.0);
        }
        assert!(fade_gain(500, window, fades) < 1.0);
    }

    #[test]
    fn a_run_covers_the_fade_and_the_guard_beside_it() {
        let frames: Vec<Decoded> = (0..40).map(|i| decoded(i * 1024, 1024)).collect();
        // No fade: the frame the edge is in, and one guard on the kept side.
        assert_eq!(run_range(&frames, 5 * 1024 + 500, true, 0), Some((5, 6)));
        assert_eq!(run_range(&frames, 5 * 1024 + 500, false, 0), Some((4, 5)));
        // An edge already on a frame boundary has nothing to trim.
        assert_eq!(run_range(&frames, 5 * 1024, true, 0), None);
        // ...unless a fade runs in from it, which is a change to the kept
        // side and has nothing to do with where the edge falls.
        let (first, last) = run_range(&frames, 5 * 1024, true, 4096).expect("a run");
        assert_eq!(first, 5);
        assert!(last >= 9, "the fade reaches four frames, got {last}");
        // And a frame is left past the run for the encoder to flush through.
        assert!(last + 1 < frames.len());
        let (first, last) = run_range(&frames, 20 * 1024, false, 4096).expect("a run");
        assert_eq!(last, 19);
        assert!(first <= 15, "the fade reaches four frames back, got {first}");
    }

    #[test]
    fn a_fade_from_an_edge_between_two_frames_still_runs() {
        // A millisecond clock: AAC frames 1024 samples long, each starting on
        // a whole millisecond at 48 kHz, leave a few samples between some.
        let frames: Vec<Decoded> =
            (0..40).map(|i| decoded(((i * 1024) as f64 / 48.0).round() as i64 * 48, 1024)).collect();
        // The edge in one of those gaps.
        let gap = (10..30)
            .find(|&i| frames[i - 1].first + 1024 < frames[i].first)
            .expect("a gap");
        let edge = frames[gap].first;
        assert_eq!(run_range(&frames, edge, false, 0), None);
        let (first, last) = run_range(&frames, edge, false, 4096).expect("a fade-out");
        assert_eq!(last, gap - 1);
        assert!(first + 4 <= last);
        let (first, last) = run_range(&frames, edge - 1, true, 4096).expect("a fade-in");
        assert_eq!(first, gap);
        assert!(last >= first + 4);
        // Without a fade there is nothing to trim, as before.
        assert_eq!(run_range(&frames, edge - 1, true, 0), None);
        // An edge inside a dropout -- a gap of a frame or more -- is not
        // a rounding gap: nothing stands in for it, as before.
        let mut holed: Vec<Decoded> = (0..20).map(|i| decoded(i * 1024, 1024)).collect();
        holed.extend((20..40).map(|i| decoded(i * 1024 + 72_000, 1024)));
        let inside = 20 * 1024 + 30_000;
        assert_eq!(run_range(&holed, inside, false, 4096), None);
        assert_eq!(run_range(&holed, inside, true, 4096), None);
        // ...so the caller moves it to where the sound breaks off, or goes on.
        assert_eq!(breaks_off(&holed, inside), Some((19, 20 * 1024)));
        assert_eq!(resumes(&holed, inside), Some(20 * 1024 + 72_000));
        assert_eq!(run_range(&holed, 20 * 1024, false, 4096).map(|r| r.1), Some(19));
        assert_eq!(run_range(&holed, 20 * 1024 + 72_000, true, 4096).map(|r| r.0), Some(20));
        // Neither where a frame reaches the edge, nor in a clock's rounding;
        // past the last frame the sound ends and does not go on.
        assert_eq!(breaks_off(&holed, 5000), None);
        assert_eq!(resumes(&holed, 5000), None);
        assert_eq!(breaks_off(&frames, edge), None);
        assert_eq!(breaks_off(&holed, i64::MAX / 4), Some((39, 40 * 1024 + 72_000)));
        assert_eq!(resumes(&holed, i64::MAX / 4), None);
        // Two frames stamped behind after the edge break nothing off.
        let mut behind: Vec<Decoded> = (0..40).map(|n| decoded(n * 1024, 1024)).collect();
        for n in [24, 25] {
            behind[n].first -= 15 * 1024;
        }
        assert_eq!(breaks_off(&behind, 20 * 1024 + 500), None);
        assert_eq!(resumes(&behind, 20 * 1024 + 500), None);
    }

    #[test]
    fn silences_the_cut_away_side() {
        let mut s = vec![1.0f32; 1024];
        mask(&mut s, 0, (400, 1 << 30));
        assert!(s[..400].iter().all(|&v| v == 0.0));
        assert!(s[400 + FADE..].iter().all(|&v| v == 1.0));
        // The fade runs up, not down.
        assert!(s[400] < s[400 + FADE - 1]);

        let mut s = vec![1.0f32; 1024];
        mask(&mut s, 0, (0, 700));
        assert!(s[700..].iter().all(|&v| v == 0.0));
        assert!(s[..700 - FADE].iter().all(|&v| v == 1.0));
        assert!(s[699] < s[700 - FADE]);
    }

    #[test]
    fn hears_the_far_side_of_a_cut_only_when_there_is_something_there() {
        let mut d = decoded(0, 1024);
        // The range starts 400 samples in; everything before it is silence,
        // which is what a cut made in a commercial break looks like.
        d.pcm[0][..400].fill(0.0);
        assert!(!outside_is_audible(&d, (400, 1 << 30)));
        // A sample below the floor is still nothing to remove.
        d.pcm[0][100] = 0.0005;
        assert!(!outside_is_audible(&d, (400, 1 << 30)));
        // Material on the far side of the cut is.
        d.pcm[0][100] = 0.5;
        assert!(outside_is_audible(&d, (400, 1 << 30)));
        // The same, at the tail edge.
        let mut d = decoded(0, 1024);
        d.pcm[0][700..].fill(0.0);
        assert!(!outside_is_audible(&d, (0, 700)));
        d.pcm[0][900] = -0.5;
        assert!(outside_is_audible(&d, (0, 700)));
    }

    #[test]
    fn brings_an_encoders_packets_onto_the_recordings_grid() {
        // AAC delays a whole frame, so its packets already land on it.
        assert_eq!(lead_in(1024, 1024), 0);
        // The three that do not, as measured from the encoders themselves:
        // AC-3 delays 256 samples of 1536, MP2 481 of 1152, LAME 1105 of
        // 1152. Each lead-in is what makes the two add up to whole frames.
        assert_eq!(lead_in(256, 1536), 1280);
        assert_eq!((256 + 1280) % 1536, 0);
        assert_eq!(lead_in(481, 1152), 671);
        assert_eq!((481 + 671) % 1152, 0);
        assert_eq!(lead_in(1105, 1152), 47);
        assert_eq!((1105 + 47) % 1152, 0);
        // Two frames of delay is still a whole number of frames.
        assert_eq!(lead_in(2048, 1024), 0);
        // LPCM has no frame length of its own and no delay either.
        assert_eq!(lead_in(0, 0), 0);
    }

    /// Real headers: a Blu-ray's 5.1 AC-3 (-27 dB, centre and surrounds at
    /// -3 dB), a disc's stereo one marked not Dolby Surround, and what the
    /// encoder here writes for each once told.
    #[test]
    fn a_frame_written_among_ac3_says_the_level_the_others_say() {
        use ff::codec::Id::{AAC, AC3, EAC3};
        // bsid 8, bsmod 0, acmod 7, cmix 0, surmix 0, lfe, dialnorm 27.
        let surround = [0x0B, 0x77, 0, 0, 0x1E, 0x40, 0xE1, 0xD8];
        let want = Ac3Said { dialogue: 27, centre: Some("0.707"), surround: Some("0.707"), dolby: None };
        assert_eq!(Ac3Said::of(AC3, &surround), Some(want));
        assert_eq!(Ac3Said::of(AAC, &surround), None);
        // An AC-3 frame in a track called E-AC-3 is read as what it is.
        assert_eq!(Ac3Said::of(EAC3, &surround), Some(want));
        assert_eq!(Ac3Said::of(AC3, &surround[..7]), None);
        let stereo = Ac3Said { dialogue: 24, centre: None, surround: None, dolby: Some(1) };
        // The last three are frames of one shape written in another's (a head
        // put into the track's shape), or in E-AC-3 for AC-3's.
        for (id, channels, said) in
            [(AC3, 6u16, want), (AC3, 2, stereo), (EAC3, 2, stereo), (AC3, 2, want), (AC3, 6, stereo), (EAC3, 6, want)]
        {
            let mut enc =
                open_encoder_saying(id, PLANAR_F32, 48_000, channels, None, 448_000, true, Some(said), None).unwrap();
            let mut frame = ff::frame::Audio::new(PLANAR_F32, 1536, enc.channel_layout());
            frame.set_rate(48_000);
            for ch in 0..frame.planes() {
                channel_mut(&mut frame, ch).fill(0.0);
            }
            frame.set_pts(Some(0));
            enc.send_frame(&frame).unwrap();
            let mut packet = ff::Packet::empty();
            enc.receive_packet(&mut packet).unwrap();
            let got = Ac3Said::of(id, packet.data().unwrap()).expect("a frame");
            assert_eq!(got.dialogue, said.dialogue, "{id:?}");
            if id == AC3 && (channels == 6) == said.centre.is_some() {
                assert_eq!(got, said);
            }
        }
    }

    /// A fade-in over the first frames of an AC-3 recording joined on, whose
    /// encoder needs sound from before them; and the level it says changing
    /// under that fade.
    #[test]
    fn a_fade_in_at_a_recordings_first_ac3_frame_is_written() {
        const SIZE: usize = 1536;
        let mut params = ff::codec::Parameters::new();
        // SAFETY: the parameters are this test's own.
        unsafe {
            let p = &mut *params.as_mut_ptr();
            p.codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_AUDIO;
            p.codec_id = ff::ffi::AVCodecID::AV_CODEC_ID_AC3;
            p.format = ff::ffi::AVSampleFormat::AV_SAMPLE_FMT_FLTP as i32;
            p.sample_rate = 48000;
            ff::ffi::av_channel_layout_default(&mut p.ch_layout, 1);
        }
        let audio = AudioInfo {
            stream_index: 0,
            pid: 0,
            language: None,
            codec: "ac3".into(),
            sample_rate: 48000,
            channels: 1,
            bits: 16,
            time_base: 1.0 / 48000.0,
            bit_rate: None,
            said: None,
        };
        let level = |dialogue| Some(Ac3Said { dialogue, centre: None, surround: None, dolby: None });
        let frames: Vec<Decoded> = (0..8)
            .map(|i| {
                let mut f = decoded(i * SIZE as i64, SIZE);
                f.said = level(if i < 3 { 27 } else { 20 });
                f
            })
            .collect();
        let fades = Fades { head: 5 * SIZE as i64, tail: 0 };
        let run = run_range(&frames, 0, true, fades.head).expect("a fade to ride");
        let mut out = HashMap::new();
        let window = (0, 100 * SIZE as i64);
        patch_run(&frames, run, true, window, fades, false, &params, &audio, 96_000, None, &mut out).unwrap();
        for i in 0..5 {
            let patch = out.get(&(i * SIZE as i64)).expect("a frame with the fade on it");
            assert_eq!(Ac3Said::of(params.id(), &patch.bytes), level(if i < 3 { 27 } else { 20 }), "frame {i}");
        }
    }

    #[test]
    fn reads_a_constant_rate_off_the_frames_themselves() {
        let frame = |bytes| Decoded {
            pts: 0,
            skipped: 0,
            dropped: 0,
            first: 0,
            bytes,
            shape: (6, 48_000),
            unread: false,
            pcm: vec![vec![0.0; 1536]],
            wide: None,
            names: false,
            bare: false,
            said: None,
            mp3: None,
            celt: false,
        };
        // 1792 bytes of a 1536 sample frame at 48 kHz is 448 kbit/s, which
        // is what the frames of a 5.1 AC-3 track are.
        let run: Vec<Decoded> = (0..4).map(|_| frame(1792)).collect();
        assert_eq!(
            own_bit_rate(ff::codec::Id::AC3, &run, 48_000, 1536),
            Some(448_000)
        );
        // One frame out of step with the rest is not a constant rate.
        let mut mixed: Vec<Decoded> = (0..4).map(|_| frame(1792)).collect();
        mixed[2] = frame(1000);
        assert_eq!(own_bit_rate(ff::codec::Id::AC3, &mixed, 48_000, 1536), None);
        // And AAC is not asked at all: its frames are as long as the sound
        // in them needs, and four that happen to agree say nothing.
        assert_eq!(own_bit_rate(ff::codec::Id::AAC, &run, 48_000, 1536), None);
    }

    /// Which frames the copy writes again: another channel count at the
    /// track's rate. Not a header of no `channel_config` (a PCE says it),
    /// and not one at half the rate, which is SBR -- parametric stereo says
    /// mono there for a track that decodes as stereo.
    #[test]
    fn mends_only_another_channel_count_at_the_tracks_rate() {
        let header = |config: u8, index: u8| {
            let f = crate::adts::AdtsFormat {
                mpeg2: true,
                profile: 1,
                sampling_index: index,
                channel_config: config,
                private: false,
                original: false,
                home: false,
            };
            f.wrap(&[0u8; 16])
        };
        let track = |channels: u16| crate::AudioInfo {
            stream_index: 1,
            pid: 0x110,
            language: None,
            codec: "aac".into(),
            sample_rate: 48_000,
            channels,
            bits: 16,
            time_base: 1.0 / 90_000.0,
            bit_rate: None,
            said: None,
        };
        let framing = |config| Some(Framing::Adts(crate::adts::AdtsFormat::parse(&header(config, 3)).unwrap()));
        let stereo: Mender<()> = Mender::new(&track(2), 192_000, framing(2), true).unwrap();
        assert!(stereo.off_shape(&header(6, 3)));
        assert!(stereo.off_shape(&header(1, 3)));
        assert!(!stereo.off_shape(&header(2, 3)));
        assert!(!stereo.off_shape(&header(0, 3)));
        assert!(!stereo.off_shape(&header(1, 6)));
        let surround: Mender<()> = Mender::new(&track(6), 384_000, framing(2), true).unwrap();
        assert!(surround.off_shape(&header(2, 3)));
        assert!(!surround.off_shape(&header(6, 3)));
        // Raw AAC, LATM, or no framing at all: nothing to read a header off.
        assert!(Mender::<()>::new(&track(2), 192_000, None, true).is_none());
        // Nothing the cut keeps is of the track's own shape (neither written
        // before nor found at the ranges' edges): the frames go out as they
        // are, and nothing is opened to write them again.
        let mut whole: Mender<()> = Mender::new(&track(2), 192_000, framing(2), true).unwrap();
        let out = whole.take("/nonexistent.ts", 1, &header(6, 3), 0.0, 0.021, ());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, header(6, 3));
        assert_eq!((whole.kept, whole.mended, whole.left), (1, 0, 0));
        // ...and the file's track is that frame's shape from then on: its
        // like go through, the track's own (or a third shape) are the ones
        // that would be written again, and no patch in the track's shape
        // stands in for anything.
        assert!(!whole.off_shape(&header(6, 3)));
        assert!(whole.off_shape(&header(2, 3)));
        assert!(whole.off_shape(&header(1, 3)));
        assert!(!whole.fits_patch(&header(6, 3)));
        assert!(!whole.fits_patch(&header(2, 3)));
        // Before anything is written: a patch for a frame of another shape
        // fits only where the track's own shape is kept somewhere.
        let mut fresh: Mender<()> = Mender::new(&track(2), 192_000, framing(2), true).unwrap();
        assert!(!fresh.fits_patch(&header(6, 3)));
        assert!(fresh.fits_patch(&header(2, 3)));
        fresh.keeps_own();
        assert!(fresh.fits_patch(&header(6, 3)));
        // Copied by request: patches are not this one's business.
        let copy: Mender<()> = Mender::new(&track(2), 192_000, framing(2), false).unwrap();
        assert!(copy.fits_patch(&header(6, 3)));
        // Settled by the count of what is kept: the track's own shape is the
        // rule as it was, another is the file's from its first frame -- the
        // track's own frames then being the ones written again.
        let mut most: Mender<()> = Mender::new(&track(2), 192_000, framing(2), true).unwrap();
        most.settle(6);
        assert!(!most.off_shape(&header(6, 3)));
        assert!(most.off_shape(&header(2, 3)));
        assert!(!most.fits_patch(&header(6, 3)));
        assert_eq!(most.audio.channels, 6);
        let mut own: Mender<()> = Mender::new(&track(2), 192_000, framing(2), true).unwrap();
        own.settle(2);
        assert!(own.off_shape(&header(6, 3)));
        assert!(own.fits_patch(&header(6, 3)));
        // The count: most frames, and the track's own on a tie.
        let tally = |pairs: &[(u8, u64)]| pairs.iter().copied().collect::<HashMap<u8, u64>>();
        assert_eq!(kept_majority(&tally(&[(2, 235), (6, 3984)]), &track(2)), Some(6));
        assert_eq!(kept_majority(&tally(&[(2, 3000), (6, 900)]), &track(2)), Some(2));
        assert_eq!(kept_majority(&tally(&[(2, 500), (6, 500)]), &track(2)), Some(2));
        assert_eq!(kept_majority(&tally(&[(6, 500), (1, 200)]), &track(2)), Some(6));
        assert_eq!(kept_majority(&tally(&[]), &track(2)), Some(2));
    }

    #[test]
    fn leaves_a_frame_inside_the_range_alone() {
        let mut s = vec![1.0f32; 1024];
        mask(&mut s, 4096, (0, 1 << 30));
        assert!(s.iter().all(|&v| v == 1.0));
    }

    #[test]
    fn only_the_dts_encoder_holds_back_a_frame_it_does_not_declare() {
        assert_eq!(undeclared_delay(ff::codec::Id::DTS), 512);
        for id in [ff::codec::Id::AAC, ff::codec::Id::AC3, ff::codec::Id::OPUS, ff::codec::Id::FLAC] {
            assert_eq!(undeclared_delay(id), 0);
        }
    }

    /// A frame held back at a window's end, after a dropout, is counted with
    /// the silence it brings: a caller asking how short the window came out
    /// is answered with what the next one opens after.
    #[test]
    fn a_frame_held_after_a_dropout_is_counted_as_laid() {
        let mut params = ff::codec::Parameters::new();
        // SAFETY: the parameters are this test's own.
        unsafe {
            let p = &mut *params.as_mut_ptr();
            p.codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_AUDIO;
            p.codec_id = ff::ffi::AVCodecID::AV_CODEC_ID_PCM_S16LE;
            p.format = ff::ffi::AVSampleFormat::AV_SAMPLE_FMT_S16 as i32;
            p.sample_rate = 48000;
            ff::ffi::av_channel_layout_default(&mut p.ch_layout, 1);
        }
        let audio = AudioInfo {
            stream_index: 0,
            pid: 0,
            language: None,
            codec: "pcm_s16le".into(),
            sample_rate: 48000,
            channels: 1,
            bits: 16,
            time_base: 1.0 / 48000.0,
            bit_rate: None,
            said: None,
        };
        let mut re =
            Reencoder::new(params, ff::codec::Id::PCM_S16LE, None, &audio, 1, 48000, 0, None).expect("a PCM track");
        let packet = |at: i64| {
            let mut p = ff::Packet::copy(&[1u8; 2048]);
            p.set_pts(Some(at));
            p.set_duration(1024);
            p
        };
        let window = (0, 48000);
        for i in 0..10 {
            re.take(&packet(i * 1024), &audio, 0.0, window, Fades::NONE, None).unwrap();
        }
        assert_eq!((re.laid_secs() * 48000.0).round() as i64, 10240);
        // 0.75 s of nothing, then one frame, which runs past the window.
        re.take(&packet(47000), &audio, 0.0, window, Fades::NONE, None).unwrap();
        assert!(re.ahead.is_some());
        assert_eq!((re.laid_secs() * 48000.0).round() as i64, 48000);
        // The next window lays it down, and is itself held to its place.
        let next = (96000, 144000);
        re.take(&packet(96000), &audio, 0.0, next, Fades::NONE, Some(1.0)).unwrap();
        assert!(re.ahead.is_none());
        assert_eq!((re.laid_secs() * 48000.0).round() as i64, 49024);
    }

    /// A range opening inside a dropout is not given the half of the frame
    /// before it that the first frame after it is decoded over.
    #[test]
    fn nothing_from_before_a_dropout_is_heard_after_it() {
        for (id, size) in [(ff::codec::Id::AC3, 1536usize), (ff::codec::Id::MP2, 1152)] {
            let frames = |level: f32| {
                let mut enc = open_encoder(id, PLANAR_F32, 48_000, 1, None, 128_000, true).unwrap();
                let mut got = Vec::new();
                for n in 0..12 {
                    let mut frame = ff::frame::Audio::new(PLANAR_F32, size, enc.channel_layout());
                    frame.set_rate(48_000);
                    frame.set_pts(Some((n * size) as i64));
                    for (i, s) in channel_mut(&mut frame, 0).iter_mut().enumerate() {
                        *s = ((n * size + i) as f32 * 0.13).sin() * level;
                    }
                    let (mut to, mut out) = (None, ff::frame::Audio::empty());
                    let (layout, format) = (enc.channel_layout(), enc.format());
                    enc.send_frame(conform(&mut to, &mut out, &frame, layout, format).unwrap()).unwrap();
                    collect_patch(&mut enc, &mut got).unwrap();
                }
                got
            };
            let (loud, quiet) = (frames(0.5), frames(0.0));
            let mut params = ff::codec::Parameters::new();
            // SAFETY: the parameters are this test's own.
            unsafe {
                let p = &mut *params.as_mut_ptr();
                p.codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_AUDIO;
                p.codec_id = id.into();
                p.format = ff::ffi::AVSampleFormat::AV_SAMPLE_FMT_FLTP as i32;
                p.sample_rate = 48000;
                ff::ffi::av_channel_layout_default(&mut p.ch_layout, 1);
            }
            let audio = AudioInfo {
                stream_index: 0,
                pid: 0,
                language: None,
                codec: id.name().into(),
                sample_rate: 48000,
                channels: 1,
                bits: 16,
                time_base: 1.0 / 48000.0,
                bit_rate: None,
                said: None,
            };
            // Frames 0..8 loud, 8..12 lost, 12..18 silent.
            let loudest = |window: (i64, i64)| {
                let mut re =
                    Reencoder::new(params.clone(), ff::codec::Id::PCM_S16LE, None, &audio, 1, 48000, 0, None).unwrap();
                for n in (0..8).chain(12..18) {
                    let from = if n < 8 { &loud[n + 2].1 } else { &quiet[n - 8].1 };
                    let mut p = ff::Packet::copy(from);
                    p.set_pts(Some((n * size) as i64));
                    p.set_duration(size as i64);
                    re.take(&p, &audio, 0.0, window, Fades::NONE, None).unwrap();
                }
                re.close_window();
                re.pending[0].iter().fold(0.0f32, |m, v| m.max(v.abs()))
            };
            let end = 18 * size as i64;
            assert!(loudest((10 * size as i64, end)) < 0.001, "{id:?}");
            // A dropout inside the range is decoded as it always was.
            assert!(loudest((2 * size as i64, end)) > 0.4, "{id:?}");
        }
    }

    /// AC-3's and MP2's encoders hold their delay back and give nothing at
    /// end of stream: the packets still reach the last sample fed.
    #[test]
    fn the_last_samples_leave_an_encoder_with_no_flush() {
        for (id, size) in [(ff::codec::Id::AC3, 1536i64), (ff::codec::Id::MP2, 1152)] {
            for over in [0, 1, 100, 250, 400, 900] {
                let total = 4 * size + over;
                let mut params = ff::codec::Parameters::new();
                // SAFETY: the parameters are this test's own.
                unsafe {
                    let p = &mut *params.as_mut_ptr();
                    p.codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_AUDIO;
                    p.codec_id = ff::ffi::AVCodecID::AV_CODEC_ID_PCM_S16LE;
                    p.format = ff::ffi::AVSampleFormat::AV_SAMPLE_FMT_S16 as i32;
                    p.sample_rate = 48000;
                    ff::ffi::av_channel_layout_default(&mut p.ch_layout, 1);
                }
                let audio = AudioInfo {
                    stream_index: 0,
                    pid: 0,
                    language: None,
                    codec: "pcm_s16le".into(),
                    sample_rate: 48000,
                    channels: 1,
                    bits: 16,
                    time_base: 1.0 / 48000.0,
                    bit_rate: None,
                    said: None,
                };
                let mut re = Reencoder::new(params, id, None, &audio, 1, 48000, 128_000, None).expect("an encoder");
                let mut p = ff::Packet::copy(&vec![1u8; 2 * total as usize]);
                p.set_pts(Some(0));
                p.set_duration(total);
                re.take(&p, &audio, 0.0, (0, total), Fades::NONE, None).unwrap();
                let mut out = Vec::new();
                re.drain(&mut out).unwrap();
                re.finish(&mut out).unwrap();
                let ends = out.last().expect("packets").1 + size;
                assert!((total..total + size).contains(&ends), "{id:?} +{over}: {ends} of {total}");
            }
        }
    }
}
