//! What two recordings must have in common to go into one file, and what is
//! done about each thing they have not.
//!
//! Cutting ranges out of one recording never raises the question: every
//! picture in the output came off the same encoder, so every picture the
//! copy carries is describable by the one stream header the output
//! declares. Joining separate recordings raises it at once. A stream is
//! declared before the first packet is written and cannot be taken back, so
//! the file has exactly one answer for the size of a picture, the rate they
//! come at, and the codec they are written in -- and a clip that answers
//! differently cannot be copied into it.
//!
//! **One clip is the master, and the file is its shape.** Every clip that
//! matches it is smart-rendered as it would be on its own: copied, bar the
//! partial GOPs at the ends of each range. Every clip that does not is
//! decoded and written afresh at the master's shape. That is the whole of
//! the arrangement, and it is the one the reference tool reaches by the same
//! reasoning.
//!
//! What counts as matching is decided here, and only here, so that the
//! answer a list is drawn from and the answer the cut acts on cannot differ.

use crate::{AudioInfo, PictureShape, Source, VideoInfo};
use ffmpeg_next as ff;

/// How close two frame rates may be and still be the same rate.
///
/// Relative, because the absolute gap between two rates that differ by a
/// thousandth is 0.03 at 30 and 0.06 at 60. 29.97 and 30 differ by a part in
/// a thousand and are emphatically not the same rate -- one of them is
/// 30000/1001 and the other is 30, and a timeline built on either shows the
/// other drifting a frame every 33 seconds -- so the tolerance has to be
/// well under that. What it is really for is the last figure of a rate that
/// arrived as a decimal.
const RATE_TOLERANCE: f64 = 1e-4;

/// The same, for a pixel aspect ratio, which is not a rate and is often
/// written as a decimal: 1440x1080 broadcast is 4/3 and arrives as
/// 1.3333333333333333.
const ASPECT_TOLERANCE: f64 = 1e-3;

/// One thing a clip does not have in common with the master.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mismatch {
    pub what: What,
    /// What the master says and what this clip says, as a reader wants them
    /// said rather than as the fields hold them.
    pub master: String,
    pub theirs: String,
}

impl Mismatch {
    /// One line, for a caller with nowhere to put a table.
    pub fn describe(&self) -> String {
        format!("{}: {} vs {}", self.what.describe(), self.master, self.theirs)
    }
}

/// Which property differs.
///
/// Split by what it costs rather than by where it is read: everything under
/// [`What::is_video`] means the pictures are written afresh, and a
/// [`What::Sound`] means one track is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    Codec,
    Size,
    /// How the samples are laid out -- 4:2:0 against 4:2:2, eight bits
    /// against ten. A decoder hands these over as they were coded and an
    /// encoder must be opened for one of them.
    Pixels,
    Rate,
    /// Interlaced against progressive, or one field order against the other.
    Scan,
    Aspect,
    /// Primaries, transfer or matrix. Pictures that disagree about what
    /// their numbers mean look like pictures from two different cameras,
    /// because that is what they are.
    Colour,
    /// How the container says the pictures are turned to be shown: a phone
    /// held upright and the same phone held sideways store pictures of one
    /// size, and differ in nothing but this. The file states one turn, the
    /// master's.
    Turn,
    /// One of the sound tracks, by position: the master's nth track against
    /// this clip's nth.
    Sound(usize, Sound),
    /// The clip has fewer sound tracks than the master, or more.
    SoundTracks,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sound {
    Codec,
    Rate,
    Channels,
    /// The codec's own record: what its packets are decoded by and do not
    /// carry themselves. See [`SoundRecord`].
    Record,
}

impl What {
    /// Whether this is about the pictures rather than about the sound.
    ///
    /// Not the same question as [`Self::costs_pictures`], and the difference
    /// is one property wide. This one sorts the differences into the two
    /// places they are said.
    pub fn is_video(self) -> bool {
        !matches!(self, What::Sound(..) | What::SoundTracks)
    }

    /// ...and whether it is a reason to write the pictures afresh.
    ///
    /// **The scan is not.** It is the one property here that no stream
    /// states: libavformat works it out from the pictures it probed, and a
    /// Japanese broadcast carries progressive-coded frames inside a 1080i
    /// stream constantly -- most animation is coded that way. So whether the
    /// frames a probe happened to see were progressive turns on whether the
    /// recording began in the programme or in the commercial before it, and
    /// the same programme two weeks running comes back progressive once and
    /// interlaced once.
    ///
    /// Measured over 1186 recordings off 32 channels: twelve of those
    /// channels hold recordings that are not all one shape and **differ in
    /// nothing but this**, and 40 recordings are the odd one out on a channel
    /// whose others agree. Every one of them was an hour of encoding to join
    /// two episodes of one series -- for a reading rather than for a
    /// difference. The reference tool does not re-cue for it either.
    ///
    /// Nothing is lost by copying them together. Each picture carries its own
    /// flags -- a frame is coded as a frame or as two fields whatever the
    /// container says about the track -- so a decoder reads them as it reads
    /// the recording's own. What the output declares is the master's, which
    /// is what it declares about every other reel as well.
    ///
    /// It is still *reported*: the run says which two readings met and that
    /// the pictures were copied anyway. See [`crate::cut`].
    pub fn costs_pictures(self) -> bool {
        self.is_video() && self != What::Scan
    }

    /// A name for this property that does not move with the prose.
    ///
    /// [`Self::describe`] is the English of it, and a window that has to say
    /// the same thing in another language cannot look a sentence up. So the
    /// two are separate: this one is a key, and it is allowed to be terse.
    pub fn slug(self) -> &'static str {
        match self {
            What::Codec => "codec",
            What::Size => "size",
            What::Pixels => "pixels",
            What::Rate => "rate",
            What::Scan => "scan",
            What::Aspect => "aspect",
            What::Colour => "colour",
            What::Turn => "turn",
            // The record under the codec's name: its two values are said as
            // the codec and its settings, which is what a window has a word
            // for.
            What::Sound(_, Sound::Codec | Sound::Record) => "audioCodec",
            What::Sound(_, Sound::Rate) => "audioRate",
            What::Sound(_, Sound::Channels) => "audioChannels",
            What::SoundTracks => "audioTracks",
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            What::Codec => "codec",
            What::Size => "frame size",
            What::Pixels => "pixel format",
            What::Rate => "frame rate",
            What::Scan => "scan",
            What::Aspect => "pixel aspect",
            What::Colour => "colour",
            What::Turn => "rotation",
            What::Sound(_, Sound::Codec) => "audio codec",
            What::Sound(_, Sound::Record) => "audio codec settings",
            What::Sound(_, Sound::Rate) => "sample rate",
            What::Sound(_, Sound::Channels) => "channels",
            What::SoundTracks => "audio tracks",
        }
    }
}

/// What has to be done to a clip for it to be written beside the master.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fit {
    /// The pictures are decoded and written afresh at the master's size,
    /// rate, scan and codec. Where this is false the clip is smart-rendered
    /// exactly as it would be cut on its own.
    pub video: bool,
    /// One per sound track the master declares: whether this clip's own
    /// track has to be written afresh to match it. A track the clip does not
    /// have at all is `false` -- there is nothing to re-encode, and the
    /// output carries a gap there.
    pub audio: Vec<bool>,
}

impl Fit {
    /// Everything carried as it is, which is what a clip cut on its own
    /// gets and what the master itself always gets.
    pub fn as_is(tracks: usize) -> Fit {
        Fit {
            video: false,
            audio: vec![false; tracks],
        }
    }

    /// Whether anything at all is written afresh.
    pub fn anything(&self) -> bool {
        self.video || self.audio.iter().any(|&a| a)
    }
}

/// Everything this clip does not have in common with the master, video
/// first.
///
/// The master compared with itself yields nothing, which is the property the
/// callers lean on: a list where every clip matches is a list that joins by
/// copying.
pub fn compare(master: &Source, clip: &Source) -> Vec<Mismatch> {
    let mut out = of_parts(&master.video, &master.audios, &clip.video, &clip.audios);
    for (nth, (m, t)) in master.audios.iter().zip(&clip.audios).enumerate() {
        if let Some((ours, theirs)) = sound_record_unlike(master, m, clip, t) {
            out.push(Mismatch {
                what: What::Sound(nth, Sound::Record),
                master: ours,
                theirs,
            });
        }
    }
    out
}

/// **Two tracks of one codec, rate and channel count whose packets are not
/// read by one record**, and what each of the two says; `None` where the
/// clip's packets decode under the master's record, or where either does not
/// say.
///
/// A track is declared once, with the master's record. Vorbis keeps its
/// codebooks there and nowhere else, a set for each quality setting: a
/// `-q:a 5` clip copied beside a `-q:a 3` one was near silence or full-scale
/// noise, with no decoder complaining. 24 bit ALAC under a 16 bit record is
/// noise as well, and 24 bit FLAC is refused by the decoder. Such a clip goes
/// the way one of another sample rate does. Recordings made with one
/// encoder's one setting have one record, and are copied as they were.
///
/// Opens both files, once each while they do not change, and only for the
/// codecs of [`has_record`].
pub(crate) fn sound_record_unlike(
    master: &Source,
    ours: &AudioInfo,
    clip: &Source,
    theirs: &AudioInfo,
) -> Option<(String, String)> {
    if ours.codec != theirs.codec
        || ours.sample_rate != theirs.sample_rate
        || ours.channels != theirs.channels
        || !has_record(&ours.codec)
        || (master.input.url == clip.input.url && ours.stream_index == theirs.stream_index)
    {
        return None;
    }
    let m = sound_record(&master.input, ours.stream_index)?;
    let t = sound_record(&clip.input, theirs.stream_index)?;
    (!t.reads_under(&m)).then(|| (m.to_string(), t.to_string()))
}

/// The codecs whose packets are not decoded by what they carry themselves
/// alone. MPEG audio, AC-3, E-AC-3, DTS, TrueHD and LATM say all of it in
/// every frame, and linear PCM of another width is another codec.
fn has_record(codec: &str) -> bool {
    codec.starts_with("adpcm_")
        || matches!(
            codec,
            "aac" | "vorbis" | "opus" | "speex" | "flac" | "alac" | "tta" | "ape"
                | "wmav1" | "wmav2" | "wmapro" | "wmavoice" | "wmalossless"
        )
}

/// What a sound track's packets are decoded by, as far as they do not say it
/// themselves: the part of the stream's record a decoder goes by, and none of
/// the tags, lengths and encoder names beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SoundRecord {
    /// AAC: the object type, the core's rate, the channel configuration and
    /// the frame length out of the AudioSpecificConfig, `None` where the
    /// frames are ADTS and say those themselves; and the profile the decoder
    /// found, where it did. Not the bytes of the config: one that says there
    /// is no SBR and one that does not mention it are the same sound.
    Aac {
        config: Option<Vec<u32>>,
        profile: Option<i32>,
    },
    /// FLAC: bits a sample, and the longest block. A decoder takes shorter
    /// blocks than the record promises and refuses longer ones.
    Flac { bits: u8, block: u16 },
    /// Everything that has to be the same: the codec's name, what of it can
    /// be said in words, and the bytes.
    Exact {
        codec: &'static str,
        said: String,
        record: Vec<u8>,
    },
}

impl SoundRecord {
    /// Whether packets made for this record decode under `master`.
    fn reads_under(&self, master: &SoundRecord) -> bool {
        use SoundRecord::{Aac, Flac};
        match (self, master) {
            (Flac { bits, block }, Flac { bits: b, block: most }) => bits == b && block <= most,
            (
                Aac { config, profile },
                Aac {
                    config: c,
                    profile: p,
                },
            ) => match (config, c) {
                (Some(ours), Some(theirs)) => ours == theirs,
                // Frames that say their own shape on one side at least. The
                // one thing left is whether there is SBR on them, or
                // parametric stereo: 2048 samples a frame against 1024.
                _ => match (profile, p) {
                    (Some(ours), Some(theirs)) => ours == theirs,
                    _ => true,
                },
            },
            (a, b) => a == b,
        }
    }

    /// Out of a stream's parameters. `None` for one that says nothing, or
    /// nothing this can read.
    fn read(params: &ff::codec::Parameters) -> Option<SoundRecord> {
        use ff::codec::Id;
        // SAFETY: the parameters are the caller's, and the record is as long
        // as they say it is.
        let (extra, align, bit_rate, profile) = unsafe {
            let p = params.as_ptr();
            let extra: &[u8] = if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
                &[]
            } else {
                std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize)
            };
            (extra, (*p).block_align, (*p).bit_rate, (*p).profile)
        };
        let exact = |codec, said: String, record: Vec<u8>| {
            Some(SoundRecord::Exact {
                codec,
                said,
                record,
            })
        };
        match params.id() {
            Id::AAC => Some(SoundRecord::Aac {
                config: aac_config(extra),
                // LC, HE-AAC and HE-AAC v2, the three told apart here.
                profile: matches!(profile, 1 | 4 | 28).then_some(profile),
            }),
            Id::FLAC => {
                let info = extra.strip_prefix(b"fLaC").and_then(|x| x.get(4..)).unwrap_or(extra);
                let block = u16::from_be_bytes(info.get(2..4)?.try_into().ok()?);
                let packed = u16::from_be_bytes(info.get(12..14)?.try_into().ok()?);
                (block > 0).then_some(SoundRecord::Flac {
                    bits: ((packed >> 4) & 0x1f) as u8 + 1,
                    block,
                })
            }
            // The 24 bytes after the atom's head, as the decoder reads them
            // (a recording of more than two channels made on a Mac has its
            // channel layout after those): the frame length, the version, the
            // depth, the three Rice parameters and the channels. The longest
            // run, the largest frame, the average bit rate and the sample
            // rate after them are not decoded by.
            Id::ALAC => {
                let cookie = extra.get(12..36).or_else(|| extra.get(..24))?;
                exact(
                    "alac",
                    format!("{} bit", cookie[5]),
                    cookie[..10].to_vec(),
                )
            }
            // The block sizes out of the first header and the whole of the
            // third, the setup. Never the second, which holds the tags.
            Id::VORBIS => {
                let [first, _, setup] = xiph_headers(extra)?;
                let mut record = vec![*first.get(28)?];
                record.extend_from_slice(setup);
                exact("vorbis", format!("setup {:08x}", fingerprint(&record)), record)
            }
            // The gain, and how the streams make up the channels. Not the
            // samples to skip at the start nor the rate it was made from.
            // Family 0 is one stream, written out the long way.
            Id::OPUS => {
                let head = extra.strip_prefix(b"OpusHead")?;
                let channels = *head.get(1)?;
                let gain = i16::from_le_bytes(head.get(8..10)?.try_into().ok()?);
                let map = match *head.get(10)? {
                    0 => vec![1, channels.saturating_sub(1), 0, 1][..2 + usize::from(channels.min(2))].to_vec(),
                    _ => head.get(11..13 + usize::from(channels))?.to_vec(),
                };
                let mut record = gain.to_le_bytes().to_vec();
                record.extend_from_slice(&map);
                exact(
                    "opus",
                    format!("gain {:.1} dB, channel map {:08x}", f64::from(gain) / 256.0, fingerprint(&map)),
                    record,
                )
            }
            // The mode and its bitstream, the frame size, and the frames in
            // a packet.
            Id::SPEEX => {
                let mut record = extra.get(40..48)?.to_vec();
                record.extend_from_slice(extra.get(56..60)?);
                record.extend_from_slice(extra.get(64..68)?);
                exact("speex", format!("settings {:08x}", fingerprint(&record)), record)
            }
            // Not the length of the recording it states at the end.
            Id::TTA => exact(
                "tta",
                format!("{} bit", extra.get(8)?),
                extra.get(4..14)?.to_vec(),
            ),
            Id::APE if !extra.is_empty() => {
                exact("ape", format!("settings {:08x}", fingerprint(extra)), extra.to_vec())
            }
            // The bit rate and the block are what the decoder of the first
            // two lays its bands and its escape codes out by, as much as the
            // two bytes of flags in the record.
            id @ (Id::WMAV1 | Id::WMAV2) if align > 0 => {
                let flags = extra.get(if id == Id::WMAV1 { 2..4 } else { 4..6 })?;
                let mut record = align.to_le_bytes().to_vec();
                record.extend_from_slice(&bit_rate.to_le_bytes());
                record.extend_from_slice(flags);
                exact(
                    id.name(),
                    format!(
                        "{} kb/s, {align}-byte blocks, settings {:08x}",
                        bit_rate / 1000,
                        fingerprint(flags)
                    ),
                    record,
                )
            }
            // Never by the bit rate for the later ones, whose decoders do not
            // ask it: it is an average there, another for every recording,
            // and there is no encoder to write one afresh with -- two lossless
            // recordings of one setting would be refused. Of Pro's and
            // Lossless's record, the depth, the speakers and the flags.
            id @ (Id::WMAPRO | Id::WMALOSSLESS) if align > 0 => {
                let mut read = extra.get(..6)?.to_vec();
                read.extend_from_slice(extra.get(14..16)?);
                let mut record = align.to_le_bytes().to_vec();
                record.extend_from_slice(&read);
                exact(
                    id.name(),
                    format!("{align}-byte blocks, settings {:08x}", fingerprint(&read)),
                    record,
                )
            }
            Id::WMAVOICE if align > 0 && !extra.is_empty() => {
                let mut record = align.to_le_bytes().to_vec();
                record.extend_from_slice(extra);
                exact(
                    "wmavoice",
                    format!("{align}-byte blocks, settings {:08x}", fingerprint(extra)),
                    record,
                )
            }
            id if id.name().starts_with("adpcm_") && align > 0 => exact(
                id.name(),
                format!("{align}-byte blocks"),
                align.to_le_bytes().to_vec(),
            ),
            _ => None,
        }
    }
}

impl std::fmt::Display for SoundRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SoundRecord::Aac { config, profile } => {
                let name = match profile {
                    Some(4) => "HE-AAC",
                    Some(28) => "HE-AAC v2",
                    _ => "AAC",
                };
                match config.as_deref() {
                    Some([object, rate, channels, short]) => write!(
                        f,
                        "{name} (object type {object}, core {rate}, channel configuration \
                         {channels}, {} samples a frame)",
                        if *short == 0 { 1024 } else { 960 }
                    ),
                    Some(_) => write!(f, "{name} (a configuration of its own)"),
                    None => write!(f, "{name}"),
                }
            }
            SoundRecord::Flac { bits, block } => write!(f, "flac ({bits} bit, blocks of {block})"),
            SoundRecord::Exact { codec, said, .. } => write!(f, "{codec} ({said})"),
        }
    }
}

/// What an AudioSpecificConfig says of the AAC under any SBR: the object
/// type, the rate, the channel configuration and whether frames are the
/// short 960. SBR stated first (object type 5 or 29) is read through to the
/// core it is on, which is what a config stating it last, or not at all,
/// opens with. Channels laid out in the config itself are read by
/// [`laid_out`]; a config of another object type is every byte of it.
fn aac_config(extra: &[u8]) -> Option<Vec<u32>> {
    let mut at = 0usize;
    let mut bits = |n: usize| -> Option<u32> {
        let mut out = 0;
        for _ in 0..n {
            out = out << 1 | u32::from(extra.get(at / 8)? >> (7 - at % 8) & 1);
            at += 1;
        }
        Some(out)
    };
    let mut object = bits(5)?;
    let index = bits(4)?;
    let rate = |index: u32, bits: &mut dyn FnMut(usize) -> Option<u32>| match index {
        15 => bits(24),
        n => Some(*[96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350]
            .get(n as usize)?),
    };
    let core = rate(index, &mut bits)?;
    let channels = bits(4)?;
    if matches!(object, 5 | 29) {
        let index = bits(4)?;
        rate(index, &mut bits)?;
        object = bits(5)?;
    }
    let whole = || Some(extra.iter().map(|&b| u32::from(b)).collect());
    if !(1..=4).contains(&object) {
        return whole();
    }
    if channels == 0 {
        return match laid_out(&mut bits) {
            Some(layout) => Some([vec![object, core, channels], layout].concat()),
            None => whole(),
        };
    }
    Some(vec![object, core, channels, bits(1)?])
}

/// The rest of a config that lays its channels out itself, up to the comment
/// at its end: FFmpeg writes its own version there (2.1, quad and 7.1), and
/// two clips made before and after an update of it are the same sound.
fn laid_out(bits: &mut dyn FnMut(usize) -> Option<u32>) -> Option<Vec<u32>> {
    let mut out = vec![bits(1)?];
    let on_a_core = bits(1)?;
    out.push(on_a_core);
    if on_a_core == 1 {
        out.push(bits(14)?);
    }
    // The extension flag; the element's tag, profile and rate; and how many
    // front, side, back, low-frequency, data and coupling elements.
    for n in [1, 4, 2, 4] {
        out.push(bits(n)?);
    }
    let mut elements = Vec::with_capacity(6);
    for n in [4, 4, 4, 2, 3, 4] {
        elements.push(bits(n)?);
    }
    // Mono, stereo and matrix mixdowns, each where it is said to be there.
    for n in [4, 4, 3] {
        let there = bits(1)?;
        out.push(there);
        if there == 1 {
            out.push(bits(n)?);
        }
    }
    for (&count, width) in elements.iter().zip([5, 5, 5, 4, 4, 5]) {
        for _ in 0..count {
            out.push(bits(width)?);
        }
    }
    out.extend(elements);
    Some(out)
}

/// The three headers of a Vorbis record: laced as Matroska keeps them, or
/// each after its length in two bytes.
fn xiph_headers(extra: &[u8]) -> Option<[&[u8]; 3]> {
    if extra.first() == Some(&2) {
        let mut at = 1;
        let mut lace = || -> Option<usize> {
            let mut n = 0;
            loop {
                let b = *extra.get(at)?;
                at += 1;
                n += usize::from(b);
                if b < 255 {
                    return Some(n);
                }
            }
        };
        let (a, b) = (lace()?, lace()?);
        let rest = extra.get(at..)?;
        return Some([rest.get(..a)?, rest.get(a..a + b)?, rest.get(a + b..)?]);
    }
    let mut rest = extra;
    let mut next = || -> Option<&[u8]> {
        let n = usize::from(u16::from_be_bytes(rest.get(..2)?.try_into().ok()?));
        let packet = rest.get(2..2 + n)?;
        rest = &rest[2 + n..];
        Some(packet)
    };
    Some([next()?, next()?, next()?])
}

/// A short name for some bytes, to say two of them apart by (FNV-1a). What is
/// compared is the bytes.
fn fingerprint(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .fold(0x811c_9dc5, |h, &b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193))
}

/// The record of one of a file's sound tracks. Kept while the file keeps its
/// size and time of change, since a join asks it of every pair several times:
/// the image or the folder's file, for a disc's title or a file read as
/// several joined, each of whose opens reads megabytes.
fn sound_record(input: &crate::input::Input, stream: usize) -> Option<SoundRecord> {
    use std::sync::Mutex;
    type Records = Vec<Option<SoundRecord>>;
    type Seen = Vec<(String, Option<(u64, std::time::SystemTime)>, Records)>;
    /// Enough for any list, and no more held than that.
    const KEPT: usize = 256;
    static SEEN: Mutex<Seen> = Mutex::new(Vec::new());
    let url = input.url.as_str();
    let identity = std::fs::metadata(&input.file)
        .ok()
        .and_then(|m| Some((m.len(), m.modified().ok()?)));
    if identity.is_some() {
        let seen = SEEN.lock().ok()?;
        if let Some((_, _, records)) = seen.iter().find(|(u, i, _)| u == url && *i == identity) {
            return records.get(stream).cloned().flatten();
        }
    }
    let ictx = crate::input::demux(url).ok()?;
    let records: Records = ictx
        .streams()
        .map(|s| {
            let params = s.parameters();
            (params.medium() == ff::media::Type::Audio)
                .then(|| SoundRecord::read(&params))
                .flatten()
        })
        .collect();
    let found = records.get(stream).cloned().flatten();
    if identity.is_some() {
        let mut seen = SEEN.lock().ok()?;
        seen.retain(|(u, _, _)| u != url);
        if seen.len() >= KEPT {
            seen.remove(0);
        }
        seen.push((url.to_string(), identity, records));
    }
    found
}

/// What [`compare`] found, turned into what the cut will do about it.
pub fn fit(master: &Source, clip: &Source) -> Fit {
    let found = compare(master, clip);
    fit_of(&found, master.audios.len(), clip.audios.len())
}

fn of_parts(
    mv: &VideoInfo,
    ma: &[AudioInfo],
    cv: &VideoInfo,
    ca: &[AudioInfo],
) -> Vec<Mismatch> {
    let mut out = video_mismatches(mv, cv);
    out.extend(sound_mismatches(ma, ca));
    out
}

fn fit_of(found: &[Mismatch], master_tracks: usize, clip_tracks: usize) -> Fit {
    let mut fit = Fit {
        video: found.iter().any(|m| m.what.costs_pictures()),
        audio: vec![false; master_tracks],
    };
    for m in found {
        if let What::Sound(nth, _) = m.what {
            if let Some(slot) = fit.audio.get_mut(nth) {
                *slot = true;
            }
        }
    }
    // A track this clip does not carry is not one that can be written
    // afresh: there is nothing to decode. `SoundTracks` says so on its own.
    for slot in fit.audio.iter_mut().skip(clip_tracks) {
        *slot = false;
    }
    fit
}

fn video_mismatches(master: &VideoInfo, clip: &VideoInfo) -> Vec<Mismatch> {
    let mut out = Vec::new();
    let mut say = |what: What, m: String, t: String| {
        if m != t {
            out.push(Mismatch {
                what,
                master: m,
                theirs: t,
            });
        }
    };
    say(What::Codec, master.codec.clone(), clip.codec.clone());
    say(
        What::Size,
        format!("{}x{}", master.width, master.height),
        format!("{}x{}", clip.width, clip.height),
    );
    if stated(master.rate_known(), clip.rate_known())
        && !near(master.frame_rate, clip.frame_rate, RATE_TOLERANCE)
        && !same_authored_rate(master, clip)
    {
        say(
            What::Rate,
            rate(master.frame_rate),
            rate(clip.frame_rate),
        );
    }
    if let (Some(m), Some(c)) = (scan(master), scan(clip)) {
        say(What::Scan, m, c);
    }
    if stated(master.shape.pix_fmt >= 0, clip.shape.pix_fmt >= 0) {
        say(
            What::Pixels,
            pixels(master.shape.pix_fmt),
            pixels(clip.shape.pix_fmt),
        );
    }
    if !same_colour(master, clip) {
        say(What::Colour, colour(&master.shape), colour(&clip.shape));
    }
    if stated(
        master.sample_aspect_ratio > 0.0,
        clip.sample_aspect_ratio > 0.0,
    ) && !near(
        master.sample_aspect_ratio,
        clip.sample_aspect_ratio,
        ASPECT_TOLERANCE,
    ) {
        say(
            What::Aspect,
            aspect(master.sample_aspect_ratio),
            aspect(clip.sample_aspect_ratio),
        );
    }
    // **How the pictures are turned is not in the pictures.** The container
    // states it once for the whole track, and the output states the
    // master's: a clip taken upright copied beside one taken sideways, both
    // stored 1920x1080, played on its side from the join on, with nothing
    // said. One that states none is not turned, which is what a player makes
    // of it, so this is not one of the fields silence passes over.
    say(
        What::Turn,
        master.shape.turn.to_string(),
        clip.shape.turn.to_string(),
    );
    out
}

/// **A field one of the two recordings does not state is not a difference.**
///
/// Everything above is read out of the container, and a transport stream is
/// not obliged to describe itself. Broadcast MPEG-2 states its colour in a
/// sequence display extension that a recording begun mid-programme can be
/// missing altogether; libavformat works the field order out from the
/// pictures it probed and reports `unknown` where they did not settle it; a
/// stream that never stated a pixel aspect ratio comes back as none at all.
/// These are gaps in the description, and one recording of a programme can
/// have them where the next week's has not.
///
/// Read as differences, they were an hour of encoding apiece. Two recordings
/// off one channel are the same pictures in the same format, and re-encoding
/// one of them because the other happened to say more about itself is work
/// nobody would ask for if they were asked. So a comparison where either side
/// is silent is passed over: the output states what the master states, which
/// is the only claim there was, and the silent recording contradicts nothing.
///
/// This costs a real difference only where one recording states a thing the
/// other actually is *not* -- and a recording that is not what it says it is
/// cannot be told apart from one that does not say, so there is nothing to
/// lose that was ever there to be had.
fn stated(master: bool, clip: bool) -> bool {
    master && clip
}

/// Whether a variable master and a clip are authored at one rate, which is
/// all a copy of the clip needs of the master's rate.
///
/// **A variable recording's average is not a rate it has.** Two recordings
/// off one phone, both declaring 60 and averaging 56.59 and 58.26 for
/// whatever the light did, were two rates by their averages, and the second
/// was decoded and written afresh whole to join the first. Nothing in the
/// output stands on the master's average where the master varies: the
/// timeline is divided finely ([`crate::cut`]'s `Grid`, `FINE`) and every
/// copied picture is placed by its own timestamp, so a clip of the rate the
/// master was authored at lands where it was taken, as the master's own
/// pictures do. Where the master is constant its timeline is one unit a
/// field of its rate, and a clip that varies would be rounded onto it, so
/// that is still compared by the average. A declared rate of a thousand is
/// the Matroska clock turned over, not a rate anything was authored at.
fn same_authored_rate(master: &VideoInfo, clip: &VideoInfo) -> bool {
    let authored = |r: f64| r.is_finite() && r > 0.0 && r < 1000.0;
    master.variable_rate
        && authored(master.base_rate)
        && authored(clip.base_rate)
        && near(master.base_rate, clip.base_rate, RATE_TOLERANCE)
}

/// The colour fields, compared one at a time so that a recording which
/// states two of the three and leaves the last unspecified is still the same
/// colour as one that states all three.
///
/// Reported as one phrase all the same -- see [`colour`] -- because what the
/// reader has to decide is the same whichever of the three it was.
fn same_colour(master: &VideoInfo, clip: &VideoInfo) -> bool {
    // `AVCOL_PRI_UNSPECIFIED`, `AVCOL_TRC_UNSPECIFIED` and
    // `AVCOL_SPC_UNSPECIFIED` are all 2. Zero is not one of them: it is
    // reserved for the primaries and the transfer, and it is RGB for the
    // matrix, which is a claim like any other.
    const UNSPECIFIED: i32 = 2;
    let same = |m: i32, c: i32| m == c || m == UNSPECIFIED || c == UNSPECIFIED;
    let (ms, cs) = (&master.shape, &clip.shape);
    // And the range, which is part of what the numbers mean: a full-range
    // clip copied beside a studio-range master has its black read as a dark
    // grey and its white clipped, and nothing in the file says otherwise.
    same(ms.primaries, cs.primaries)
        && same(ms.transfer, cs.transfer)
        && same_matrix(master, clip)
        && ms.full_range() == cs.full_range()
}

/// **An unstated matrix is not an unknown one.** A player reads it by the
/// picture's size -- BT.709 for high definition, BT.601 below -- and so does
/// the cut where it converts a reel ([`crate::cut_conform::matrices`]). And a
/// decoder that has read a stated matrix keeps it for the pictures after
/// that state none: a clip copied after a master that states one is shown
/// through the master's. A 720p recording stating BT.601 (OBS's 601 colour
/// space) joined with a 720p clip that states nothing was copied, and the
/// clip's BT.709 samples played through BT.601 -- in the .ts as in the
/// .mp4 and .mkv, where the container states the master's matrix too. So
/// where one of the two is unstated, it is compared as read; a matrix that
/// is not one a picture can be converted between (RGB, YCgCo) still counts
/// as matching an unstated one, as before.
fn same_matrix(master: &VideoInfo, clip: &VideoInfo) -> bool {
    let (m, c) = (master.shape.matrix, clip.shape.matrix);
    if m == c {
        return true;
    }
    // Two stated matrices that differ differ, as they always did.
    if m != UNSTATED_MATRIX && c != UNSTATED_MATRIX {
        return false;
    }
    match (
        read_matrix(m, master.width, master.height),
        read_matrix(c, clip.width, clip.height),
    ) {
        (Some(m), Some(c)) => m == c,
        _ => true,
    }
}

/// `AVCOL_SPC_UNSPECIFIED`.
const UNSTATED_MATRIX: i32 = 2;

/// The YUV matrix a picture's samples are read with, as
/// [`crate::cut_conform::matrices`] reads it: what the recording states, or
/// by size where it states nothing (1280 across or more than 576 lines is
/// high definition, mpv's rule). BT.470BG and SMPTE 170M are one matrix.
/// `None` for one that is not a YUV matrix to convert between.
pub(crate) fn read_matrix(space: i32, width: u32, height: u32) -> Option<i32> {
    use ff::ffi::AVColorSpace as S;
    match space {
        x if x == S::AVCOL_SPC_BT709 as i32 => Some(S::AVCOL_SPC_BT709 as i32),
        x if x == S::AVCOL_SPC_BT470BG as i32 || x == S::AVCOL_SPC_SMPTE170M as i32 => {
            Some(S::AVCOL_SPC_SMPTE170M as i32)
        }
        x if x == S::AVCOL_SPC_BT2020_NCL as i32 || x == S::AVCOL_SPC_BT2020_CL as i32 => {
            Some(S::AVCOL_SPC_BT2020_NCL as i32)
        }
        x if x == S::AVCOL_SPC_FCC as i32 || x == S::AVCOL_SPC_SMPTE240M as i32 => Some(x),
        x if x == S::AVCOL_SPC_UNSPECIFIED as i32 => Some(if width >= 1280 || height > 576 {
            S::AVCOL_SPC_BT709 as i32
        } else {
            S::AVCOL_SPC_SMPTE170M as i32
        }),
        _ => None,
    }
}

fn sound_mismatches(master: &[AudioInfo], clip: &[AudioInfo]) -> Vec<Mismatch> {
    let mut out = Vec::new();
    if master.len() != clip.len() {
        out.push(Mismatch {
            what: What::SoundTracks,
            master: master.len().to_string(),
            theirs: clip.len().to_string(),
        });
    }
    for (nth, m) in master.iter().enumerate() {
        let Some(t) = clip.get(nth) else { break };
        let mut say = |which: Sound, a: String, b: String| {
            if a != b {
                out.push(Mismatch {
                    what: What::Sound(nth, which),
                    master: a,
                    theirs: b,
                });
            }
        };
        say(Sound::Codec, m.codec.clone(), t.codec.clone());
        say(
            Sound::Rate,
            format!("{} Hz", m.sample_rate),
            format!("{} Hz", t.sample_rate),
        );
        say(
            Sound::Channels,
            m.channels.to_string(),
            t.channels.to_string(),
        );
    }
    out
}

fn near(a: f64, b: f64, tolerance: f64) -> bool {
    let scale = a.abs().max(b.abs());
    if scale <= 0.0 {
        return true;
    }
    (a - b).abs() <= tolerance * scale
}

/// A frame rate as a reader states one: 29.97 rather than 29.970029970029973.
fn rate(fps: f64) -> String {
    let rounded = (fps * 100.0).round() / 100.0;
    if (rounded - rounded.round()).abs() < 1e-9 {
        format!("{:.0}", rounded)
    } else {
        format!("{rounded:.2}")
    }
}

fn aspect(sar: f64) -> String {
    if sar <= 0.0 {
        return "square".into();
    }
    let r = ff::Rational::from(sar).reduce();
    format!("{}:{}", r.numerator(), r.denominator())
}

/// The pixel format's own name -- `yuv420p`, `yuv420p10le` -- as libavutil
/// spells it.
///
/// Its own name and not a description of it, because a description would be
/// a table of them kept here and the only reader is a person deciding
/// whether to re-encode a clip. A format libavutil has no name for is
/// unnamed rather than absent: two clips whose formats are both unnamed are
/// still two clips, and comparing the numbers is what decides the question.
fn pixels(pix_fmt: i32) -> String {
    let name = unsafe {
        let p = named::av_get_pix_fmt_name(pix_fmt);
        if p.is_null() {
            None
        } else {
            std::ffi::CStr::from_ptr(p).to_str().ok().map(str::to_owned)
        }
    };
    name.unwrap_or_else(|| format!("format {pix_fmt}"))
}

/// The three colour fields as one phrase.
///
/// One phrase and not three mismatches: primaries, transfer and matrix are
/// read together, mean nothing apart, and a clip that differs in one of them
/// almost always differs in all three. What the reader has to decide is the
/// same either way.
fn colour(shape: &PictureShape) -> String {
    let name = |f: unsafe extern "C" fn(i32) -> *const std::os::raw::c_char, v: i32| -> String {
        let p = unsafe { f(v) };
        if p.is_null() {
            return v.to_string();
        }
        unsafe { std::ffi::CStr::from_ptr(p) }
            .to_str()
            .map(str::to_owned)
            .unwrap_or_else(|_| v.to_string())
    };
    format!(
        "{}/{}/{}{}",
        name(colour_primaries_name, shape.primaries),
        name(colour_transfer_name, shape.transfer),
        name(colour_space_name, shape.matrix),
        if shape.full_range() { " full range" } else { "" },
    )
}

// libavutil takes these as its own enums; the fields hold the plain
// integers the container stated -- and a container may state any of them.
// MPEG-2's sequence display extension is eight bits a field, and libavcodec
// passes the three colour fields through unchecked, so a recording can carry
// primaries of 13, which no `AVColorPrimaries` is. A Rust enum holding a
// value it has no variant for is undefined behaviour, so the names are asked
// for through declarations that take the int libavutil actually receives (a
// C enum is passed as one) instead of by transmuting into the bindings'
// enums. libavutil answers null for a value it has no name for.
mod named {
    use std::os::raw::{c_char, c_int};

    extern "C" {
        pub fn av_get_pix_fmt_name(v: c_int) -> *const c_char;
        pub fn av_color_primaries_name(v: c_int) -> *const c_char;
        pub fn av_color_transfer_name(v: c_int) -> *const c_char;
        pub fn av_color_space_name(v: c_int) -> *const c_char;
    }
}

use named::{
    av_color_primaries_name as colour_primaries_name,
    av_color_space_name as colour_space_name,
    av_color_transfer_name as colour_transfer_name,
};

/// Interlaced or not, and which field leads. `None` where the recording does
/// not say.
///
/// The field order is only asked where the scan is interlaced. A
/// progressive stream may carry any of several numbers there depending on
/// what wrote it, and none of them means anything: two progressive streams
/// that disagree about a field order they do not have are not two shapes of
/// picture.
///
/// `AV_FIELD_UNKNOWN` is not "progressive", which is what it used to be read
/// as. libavformat works the field order out from the pictures it probed and
/// leaves it unknown where they did not settle it, so the same broadcast
/// recorded two weeks running can come back interlaced once and unknown once.
/// Called progressive, the second of those was an hour of encoding to make it
/// match the first. See [`stated`].
fn scan(v: &VideoInfo) -> Option<String> {
    if v.field_order == 0 {
        return None;
    }
    if !v.interlaced() {
        return Some("progressive".into());
    }
    if v.top_field_first() {
        Some("interlaced, top field first".into())
    } else {
        Some("interlaced, bottom field first".into())
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn video() -> VideoInfo {
        VideoInfo {
            chosen_by_size: false,
            among_sizes: false,
            stream_index: 0,
            codec: "h264".into(),
            width: 1920,
            height: 1080,
            frame_rate: 30000.0 / 1001.0,
            base_rate: 30000.0 / 1001.0,
            has_b_frames: 2,
            time_base: 1.0 / 90_000.0,
            sample_aspect_ratio: 1.0,
            framing: crate::bitstream::NalFraming::AnnexB,
            shape: PictureShape {
                pix_fmt: ff::ffi::AVPixelFormat::AV_PIX_FMT_YUV420P as i32,
                primaries: ff::ffi::AVColorPrimaries::AVCOL_PRI_BT709 as i32,
                transfer: ff::ffi::AVColorTransferCharacteristic::AVCOL_TRC_BT709 as i32,
                matrix: ff::ffi::AVColorSpace::AVCOL_SPC_BT709 as i32,
                range: 0,
                turn: Default::default(),
            },
            pulldown: false,
            variable_rate: false,
            closest: 0.0,
            field_order: 0,
            bit_rate: Some(17_000_000.0),
            vc1: None,
            field_shape: None,
        }
    }

    fn sound() -> AudioInfo {
        AudioInfo {
            stream_index: 1,
            pid: 0x111,
            language: None,
            codec: "aac".into(),
            sample_rate: 48_000,
            channels: 2,
            bits: 16,
            time_base: 1.0 / 90_000.0,
            bit_rate: Some(192_000),
            said: None,
        }
    }

    /// A clip compared with itself has nothing to answer for, which is what
    /// lets a list of recordings off one recorder join by copying.
    #[test]
    fn the_same_shape_matches() {
        assert!(video_mismatches(&video(), &video()).is_empty());
        assert!(sound_mismatches(&[sound()], &[sound()]).is_empty());
    }

    fn record(id: ff::codec::Id, extra: &[u8], align: i32, bit_rate: i64) -> SoundRecord {
        let mut params = ff::codec::Parameters::new();
        // SAFETY: the parameters are this test's own, and free the record
        // with themselves; it is padded as libav asks.
        unsafe {
            let p = params.as_mut_ptr();
            (*p).codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_AUDIO;
            (*p).codec_id = id.into();
            (*p).block_align = align;
            (*p).bit_rate = bit_rate;
            let buf = ff::ffi::av_mallocz(extra.len() + 64) as *mut u8;
            std::ptr::copy_nonoverlapping(extra.as_ptr(), buf, extra.len());
            (*p).extradata = buf;
            (*p).extradata_size = extra.len() as i32;
        }
        SoundRecord::read(&params).unwrap()
    }

    /// Vorbis is told apart by its setup and its block sizes, in either form
    /// the record comes in, and not by its tags.
    #[test]
    fn a_vorbis_clip_of_another_setup_is_unlike() {
        let first = |blocks: u8| {
            let mut id = vec![0u8; 30];
            id[28] = blocks;
            id
        };
        let laced = |blocks: u8, tags: &[u8], setup: &[u8]| {
            let mut out = vec![2, 30];
            out.extend(std::iter::repeat_n(255u8, tags.len() / 255));
            out.push((tags.len() % 255) as u8);
            out.extend(first(blocks));
            out.extend(tags);
            out.extend(setup);
            record(ff::codec::Id::VORBIS, &out, 0, 0)
        };
        let counted = |blocks: u8, tags: &[u8], setup: &[u8]| {
            let mut out = Vec::new();
            for part in [&first(blocks)[..], tags, setup] {
                out.extend((part.len() as u16).to_be_bytes());
                out.extend(part);
            }
            record(ff::codec::Id::VORBIS, &out, 0, 0)
        };
        let master = laced(0xb8, &[7; 600], b"books of q3");
        assert!(laced(0xb8, &[1; 12], b"books of q3").reads_under(&master));
        assert!(counted(0xb8, &[1; 12], b"books of q3").reads_under(&master));
        assert!(!laced(0xb8, &[7; 600], b"books of q5").reads_under(&master));
        assert!(!laced(0xa9, &[7; 600], b"books of q3").reads_under(&master));
    }

    /// Lossless sound by its depth; FLAC of shorter blocks than the record
    /// promises is read, and of longer ones is not.
    #[test]
    fn lossless_sound_of_another_depth_is_unlike() {
        let flac = |bits: u8, block: u16| {
            let mut info = vec![0u8; 34];
            info[2..4].copy_from_slice(&block.to_be_bytes());
            info[12] = 0x02 | (bits - 1) >> 4;
            info[13] = (bits - 1) << 4;
            record(ff::codec::Id::FLAC, &info, 0, 0)
        };
        assert_eq!(flac(24, 4096), SoundRecord::Flac { bits: 24, block: 4096 });
        assert!(flac(16, 4096).reads_under(&flac(16, 4096)));
        assert!(flac(16, 1152).reads_under(&flac(16, 4096)));
        assert!(!flac(16, 4096).reads_under(&flac(16, 1152)));
        assert!(!flac(24, 4096).reads_under(&flac(16, 4096)));

        let alac = |bits: u8, average: u8| {
            let mut atom = vec![0u8; 36];
            atom[12..16].copy_from_slice(&4096u32.to_be_bytes());
            atom[17] = bits;
            atom[21] = 2;
            atom[31] = average;
            record(ff::codec::Id::ALAC, &atom, 0, 0)
        };
        assert!(alac(16, 9).reads_under(&alac(16, 200)));
        assert!(!alac(24, 9).reads_under(&alac(16, 9)));
        let wma = |rate: i64, align: i32| {
            record(ff::codec::Id::WMAV2, &[0, 0, 0, 0, 1, 0, 0, 0, 0, 0], align, rate)
        };
        assert!(wma(128_000, 2973).reads_under(&wma(128_000, 2973)));
        assert!(!wma(64_000, 1487).reads_under(&wma(128_000, 2973)));

        // WMA Lossless states an average for its bit rate.
        let lossless = |bits: u8, rate: i64| {
            let mut extra = [0u8; 18];
            extra[0] = bits;
            extra[2] = 3;
            record(ff::codec::Id::WMALOSSLESS, &extra, 13_375, rate)
        };
        assert!(lossless(16, 701_000).reads_under(&lossless(16, 655_000)));
        assert!(!lossless(24, 701_000).reads_under(&lossless(16, 701_000)));
    }

    /// AAC by what the frames are decoded as, not by how the config spells
    /// it; and a broadcast's ADTS, which says nothing here, matches.
    #[test]
    fn aac_is_compared_by_its_core() {
        let aac = |extra: &[u8]| record(ff::codec::Id::AAC, extra, 0, 0);
        // LC 48 kHz stereo: bare, and with "no SBR" said after it.
        let lc = aac(&[0x11, 0x90]);
        assert!(aac(&[0x11, 0x90, 0x56, 0xe5, 0x00]).reads_under(&lc));
        // HE-AAC on a 24 kHz core: said last, not said, said first.
        let he = aac(&[0x13, 0x10, 0x56, 0xe5, 0x98]);
        assert!(!he.reads_under(&lc));
        assert!(aac(&[0x13, 0x10]).reads_under(&he));
        assert!(aac(&[0x2b, 0x11, 0x88, 0x00]).reads_under(&he));
        // 960 samples a frame.
        assert!(!aac(&[0x11, 0x94]).reads_under(&lc));
        assert!(aac(&[]).reads_under(&lc));
        assert!(lc.reads_under(&aac(&[])));
    }

    /// AAC that lays its channels out in its config, by the layout and not
    /// by the writer's name after it.
    #[test]
    fn a_layout_in_the_config_is_compared_without_its_comment() {
        // What FFmpeg writes for 2.1 (object type 2, 48 kHz, configuration
        // 0): a front pair and a low-frequency element, and its version.
        let made_by = |comment: &[u8], front: &str| {
            // Object, rate, channels; the three flags; tag, profile, rate;
            // the counts of the elements; no mixdowns; the elements.
            let said = [
                "00010", "0011", "0000", "000", "0000", "01", "0011", "0001", "0000", "0000", "01",
                "000", "0000", "000", front, "0000",
            ]
            .concat();
            let mut out: Vec<u8> = said
                .as_bytes()
                .chunks(8)
                .map(|b| b.iter().fold(0, |v, &c| v << 1 | (c - b'0')) << (8 - b.len()))
                .collect();
            out.push(comment.len() as u8);
            out.extend(comment);
            record(ff::codec::Id::AAC, &out, 0, 0)
        };
        let ours = made_by(b"Lavc61.19.101", "10000");
        assert!(made_by(b"Lavc60.3.100", "10000").reads_under(&ours));
        assert!(!made_by(b"Lavc61.19.101", "10001").reads_under(&ours));
    }

    /// Opus by its gain and channel map, not by the samples it skips.
    #[test]
    fn opus_of_another_gain_is_unlike() {
        let opus = |skip: u8, gain: u8, tail: &[u8]| {
            let mut head = b"OpusHead\x01\x02".to_vec();
            head.extend([skip, 1, 0x80, 0xbb, 0, 0, 0, gain]);
            head.extend(tail);
            record(ff::codec::Id::OPUS, &head, 0, 0)
        };
        let plain = opus(0x38, 0, &[0]);
        assert!(opus(0, 0, &[0]).reads_under(&plain));
        assert!(opus(0x38, 0, &[1, 1, 1, 0, 1]).reads_under(&plain));
        assert!(!opus(0x38, 3, &[0]).reads_under(&plain));
        assert!(!opus(0x38, 0, &[1, 2, 0, 0, 1]).reads_under(&plain));
    }

    /// 29.97 and 30 are not the same rate, and the tolerance that lets a
    /// decimal through must not let this through.
    #[test]
    fn drop_frame_is_not_thirty() {
        let mut theirs = video();
        theirs.frame_rate = 30.0;
        theirs.base_rate = 30.0;
        let found = video_mismatches(&video(), &theirs);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].what, What::Rate);
        assert_eq!((found[0].master.as_str(), found[0].theirs.as_str()), ("29.97", "30"));
    }

    /// Two progressive streams that disagree about a field order neither of
    /// them has are the same shape of picture.
    #[test]
    fn a_field_order_without_fields_says_nothing() {
        let mut theirs = video();
        theirs.field_order = 1;
        assert!(video_mismatches(&video(), &theirs).is_empty());
    }

    /// ...and a recording that does not say which way its fields run is not
    /// a recording that disagrees with one that does. libavformat leaves the
    /// field order unknown where the pictures it probed did not settle it,
    /// which is the same broadcast on a week when the recorder began a second
    /// later. See `stated`.
    #[test]
    fn an_unstated_field_order_is_not_a_difference() {
        let mut master = video();
        master.field_order = 2;
        let mut theirs = video();
        theirs.field_order = 0;
        assert!(video_mismatches(&master, &theirs).is_empty());
        assert!(video_mismatches(&theirs, &master).is_empty());
    }

    /// The same for the colour, one field at a time: a recording that states
    /// two of the three and leaves the matrix unspecified is the same colour
    /// as one that states all three.
    #[test]
    fn an_unspecified_colour_is_not_a_difference() {
        let mut theirs = video();
        theirs.shape.matrix = ff::ffi::AVColorSpace::AVCOL_SPC_UNSPECIFIED as i32;
        assert!(video_mismatches(&video(), &theirs).is_empty());
        theirs.shape.primaries = ff::ffi::AVColorPrimaries::AVCOL_PRI_UNSPECIFIED as i32;
        theirs.shape.transfer =
            ff::ffi::AVColorTransferCharacteristic::AVCOL_TRC_UNSPECIFIED as i32;
        assert!(video_mismatches(&video(), &theirs).is_empty());
    }

    /// A colour that is *stated* and differs is still a difference. Two
    /// recordings whose pictures mean different things by the same numbers
    /// look like pictures from two cameras, because that is what they are.
    #[test]
    fn a_stated_colour_that_differs_is_a_difference() {
        let mut theirs = video();
        theirs.shape.matrix = ff::ffi::AVColorSpace::AVCOL_SPC_BT470BG as i32;
        let found = video_mismatches(&video(), &theirs);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].what, What::Colour);
    }

    /// An unstated matrix is read by size, as the cut converts and a player
    /// shows it: high definition is BT.709, so a 720p clip that states
    /// nothing is not the colour of a 720p master stating BT.601, in either
    /// direction -- and still is the colour of one stating BT.709.
    #[test]
    fn an_unstated_matrix_is_read_by_size() {
        let mut master = video();
        (master.width, master.height) = (1280, 720);
        master.shape.matrix = ff::ffi::AVColorSpace::AVCOL_SPC_SMPTE170M as i32;
        let mut theirs = master.clone();
        theirs.shape.matrix = ff::ffi::AVColorSpace::AVCOL_SPC_UNSPECIFIED as i32;
        let found = video_mismatches(&master, &theirs);
        assert_eq!(found.iter().map(|m| m.what).collect::<Vec<_>>(), vec![What::Colour]);
        assert!(fit_of(&found, 1, 1).video);
        assert_eq!(video_mismatches(&theirs, &master).len(), 1);
        master.shape.matrix = ff::ffi::AVColorSpace::AVCOL_SPC_BT709 as i32;
        assert!(video_mismatches(&master, &theirs).is_empty());
        // Standard definition reads BT.601, which BT.470BG is.
        let mut sd = video();
        (sd.width, sd.height) = (720, 480);
        sd.shape.matrix = ff::ffi::AVColorSpace::AVCOL_SPC_BT470BG as i32;
        let mut silent = sd.clone();
        silent.shape.matrix = ff::ffi::AVColorSpace::AVCOL_SPC_UNSPECIFIED as i32;
        assert!(video_mismatches(&sd, &silent).is_empty());
        sd.shape.matrix = ff::ffi::AVColorSpace::AVCOL_SPC_BT709 as i32;
        assert_eq!(video_mismatches(&sd, &silent).len(), 1);
    }

    /// Two clips off one phone are one rate, whatever their averages: the
    /// master's pictures vary, so its timeline is divided finely and the
    /// clip's pictures are placed by their own times. Not onto a constant
    /// master, whose timeline is its own rate's fields; and not where the
    /// declared rates differ.
    #[test]
    fn a_variable_master_compares_the_authored_rate() {
        let phone = |average: f64, variable: bool| {
            let mut v = video();
            (v.frame_rate, v.base_rate, v.variable_rate) = (average, 60.0, variable);
            v
        };
        assert!(video_mismatches(&phone(56.59, true), &phone(58.26, true)).is_empty());
        assert!(video_mismatches(&phone(56.59, true), &phone(60.0, false)).is_empty());
        let found = video_mismatches(&phone(59.98, false), &phone(56.59, true));
        assert_eq!(found.iter().map(|m| m.what).collect::<Vec<_>>(), vec![What::Rate]);
        let mut thirty = phone(29.5, true);
        thirty.base_rate = 30.0;
        assert_eq!(video_mismatches(&phone(56.59, true), &thirty).len(), 1);
        // Matroska's clock turned over is no authored rate.
        let (mut a, mut b) = (phone(23.9, true), phone(29.9, true));
        (a.base_rate, b.base_rate) = (1000.0, 1000.0);
        assert_eq!(video_mismatches(&a, &b).len(), 1);
    }

    /// And a recording that never stated a pixel aspect ratio is not one
    /// that claims square pixels.
    #[test]
    fn an_unstated_aspect_is_not_a_difference() {
        let mut master = video();
        master.sample_aspect_ratio = 4.0 / 3.0;
        let mut theirs = video();
        theirs.sample_aspect_ratio = 0.0;
        assert!(video_mismatches(&master, &theirs).is_empty());
        assert!(video_mismatches(&theirs, &master).is_empty());
    }

    /// Two clips off one phone, one held upright and one sideways, are one
    /// size and one codec and not one shape: the file states one turn. A
    /// clip turned as the master is, is copied beside it.
    #[test]
    fn a_turn_that_differs_is_a_difference() {
        let upright = crate::blend::Turn::quarter(1);
        let mut master = video();
        let mut theirs = video();
        theirs.shape.turn = upright;
        for (m, t) in [(&master, &theirs), (&theirs, &master)] {
            let found = video_mismatches(m, t);
            assert_eq!(found.iter().map(|m| m.what).collect::<Vec<_>>(), vec![What::Turn]);
            assert!(fit_of(&found, 1, 1).video);
        }
        assert_eq!(video_mismatches(&master, &theirs)[0].describe(), "rotation: 0° vs 90°");
        master.shape.turn = upright;
        assert!(video_mismatches(&master, &theirs).is_empty());
    }

    /// A scan read one way on one recording and the other way on the next is
    /// reported and costs nothing: no stream states it, and the pictures
    /// carry their own flags whatever the container was read as saying. See
    /// `costs_pictures`.
    #[test]
    fn a_scan_is_said_and_not_re_encoded() {
        let mut master = video();
        master.field_order = 2;
        let mut theirs = video();
        theirs.field_order = 1;
        let found = video_mismatches(&master, &theirs);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].what, What::Scan);
        assert!(!fit_of(&found, 1, 1).video);
        assert!(!fit_of(&found, 1, 1).anything());
    }

    /// ...and it does not hide a difference beside it. A recording of another
    /// size is written afresh whatever its scan was read as.
    #[test]
    fn a_scan_beside_a_real_difference_still_costs() {
        let mut master = video();
        master.field_order = 2;
        let mut theirs = video();
        theirs.field_order = 1;
        theirs.width = 1440;
        let found = video_mismatches(&master, &theirs);
        assert_eq!(found.len(), 2);
        assert!(fit_of(&found, 1, 1).video);
    }

    /// A track the clip does not have is not a track that can be written
    /// afresh -- but the difference is still reported, because the output
    /// declares a track that carries a gap there.
    #[test]
    fn a_missing_track_is_said_and_not_re_encoded() {
        let found = of_parts(&video(), &[sound(), sound()], &video(), &[sound()]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].what, What::SoundTracks);
        assert_eq!(fit_of(&found, 2, 1).audio, vec![false, false]);
    }

    /// A clip whose sound is in another codec has that one track written
    /// afresh, and its pictures left alone.
    #[test]
    fn one_track_in_another_codec_costs_one_track() {
        let mut theirs = sound();
        theirs.codec = "ac3".into();
        let found = of_parts(&video(), &[sound()], &video(), &[theirs]);
        let f = fit_of(&found, 1, 1);
        assert!(!f.video);
        assert_eq!(f.audio, vec![true]);
    }

    /// Ten bits and eight are two shapes of picture, whatever else the two
    /// recordings have in common -- and the difference is named the way
    /// libavutil names it, since that is what a person would look up.
    #[test]
    fn bit_depth_is_a_shape() {
        let mut theirs = video();
        theirs.shape.pix_fmt = ff::ffi::AVPixelFormat::AV_PIX_FMT_YUV420P10LE as i32;
        let found = video_mismatches(&video(), &theirs);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].what, What::Pixels);
        assert_eq!(
            (found[0].master.as_str(), found[0].theirs.as_str()),
            ("yuv420p", "yuv420p10le")
        );
    }

    /// Colour fields libavutil has no name for -- a recording is free to
    /// state them -- are said as the numbers they are.
    #[test]
    fn a_colour_with_no_name_is_its_number() {
        let mut theirs = video();
        theirs.shape.primaries = 13;
        theirs.shape.transfer = 200;
        let found = video_mismatches(&video(), &theirs);
        let colour = found.iter().find(|m| m.what == What::Colour).expect("colour");
        assert!(colour.theirs.starts_with("13/200/"), "{}", colour.theirs);
    }
}
