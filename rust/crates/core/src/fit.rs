//! What a disc holds, and what has to come off for a night's cuts to fit it.
//!
//! A list of cuts is written onto one disc or it is not, and the answer is
//! wanted **before** the writing starts rather than after four hours of it.
//! So this works the size out from what the recordings already say about
//! themselves -- how many bits a second their pictures take, measured while
//! they were indexed, and how many their sound takes -- and from how much of
//! each of them is being kept.
//!
//! What comes out is one number: the share of their own size the pictures
//! must be written back at for the disc to close. That share is the same for
//! every recording in the list, which is the point of it. Each recording's
//! own encoder decided how to spend its bits; giving the busy one a harder
//! time than the quiet one because it happens to be longer would undo that
//! for no reason. See [`crate::cut::CutOptions::video_share`].

use ffmpeg_next as ff;

use crate::Source;

/// A disc, and what it holds.
#[derive(Clone, Copy, Debug)]
pub struct Disc {
    pub name: &'static str,
    pub bytes: u64,
}

/// The discs a recorder or a burner writes. The single and dual layer are
/// what almost everything is; the two above them are BDXL, which many drives
/// and most players cannot read.
pub const DISCS: &[Disc] = &[
    Disc {
        name: "BD-R/RE 25GB",
        bytes: 25_025_314_816,
    },
    Disc {
        name: "BD-R/RE DL 50GB",
        bytes: 50_050_629_632,
    },
    Disc {
        name: "BD-R XL 100GB",
        bytes: 100_103_356_416,
    },
    Disc {
        name: "BD-R XL 128GB",
        bytes: 128_001_769_472,
    },
];

/// What a disc of `capacity` bytes holds of a disc of recordings, where
/// the image is `overwritable` -- laid out as a recorder formats a BD-RE
/// ([`crate::udfw::overwritable_room`]) -- or not.
///
/// A read-only image, and a folder with no image at all, are priced at the
/// disc's own size as they always were. An overwritable one is a BD-RE as a
/// recorder formats it, whatever the disc was named: 24.12 GB of files on a
/// single layer, 48.34 GB on a dual -- and no more on a BDXL, which no
/// recorder writes that way, so an image past the dual layer is refused
/// (`udfw`). Priced at "25GB", a list between 24.12 and 24.78 GB was said to
/// fit and came out a dual-layer image the burner refuses for the disc.
///
/// A size given in bytes is a dual layer's where the dual-layer image fits
/// in it (48,440,016,896 bytes or more), not only from the "50GB" disc up:
/// a medium of 49 GB takes that image, and was priced as a single layer.
pub fn holds(capacity: u64, overwritable: bool) -> u64 {
    if !overwritable {
        return capacity;
    }
    let [single, dual] = crate::udfw::overwritable_room();
    if capacity >= crate::udfw::overwritable_size()[1] {
        dual
    } else {
        capacity.min(single)
    }
}

/// How much of a disc to leave alone.
///
/// The estimate below is an estimate: [`Profile`] prices each kept stretch
/// from the bytes between its entry points, but the pictures re-encoded at
/// the ends of every range are not priced, and the transrater can write a
/// little more than the share it was asked for. A disc that turns out a
/// hundred megabytes too large is four hours of writing and a coaster, so the
/// default keeps a little back.
pub const MARGIN: f64 = 0.01;

/// What the disc's own files cost, beyond the streams.
///
/// Measured on the reference discs: a fifty-minute recording's clip index is
/// 28 kB, its playlist 1.6 kB, and the disc's own list of them a few hundred
/// bytes. The index is a table of entry points, so it grows with the length
/// rather than with the size.
fn disc_files(seconds: f64) -> u64 {
    // Saturating, as in [`estimate_at`]: a length out of the window can be
    // anything, and the cast alone already stops at `u64::MAX`.
    ((seconds * 10.0) as u64).saturating_add(4_096)
}

/// And what the stream is padded out to.
///
/// A recorder stops a stream on a 196,608-byte boundary and this program does
/// the same, so a clip costs up to that much more than its contents. Half of
/// it, on average, and the average is what an estimate wants.
const PADDING: u64 = 98_304;

/// What the disc as a whole costs before any recording is on it: the
/// directories, the image's own descriptors, and the room a burner wants.
const DISC_FLOOR: u64 = 1_048_576;

/// What one cut is expected to come to on a disc.
#[derive(Clone, Copy, Debug, Default)]
pub struct Estimate {
    /// How much of the recording is being kept.
    pub seconds: f64,
    /// What it comes to written as it is: pictures, sound, the tables that
    /// describe them and the framing a disc puts round them.
    pub bytes: u64,
    /// Of which the pictures. The only part that can be made smaller.
    pub video_bytes: u64,
    /// Whether the pictures *can* be made smaller -- which is to say whether
    /// they are MPEG-2. See [`crate::cut::CutOptions::video_share`].
    pub can_shrink: bool,
}

/// Where the cut is going, which decides what the framing round it costs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Going {
    /// Onto a disc, where every packet carries four more bytes saying when
    /// it arrived.
    Disc,
    /// Into a file, where it does not.
    File,
}

/// How much of a recording a list of kept ranges keeps.
pub fn kept_seconds(keeps: &[(f64, f64)]) -> f64 {
    keeps.iter().map(|(a, b)| (b - a).max(0.0)).sum()
}

/// What a recording costs per second, and whether any of it can be given
/// back.
///
/// Read off a recording once and carried about afterwards. The list window
/// works out what a disc would hold every time a range moves, and neither
/// number changes when one does -- so the recording is not opened again to
/// ask.
#[derive(Clone, Copy, Debug, Default)]
pub struct Rates {
    /// Bits a second the pictures take.
    pub video: f64,
    /// Bits a second the sound takes, all tracks together.
    pub audio: f64,
    /// Whether the pictures can be written back smaller. See
    /// [`crate::cut::CutOptions::video_share`].
    pub can_shrink: bool,
}

/// What a recording costs per second.
///
/// Both rates are measured rather than declared: a transport stream states a
/// bit rate for almost nothing it carries, and the one number in its own
/// header is the multiplex's rather than the programme's.
pub fn rates(src: &Source) -> Rates {
    let audio = src.audios.iter().map(audio_rate).sum();
    Rates {
        // The pictures, as counted when the recording was indexed. Where that
        // count is missing -- a container's own seek table says nothing of
        // it -- the file's own rate stands in, less what the sound takes.
        video: src
            .video
            .bit_rate
            .filter(|r| r.is_finite() && *r > 0.0)
            .map(|r| r * written_scale(src))
            .unwrap_or_else(|| uncounted(file_rate(src), audio, src.on_a_ts)),
        audio,
        can_shrink: crate::cut::shrinkable(src),
    }
}

/// The recording's tracks, each stating what it is priced at where it
/// states nothing itself and what its codec is worth says nothing either.
///
/// **Lossless sound is not carried at a rate a codec is worth.** TrueHD and
/// DTS-HD state none, and by [`worth`] are 64 kbit/s a channel and the DTS
/// core's rate: an MPEG-2 Blu-ray's 5.1 TrueHD was priced at 384 kbit/s for
/// the 1.5 to 5 Mbit/s it is, and what was fitted to a disc came out 10 to
/// 17% larger than the disc. Where the pictures were counted, what such tracks take is what
/// the file holds beyond everything else in it: never under the codec's
/// figure, nor over the samples themselves.
///
/// For what goes into a transport stream. Any other file is priced as one
/// that is, which is more than its sound takes, and is held to the
/// recording's own rate besides.
pub fn priced(src: &Source) -> Vec<crate::AudioInfo> {
    let mut tracks = src.audios.clone();
    let silent = |a: &crate::AudioInfo| lossless(&a.codec) && a.bit_rate.is_none_or(|r| r == 0);
    if !tracks.iter().any(silent) {
        return tracks;
    }
    let counted = src.video.bit_rate.filter(|r| r.is_finite() && *r > 0.0);
    let (pictures, sound) = if src.on_a_ts { (TS_FRAMING, 1.1) } else { (1.0, 1.0) };
    // A disc's packets carry four bytes more, which `Profile` knows by.
    let packets = if on_a_disc(src) { 192.0 / 188.0 } else { 1.0 };
    let said: f64 = tracks.iter().filter(|a| !silent(a)).map(audio_rate).sum();
    // Over the pictures' own span, as the index counted them, where they
    // begin well after the sound ([`crate::index::walk`]).
    let first = src.points.first().map_or(0.0, |p| p.time);
    let late = if first > (src.duration / 20.0).max(1.0) { first } else { 0.0 };
    let counted = counted.map(|v| if late > 0.0 { v * (src.duration - late).max(0.0) / src.duration } else { v });
    let left = counted
        .map(|v| (file_rate(src) / packets - v * written_scale(src) * pictures) / sound - said);
    share_out(&mut tracks, silent, left);
    tracks
}

/// `left` bits a second over the tracks `silent` picks, by what their samples
/// weigh. A track keeps its own price where nothing is known.
fn share_out(
    tracks: &mut [crate::AudioInfo],
    silent: impl Fn(&crate::AudioInfo) -> bool,
    left: Option<f64>,
) {
    let samples = |a: &crate::AudioInfo| {
        f64::from(a.sample_rate) * f64::from(a.channels) * f64::from(a.bits.max(16))
    };
    let all: f64 = tracks.iter().filter(|a| silent(a)).map(samples).sum();
    let Some(left) = left.filter(|l| l.is_finite() && all > 0.0) else {
        return;
    };
    for a in tracks.iter_mut().filter(|a| silent(a)) {
        let most = samples(a);
        let rate = (left * most / all).min(most).max(audio_rate(a));
        a.bit_rate = Some(rate as usize);
    }
}

/// Codecs that keep every sample, whose rate is the material's. DTS states
/// its rate where it is only the core.
fn lossless(codec: &str) -> bool {
    matches!(codec, "truehd" | "mlp" | "dts" | "flac" | "alac" | "wavpack" | "tta" | "ape" | "tak")
}

/// Whether the recording is in a disc's packets of 192 bytes.
fn on_a_disc(src: &Source) -> bool {
    let name = src.input.file.to_string_lossy().to_ascii_lowercase();
    src.on_a_ts && (src.input.range.is_some() || name.ends_with(".m2ts") || name.ends_with(".mts"))
}

/// What the pictures take of a file whose pictures were never counted.
///
/// A tenth off for everything else is what it comes to in a transport
/// stream, whose packets take most of that tenth. An `.mp4` or a `.mov` has
/// next to no framing, and a tenth is far from what its sound is: MPEG-2 at
/// 6 Mbit/s beside 64 kbit/s of AAC was priced 6% low, and a disc fitted to
/// it came out 3 to 4% larger than the disc; beside 1.5 Mbit/s of linear PCM
/// the pictures were priced high and pressed for nothing. So there it is the
/// sound's own rate that comes off -- and no more than half the file, where
/// lossless sound that states no rate is priced as its samples.
fn uncounted(file: f64, audio: f64, on_a_ts: bool) -> f64 {
    if on_a_ts {
        file * 0.9
    } else {
        (file - audio).max(file * 0.5)
    }
}

/// What a sound track costs, where the container did not say what it costs.
///
/// Two ways to arrive here and they want opposite answers. Linear PCM states
/// no rate because it does not need one: it is the samples themselves, and
/// what they weigh is arithmetic on the three numbers beside them. Everything
/// else has had its rate taken away rather than never had one -- a recording
/// whose opening belongs to the programme before it carries that programme's
/// sound in its header, and what the container said about it is dropped
/// rather than believed (see [`crate::scan_with`]).
///
/// Sizing a compressed track with the PCM arithmetic puts 1.5 Mbit/s against
/// a track carried at a quarter of that. On the six broadcast recordings
/// measured here four had their opening dropped that way, and the estimate
/// came out 14% over on each of them: eight percent of a disc handed back for
/// nothing. So what a codec is worth at this many channels stands in
/// instead, which is what a re-encode of the track would spend.
///
/// **An AAC track's stated rate is not always a statement.** ADTS and LATM
/// frames carry no rate, so what libav states for one on a transport stream
/// is the average of the few frames its probe read -- and where those were
/// the quiet opening of a recording, it is a fraction of the track's: 29
/// kbit/s for a recorder title's stereo track carried at 190. Priced at that,
/// a 300 s cut fitted to 400 MB came out 8.5 MB past the price on the sound
/// alone. So a stated AAC rate below half of what the codec is worth at
/// that many channels is taken for that and not believed.
///
/// Only there: an MP4 or a Matroska file states what the track holds, and
/// AAC-LC at 64 kbit/s or HE-AAC at 48 is common and true -- distrusted
/// everywhere, an MPEG-2 cut with a 64k stereo and a 40k mono track fitted
/// to 30 MB came to 26.0 MB at 51% where 57% had made 28.9, and the window
/// priced the track at three times its rate. What libav read off frames is
/// told by the clock: a program or transport stream counts in 90 kHz, an
/// MP4's sound in its own samples and Matroska in milliseconds. LATM is
/// carried in nothing else. (A transport stream really carried that low is
/// still priced high: none of 35 broadcast services states one; a recording
/// that opens quiet does.)
pub fn audio_rate(a: &crate::AudioInfo) -> f64 {
    let derived = worth(a);
    let unlikely = if probed(a) { derived / 2 } else { 0 };
    if let Some(stated) = a.bit_rate.filter(|r| *r > 0 && *r >= unlikely) {
        return stated as f64;
    }
    if derived > 0 {
        return derived as f64;
    }
    f64::from(a.sample_rate) * f64::from(a.channels) * f64::from(a.bits.max(16))
}

/// What a track's codec is ordinarily carried at, at its channels.
pub(crate) fn worth(a: &crate::AudioInfo) -> usize {
    codec_named(&a.codec).map_or(0, |id| crate::cut::derived_bit_rate(id, a.channels))
}

/// The codec a track's name says it is.
///
/// Not by the decoder's name alone: libav's for DTS is "dca". A stereo track
/// turned into DTS was priced at its own 192 kbit/s for the 768 it is written
/// at, and a DTS-HD track, which states no rate, at its samples: 6.9 Mbit/s
/// for the 2 of one measured here, and an MPEG-2 recording with it was
/// refused a disc it fits on with its pictures at three quarters.
fn codec_named(name: &str) -> Option<ff::codec::Id> {
    match name {
        "dts" => Some(ff::codec::Id::DTS),
        name => ff::decoder::find_by_name(name).map(|c| c.id()),
    }
}

/// Whether a track's rate is one libav read off its first few frames, which
/// is what it states for AAC on a 90 kHz clock. See [`audio_rate`].
fn probed(a: &crate::AudioInfo) -> bool {
    a.codec == "aac_latm" || (a.codec.starts_with("aac") && (a.time_base * 90_000.0 - 1.0).abs() < 1e-6)
}

/// The rate a track states, for what is written of it afresh.
///
/// Not one read off a silent opening: a recording asked to have its whole
/// track encoded again had it written at those first frames' rate, 20 kbit/s
/// for its 190. Told by a sixth of what the codec is worth -- 32 kbit/s in
/// stereo -- where [`audio_rate`] asks for half: a price too high costs a
/// little of a disc, while a stream honestly carried at 64 kbit/s, or HE-AAC
/// at 48, is to have its seams written as it is.
pub(crate) fn stated_rate(a: &crate::AudioInfo) -> Option<usize> {
    let unlikely = if probed(a) { worth(a) / 6 } else { 0 };
    a.bit_rate.filter(|&r| r > 0 && r >= unlikely)
}

/// What the sound will be written as, where a command line asked for it to
/// be written differently from how it came.
///
/// Each field is `None` (or [`crate::cut::AudioCodec::Source`]) for "as the
/// recording has it".
#[derive(Clone, Debug, Default)]
pub struct SoundAsked {
    pub codec: crate::cut::AudioCodec,
    pub channels: Option<u16>,
    pub sample_rate: Option<u32>,
    pub bits: Option<u8>,
    pub bit_rate: Option<usize>,
    /// Whether the whole track is asked to be written again. Without it a
    /// bit rate is what the few frames at a seam are written at, and the
    /// track is copied.
    pub reencode: bool,
    /// Stream indices left out of the cut.
    pub dropped: Vec<usize>,
    /// Whether the cut is going into a transport stream, where linear PCM
    /// is carried in pairs of channels.
    pub to_ts: bool,
}

/// [`rates`], with the sound counted as it will be written rather than as it
/// came in: a track left out costs nothing, and one re-encoded costs what
/// the encoder spends. The window does the same sum for its disc gauge
/// (`soundRate` in `app.js`); `--fit` asked the recording, and a cut to
/// linear PCM came out a gigabyte and more past the disc it was fitted to.
pub fn rates_as_written(src: &Source, asked: &SoundAsked) -> Rates {
    let mut r = rates(src);
    let tracks = if asked.to_ts { priced(src) } else { src.audios.clone() };
    r.audio = tracks
        .iter()
        .filter(|a| !asked.dropped.contains(&a.stream_index))
        .map(|a| written_rate(a, asked))
        .sum();
    r
}

fn written_rate(a: &crate::AudioInfo, asked: &SoundAsked) -> f64 {
    use crate::cut::AudioCodec;
    let target = match asked.codec {
        AudioCodec::Source => a.codec.as_str(),
        c => c.as_str(),
    };
    let pcm = target == "lpcm" || target.starts_with("pcm_");
    // Lossless sound is carried through frame by frame unless another codec
    // was named for it -- see `plan_audio`.
    let whole = matches!(a.codec.as_str(), "dts" | "truehd" | "mlp") && target == a.codec;
    let channels = asked.channels.unwrap_or(a.channels);
    let rewritten = !whole
        && (target != a.codec
            || channels != a.channels
            || asked.sample_rate.is_some_and(|r| r != a.sample_rate)
            || asked.reencode && asked.bit_rate.is_some()
            || (pcm && asked.bits.is_some_and(|b| b != a.bits)));
    if !rewritten {
        // A DVD's linear PCM goes into a transport stream as Blu-ray's
        // (`carriage` in `cut`), which holds its channels in pairs and its
        // samples at 16 or 24 bits. What the DVD states is its own: a mono
        // track 768 kbit/s written as 1536, 20 bits written as 24. Priced at
        // the DVD's figure, a mono title fitted onto a disc came out 10% past
        // it. A track already Blu-ray's states the padded figure itself.
        if asked.to_ts && a.codec == "pcm_dvd" && a.channels > 0 && a.sample_rate > 0 {
            let bits = if a.bits > 16 { 24 } else { 16 };
            let paid = u32::from(a.channels) + u32::from(a.channels % 2);
            return f64::from(a.sample_rate) * f64::from(paid) * f64::from(bits);
        }
        // Asked to be written again and at no rate named: the same codec at
        // its own rate, and not under the stereo figure where it states none.
        if asked.reencode && !whole && !pcm {
            return at_its_own(a);
        }
        return audio_rate(a);
    }
    if pcm {
        let rate = asked.sample_rate.unwrap_or(a.sample_rate);
        // Blu-ray's has no rate under 48 kHz: 32 kHz sound turned into it was
        // priced at two thirds of what is written, and came out past the goal.
        let rate = if asked.to_ts { crate::audio::writable_rate(ff::codec::Id::PCM_BLURAY, rate) } else { rate };
        let bits = asked.bits.unwrap_or(a.bits).max(16);
        // In u32: the count is the container's, and 65535 is a u16.
        let paid = u32::from(channels) + if asked.to_ts { u32::from(channels % 2) } else { 0 };
        return f64::from(rate) * f64::from(paid) * f64::from(bits);
    }
    let id = codec_named(target);
    let ordinary = id.map_or(0, |id| crate::cut::derived_bit_rate(id, channels));
    if let Some(b) = asked.bit_rate {
        // One the encoder will not open at is written at what the codec is
        // ordinarily carried at (`plan_audio`): DTS asked for at 64 kbit/s.
        let opens = |b: usize| {
            let rate = asked.sample_rate.unwrap_or(a.sample_rate);
            id.is_none_or(|id| crate::audio::opens_at(id, crate::audio::writable_rate(id, rate), channels, b))
        };
        return if b < ordinary && !opens(b) && opens(ordinary) { ordinary as f64 } else { b as f64 };
    }
    if target != a.codec {
        return if id.is_some() { ordinary as f64 } else { audio_rate(a) };
    }
    // The recording's own codec, folded: its figure comes down with the
    // channels, as the cut takes it down.
    let own = at_its_own(a);
    if a.channels > 0 && channels != a.channels {
        (own * f64::from(channels) / f64::from(a.channels)).max(128_000.0)
    } else {
        own
    }
}

/// What a track costs written again in its own codec. One that states no rate
/// is not written under the stereo figure, mono included (`plan_audio`).
fn at_its_own(a: &crate::AudioInfo) -> f64 {
    match stated_rate(a) {
        None if worth(a) > 0 => audio_rate(a).max(192_000.0),
        _ => audio_rate(a),
    }
}

/// What a cut of this recording is expected to come to.
pub fn estimate(src: &Source, keeps: &[(f64, f64)], going: Going) -> Estimate {
    let seconds = if keeps.is_empty() {
        src.duration
    } else {
        kept_seconds(keeps)
    };
    let busier = if keeps.is_empty() {
        0.0
    } else {
        Profile::of(src).busier(keeps)
    };
    let mut rates = rates(src);
    if going == Going::Disc {
        rates.audio = priced(src).iter().map(audio_rate).sum();
    }
    let mut out = estimate_kept(rates, seconds, busier, going);
    // **A cut into a file carries things a disc has no room for**, and the
    // largest of them by far is the data broadcast: the pages behind the blue
    // button are between a hundredth and a fifth of what a broadcast spends,
    // and nothing measured them. So for a file the recording's own rate
    // stands in for the sum of its parts -- it is the honest witness to
    // everything the recording carries, including what was never counted --
    // wherever it is the larger of the two.
    if going == Going::File {
        let whole = (file_rate(src) / 8.0 * seconds + busier * TS_FRAMING).max(0.0) as u64;
        out.bytes = out.bytes.max(whole);
    }
    out
}

/// The same, for a recording whose rates are already known.
pub fn estimate_at(rates: Rates, seconds: f64, going: Going) -> Estimate {
    estimate_kept(rates, seconds, 0.0, going)
}

/// [`estimate_at`], with the pictures of the stretches kept `busier` than the
/// recording's average by that many bytes ([`Profile::busier`]; less than
/// nought for stretches quieter than it).
pub fn estimate_kept(rates: Rates, seconds: f64, busier: f64, going: Going) -> Estimate {
    let (video_rate, audio_rate) = (rates.video.max(0.0), rates.audio.max(0.0));
    // A file's packets are 188 bytes where a disc's are 192, and everything
    // else about the framing is the same.
    let (framing, sound, extras) = match going {
        Going::Disc => (FRAMING, SOUND_FRAMING, disc_files(seconds).saturating_add(PADDING)),
        Going::File => (FRAMING * 188.0 / 192.0, FILE_SOUND_FRAMING, 0),
    };
    let busier = if busier.is_finite() { busier } else { 0.0 };
    let video_es = (video_rate / 8.0 * seconds + busier).max(0.0);
    let audio_es = audio_rate / 8.0 * seconds;
    let video_bytes = (video_es * framing) as u64;
    let streams = video_es * framing + audio_es * sound;
    // The tables: by the second on a disc, whose own are sent at a fixed
    // rate ([`DISC_TABLES`]); as a share of the rest in a file, which
    // carries the recording's own at the recording's rate.
    let whole = match going {
        Going::Disc => streams + DISC_TABLES * seconds.max(0.0),
        Going::File => streams * TABLES,
    };
    // Saturating: a float past the end of a u64 casts to u64::MAX, and the
    // numbers here come from the window (`disc_room`) as well as from a file.
    let bytes = (whole as u64).saturating_add(extras);
    Estimate {
        seconds,
        bytes,
        video_bytes,
        can_shrink: rates.can_shrink,
    }
}

/// Where a recording's bytes lie along its clock: the byte each entry point
/// starts at, against its time.
///
/// **The rates above are an average over the whole recording, and a cut keeps
/// part of it.** A cut of its busiest minutes is dearer per second than that
/// average, and priced at the average it came out larger than the disc it was
/// fitted to: thirty seconds of a broadcast in two pieces, 6% over the price,
/// so a 20 MB disc came to 21 MB; four minutes of another, 1.7% over, past
/// [`MARGIN`]. The index already knows where in the file every entry point
/// is, and the bytes between two of them are what the copy carries for that
/// stretch -- so the stretches kept are priced from those, the difference from
/// the average put on the pictures, which are what moves (the sound and the
/// tables go out at the same rate whatever the pictures are doing).
///
/// Only pairs of neighbouring points whose bytes go forward count: a title
/// read out of several files starts each over, and a point with no byte says
/// nothing. Clock no pair covers -- before the first point, after the last,
/// an index with no bytes at all -- is priced at the average, as before.
#[derive(Clone, Debug, Default)]
pub struct Profile {
    /// Neighbouring entry points as (from, to, bytes between): time in
    /// order, on the clock the kept ranges are given in.
    pairs: Vec<(f64, f64, f64)>,
    /// Bytes a second over all of them.
    average: f64,
    /// What a byte of the pictures' own takes of the file: its packets'
    /// framing. The difference from the average is in the file's bytes and
    /// is wanted in the pictures'.
    framing: f64,
}

impl Profile {
    /// Read off the entry points of a recording.
    pub fn of(src: &Source) -> Profile {
        let framing = if !src.on_a_ts {
            1.0
        } else if on_a_disc(src) {
            // A disc's packets are 192 bytes, as written.
            FRAMING
        } else {
            TS_FRAMING
        };
        let at: Vec<(f64, f64)> = src
            .points
            .iter()
            .filter(|p| p.pos >= 0 && p.time.is_finite())
            .map(|p| (p.time, p.pos as f64))
            .collect();
        Profile::from_points(&at, framing)
    }

    fn from_points(at: &[(f64, f64)], framing: f64) -> Profile {
        let mut pairs: Vec<(f64, f64, f64)> = at
            .windows(2)
            .filter_map(|w| {
                let ((t0, p0), (t1, p1)) = (w[0], w[1]);
                (t1 > t0 && p1 >= p0).then_some((t0, t1, p1 - p0))
            })
            .collect();
        // In order and apart, which is what [`Profile::busier`] looks them
        // up by: a clock that runs over itself (two files on the same one)
        // keeps the first of what overlaps.
        pairs.sort_by(|x, y| x.0.total_cmp(&y.0));
        let mut reach = f64::NEG_INFINITY;
        pairs.retain(|&(t0, t1, _)| {
            let apart = t0 >= reach;
            if apart {
                reach = t1;
            }
            apart
        });
        let (clock, bytes) = pairs
            .iter()
            .fold((0.0, 0.0), |(c, b), &(t0, t1, n)| (c + (t1 - t0), b + n));
        // Too little of it to say anything about an average: nothing.
        if clock < 10.0 || bytes <= 0.0 {
            return Profile::default();
        }
        Profile {
            pairs,
            average: bytes / clock,
            framing,
        }
    }

    /// How many bytes of pictures `keeps` hold beyond what the average says
    /// they do (less than nought where they hold fewer). Nought where nothing
    /// is known.
    pub fn busier(&self, keeps: &[(f64, f64)]) -> f64 {
        if self.pairs.is_empty() {
            return 0.0;
        }
        let mut over = 0.0;
        for &(a, b) in keeps {
            // Nothing for a range that runs backwards, or is not a number.
            if b.partial_cmp(&a) != Some(std::cmp::Ordering::Greater) {
                continue;
            }
            // The first pair that ends past `a`: they are in time order and
            // do not overlap.
            let from = self.pairs.partition_point(|&(_, t1, _)| t1 <= a);
            for &(t0, t1, n) in &self.pairs[from..] {
                if t0 >= b {
                    break;
                }
                let held = b.min(t1) - a.max(t0);
                if held > 0.0 {
                    over += held * (n / (t1 - t0) - self.average);
                }
            }
        }
        over / self.framing
    }
}

/// What the framing round the pictures costs.
///
/// A coded picture is carried in transport packets of 188 bytes, of which 184
/// are payload; a Blu-ray puts four more in front of every packet to say when
/// it arrived; and each picture takes a PES header and leaves its last packet
/// part empty. The first of those is 192/184 and the rest is measured: on the
/// reference disc, a stream whose pictures come to 1.58 MB a second takes
/// 1.67 MB a second of packets.
const FRAMING: f64 = 1.056;

/// [`FRAMING`] in a file's 188-byte packets, where a disc's are 192.
pub const TS_FRAMING: f64 = FRAMING * 188.0 / 192.0;

/// And round the sound, which fares worse.
///
/// A sound frame is a fiftieth of the size of a picture, so the PES header
/// and the part-empty packet at the end of each PES are a larger share of
/// it. On a disc the muxer gathers frames into a PES up to 2930 bytes, and
/// what that comes to was counted on cuts written with `--bdav`: AC-3 at
/// 448k 1.071 and at 192k 1.084, MP2 1.083, AAC 1.07-1.11 (broadcast
/// recordings of six stations, and 1.13 against the rate libav states for
/// the track) -- and linear PCM, sent in a PES every 5 ms, 1.195. This is
/// the largest of those. It was 1.4, more than any of them pays: a DVD
/// title with linear PCM was priced 5% of the disc over what it came to,
/// and `--fit` and the window's fitting left that much of the disc empty.
const SOUND_FRAMING: f64 = 1.2;

/// [`SOUND_FRAMING`] in a file, where every sound frame goes out in a PES of
/// its own: MP2 1.224 and AAC 1.14 counted on `.ts` cuts. Left at the
/// figure it has had (1.4 in 192-byte packets), as a file is also held to
/// the recording's own rate (see [`estimate`]).
const FILE_SOUND_FRAMING: f64 = 1.4 * 188.0 / 192.0;

/// And what the recording's own account of itself costs on top, in a file:
/// the tables that describe the streams. A `.ts` cut carries the broadcast's
/// own as the broadcast sent them, and [`estimate`] holds a file to the
/// recording's own rate besides.
const TABLES: f64 = 1.007;

/// What a disc's tables cost, in bytes a second.
///
/// **A disc's are sent at a rate of their own, not as a share of the
/// pictures.** The list of programmes and the map go out every frame
/// (`pat_period` in `cut.rs`), the clock in a packet of its own on 0x1001
/// (`si::graft`), and a partial stream's SIT, its SDT and the odd empty
/// packet besides -- whatever the pictures are doing, so the fewer bytes
/// `--fit` leaves the pictures, the larger a share of the disc the tables
/// are. Priced as 0.7% of the content, they came to 1.4% of a recorder
/// title cut to 300 s at 75% (5.5 MB against 3.7 priced), and a run fitted
/// to 400 MB came out over it. Counted on three cuts written to a disc: a
/// broadcast recorder title 99 packets a second (PAT, PMT and clock 30
/// each, SIT 5), a broadcast `.ts` 104 (SIT 11), a DVD title with linear
/// PCM 103 (no clock packet, but the map 50 times a second, between sound
/// packets as often as that). 104 packets of 192 bytes.
const DISC_TABLES: f64 = 104.0 * 192.0;

/// The file's own rate, for a recording whose pictures were never counted.
fn file_rate(src: &Source) -> f64 {
    let bytes = match &src.input.range {
        Some(r) => r.len,
        // The file on disk rather than the name the recording is known by:
        // the two differ for a `file:` name, whose metadata is nothing.
        None => std::fs::metadata(&src.input.file).map(|m| m.len()).unwrap_or(0),
    };
    if src.duration <= 0.0 || bytes == 0 {
        return 0.0;
    }
    bytes as f64 * 8.0 / src.duration * written_scale(src)
}

/// How much more a second of the recording that is written costs than a
/// second of its clock.
///
/// **Both rates are an average over the clock, and the clock has stretches
/// no cut writes** ([`Source::unwritten`]): at a recorder's seam, from where
/// one stretch stops to the first entry point of the next. Mostly a few
/// pictures; on one recorder title measured here 18.9 s of clock holding 14
/// of them. The bytes were spread over the whole clock, the seconds kept (the
/// list's `keepsOf`, the planner's ranges) are counted around those
/// stretches, and their product came out short by the share of the clock
/// they take -- 0.7% on that title, most of [`MARGIN`]. 1 for every
/// recording without seams.
pub(crate) fn written_scale(src: &Source) -> f64 {
    clock_per_written(src.duration, &thin_stretches(src))
}

/// [`Source::unwritten`], less what of it the file holds at its full rate.
///
/// **A recorder's unwritten clock is nearly empty; the tail of a recording
/// joined onto an overlapping one is not.** Two reservations of one channel
/// whose margins overlapped, joined end to end, carry the minutes they share
/// twice, and the one before the join is cut short by them (`ends` ahead of
/// `time`, see [`crate::restamp::Restamp::seams`]): that tail is on the clock
/// and in the bytes at the rate of everything round it, so the bytes over the
/// clock are already the rate of what is written. Counted as a recorder's
/// stretch it put the price up by the whole clock over the rest -- a real
/// 8.6 s overlap in two minutes, 8% -- and `--fit` / 収める left that much of
/// the disc empty. What lies after `time`, up to the first picture the
/// recording after the join can be cut from, is counted as it always was.
fn thin_stretches(src: &Source) -> Vec<(f64, f64)> {
    let holes = src.unwritten();
    if src.input.found_joined().is_none() || !src.joins.iter().any(|s| s.ends < s.time) {
        return holes;
    }
    let eps = src.video.frame_duration() / 2.0;
    holes
        .into_iter()
        .filter_map(|(from, to)| {
            // The seam this stretch belongs to: the one whose overlap it opens
            // with. A stretch of no seam's overlap is kept whole.
            let from = src
                .joins
                .iter()
                .find(|s| s.ends < s.time && (s.ends.min(s.time) - from).abs() <= 1e-9)
                .map_or(from, |s| from.max(s.time));
            (to - from > eps).then_some((from, to))
        })
        .collect()
}

/// [`written_scale`] from the length of the clock and its unwritten
/// stretches.
fn clock_per_written(duration: f64, holes: &[(f64, f64)]) -> f64 {
    if duration.is_nan() || duration <= 0.0 {
        return 1.0;
    }
    // Once each, where two stretches overlap: a seam whose next stretch has
    // no entry point of its own runs its stretch on past the seam after it,
    // and that clock was counted twice.
    let mut spans: Vec<(f64, f64)> = holes
        .iter()
        .map(|&(a, b)| (a.max(0.0), b.min(duration)))
        .filter(|&(a, b)| b > a)
        .collect();
    spans.sort_by(|x, y| x.0.total_cmp(&y.0));
    let (mut held, mut reach) = (0.0, 0.0f64);
    for (a, b) in spans {
        let a = a.max(reach);
        if b > a {
            held += b - a;
        }
        reach = reach.max(b);
    }
    let written = duration - held;
    if held > 0.0 && written > 0.0 {
        duration / written
    } else {
        1.0
    }
}

/// What a list of cuts comes to against a disc.
#[derive(Clone, Copy, Debug, Default)]
pub struct Fit {
    /// What they come to written as they are.
    pub bytes: u64,
    /// Of which the pictures.
    pub video_bytes: u64,
    /// The disc, and how much of it is being kept back.
    pub capacity: u64,
    pub usable: u64,
    /// What share of their own size the pictures have to be written at. 1.0
    /// where the list already fits.
    pub share: f64,
    /// Whether it fits as it is.
    pub fits: bool,
    /// Whether it can be made to fit at all. A list whose pictures cannot be
    /// made smaller -- or whose sound alone is larger than the disc -- cannot.
    pub reachable: bool,
}

/// The least a picture may be asked to come to.
///
/// Below about here the pictures stop being a smaller version of themselves.
/// A list that cannot fit without going under this is a list that wants a
/// larger disc or one fewer recording on it, and saying so is more use than
/// writing four hours of mush.
pub const FLOOR: f64 = 0.35;

/// What the disc in a folder already holds, in bytes: everything under its
/// `BDAV` ([`crate::bdav::root`]), counted as it stands. Nothing where there
/// is no disc there yet or it cannot be read.
///
/// **A disc written into a folder that already holds one is added to** (see
/// [`crate::bdav::prepare`]), so the room a run has is the disc less this --
/// the list alone priced against the whole disc said "fits" on the fourth
/// night of a week's disc, and the disc came out larger than the one it was
/// meant for. It is what the window's after-run check measures as well, so
/// the two say the same thing about the same disc. Passed to [`fit`] as
/// `capacity - already_on`: the margin is kept back from what the estimate
/// is made for, which is the new recordings; what is already written is a
/// measured size, not an estimate.
pub fn already_on(at: &std::path::Path) -> u64 {
    fn under(at: &std::path::Path) -> u64 {
        let Ok(entries) = std::fs::read_dir(at) else {
            return 0;
        };
        entries
            .flatten()
            .map(|e| match e.file_type() {
                // Not through a link: the same rule the window's after-run
                // count keeps, and a link to a folder of its own is a loop.
                Ok(t) if t.is_dir() => under(&e.path()),
                _ => e.metadata().map(|m| m.len()).unwrap_or(0),
            })
            .fold(0u64, u64::saturating_add)
    }
    under(&crate::bdav::root(at))
}

/// Work out what has to come off.
pub fn fit(estimates: &[Estimate], capacity: u64, margin: f64) -> Fit {
    let bytes: u64 = estimates
        .iter()
        .fold(DISC_FLOOR, |sum, e| sum.saturating_add(e.bytes));
    // Only the pictures of the recordings that have pictures this can rewrite.
    // A recording in H.264 on the same disc still takes its own room; it
    // simply cannot be asked for any of it back.
    let video_bytes: u64 = estimates
        .iter()
        .filter(|e| e.can_shrink)
        .fold(0u64, |sum, e| sum.saturating_add(e.video_bytes));
    let usable = (capacity as f64 * (1.0 - margin.clamp(0.0, 0.5))) as u64;
    if bytes <= usable {
        return Fit {
            bytes,
            video_bytes,
            capacity,
            usable,
            share: 1.0,
            fits: true,
            reachable: true,
        };
    }
    // What is left for the pictures once everything that cannot move has had
    // its room.
    let fixed = bytes.saturating_sub(video_bytes);
    let room = usable.saturating_sub(fixed) as f64;
    let share = if video_bytes == 0 {
        0.0
    } else {
        room / video_bytes as f64
    };
    Fit {
        bytes,
        video_bytes,
        capacity,
        usable,
        share: share.clamp(0.0, 1.0),
        fits: false,
        reachable: share >= FLOOR,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(codec: &str, channels: u16, bit_rate: Option<usize>) -> crate::AudioInfo {
        crate::AudioInfo {
            stream_index: 1,
            pid: 0x1100,
            language: None,
            codec: codec.into(),
            sample_rate: 48_000,
            channels,
            bits: 16,
            time_base: 1.0 / 90_000.0,
            bit_rate,
            said: None,
        }
    }

    #[test]
    fn a_track_that_states_its_rate_is_taken_at_its_word() {
        assert_eq!(audio_rate(&track("aac", 2, Some(178_000))), 178_000.0);
    }

    /// The case that cost a disc: a recording whose opening belongs to the
    /// programme before it has its stated rate dropped, and the arithmetic
    /// that sizes linear PCM then charged an AAC track 1.5 Mbit/s.
    #[test]
    fn a_compressed_track_with_no_rate_is_not_sized_as_pcm() {
        let pcm_arithmetic = 48_000.0 * 2.0 * 16.0;
        let r = audio_rate(&track("aac", 2, None));
        assert!(r < pcm_arithmetic / 4.0, "{r} is PCM arithmetic, not AAC");
        assert_eq!(r, 192_000.0);
    }

    #[test]
    fn linear_pcm_is_still_its_own_samples() {
        assert_eq!(
            audio_rate(&track("pcm_bluray", 2, None)),
            48_000.0 * 2.0 * 16.0
        );
    }

    /// The probe's average over a quiet opening: a fraction of the track.
    #[test]
    fn an_aac_rate_read_off_a_quiet_opening_is_not_believed() {
        assert_eq!(audio_rate(&track("aac", 2, Some(29_021))), 192_000.0);
        assert_eq!(audio_rate(&track("aac", 2, Some(96_000))), 96_000.0);
        assert_eq!(audio_rate(&track("aac", 6, Some(150_000))), 384_000.0);
        // A frame that says its own rate says it truly.
        assert_eq!(audio_rate(&track("ac3", 2, Some(64_000))), 64_000.0);
        // And so does an MP4 (the sound's own samples) or Matroska
        // (milliseconds): AAC-LC at 64k and HE-AAC at 48 are common there.
        let mut mp4 = track("aac", 2, Some(64_000));
        mp4.time_base = 1.0 / 48_000.0;
        assert_eq!(audio_rate(&mp4), 64_000.0);
        let mut mkv = track("aac", 2, Some(48_000));
        mkv.time_base = 1.0 / 1_000.0;
        assert_eq!(audio_rate(&mkv), 48_000.0);
        // LATM is only ever in a transport stream.
        assert_eq!(audio_rate(&track("aac_latm", 2, Some(30_000))), 192_000.0);
    }

    /// TrueHD states no rate: what the file holds beyond the rest is its.
    #[test]
    fn lossless_sound_takes_what_the_file_has_left() {
        let silent = |a: &crate::AudioInfo| lossless(&a.codec) && a.bit_rate.is_none();
        let mut t = [track("truehd", 6, None), track("ac3", 6, Some(448_000)), track("truehd", 2, None)];
        share_out(&mut t, silent, Some(4_000_000.0));
        assert_eq!(t[0].bit_rate, Some(3_000_000));
        assert_eq!(t[1].bit_rate, Some(448_000));
        assert_eq!(t[2].bit_rate, Some(1_000_000));
        // No more than its samples, no less than it was priced at, and as it
        // was where nothing is known.
        for (left, want) in [(Some(9e6), Some(4_608_000)), (Some(-1e6), Some(384_000)), (None, None)] {
            let mut t = [track("truehd", 6, None)];
            share_out(&mut t, silent, left);
            assert_eq!(t[0].bit_rate, want);
        }
        // DTS-HD is no less than its core, and not all of its samples.
        assert_eq!(audio_rate(&track("dts", 6, None)), 1_536_000.0);
        for (left, want) in [(2e6, 2_000_000), (1e6, 1_536_000)] {
            let mut t = [track("dts", 6, None)];
            share_out(&mut t, silent, Some(left));
            assert_eq!(t[0].bit_rate, Some(want));
        }
    }

    /// What is written afresh follows a low rate and not a silent opening's.
    #[test]
    fn a_silent_openings_rate_is_not_written_at() {
        for (codec, channels, rate, believed) in [
            ("aac", 2, 4_964, false),
            ("aac", 2, 29_021, false),
            ("aac", 2, 48_000, true),
            ("aac", 2, 64_000, true),
            ("aac_latm", 6, 30_000, false),
            ("ac3", 2, 32_000, true),
            ("aac", 2, 0, false),
        ] {
            assert_eq!(stated_rate(&track(codec, channels, Some(rate))), believed.then_some(rate), "{codec} {rate}");
        }
        let mut mp4 = track("aac", 2, Some(2_000));
        mp4.time_base = 1.0 / 48_000.0;
        assert_eq!(stated_rate(&mp4), Some(2_000));
    }

    /// Pictures nobody counted: an `.mp4`'s are the file less its sound, a
    /// transport stream's the tenth less they have been.
    #[test]
    fn uncounted_pictures_are_the_file_less_its_sound() {
        assert_eq!(uncounted(6.08e6, 64e3, false), 6.016e6);
        assert_eq!(uncounted(7.5e6, 1.536e6, false), 5.964e6);
        // Sound priced over what it can be takes half at the most.
        assert_eq!(uncounted(6e6, 6.9e6, false), 3e6);
        assert_eq!(uncounted(10e6, 200e3, true), 9e6);
        assert_eq!(uncounted(0.0, 192e3, false), 0.0);
    }

    /// Mono that states no rate, written afresh, is written at 192 kbit/s.
    #[test]
    fn mono_written_afresh_is_priced_at_what_it_is_written_at() {
        let at = SoundAsked { sample_rate: Some(44_100), ..SoundAsked::default() };
        assert_eq!(written_rate(&track("aac", 1, None), &at), 192_000.0);
        assert_eq!(written_rate(&track("aac", 1, None), &SoundAsked::default()), 96_000.0);
        assert_eq!(written_rate(&track("aac", 1, Some(64_000)), &at), 64_000.0);
        assert_eq!(written_rate(&track("aac", 6, None), &at), 384_000.0);
        // And where nothing but writing it again was asked for.
        let again = SoundAsked { reencode: true, ..SoundAsked::default() };
        assert_eq!(written_rate(&track("aac", 1, None), &again), 192_000.0);
        assert_eq!(written_rate(&track("aac", 1, Some(64_000)), &again), 64_000.0);
    }

    /// Linear PCM into a transport stream at a rate Blu-ray's has.
    #[test]
    fn linear_pcm_is_priced_at_the_rate_it_is_written_at() {
        let lpcm = |to_ts, sample_rate| SoundAsked { codec: crate::cut::AudioCodec::Lpcm, to_ts, sample_rate, ..SoundAsked::default() };
        let own = track("aac", 2, Some(192_000));
        assert_eq!(written_rate(&own, &lpcm(true, Some(32_000))), 1_536_000.0);
        assert_eq!(written_rate(&own, &lpcm(true, Some(96_000))), 3_072_000.0);
        assert_eq!(written_rate(&own, &lpcm(false, Some(32_000))), 1_024_000.0);
    }

    /// DTS at what it is written at, also where the rate named is one its
    /// encoder does not take.
    #[test]
    fn sound_turned_into_dts_is_priced_as_dts() {
        let own = track("ac3", 2, Some(192_000));
        let dts = |bit_rate| SoundAsked { codec: crate::cut::AudioCodec::Dts, bit_rate, ..SoundAsked::default() };
        assert_eq!(written_rate(&own, &dts(None)), 768_000.0);
        assert_eq!(written_rate(&own, &dts(Some(64_000))), 768_000.0);
        assert_eq!(written_rate(&own, &dts(Some(1_000_000))), 1_000_000.0);
        assert_eq!(written_rate(&track("ac3", 6, Some(448_000)), &dts(None)), 1_536_000.0);
        // DTS is carried as it is, also where it is named and a rate with it.
        let again = SoundAsked { reencode: true, ..dts(Some(768_000)) };
        assert_eq!(written_rate(&track("dts", 6, Some(1_536_000)), &again), 1_536_000.0);
    }

    /// A bit rate alone changes the frames at a seam, not what the track
    /// weighs: priced at it, 5.1 AC-3 at 448 kbit/s and `--audio-bitrate 64k`
    /// came out 16% over the size named.
    #[test]
    fn a_bit_rate_counts_where_the_track_is_written_again() {
        let mut at = SoundAsked { bit_rate: Some(64_000), ..SoundAsked::default() };
        let own = track("ac3", 6, Some(448_000));
        assert_eq!(written_rate(&own, &at), 448_000.0);
        assert_eq!(written_rate(&track("aac", 6, Some(448_000)), &SoundAsked { codec: crate::cut::AudioCodec::Ac3, ..at.clone() }), 64_000.0);
        at.reencode = true;
        assert_eq!(written_rate(&own, &at), 64_000.0);
    }

    /// A rate of nought is a container saying it does not know, which is the
    /// same as saying nothing.
    #[test]
    fn a_stated_nought_is_not_a_rate() {
        assert_eq!(audio_rate(&track("aac", 1, Some(0))), 96_000.0);
    }

    /// A DVD's LPCM copied into a transport stream is Blu-ray's: channels
    /// in pairs, 16 or 24 bits. Into a file it stays what the DVD states.
    #[test]
    fn dvd_lpcm_into_a_transport_stream_is_priced_as_written() {
        let ts = SoundAsked { to_ts: true, ..SoundAsked::default() };
        let file = SoundAsked::default();
        let mono = track("pcm_dvd", 1, Some(768_000));
        assert_eq!(written_rate(&mono, &ts), 1_536_000.0);
        assert_eq!(written_rate(&mono, &file), 768_000.0);
        let stereo = track("pcm_dvd", 2, Some(1_536_000));
        assert_eq!(written_rate(&stereo, &ts), 1_536_000.0);
        let mut twenty = track("pcm_dvd", 2, Some(1_920_000));
        twenty.bits = 24;
        assert_eq!(written_rate(&twenty, &ts), 2_304_000.0);
        // Blu-ray's own states the padded figure already.
        let bd = track("pcm_bluray", 1, Some(1_536_000));
        assert_eq!(written_rate(&bd, &ts), 1_536_000.0);
    }

    /// A recorder's title of 2752 s whose seams hold 19.4 s of clock with
    /// (near enough) no pictures in it: its bytes were measured over the
    /// whole clock and are written in the rest of it, 0.7% more a second.
    #[test]
    fn the_clock_no_cut_writes_does_not_thin_the_rate() {
        let holes = [(1641.19, 1641.26), (1968.66, 1987.56), (2284.65, 2285.04)];
        let k = clock_per_written(2752.4, &holes);
        assert!((k - 2752.4 / (2752.4 - 19.36)).abs() < 1e-9, "{k}");
        assert_eq!(clock_per_written(2752.4, &[]), 1.0);
        // A stretch past the end counts only as far as the end; one past
        // it, or a clock of nothing, changes nothing.
        assert!((clock_per_written(100.0, &[(90.0, 120.0)]) - 100.0 / 90.0).abs() < 1e-12);
        assert_eq!(clock_per_written(100.0, &[(150.0, 160.0)]), 1.0);
        assert_eq!(clock_per_written(0.0, &holes), 1.0);
        assert_eq!(clock_per_written(10.0, &[(0.0, 10.0)]), 1.0);
        // Two stretches over the same clock count it once.
        let k = clock_per_written(100.0, &[(10.0, 30.0), (20.0, 40.0), (25.0, 26.0)]);
        assert!((k - 100.0 / 70.0).abs() < 1e-12, "{k}");
    }

    /// A recording of 100 s at 1 MB a second, but for 10 s at 3 MB.
    fn busy_middle() -> Profile {
        let mut at = Vec::new();
        let mut pos = 0.0;
        for k in 0..=100 {
            let t = k as f64;
            at.push((t, pos));
            pos += if (40.0..50.0).contains(&t) { 3e6 } else { 1e6 };
        }
        Profile::from_points(&at, 1.0)
    }

    #[test]
    fn a_busy_stretch_is_priced_from_its_own_bytes() {
        let p = busy_middle();
        let average = 120e6 / 100.0;
        // The busy ten seconds hold 30 MB, against 12 at the average.
        assert!((p.busier(&[(40.0, 50.0)]) - (30e6 - 10.0 * average)).abs() < 1.0);
        // A quiet stretch is cheaper than the average.
        assert!((p.busier(&[(0.0, 10.0)]) - (10e6 - 10.0 * average)).abs() < 1.0);
        // Half a pair counts half its bytes; the whole recording is the
        // average and nothing else.
        assert!((p.busier(&[(45.5, 46.0)]) - (1.5e6 - 0.5 * average)).abs() < 1.0);
        assert!(p.busier(&[(0.0, 100.0)]).abs() < 1.0);
        // Clock no pair covers is the average.
        assert!(p.busier(&[(100.0, 200.0), (-5.0, 0.0)]).abs() < 1e-9);
        // Two ranges add up.
        let two = p.busier(&[(40.0, 45.0), (45.0, 50.0)]);
        assert!((two - p.busier(&[(40.0, 50.0)])).abs() < 1.0);
    }

    #[test]
    fn bytes_that_go_back_or_are_missing_say_nothing() {
        // A title in two files, each counted from nought.
        let at = [(0.0, 0.0), (10.0, 10e6), (20.0, 20e6), (30.0, 5e6), (40.0, 15e6)];
        let p = Profile::from_points(&at, 1.0);
        assert_eq!(p.pairs.len(), 3);
        assert!((p.average - 1e6).abs() < 1e-6);
        // Too little clock to know an average from.
        assert!(Profile::from_points(&[(0.0, 0.0), (5.0, 1e6)], 1.0).pairs.is_empty());
        assert_eq!(Profile::default().busier(&[(0.0, 10.0)]), 0.0);
    }

    #[test]
    fn the_pictures_carry_what_a_busy_stretch_costs() {
        let r = Rates {
            video: 8e6,
            audio: 0.0,
            can_shrink: true,
        };
        let plain = estimate_at(r, 10.0, Going::File);
        let busy = estimate_kept(r, 10.0, 5e6, Going::File);
        assert!(busy.video_bytes > plain.video_bytes);
        assert_eq!(estimate_kept(r, 10.0, 0.0, Going::Disc).bytes, estimate_at(r, 10.0, Going::Disc).bytes);
        // Never below nothing.
        assert_eq!(estimate_kept(r, 10.0, -1e9, Going::File).video_bytes, 0);
    }

    /// A disc's tables go out by the second: pictures written at a quarter
    /// of the rate do not take a quarter of the tables with them.
    #[test]
    fn a_discs_tables_are_paid_by_the_second() {
        let r = |video: f64| Rates {
            video,
            audio: 192_000.0,
            can_shrink: true,
        };
        let full = estimate_at(r(12e6), 300.0, Going::Disc);
        let quarter = estimate_at(r(3e6), 300.0, Going::Disc);
        let less = (full.bytes - quarter.bytes) as f64;
        let pictures = (full.video_bytes - quarter.video_bytes) as f64;
        assert!((less - pictures).abs() < 2.0, "{less} vs {pictures}");
        // Nothing but tables and the disc's own files.
        let none = estimate_at(r(0.0), 300.0, Going::Disc);
        let sound = 192_000.0 / 8.0 * 300.0 * SOUND_FRAMING;
        let left = none.bytes as f64 - sound - (disc_files(300.0) + PADDING) as f64;
        assert!((left - DISC_TABLES * 300.0).abs() < 2.0, "{left}");
        // A file keeps its share, as before.
        let file = estimate_at(r(12e6), 300.0, Going::File);
        let streams = 12e6 / 8.0 * 300.0 * FRAMING * 188.0 / 192.0
            + 192_000.0 / 8.0 * 300.0 * FILE_SOUND_FRAMING;
        assert_eq!(file.bytes, (streams * TABLES) as u64);
    }

    fn clip(bytes: u64, video: u64) -> Estimate {
        Estimate {
            seconds: 3600.0,
            bytes,
            video_bytes: video,
            can_shrink: true,
        }
    }

    #[test]
    fn a_list_that_fits_is_left_alone() {
        let f = fit(&[clip(10_000_000_000, 9_000_000_000)], DISCS[0].bytes, 0.0);
        assert!(f.fits);
        assert_eq!(f.share, 1.0);
    }

    #[test]
    fn the_share_is_what_the_pictures_have_to_give_back() {
        // Thirty gigabytes onto twenty-five, of which twenty-seven are
        // pictures: the three that are not have to stay, so the pictures have
        // to come to (25 - 3) of 27.
        let f = fit(&[clip(30_000_000_000, 27_000_000_000)], 25_000_000_000, 0.0);
        assert!(!f.fits);
        assert!(f.reachable);
        let fixed = 30_000_000_000.0 - 27_000_000_000.0 + DISC_FLOOR as f64;
        let want = (25_000_000_000.0 - fixed) / 27_000_000_000.0;
        assert!((f.share - want).abs() < 1e-6, "{} vs {want}", f.share);
    }

    #[test]
    fn an_overwritable_image_holds_what_a_recorder_lays_out() {
        assert_eq!(holds(DISCS[0].bytes, false), DISCS[0].bytes);
        assert_eq!(holds(DISCS[0].bytes, true), 24_118_755_328);
        assert_eq!(holds(DISCS[1].bytes, true), 48_338_763_776);
        assert_eq!(holds(DISCS[2].bytes, true), 48_338_763_776);
        assert_eq!(holds(30_000_000_000, true), 24_118_755_328);
        assert_eq!(holds(4_700_000_000, true), 4_700_000_000);
        assert_eq!(holds(48_440_016_896, true), 48_338_763_776);
        assert_eq!(holds(48_440_016_895, true), 24_118_755_328);
    }

    #[test]
    fn a_margin_holds_some_of_the_disc_back() {
        let tight = fit(&[clip(30_000_000_000, 27_000_000_000)], 25_000_000_000, 0.0);
        let safe = fit(&[clip(30_000_000_000, 27_000_000_000)], 25_000_000_000, 0.02);
        assert!(safe.share < tight.share);
        assert_eq!(safe.usable, 24_500_000_000);
    }

    #[test]
    fn what_cannot_be_reached_says_so() {
        // Sixty gigabytes onto twenty-five is more than the pictures can give.
        let f = fit(&[clip(60_000_000_000, 54_000_000_000)], 25_000_000_000, 0.01);
        assert!(!f.reachable);
    }

    #[test]
    fn a_recording_that_cannot_be_rewritten_still_takes_its_room() {
        let mut fixed = clip(10_000_000_000, 9_000_000_000);
        fixed.can_shrink = false;
        let f = fit(&[fixed, clip(20_000_000_000, 18_000_000_000)], 25_000_000_000, 0.0);
        // Only the second recording's pictures can give anything back, so
        // the share is worked out against those alone -- and the first
        // recording's ten gigabytes count against the disc in full.
        assert_eq!(f.video_bytes, 18_000_000_000);
        let fixed = 30_000_000_000.0 - 18_000_000_000.0 + DISC_FLOOR as f64;
        let want = (25_000_000_000.0 - fixed) / 18_000_000_000.0;
        assert!((f.share - want).abs() < 1e-6, "{} vs {want}", f.share);
    }
}
