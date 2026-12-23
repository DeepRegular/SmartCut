//! Finding the places a commercial break is likely to start or end.
//!
//! Japanese broadcasters butt commercials together in 15-second units and
//! leave a short silence at every junction. Two things separate those
//! junctions from the pauses inside a programme:
//!
//! * they are longer -- around a second, against 0.1-0.4 s for a pause in
//!   dialogue;
//! * they line up on a 15-second grid with their neighbours.
//!
//! Neither is conclusive on its own, so what comes out of here is a ranked
//! list of *candidates*, not a decision.

use anyhow::{anyhow, Result};
use ffmpeg_next as ff;
use crate::input::ReadPackets;

use crate::Source;

/// A stretch of near-silence.
#[derive(Debug, Clone, Copy)]
pub struct Silence {
    pub start: f64,
    pub end: f64,
}

impl Silence {
    pub fn centre(&self) -> f64 {
        (self.start + self.end) / 2.0
    }

    pub fn duration(&self) -> f64 {
        self.end - self.start
    }
}

/// A place worth offering as a cut point.
#[derive(Debug, Clone)]
pub struct Candidate {
    /// Middle of the silence -- where a cut would be least audible.
    pub time: f64,
    pub silence: f64,
    /// The silent stretch itself, which is where the junction may sit.
    pub start: f64,
    pub end: f64,
    /// How many junctions this one belongs to a 15-second run with. A long
    /// run is a commercial block; a lone silence is probably just a pause.
    pub run: usize,
    /// 0..1, from the run length and how long the silence is.
    pub score: f64,
}

pub struct DetectOptions {
    /// Everything quieter than this counts as silence.
    pub threshold_db: f64,
    /// Ignore anything shorter; programme pauses are brief.
    pub min_silence: f64,
    /// How far off a 15-second multiple a neighbour may sit, over and above
    /// what the silences themselves allow.
    pub grid_tolerance: f64,
    /// How full of junctions a block has to be to count as one. A run of
    /// commercials is silent at nearly every 15-second boundary, because that
    /// is what the boundaries are. A chain that only touches a few of them
    /// is dialogue that happened to pause on the beat -- and in a talkative
    /// programme the silences are already about one per fifteen seconds, so
    /// landing on the grid is no achievement at all.
    pub min_fill: f64,
    /// Ceiling on the slack the silences may contribute. A junction is timed
    /// by the middle of its silence, but the cut may be anywhere inside it,
    /// so a long silence is genuinely less certain about where the junction
    /// is -- up to a point, beyond which it is not a junction being measured
    /// but a quiet passage.
    pub grid_max_slack: f64,
    /// Whether a few seconds of missing logo counts as a break.
    ///
    /// **Off, and it has to be asked for.** A subscription channel drops its
    /// own animated ident into a programme where the terrestrial broadcast
    /// had its commercials, three to nine seconds of it, and a break that
    /// short is thrown away by [`crate::logo::LogoOptions::min_absent`]. The
    /// sound is what says one is there -- an insert is cut in, so the
    /// programme's audio stops for it.
    ///
    /// It is not asked for by default because **the same test catches a
    /// programme's own full-screen caption card**, which takes the corner
    /// just as thoroughly and which some programmes lay over silence.
    /// Nothing in the corner separates the two -- the correlation falls to
    /// nought on a card as surely as on an ident, the card carrying the logo
    /// drawn grey on black -- and the silences overlap, 0.8 to 1.0 s on a
    /// card against 1.1 to 1.5 on an ident. What thins them out is the floor
    /// on the length, and it does not clear them: over twenty episodes of
    /// one such programme, a quarter of what was left after that floor was
    /// still a caption card. See [`crate::logo::LogoOptions::min_insert`].
    pub find_inserts: bool,
}

impl Default for DetectOptions {
    fn default() -> Self {
        Self {
            threshold_db: -50.0,
            min_silence: 0.4,
            grid_tolerance: 0.15,
            grid_max_slack: 0.6,
            min_fill: 0.6,
            find_inserts: false,
        }
    }
}

/// Where the loud samples of one decoded audio frame begin and end.
///
/// Sample positions, not element indexes and not frames: a stretch of
/// silence is timed to the sample it starts on, because the frame it starts
/// in is 21 milliseconds of AAC and two thirds of a picture. Asked of the
/// whole frame it came back as "somewhere in here", and the mark the editor
/// puts at a boundary was up to a frame away from where the sound actually
/// stops -- which is what a level meter beside it shows, and what was
/// reported.
///
/// `None` where every sample is under the level. The loudest channel is what
/// answers, as it did when this was a peak: a stretch is silent when all of
/// them are.
fn loud_bounds(frame: &ff::frame::Audio, floor: f64) -> Option<(usize, usize)> {
    use ff::format::sample::Sample;
    // A frame can hold more planes than an `AVFrame` has `data` pointers:
    // eight is all there are, and a corrupt header in an off-air recording is
    // enough to ask for a ninth. Read through `plane` that is a panic rather
    // than an error, and it took the whole detection down on one recording in
    // a survey of thirty-five. Every channel is read through `extended_data`
    // instead (see [`channel`]): stopping at the eighth left the rest of a
    // 22.2 track unheard, and a stretch where only those were loud was called
    // silent.
    let planes = if frame.is_planar() { frame.planes() } else { 1 };
    // Nothing to read. `planes` is nought where the frame carries no buffer
    // at all, and asking one for its bytes is a panic rather than an error.
    if frame.planes() == 0 {
        return None;
    }
    let mut first: Option<usize> = None;
    let mut last: Option<usize> = None;
    // An interleaved frame holds every channel in plane nought, so element
    // `i` stands at sample `i / step`.
    let step = if frame.is_planar() {
        1
    } else {
        (frame.channels() as usize).max(1)
    };
    let mut take = |bounds: Option<(usize, usize)>| {
        if let Some((from, to)) = bounds {
            first = Some(first.map_or(from / step, |f: usize| f.min(from / step)));
            last = Some(last.map_or(to / step, |l: usize| l.max(to / step)));
        }
    };
    if frame.is_planar() {
        for p in 0..planes {
            // Counted in samples rather than read off `data`: an `AVFrame`
            // sets `linesize` for the first plane alone, so the second
            // channel of a planar frame reads as no bytes at all.
            take(match frame.format() {
                Sample::F32(_) => over(channel::<f32>(frame, p).iter().map(|v| v.abs() as f64), floor),
                Sample::F64(_) => over(channel::<f64>(frame, p).iter().map(|v| v.abs()), floor),
                Sample::I16(_) => over(
                    channel::<i16>(frame, p).iter().map(|v| v.unsigned_abs() as f64 / 32768.0),
                    floor,
                ),
                Sample::I32(_) => over(
                    channel::<i32>(frame, p)
                        .iter()
                        .map(|v| v.unsigned_abs() as f64 / 2147483648.0),
                    floor,
                ),
                // Unsigned, with silence at the middle of the scale. Left to
                // the arm below, a quiet 8-bit PCM track was never silent.
                Sample::U8(_) => over(
                    channel::<u8>(frame, p).iter().map(|&v| (v as f64 - 128.0).abs() / 128.0),
                    floor,
                ),
                // An unknown layout is never called silent, so the whole
                // frame reads as loud.
                _ => return Some((0, frame.samples().saturating_sub(1))),
            });
        }
    } else {
        // `plane` cannot be asked for an interleaved frame's samples: it
        // hands back `samples()` elements whatever the layout, which is one
        // channel's worth. The bytes are read instead, and `linesize` is the
        // buffer rather than what the frame holds, so the padding at the end
        // of it is left alone.
        let (width, scale) = match frame.format() {
            Sample::F32(_) => (4, 1.0),
            Sample::F64(_) => (8, 1.0),
            Sample::I16(_) => (2, 32768.0),
            Sample::I32(_) => (4, 2147483648.0),
            Sample::U8(_) => (1, 128.0),
            _ => return Some((0, frame.samples().saturating_sub(1))),
        };
        let bytes = frame.data(0);
        let held = (frame.samples() * step * width).min(bytes.len());
        let level = |c: &[u8]| -> f64 {
            match frame.format() {
                Sample::F32(_) => f32::from_ne_bytes(c.try_into().expect("width")).abs() as f64,
                Sample::F64(_) => f64::from_ne_bytes(c.try_into().expect("width")).abs(),
                Sample::I16(_) => {
                    i16::from_ne_bytes(c.try_into().expect("width")).unsigned_abs() as f64
                }
                Sample::U8(_) => (c[0] as f64 - 128.0).abs(),
                _ => i32::from_ne_bytes(c.try_into().expect("width")).unsigned_abs() as f64,
            }
        };
        take(over(
            bytes[..held].chunks_exact(width).map(|c| level(c) / scale),
            floor,
        ));
    }
    Some((first?, last?))
}

/// Channel `p` of a planar frame, `samples()` of them, whatever the count.
///
/// As `audio::channel` does it: past the eighth, a channel is in
/// `extended_data` alone. `T` has to be the frame's own sample type, which
/// each caller (here and [`crate::wave`]) matches on before asking.
pub(crate) fn channel<T>(frame: &ff::frame::Audio, p: usize) -> &[T] {
    assert!(frame.is_planar() && p < frame.planes());
    // SAFETY: a planar frame holds one `extended_data` pointer per channel,
    // each to `samples()` samples of its format, for as long as the frame is
    // borrowed. `planes()` is the channel count and is nought where there is
    // no buffer.
    unsafe {
        let data = *(*frame.as_ptr()).extended_data.add(p);
        if data.is_null() {
            return &[];
        }
        std::slice::from_raw_parts(data as *const T, frame.samples())
    }
}

/// The first and last of a run of levels that reach `floor`.
fn over(levels: impl Iterator<Item = f64>, floor: f64) -> Option<(usize, usize)> {
    let mut first: Option<usize> = None;
    let mut last: Option<usize> = None;
    for (i, v) in levels.enumerate() {
        if v >= floor {
            first.get_or_insert(i);
            last = Some(i);
        }
    }
    Some((first?, last?))
}

/// Walk the audio and note every stretch quieter than the threshold.
pub fn find_silences(src: &Source, opts: &DetectOptions) -> Result<Vec<Silence>> {
    find_silences_with(src, opts, None)
}

/// As [`find_silences`], reporting how far through the audio it has read.
pub fn find_silences_with(
    src: &Source,
    opts: &DetectOptions,
    progress: Option<Box<dyn FnMut(f64) + Send>>,
) -> Result<Vec<Silence>> {
    let found = read_sound(src, opts, false, progress)?.0;
    let holes = crate::logo::dropped(src);
    if holes.is_empty() {
        return Ok(found);
    }
    Ok(without_dropped(found, &holes, opts))
}

/// The silences less the earlier copy of an overlap two joined recordings
/// both hold, which no cut writes and the editor does not show (see
/// [`crate::logo::dropped`]): one found there was found again after the join,
/// and one that ran on into the recording after the join was two, with a mark
/// at the join. Taken out of the clock and put back, as the pictures' pass
/// does.
fn without_dropped(found: Vec<Silence>, holes: &[(f64, f64)], opts: &DetectOptions) -> Vec<Silence> {
    folded_silences(&found, holes)
        .into_iter()
        .filter(|s| s.duration() + 1e-9 >= opts.min_silence)
        .map(|s| Silence {
            start: crate::logo::unfolded(holes, s.start),
            end: crate::logo::unfolded(holes, s.end),
        })
        .collect()
}

/// The silences on the clock the kept pictures run on end to end
/// ([`crate::logo::folded`]): what lies in a dropped stretch left out, and a
/// silence that runs across one joined up.
fn folded_silences(found: &[Silence], holes: &[(f64, f64)]) -> Vec<Silence> {
    use crate::logo::folded;
    // Each silence cut by the stretches, on the folded clock: a piece that
    // stops where one begins ends where the pictures after it resume.
    let mut pieces: Vec<(f64, f64)> = Vec::new();
    for s in found {
        let mut from = s.start;
        for &(a, b) in holes.iter().chain(std::iter::once(&(f64::INFINITY, f64::INFINITY))) {
            if from >= s.end {
                break;
            }
            let upto = s.end.min(a);
            if upto > from {
                if let (Some(x), Some(y)) = (folded(holes, from), folded(holes, upto).or_else(|| folded(holes, b))) {
                    pieces.push((x, y));
                }
            }
            from = from.max(b);
        }
    }
    pieces.sort_by(|p, q| p.0.total_cmp(&q.0));
    // Where each stretch was taken out, on the folded clock. The sound of the
    // recording after a join can begin a few hundredths after its pictures,
    // so a silence that runs across one is joined over that much.
    let at: Vec<f64> = holes.iter().filter_map(|&(_, b)| folded(holes, b)).collect();
    let mut out: Vec<(f64, f64)> = Vec::new();
    for (x, y) in pieces {
        match out.last_mut() {
            Some(last)
                if x <= last.1 + 1e-6
                    || (x - last.1 <= 0.1 && at.iter().any(|&p| p >= last.1 - 1e-6 && p <= x + 1e-6)) =>
            {
                last.1 = last.1.max(y)
            }
            _ => out.push((x, y)),
        }
    }
    out.into_iter().map(|(start, end)| Silence { start, end }).collect()
}

/// [`blocks`] from the silences themselves, on a recording whose joined clock
/// holds the earlier copy of an overlap ([`crate::logo::dropped`]): read on
/// the clock the kept pictures run on, so that a break the overlap cut in two
/// is one chain of junctions rather than two that the overlap's length puts
/// off the grid -- and the seconds of it the later copy carries are not left
/// as programme. Every other recording is read exactly as [`blocks`] reads it.
pub fn blocks_in(
    src: &crate::Source,
    silences: &[Silence],
    opts: &DetectOptions,
    min_score: f64,
) -> Vec<Block> {
    let holes = crate::logo::dropped(src);
    if holes.is_empty() {
        return blocks(&candidates(silences, opts), opts, min_score);
    }
    let folded: Vec<Silence> = folded_silences(silences, &holes)
        .into_iter()
        .filter(|s| s.duration() + 1e-9 >= opts.min_silence)
        .collect();
    let mut out = blocks(&candidates(&folded, opts), opts, min_score);
    for b in &mut out {
        b.start = crate::logo::unfolded(&holes, b.start);
        b.end = crate::logo::unfolded(&holes, b.end);
    }
    out
}

/// [`blocks_from_resets`] on a recording whose joined clock holds the earlier
/// copy of an overlap, for the reason [`blocks_in`] gives: the marks in the
/// dropped stretch are left out and the rest read on the clock the kept
/// pictures run on, so the marks either side of the join stand their
/// broadcast's own 15 seconds apart.
pub fn blocks_from_resets_in(src: &crate::Source, resets: &[f64], duration: f64) -> Vec<Block> {
    resets_over(&crate::logo::dropped(src), resets, duration)
}

/// [`blocks_from_resets_in`], given the stretches.
fn resets_over(holes: &[(f64, f64)], resets: &[f64], duration: f64) -> Vec<Block> {
    if holes.is_empty() {
        return blocks_from_resets(resets, duration);
    }
    let folded: Vec<f64> = resets
        .iter()
        .filter_map(|&t| crate::logo::folded(holes, t))
        .collect();
    let less: f64 = holes.iter().map(|&(a, b)| b - a).sum();
    let mut out = blocks_from_resets(&folded, duration - less);
    for b in &mut out {
        b.start = crate::logo::unfolded(holes, b.start);
        b.end = crate::logo::unfolded(holes, b.end);
    }
    out
}

/// The sound and the caption marks, out of one read of the recording.
///
/// They were two reads, and on a share reading the recording is the whole of
/// what either of them costs: a caption stream is a few hundred kilobytes of
/// a four-gigabyte file and the sound is a few tens of megabytes, and both
/// passes went past every byte to find them. The caption stream is read
/// where the recording carries one, and what it says is handed back beside
/// the silences for the caller to prefer or to drop.
///
/// The sound is walked either way, which costs a decode that a recording
/// whose marks turn out to be good does not need. That decode is seconds and
/// the read it would otherwise have to make is minutes.
pub fn silences_and_resets(
    src: &Source,
    opts: &DetectOptions,
    progress: Option<Box<dyn FnMut(f64) + Send>>,
) -> Result<(Vec<Silence>, Result<Vec<f64>>)> {
    read_sound(src, opts, true, progress)
}

fn read_sound(
    src: &Source,
    opts: &DetectOptions,
    marks_too: bool,
    mut progress: Option<Box<dyn FnMut(f64) + Send>>,
) -> Result<(Vec<Silence>, Result<Vec<f64>>)> {
    crate::init()?;
    let audio = src
        .audio
        .as_ref()
        .ok_or_else(|| anyhow!("{} has no audio", src.path))?;
    let mut ictx = crate::input::demux(&src.input.url)?;
    // From the head as the cut and the waveform read it, sought only where
    // the open has lost some of it -- a Matroska file with a WebVTT block
    // libavformat cannot parse, whose first two seconds of sound the open's
    // look ahead threw away: a quiet stretch that began inside them was
    // marked from where the read picked up again, half a second late on the
    // file measured. See [`crate::sound::sought_at_head`]. And from the
    // cluster the sound starts in, where that is ahead of the first key
    // picture's: see [`crate::sound::sound_from_head`].
    //
    // Sought, the pictures stay switched on as well, as in
    // [`crate::wave::read_wave`]: with the sound alone, the Matroska
    // demuxer's read after the seek left out the frame stamped before the
    // first key picture (an AAC priming frame at -21 ms), and a quiet head
    // was measured from a frame late. A read that failed to say is taken as
    // sought: the pictures cost only their reading.
    let sought =
        crate::sound::sound_from_head(&mut ictx, &src.input.url, audio.stream_index).unwrap_or(true);
    // Every subtitle stream but WebVTT, which carries no reset and costs the
    // sound: a block of it libavformat cannot parse throws away the rest of
    // its cluster, so with the stream left on, a video site's Matroska file
    // lost about two seconds of sound at every cue -- half of it, read as
    // neither loud nor quiet. Switched off, its blocks are never parsed.
    let captions = if marks_too {
        crate::caption::reset_streams(&ictx)
            .into_iter()
            .filter(|&(i, _)| {
                ictx.stream(i)
                    .is_none_or(|s| s.parameters().id() != ff::codec::Id::WEBVTT)
            })
            .collect()
    } else {
        Vec::new()
    };
    // The sound and, where it is wanted, the subtitles. Everything else goes
    // by unassembled, which is most of the recording. See
    // [`crate::input::keep_only`].
    let mut keep: Vec<usize> = captions.iter().map(|(i, _)| *i).collect();
    keep.push(audio.stream_index);
    if sought {
        keep.push(src.video.stream_index);
    }
    crate::input::keep_only(&mut ictx, &keep);
    let mut marks = crate::caption::Marks::new(captions.clone());
    let params = ictx
        .stream(audio.stream_index)
        .ok_or_else(|| anyhow!("audio stream vanished"))?
        .parameters();
    // Told the time base its packets are stamped in, as the waveform's
    // decoder is ([`crate::wave`]): without it the samples a packet asks to
    // have skipped -- an MP4 edit list's AAC priming, an Opus pre-skip -- are
    // dropped while the frame keeps the packet's stamp, and every quiet
    // stretch was put 6-21 ms early, off the outline the waveform draws.
    let mut decoder = ff::codec::context::Context::from_parameters(params)?.decoder();
    if audio.time_base > 0.0 && audio.time_base.is_finite() {
        decoder.set_packet_time_base(ff::Rational::from(audio.time_base));
    }
    let mut decoder = decoder.audio()?;

    let floor = 10f64.powf(opts.threshold_db / 20.0);
    let rate = audio.sample_rate.max(1) as f64;
    let mut frame = ff::frame::Audio::empty();
    let mut out: Vec<Silence> = Vec::new();
    // Where a stretch of quiet began, which is the instant after the last
    // loud sample before it -- not the start of the first frame that
    // happened to hold none.
    let mut quiet_from: Option<f64> = None;
    // ...and the instant after the last loud sample seen at all, which is
    // what the next stretch of quiet will start at.
    let mut loud_until = 0.0;
    let mut last_end = 0.0;
    let mut told = -1.0;

    // One decoded frame: where it starts, how long it lasts and where its
    // loud samples begin and end, against the stretch of quiet running when
    // it arrived.
    let mut heard = |t: f64, rate: f64, dur: f64, bounds: Option<(usize, usize)>| {
        match bounds {
            // The sound comes back at the first loud sample, which is
            // where a stretch of quiet ends.
            Some((first, last)) => {
                if let Some(from) = quiet_from.take() {
                    out.push(Silence {
                        start: from,
                        end: t + first as f64 / rate,
                    });
                }
                loud_until = t + (last + 1) as f64 / rate;
            }
            // Nothing in this frame. A stretch already running carries
            // on; a new one began where the sound last stopped, which
            // may be part way through the frame before this one.
            None => {
                if quiet_from.is_none() {
                    quiet_from = Some(loud_until.min(t));
                }
            }
        }
        last_end = t + dur;
        if let Some(f) = progress.as_mut() {
            let done = (t / src.duration.max(1e-9)).clamp(0.0, 1.0);
            if done - told >= 0.02 {
                told = done;
                f(done);
            }
        }
    };
    // **One frame stamped out of place.** A frame whose time alone was
    // knocked ahead or back -- a bit of its PES header flipped in reception,
    // by a tenth of a second or by hours -- with the frame after it where the
    // sound carries on: taken at its stamp, a loud one ended the quiet
    // stretch running when it came at that stamp, and the editor's quiet lane
    // and the CM candidates had one silence running on for as long as the
    // stamp was knocked ahead. Each frame is held until the next one is
    // decoded, and goes down end to end where it is such a frame (see
    // [`out_of_place`]). A real gap in the sound is followed by frames that
    // carry on from the frame after it, and is left as it is.
    // Where a frame starts, its rate, how long it lasts, and its loud
    // samples' bounds.
    type Heard = (f64, f64, f64, Option<(usize, usize)>);
    let mut held: Option<Heard> = None;
    let mut ended: Option<f64> = None;
    let mut hand_on = |next: Option<f64>, held: Heard| {
        let (mut t, rate, dur, bounds) = held;
        if let Some(end) = ended.filter(|&end| out_of_place(end, t, dur, next)) {
            t = laid_at(end, dur, next);
        }
        ended = Some(t + dur);
        heard(t, rate, dur, bounds);
    };
    let mut take = |frame: &ff::frame::Audio| {
        let Some(pts) = frame.pts() else { return };
        let t = pts as f64 * audio.time_base - src.start_time;
        // The frame's own rate, which is the one its samples are counted
        // at: HE-AAC declares the core's half rate in the container and
        // decodes to the full one, and counting at the declared rate put
        // every silence's edges twice as far into its frame as they are.
        let rate = match frame.rate() {
            0 => rate,
            own => f64::from(own),
        };
        let dur = frame.samples() as f64 / rate;
        let bounds = loud_bounds(frame, floor);
        if let Some(before) = held.replace((t, rate, dur, bounds)) {
            hand_on(Some(t), before);
        }
    };
    for (stream, packet) in ictx.read_packets() {
        if stream.index() != audio.stream_index {
            marks.take(stream.index(), &packet, src);
            continue;
        }
        if decoder.send_packet(&packet).is_err() {
            continue;
        }
        while decoder.receive_frame(&mut frame).is_ok() {
            take(&frame);
        }
    }
    // Whatever a decoder is still holding is the end of the recording, and
    // a quiet tail is measured to where the sound really stops. None of the
    // decoders a recording here is likely to carry holds a frame back (AAC,
    // AC-3, E-AC-3, MP2, MP3, Opus, Vorbis, FLAC, ALAC, DTS and TrueHD were
    // tried, and gave the same tail drained or not), so this is for the one
    // that does; [`crate::blank`] drains its pictures the same way.
    if decoder.send_eof().is_ok() {
        while decoder.receive_frame(&mut frame).is_ok() {
            take(&frame);
        }
    }
    // The last frame, with nothing after it to say it is out of place.
    if let Some(last) = held.take() {
        hand_on(None, last);
    }
    if let Some(f) = progress.as_mut() {
        f(1.0);
    }
    if let Some(from) = quiet_from {
        out.push(Silence {
            start: from,
            end: last_end,
        });
    }
    // With the saved answer's hair of slack (the GUI's `flat_keep`), so a
    // stretch of exactly the minimum is not dropped fresh and kept cached.
    out.retain(|s| s.duration() + 1e-9 >= opts.min_silence);
    let resets = if captions.is_empty() {
        Err(crate::caption::NoResets.into())
    } else {
        marks.settle()
    };
    Ok((out, resets))
}

/// Whether a sound frame stamped `t`, `dur` long, is one stamped out of place
/// rather than the first after a real gap: past the end of the frame before
/// it (`ended`) by more than half itself, with the frame after it (`next`)
/// starting before its middle -- the rule `stray_stamp` in
/// [`crate::playback_audio`] keeps.
///
/// Or knocked back by more than half itself, with the frame after it carrying
/// on from where the sound had got to. Taken at its stamp, a loud one cut the
/// quiet stretch it fell in in two and the half after it began where the
/// stamp put the frame, seconds early; a quiet one that opened a stretch
/// opened it there. Two recordings joined with `cat` whose clock goes back,
/// and a recorder's seam whose sound overlaps by a frame, have the frames
/// after the join carrying on from the first of them -- one frame on by their
/// own stamps -- and stand. The last frame, with none after it, is where it
/// is stamped.
pub(crate) fn out_of_place(ended: f64, t: f64, dur: f64, next: Option<f64>) -> bool {
    next.is_some_and(|next| {
        (t - ended > dur / 2.0 + 1e-3 && next < t + dur / 2.0)
            || (ended - t > dur / 2.0 + 1e-3
                && next > ended - dur / 2.0
                && next - t > dur * 1.5 + 1e-3)
    })
}

/// Where a frame [`out_of_place`] goes down: end to end after the frame
/// before it (`ended`) -- unless the frame after it (`next`) says a real gap
/// comes first (the first frame after a dropout, or after a recording's
/// forward leap, its stamp knocked ahead): then a whole frame before that
/// one, after the gap, as the cut, sound-only and the preview lay it. End to
/// end there, the frame went down before the gap, its level drawn seconds
/// early and a notch of silence left where it belongs.
pub(crate) fn laid_at(ended: f64, dur: f64, next: Option<f64>) -> f64 {
    match next {
        Some(next) if next - dur - ended > dur / 2.0 + 1e-3 => next - dur,
        _ => ended,
    }
}

/// Rank the silences by how much they look like commercial junctions.
/// Could two junctions be a whole number of 15-second units apart?
///
/// Timing a junction by the middle of its silence is only an estimate: the
/// cut may be anywhere in the silent stretch, so a long silence says less
/// about where the junction is than a short one. Taking the slack from the
/// silences themselves is what lets one fixed rule fit channels whose
/// junction silences run 0.4s and channels whose run 1.4s -- with a ceiling,
/// because past a point a long quiet stretch is not a junction at all.
fn on_grid(a: (f64, f64), b: (f64, f64), opts: &DetectOptions) -> bool {
    let gap = ((b.0 + b.1) - (a.0 + a.1)) / 2.0;
    let slack = (((a.1 - a.0) + (b.1 - b.0)) / 2.0).min(opts.grid_max_slack) + opts.grid_tolerance;
    let units = (gap / 15.0).round();
    (1.0..=8.0).contains(&units) && (gap - units * 15.0).abs() <= slack
}

pub fn candidates(silences: &[Silence], opts: &DetectOptions) -> Vec<Candidate> {
    let spans: Vec<(f64, f64)> = silences.iter().map(|s| (s.start, s.end)).collect();

    let mut out = Vec::with_capacity(silences.len());
    for (i, s) in silences.iter().enumerate() {
        let mut run = 1usize;
        // Walk forwards then backwards along grid-aligned neighbours, taking
        // the *next* junction each way rather than the furthest one that
        // happens to sit on the grid.
        //
        // Both searches used to run up the list from nought, so the backward
        // one stepped straight to the earliest neighbour and skipped every
        // junction between. On a break of three junctions a minute apart,
        // the last one chained 60 s back to the first, found nothing before
        // that, and counted a run of two where its neighbours counted three:
        // it scored 0.51 against their 0.68, fell under the threshold, and
        // the break was left with two junctions and thrown away for it.
        for dir in [1i64, -1] {
            let mut at = i;
            loop {
                let next = if dir > 0 {
                    (at + 1..spans.len()).find(|&j| on_grid(spans[at], spans[j], opts))
                } else {
                    (0..at).rev().find(|&j| on_grid(spans[j], spans[at], opts))
                };
                match next {
                    Some(j) => {
                        run += 1;
                        at = j;
                    }
                    None => break,
                }
            }
        }
        let long = (s.duration() / 1.0).min(1.0);
        let chained = ((run.saturating_sub(1)) as f64 / 4.0).min(1.0);
        // Evenly weighted, which they were not while the run was being
        // undercounted. Counted properly, a chain runs long in any talkative
        // programme -- a pause every fifteen seconds is what conversation
        // sounds like -- so at 0.65 the chain alone all but decided it: a
        // 0.41 s pause, the shortest length this even looks at, chained four
        // deep and scored 0.63, over the 0.6 a block is built from, and
        // bridged the pauses either side of it into twenty-nine seconds of
        // "commercial" in a recording that has none. Half and half, that
        // pause scores 0.58 and the run it would have bridged never forms,
        // while a real junction -- a second of silence -- clears the line on
        // the strength of its own length.
        out.push(Candidate {
            time: s.centre(),
            silence: s.duration(),
            start: s.start,
            end: s.end,
            run,
            score: 0.5 * long + 0.5 * chained,
        });
    }
    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// A run of junctions: one commercial break, from its first cut point to its
/// last.
#[derive(Debug, Clone)]
pub struct Block {
    pub start: f64,
    pub end: f64,
    pub junctions: usize,
    pub score: f64,
}

impl Block {
    pub fn duration(&self) -> f64 {
        self.end - self.start
    }
}

/// Group junctions that sit on a common 15-second grid into breaks.
///
/// A single silence proves nothing, so only chains survive: the shape being
/// looked for is several junctions spaced 15, 30 or 60 seconds apart, which
/// is what a string of commercials produces and a conversation does not.
pub fn blocks(candidates: &[Candidate], opts: &DetectOptions, min_score: f64) -> Vec<Block> {
    let mut strong: Vec<&Candidate> = candidates.iter().filter(|c| c.score >= min_score).collect();
    strong.sort_by(|a, b| {
        a.time
            .partial_cmp(&b.time)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut out: Vec<Block> = Vec::new();
    let mut current: Vec<&Candidate> = Vec::new();

    for c in strong {
        match current.last() {
            Some(prev) if on_grid((prev.start, prev.end), (c.start, c.end), opts) => {
                current.push(c)
            }
            Some(_) => {
                flush(&mut out, &current);
                current = vec![c];
            }
            None => current.push(c),
        }
    }
    flush(&mut out, &current);
    out.retain(|b| b.junctions >= 3 && fill(b) >= opts.min_fill);
    out
}

/// Put each block's boundaries on the picture the cut actually happens on.
///
/// A block arrives timed by estimates -- the middle of a silence, or the
/// moment a logo's rolling average crossed a threshold. Neither is a picture,
/// and on real material they land a fifth of a second to a third of a second
/// off. The cut itself is a change between consecutive pictures, and
/// [`crate::thumbs::cut_near`] finds which one.
pub fn refine_boundaries(src: &crate::Source, blocks: &mut [Block], window: f64, floor: f64) {
    // Nothing to refine against. A recording whose access points have not been
    // found yet -- see [`crate::Outline`] -- would send [`crate::thumbs::cut_near`]
    // looking for the entry point before each boundary, find none, and read the
    // file from its beginning to get there: twenty minutes of video decoded to
    // move one mark by a frame, and again for the next mark. The estimate the
    // block arrived with is a great deal better than that.
    if src.points.is_empty() {
        return;
    }
    for b in blocks.iter_mut() {
        // The head of the recording is not a cut; it is where the file starts.
        if b.start > 0.0 {
            b.start = crate::thumbs::cut_near(src, b.start, window, floor).unwrap_or(b.start);
        }
        if !at_the_end(b.end, src.duration) {
            b.end = crate::thumbs::cut_near(src, b.end, window, floor).unwrap_or(b.end);
        }
        b.end = b.end.max(b.start);
    }
}

/// Whether a block runs to the end of the recording, which is not a cut
/// either: it is where the file stops.
///
/// To a hair, not to the bit. On a recording whose joined clock holds a
/// dropped stretch the end was taken off that clock and put back on
/// ([`crate::logo::unfolded`]), and comes back a rounding short of the length
/// about one time in sixteen: read as a boundary, it was moved on to whatever
/// change of picture stood in the last half second, and the rest of the
/// break was kept as programme.
fn at_the_end(t: f64, duration: f64) -> bool {
    t >= duration - 1e-6
}

/// How close to either end of the recording still counts as its edge.
const EDGE: f64 = 1.5;

/// What a junction is asked about the pictures with, which is what
/// [`refine_boundaries`] puts a boundary on the frame with.
const CUT_WINDOW: f64 = 0.5;
const CUT_FLOOR: f64 = 0.08;

/// What share of a block's 15-second boundaries actually carry a junction.
fn fill(b: &Block) -> f64 {
    let units = ((b.end - b.start) / 15.0).round().max(1.0);
    b.junctions as f64 / (units + 1.0)
}

fn flush(out: &mut Vec<Block>, run: &[&Candidate]) {
    if run.len() < 2 {
        return;
    }
    out.push(Block {
        start: run[0].time,
        end: run[run.len() - 1].time,
        junctions: run.len(),
        score: run.iter().map(|c| c.score).sum::<f64>() / run.len() as f64,
    });
}

/// Combine the two readings of where a break is.
///
/// They are good at different things. The silences give junction times that
/// are exact -- they sit on the 15-second grid the commercials were cut to --
/// but a run of them ends at the *last* junction, which is the start of the
/// final commercial, not its end. The logo knows where the break really ends,
/// but its own edges lag by however long a window was averaged to score it.
///
/// So: take the extent from the logo, and pull each edge onto the nearest
/// junction -- or onto the grid position continuing from the last one.
pub fn blocks_from_logo(
    candidates: &[Candidate],
    logo_absent: &[(f64, f64)],
    logo_brief: &[(f64, f64)],
    opts: &DetectOptions,
    snap: f64,
    duration: f64,
    pictures: Option<&crate::Source>,
) -> Vec<Block> {
    // **Two recordings of one channel whose reservations overlapped**, joined
    // end to end: the earlier copy of what both hold is read by none of the
    // passes ([`crate::logo::dropped`]), and the break is read on the clock
    // the kept pictures run on and put back. Read on the joined clock, a
    // break the overlap cut in two ended on a silence in that copy, or on the
    // grid continued from its junctions, which the overlap's length put off
    // the later copy's: the seconds of the break the later copy carries were
    // kept as programme.
    let dropped = pictures.map(crate::logo::dropped).unwrap_or_default();
    if !dropped.is_empty() {
        let mut heard: Vec<Silence> =
            candidates.iter().map(|c| Silence { start: c.start, end: c.end }).collect();
        heard.sort_by(|a, b| a.start.total_cmp(&b.start));
        let heard: Vec<Silence> = folded_silences(&heard, &dropped)
            .into_iter()
            .filter(|s| s.duration() + 1e-9 >= opts.min_silence)
            .collect();
        let cands = self::candidates(&heard, opts);
        // An instant inside a dropped stretch is where the kept pictures
        // resume after it.
        let fold = |t: f64| {
            crate::logo::folded(&dropped, t).unwrap_or_else(|| {
                let (_, b) = dropped.iter().find(|&&(a, b)| t >= a && t < b).copied().unwrap_or((t, t));
                crate::logo::folded(&dropped, b).unwrap_or(t)
            })
        };
        let span = |v: &[(f64, f64)]| -> Vec<(f64, f64)> { v.iter().map(|&(a, b)| (fold(a), fold(b))).collect() };
        let less: f64 = dropped.iter().map(|&(a, b)| b - a).sum();
        let back = |t: f64| crate::logo::unfolded(&dropped, t);
        let mut out = logo_blocks(
            &cands,
            &span(logo_absent),
            &span(logo_brief),
            opts,
            snap,
            duration - less,
            pictures,
            &back,
        );
        for b in &mut out {
            b.start = back(b.start);
            b.end = back(b.end);
        }
        return out;
    }
    logo_blocks(candidates, logo_absent, logo_brief, opts, snap, duration, pictures, &|t| t)
}

/// [`blocks_from_logo`] on one clock: `joined` puts an instant of it on the
/// recording's, for asking the pictures.
#[allow(clippy::too_many_arguments)]
fn logo_blocks(
    candidates: &[Candidate],
    logo_absent: &[(f64, f64)],
    logo_brief: &[(f64, f64)],
    opts: &DetectOptions,
    snap: f64,
    duration: f64,
    pictures: Option<&crate::Source>,
    joined: &dyn Fn(f64) -> f64,
) -> Vec<Block> {
    let mut junctions: Vec<f64> = candidates
        .iter()
        .filter(|c| c.score >= 0.6)
        .map(|c| c.time)
        .collect();
    junctions.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

    let nearest = |t: f64, within: f64, from: &[f64]| -> Option<f64> {
        from.iter()
            .copied()
            .filter(|x| (x - t).abs() <= within)
            .min_by(|a, b| (a - t).abs().partial_cmp(&(b - t).abs()).unwrap())
    };
    // **A junction with no change of picture on it is not the head of a
    // break.** Two silences frequently stand within reach of a logo's edge --
    // the one at the head of the break and the one between its first
    // commercial and its second -- and taking the nearer of them is a coin
    // toss the edge's own lag decides. A break begins where the picture is
    // replaced, so a silence that no cut stands on is a pause in a programme
    // and is passed over.
    //
    // Asked of the pictures where there are any to ask. A recording nothing
    // has walked has no entry points to seek to, and reading it from the
    // beginning to place one boundary is a great deal worse than placing it
    // with the silences alone. See [`refine_boundaries`].
    //
    // Only the junctions a break's start could be snapped to are asked
    // about. Every one of them costs a seek and a second of decoding, and a
    // half-hour recording carries forty that no edge is anywhere near.
    let in_reach = |t: f64| logo_absent.iter().any(|&(a, _)| (a - t).abs() <= snap * 2.0);
    let usable: Vec<f64> = match pictures {
        Some(src) if !src.points.is_empty() => junctions
            .iter()
            .copied()
            .filter(|&t| in_reach(t))
            .filter(|&t| crate::thumbs::cut_within(src, joined(t), CUT_WINDOW, CUT_FLOOR).unwrap_or(true))
            .collect(),
        _ => Vec::new(),
    };
    // The nearest junction a cut stands on, or -- where none of them does, or
    // there were no pictures to ask -- the nearest junction there is.
    let pick = |t: f64, within: f64| -> Option<f64> {
        nearest(t, within, &usable).or_else(|| nearest(t, within, &junctions))
    };

    // A few seconds of corner with no logo in it, which a subscription
    // channel drops into a programme where the terrestrial broadcast had its
    // commercials -- its own animated ident, three to nine seconds of it. The
    // pictures cannot tell one from the programme's own full-screen caption
    // card, which takes the corner just as thoroughly; on the recording this
    // was measured against there were three of each.
    //
    // **The sound can.** An insert is cut in, so the programme's audio stops
    // for it; a caption card is the programme, and the audio runs through.
    // Measured on that recording, every ident carries a silence of about a
    // second and no caption card has one within two and a half seconds of it.
    //
    // A junction's silence is around a second and a pause in dialogue is 0.1
    // to 0.4, so the length asked for is the middle of that gap. See
    // [`DetectOptions::min_silence`], which is the floor the silences
    // arrived at.
    const INSERT_SILENCE: f64 = 0.7;
    //
    // An insert is taken as it stands rather than put through the snapping
    // below. That machinery is about a break whose edges the logo is vague
    // about and whose junctions say where the commercials meet; three
    // seconds of ident has one junction, in the middle of it, and pulling an
    // edge six seconds onto it would step outside the insert altogether.
    // What the ends want is the frame the picture changes on, and
    // [`refine_boundaries`] is what does that.
    let inserts: Vec<Block> = logo_brief
        .iter()
        .filter(|_| opts.find_inserts)
        .filter(|&&(a, b)| {
            candidates
                .iter()
                .any(|c| c.silence >= INSERT_SILENCE && c.end > a && c.start < b)
        })
        .map(|&(a, b)| Block {
            start: a,
            end: b,
            junctions: 1,
            score: 0.8,
        })
        .collect();

    // How late an absence may begin and still be the head's. The recording's
    // zero is its earliest stream, which on a broadcast is the sound, and two
    // of 150 recordings had no entry picture until more than [`EDGE`] after it
    // (1.50 and 1.63 s): a break the recording opened in began at that
    // picture then, was snapped to a junction seconds on, and what stood in
    // front of the junction was left as programme.
    let head = pictures
        .and_then(|src| src.points.first().map(|p| p.time + src.video.frame_duration()))
        .filter(|t| t.is_finite())
        .map_or(EDGE, |t| t.max(EDGE));
    let mut out: Vec<Block> = logo_absent
        .iter()
        .map(|&(a, b)| {
            // the start lags by the scoring window, so allow a wider pull
            let start = pick(a, snap * 2.0).unwrap_or(a);

            // The break's own junctions, and the grid continuing past the
            // last of them: that is where the final commercial ends, and no
            // silence marks it because the programme simply resumes.
            let mine: Vec<f64> = junctions
                .iter()
                .copied()
                .filter(|&t| t >= start - 0.1 && t <= b + snap)
                .collect();
            let mut grid = mine.clone();
            if let Some(&last) = mine.last() {
                grid.extend((1..=8).map(|k| last + 15.0 * k as f64));
            }
            // Not past the end of the recording. A logo back in its last
            // few seconds is a return (see logo::intervals_from), and a
            // grid position the recording never reached is not where it
            // came back: the block ran off the end over that programme.
            if duration > 0.0 {
                grid.retain(|&t| t <= duration);
            }
            let end = nearest(b, snap, &grid).unwrap_or(b);
            let inside = mine.iter().filter(|&&t| t <= end + 0.1).count();
            // At the head there is nothing before the recording to keep, so
            // the block runs from the very start rather than from the first
            // picture the logo was missing on.
            let at_head = a <= head;
            let start = if at_head { 0.0 } else { start };
            // ...and at the tail nothing after it: an absence that runs off
            // the end is the recording having stopped inside the break, and
            // pulled back onto a junction or a grid position within reach it
            // left the last seconds of the break as programme.
            let end = if b >= duration - EDGE && duration > 0.0 { duration } else { end };
            Block {
                start,
                // Held against the start the block keeps, not the junction
                // the head's start was snapped to and then dropped: a short
                // absence at the head whose nearest junction stands seconds
                // past the logo's return ran the block on to that junction,
                // over programme the logo had already come back on.
                end: end.max(start),
                junctions: inside,
                score: if inside >= 2 { 1.0 } else { 0.7 },
            }
        })
        // An edge is what is left of a programme the recorder caught the end
        // or the beginning of, and those run to a few seconds where a break
        // never would.
        .filter(|blk| {
            let edge = blk.start <= EDGE || blk.end >= duration - EDGE;
            blk.duration() >= if edge { 1.0 } else { opts.min_silence.max(5.0) }
        })
        .collect();
    // ...and the inserts, which are shorter than that floor by their nature.
    // A break's start may have been pulled back onto an ident's own silence,
    // and an insert that the break now covers is not a second block.
    let inserts: Vec<Block> = inserts
        .into_iter()
        .filter(|i| !out.iter().any(|b| i.end > b.start && i.start < b.end))
        .collect();
    out.extend(inserts);
    out.sort_by(|a, b| a.start.total_cmp(&b.start));
    out
}

/// How far off a 15-second multiple two resets may sit. Far tighter than the
/// silences are allowed, because a reset is a timestamp rather than a stretch
/// to guess a cut inside: measured across four recordings the worst neighbour
/// was 0.03 s off its grid position.
const RESET_GRID: f64 = 0.35;

/// A lone reset within one commercial unit of either end of the recording is
/// the recorder having started or stopped inside a break. Further in than
/// that, a single mark says a break happened here and nothing about where its
/// other end is, so nothing is offered.
const RESET_EDGE: f64 = 15.0;

/// How many 15-second units may lie between two resets and still be one break.
///
/// The silences are held to eight -- two minutes -- because a chain of them
/// forming by accident is the whole of what that reading has to defend
/// against. A reset is not an accident. It is a mark the broadcaster's own
/// equipment stamped on the junction, and the tolerance it is held to says
/// as much: 0.35 s against the silences' adaptive slack.
///
/// What eight cost instead was the stations that mark only the two ends of a
/// break rather than every junction inside it. There the whole break is one
/// gap, and a break is routinely longer than two minutes: measured across a
/// season of one BS channel's anime slots, the mid-programme break is 135 s
/// (nine units) or 150 s (ten) every time, and every one of them was thrown
/// away for being too long to be a break.
///
/// Twelve. Three minutes is longer than any mid-programme break measured and
/// far short of the stretch of programme that separates two of them, which
/// runs to twenty-five units and more. A station that marks every junction is
/// unaffected either way -- its resets are one unit apart, and a long break
/// there is a chain of ones.
const RESET_UNITS: f64 = 12.0;

/// How many of a recording's resets must sit one unit from the next before
/// the station counts as marking every junction rather than only the places
/// its programme stops and starts.
const RESET_INTERIOR: usize = 3;

/// Whether these marks are a reading of the recording's breaks, or only notes
/// on where some of them are.
///
/// Every station that marks anything marks the two ends of a break, so the
/// ends say nothing about which kind of station this is. What does is a mark
/// *inside* a break: two resets one 15-second unit apart, which is one
/// commercial ending and the next beginning. A station that marks every
/// junction leaves a run of those across each break; a station that marks
/// only where the programme stops and starts leaves none at all.
///
/// Measured over fifty half-hour recordings. The twenty-four from three
/// stations that mark throughout carry between 5 and 30 such adjacent pairs;
/// the twenty-six from a station that marks only the ends carry between 0 and
/// 2. [`RESET_INTERIOR`] sits in the middle of that gap.
///
/// It matters because the resets are read *instead of* the logo and the
/// silences rather than beside them. Where they are a complete reading that
/// is right, and the measurements behind the preference order say so: a mark
/// is exact where the other two guess. Where they are not, the preference
/// order reads six marks, emits one break, and never looks at the recording
/// that has four -- which is what the logo, left unread, had found.
pub fn marks_every_junction(resets: &[f64]) -> bool {
    resets
        .windows(2)
        .filter(|w| (w[1] - w[0] - 15.0).abs() <= RESET_GRID)
        .count()
        >= RESET_INTERIOR
}

/// Group caption resets into breaks.
///
/// The same shape as [`blocks`] -- junctions a whole number of 15-second
/// units apart -- but without the fill requirement, which exists to defend
/// against silences landing on the grid by accident. A reset is not an
/// accident: it is the caption service being told the programme it was
/// captioning has stopped. Broadcasters differ in how many junctions they
/// mark (one channel measured marks every one, another only some), so
/// demanding a full grid would throw away the sparser channel for no gain.
pub fn blocks_from_resets(resets: &[f64], duration: f64) -> Vec<Block> {
    let on_grid = |a: f64, b: f64| {
        let gap = b - a;
        let units = (gap / 15.0).round();
        (1.0..=RESET_UNITS).contains(&units) && (gap - units * 15.0).abs() <= RESET_GRID
    };

    let mut runs: Vec<Vec<f64>> = Vec::new();
    for &t in resets {
        match runs.last_mut() {
            Some(run) if on_grid(*run.last().expect("runs are never empty"), t) => run.push(t),
            _ => runs.push(vec![t]),
        }
    }

    // **The programme's opening, marked at both ends, is not a break.** Only
    // a station that marks every junction gets here (see
    // [`marks_every_junction`]), and the mark in the first seconds of a
    // recording is where its programme begins. The piece after it runs to
    // the next mark unbroken -- an opening, a cold open and the opening, the
    // title and sponsor cards -- and where that is a whole number of units
    // long the two marks read as a break: 90 s of opening offered as a
    // commercial, and taken out by anyone who accepted it. A break the
    // station marks has a mark at every junction inside it, so a first gap
    // of more than one unit is one piece, and at the head that piece is the
    // programme. The mark stands alone, and the edge rule below makes the
    // stretch in front of it the block it is: the end of the slot before.
    //
    // Only the head. At the tail a single long piece is as often the
    // teleshopping that fills the end of a slot, and further in, a lone
    // two-minute spot is as likely as a stretch of programme -- measured
    // across forty recordings of such stations, the long unmarked gaps
    // inside a recording were spots as often as programme, and the first
    // gap after the head mark was programme every time it was longer than a
    // unit (five recordings: 60, 90 twice, 135 and 165 s).
    if let Some(run) = runs.first_mut() {
        if run.len() >= 2 && run[0] <= RESET_EDGE && run[1] - run[0] > 15.0 + RESET_GRID {
            let rest = run.split_off(1);
            runs.insert(1, rest);
        }
    }

    runs.into_iter()
        .filter_map(|run| {
            let (first, last) = (run[0], *run.last().expect("runs are never empty"));
            if run.len() >= 2 {
                return Some(Block {
                    start: first,
                    end: last,
                    junctions: run.len(),
                    score: 1.0,
                });
            }
            // The recording's own ends are the only thing that can stand in
            // for the junction a lone mark is missing.
            if first <= RESET_EDGE {
                Some(Block {
                    start: 0.0,
                    end: first,
                    junctions: 1,
                    score: 0.9,
                })
            } else if duration >= first && duration - first <= RESET_EDGE {
                // Only where the end is known to be after the mark: a
                // container that gives no length says nought, and read as
                // an end that made a block ending before it began.
                Some(Block {
                    start: first,
                    end: duration,
                    junctions: 1,
                    score: 0.9,
                })
            } else {
                None
            }
        })
        // Two lone marks near the same end each stand in for the same missing
        // junction, and each made a block running to that end: one inside the
        // other. A station that marks a sponsor card and the spot after it in
        // the last fifteen seconds gave two tail blocks, so the break was
        // counted twice and a mark was put down in the middle of it. The one
        // that covers the other is kept.
        .fold(Vec::new(), |mut out: Vec<Block>, b| {
            match out.last_mut() {
                Some(p) if b.start >= p.start && b.end <= p.end => {}
                Some(p) if p.start >= b.start && p.end <= b.end => *p = b,
                _ => out.push(b),
            }
            out
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tail block read on the folded clock is still the end of the
    /// recording when it is put back, whatever the rounding did to it.
    #[test]
    fn a_tail_block_put_back_on_the_joined_clock_ends_the_recording() {
        let mut short = 0;
        for k in 0..2000u32 {
            let tick = |n: u32| f64::from(n) / 90000.0;
            let from = tick(135_000_000 + k * 7919);
            let to = from + tick(1_350_000 + k * 3001);
            let duration = to + tick(150_000_000 + k * 6007);
            let out = resets_over(&[(from, to)], &[duration - 5.0], duration);
            assert_eq!(out.len(), 1);
            short += usize::from(out[0].end < duration);
            assert!(at_the_end(out[0].end, duration));
        }
        // The case the hair is for does arise.
        assert!(short > 0);
        assert!(!at_the_end(1799.9, 1800.0));
    }

    /// A break the overlap cut in two, marked at every junction, is one block
    /// that runs over the stretch no cut keeps to the last mark of the later
    /// copy; the earlier copy's marks in that stretch are not read.
    #[test]
    fn resets_either_side_of_an_overlap_are_one_break() {
        // Broadcast marks every 15 s from 600 to 750; the earlier recording
        // stops at 752 and the later one began at 740 (12 s held twice): on
        // the joined clock the later copy is 12 s on, from 752.
        let broadcast: Vec<f64> = (0..11).map(|k| 600.0 + 15.0 * k as f64).collect();
        let holes = [(740.0, 752.0)];
        let mut joined: Vec<f64> = broadcast.iter().copied().filter(|&t| t < 752.0).collect();
        joined.extend(broadcast.iter().filter(|&&t| t >= 740.0).map(|t| t + 12.0));
        joined.sort_by(f64::total_cmp);
        let plain = blocks_from_resets(&joined, 1812.0);
        // Read as it stands the later copy's mark at 762 is a lone one.
        assert!(plain.iter().all(|b| b.end < 752.0), "{plain:?}");
        let out = resets_over(&holes, &joined, 1812.0);
        assert_eq!(out.len(), 1, "{out:?}");
        assert!((out[0].start - 600.0).abs() < 1e-9 && (out[0].end - 762.0).abs() < 1e-9, "{out:?}");
    }

    /// A sound frame whose stamp alone was knocked ahead or back goes down
    /// end to end; the first frame after a real gap, and after a clock that
    /// really goes back, stays where it is stamped.
    #[test]
    fn a_sound_frame_stamped_ahead_alone_is_put_back() {
        let f = 1024.0 / 48000.0;
        // A bit of the stamp flipped, 23.3 s or 0.364 s ahead, the frame
        // after it where the sound carries on.
        assert!(out_of_place(10.0, 10.0 + 23.3, f, Some(10.0 + f)));
        assert!(out_of_place(10.0, 10.0 + 0.364, f, Some(10.0 + f)));
        // A real gap: the frames after it carry on from it.
        assert!(!out_of_place(10.0, 10.5, f, Some(10.5 + f)));
        // Where it belongs, and the last frame of the recording.
        assert!(!out_of_place(10.0, 10.0, f, Some(10.0 + f)));
        assert!(!out_of_place(10.0, 33.3, f, None));
        // Knocked back, the frame after it carrying on from 10 s...
        assert!(out_of_place(10.0, 10.0 - 23.3, f, Some(10.0 + f)));
        // ...and a clock that really goes back, at a `cat` join.
        assert!(!out_of_place(10.0, 4.0, f, Some(4.0 + f)));
        // ...or by a frame, at a recorder's seam: every frame after it is
        // where it is stamped, not each moved on by the one before.
        assert!(!out_of_place(10.0, 10.0 - f, f, Some(10.0)));
        assert!(!out_of_place(10.0, 10.0 - 1.2 * f, f, Some(10.0 - 0.2 * f)));
        // Where it goes: end to end where the sound carries on...
        assert_eq!(laid_at(10.0, f, Some(10.0 + f)), 10.0);
        // ...and, the first frame after a real gap of half a second (its
        // stamp knocked ahead), a whole frame before the frame after it.
        assert!(out_of_place(10.0, 10.0 + 23.3, f, Some(10.5 + f)));
        assert_eq!(laid_at(10.0, f, Some(10.5 + f)), 10.5 + f - f);
        // Under half a frame of gap is jitter: end to end.
        assert_eq!(laid_at(10.0, f, Some(10.0 + 1.4 * f)), 10.0);
    }

    /// The quiet lane leaves out what the earlier copy of an overlap holds,
    /// and a silence running across the join is one.
    #[test]
    fn the_earlier_copy_of_an_overlap_is_not_quiet_twice() {
        let opts = DetectOptions::default();
        let holes = [(68.0, 76.4)];
        let s = |start: f64, end: f64| Silence { start, end };
        let out = without_dropped(
            vec![s(10.0, 11.0), s(67.5, 69.0), s(70.0, 71.0), s(76.42, 77.0), s(90.0, 91.0)],
            &holes,
            &opts,
        );
        let got: Vec<(f64, f64)> = out.iter().map(|s| (s.start, s.end)).collect();
        assert_eq!(got.len(), 3, "{got:?}");
        assert_eq!(got[0], (10.0, 11.0));
        assert!((got[1].0 - 67.5).abs() < 1e-9 && (got[1].1 - 77.0).abs() < 1e-9, "{got:?}");
        assert_eq!(got[2], (90.0, 91.0));
    }

    /// A planar frame of `samples` per channel, with the named positions
    /// carrying full scale on the channel given.
    fn planar(samples: usize, channels: i32, loud: &[(usize, usize)]) -> ff::frame::Audio {
        let layout = ff::channel_layout::ChannelLayout::default(channels);
        let mut frame =
            ff::frame::Audio::new(ff::format::Sample::F32(ff::format::sample::Type::Planar), samples, layout);
        // Through `extended_data`, which is where a channel past the eighth
        // is kept.
        let mut channel = |p: usize| unsafe {
            let data = *(*frame.as_mut_ptr()).extended_data.add(p);
            std::slice::from_raw_parts_mut(data as *mut f32, samples)
        };
        // A fresh frame's buffer is whatever was in the allocation.
        for p in 0..channels as usize {
            channel(p).fill(0.0);
        }
        for &(ch, at) in loud {
            channel(ch)[at] = 1.0;
        }
        frame
    }

    /// ...and the same thing interleaved, where element `i` stands at sample
    /// `i / channels` and reading it as if it did not is what put a boundary
    /// in the wrong place.
    fn packed(samples: usize, channels: i32, loud: &[(usize, usize)]) -> ff::frame::Audio {
        let layout = ff::channel_layout::ChannelLayout::default(channels);
        let mut frame =
            ff::frame::Audio::new(ff::format::Sample::I16(ff::format::sample::Type::Packed), samples, layout);
        frame.data_mut(0).fill(0);
        let width = 2;
        let step = channels as usize;
        for &(ch, at) in loud {
            let i = (at * step + ch) * width;
            frame.data_mut(0)[i..i + width].copy_from_slice(&i16::MAX.to_ne_bytes());
        }
        frame
    }

    #[test]
    fn a_silent_frame_has_no_loud_samples() {
        assert_eq!(loud_bounds(&planar(1024, 2, &[]), 0.003), None);
    }

    /// The whole point of the pass: where the sound stops inside a frame, not
    /// which frame it stopped in.
    #[test]
    fn the_bounds_are_the_first_and_last_loud_sample() {
        let frame = planar(1024, 2, &[(0, 100), (1, 900)]);
        assert_eq!(loud_bounds(&frame, 0.003), Some((100, 900)));
        // Either channel alone answers for the frame: a stretch is silent
        // when all of them are.
        assert_eq!(loud_bounds(&planar(1024, 2, &[(1, 5)]), 0.003), Some((5, 5)));
    }

    /// A channel past the eighth is heard too. A 22.2 track is 24 planes, and
    /// the last sixteen of them were never read.
    #[test]
    fn every_channel_of_a_wide_track_is_read() {
        assert_eq!(loud_bounds(&planar(1024, 24, &[]), 0.003), None);
        assert_eq!(loud_bounds(&planar(1024, 24, &[(20, 700)]), 0.003), Some((700, 700)));
        assert_eq!(
            loud_bounds(&planar(1024, 10, &[(9, 50), (2, 600)]), 0.003),
            Some((50, 600))
        );
    }

    /// Unsigned 8-bit is silent at 128, not at nought.
    #[test]
    fn unsigned_bytes_are_silent_in_the_middle() {
        let layout = ff::channel_layout::ChannelLayout::default(2);
        let mut frame =
            ff::frame::Audio::new(ff::format::Sample::U8(ff::format::sample::Type::Packed), 256, layout);
        frame.data_mut(0).fill(128);
        assert_eq!(loud_bounds(&frame, 0.003), None);
        frame.data_mut(0)[2 * 40 + 1] = 250;
        assert_eq!(loud_bounds(&frame, 0.003), Some((40, 40)));
    }

    /// Under the level is not loud, however many samples of it there are.
    #[test]
    fn the_level_is_what_decides() {
        let mut frame = planar(1024, 1, &[]);
        for (i, v) in frame.plane_mut::<f32>(0).iter_mut().enumerate() {
            *v = if i == 400 { 0.01 } else { 0.001 };
        }
        assert_eq!(loud_bounds(&frame, 0.003), Some((400, 400)));
        assert_eq!(loud_bounds(&frame, 0.05), None);
    }

    /// A short absence at the head of a recording ends where the logo came
    /// back, not at a junction its start was snapped to past that.
    #[test]
    fn a_head_absence_is_not_run_on_to_a_later_junction() {
        let at = |time: f64| Candidate {
            time,
            silence: 1.0,
            start: time - 0.5,
            end: time + 0.5,
            run: 2,
            score: 0.8,
        };
        let opts = DetectOptions::default();
        let blocks =
            blocks_from_logo(&[at(5.9), at(65.0)], &[(0.3, 2.3)], &[], &opts, 3.0, 100.0, None);
        assert_eq!(blocks.len(), 1);
        assert_eq!((blocks[0].start, blocks[0].end), (0.0, 2.3));
        // ...while one whose junction stands at the logo's return still
        // ends on it.
        let blocks =
            blocks_from_logo(&[at(2.0), at(65.0)], &[(0.3, 2.3)], &[], &opts, 3.0, 100.0, None);
        assert_eq!((blocks[0].start, blocks[0].end), (0.0, 2.0));
    }

    /// Two lone marks in the last (or first) fifteen seconds are one break
    /// that runs off that end, not two.
    #[test]
    fn two_lone_marks_at_an_end_are_one_block() {
        let tail = blocks_from_resets(&[1773.7, 1788.7, 1793.7, 1803.7], 1805.4);
        let tail: Vec<(f64, f64)> = tail.iter().map(|b| (b.start, b.end)).collect();
        assert_eq!(tail, vec![(1773.7, 1788.7), (1793.7, 1805.4)]);
        let head = blocks_from_resets(&[3.7, 9.0, 300.0, 315.0], 1800.0);
        let head: Vec<(f64, f64)> = head.iter().map(|b| (b.start, b.end)).collect();
        assert_eq!(head, vec![(0.0, 9.0), (300.0, 315.0)]);
    }

    /// The opening after the head mark, marked at its end too, is programme;
    /// a first gap of one unit at the head, and a long gap anywhere else,
    /// are read as they were.
    #[test]
    fn an_opening_marked_at_both_ends_is_programme() {
        let spans = |r: &[f64]| -> Vec<(f64, f64)> {
            blocks_from_resets(r, 1805.0).iter().map(|b| (b.start, b.end)).collect()
        };
        // A 90 s opening, the sponsor card, then a break marked throughout.
        assert_eq!(
            spans(&[3.8, 93.8, 98.8, 113.8, 128.8, 143.8]),
            vec![(0.0, 3.8), (98.8, 143.8)]
        );
        // Cold open and opening, then a break whose first junction is on the
        // grid with the opening's end: the break starts at that end.
        assert_eq!(spans(&[4.5, 139.5, 169.5, 199.5]), vec![(0.0, 4.5), (139.5, 199.5)]);
        // A 15 s spot at the head is still a break.
        assert_eq!(spans(&[4.4, 19.4, 34.5]), vec![(4.4, 34.5)]);
        // A long gap with no mark in it further in is still a break.
        assert_eq!(
            spans(&[4.1, 348.2, 1079.2, 1169.2]),
            vec![(0.0, 4.1), (1079.2, 1169.2)]
        );
    }

    /// An absence that runs off the end of the recording makes a block that
    /// runs to the end, not one pulled back onto a junction short of it.
    #[test]
    fn a_tail_absence_runs_to_the_end() {
        let at = |time: f64| Candidate {
            time,
            silence: 1.0,
            start: time - 0.5,
            end: time + 0.5,
            run: 2,
            score: 0.8,
        };
        let opts = DetectOptions::default();
        let blocks = blocks_from_logo(
            &[at(1700.0), at(1715.0), at(1798.0)],
            &[(1700.2, 1800.0)],
            &[],
            &opts,
            3.0,
            1800.0,
            None,
        );
        assert_eq!(blocks.len(), 1);
        assert_eq!((blocks[0].start, blocks[0].end), (1700.0, 1800.0));
    }

    /// A logo back a couple of seconds before the end is not an absence off
    /// the end, and the grid continuing past its last junction can then
    /// stand beyond the recording: the block ends where the logo returned,
    /// not on a grid position the recording never reached.
    #[test]
    fn a_return_near_the_end_is_not_snapped_past_it() {
        let at = |time: f64| Candidate {
            time,
            silence: 1.0,
            start: time - 0.5,
            end: time + 0.5,
            run: 2,
            score: 0.8,
        };
        let opts = DetectOptions::default();
        let junctions: Vec<Candidate> = (0..6).map(|k| at(1710.5 + 15.0 * k as f64)).collect();
        let blocks = blocks_from_logo(&junctions, &[(1710.6, 1798.0)], &[], &opts, 3.0, 1800.0, None);
        assert_eq!(blocks.len(), 1);
        assert_eq!((blocks[0].start, blocks[0].end), (1710.5, 1798.0));
    }

    /// An interleaved frame's element index is not its sample position.
    #[test]
    fn an_interleaved_frame_is_divided_by_its_channels() {
        let frame = packed(512, 2, &[(1, 300)]);
        assert_eq!(loud_bounds(&frame, 0.003), Some((300, 300)));
    }
}
