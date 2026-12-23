//! Live audio for the preview player, straight to the sound card.
//!
//! The video half of playback (`preview::play_from`) paces itself against a
//! wall clock, and so does this: both are handed the one instant playback
//! began at, and every sample carries the moment on that clock it is due to
//! be heard. See [`SLACK`] for why that has to be said rather than left to
//! the card.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ffmpeg_next as ff;
use crate::input::ReadPackets;

use crate::Source;

/// About a second of interleaved samples -- enough that the video decode
/// sharing the same CPU cannot starve the card between pictures.
fn capacity(sample_rate: u32, channels: u16) -> usize {
    sample_rate as usize * channels as usize
}

/// How loud the card is fed, as a plain multiplier on the samples.
///
/// Shared rather than given once, because it is changed while playback is
/// running: the thread below is inside a decode loop for as long as the
/// sound lasts, and the hand on the slider is in another window entirely.
/// Both ends hold the same one, and the output callback reads it afresh on
/// every buffer.
///
/// The bits of an `f32` in an `AtomicU32`, there being no atomic float. It
/// is read on the audio callback, where a lock is the one thing that must
/// not happen: a callback that waits is a callback that misses its deadline,
/// and a missed deadline is heard.
///
/// A multiplier and not a percentage: what a slider's position should mean
/// in loudness is a question about the person looking at it, and it is
/// answered where the slider is. See `gain` in the editor window.
#[derive(Clone)]
pub struct Volume(Arc<AtomicU32>);

impl Volume {
    pub fn new(gain: f32) -> Self {
        let v = Self(Arc::new(AtomicU32::new(0)));
        v.set(gain);
        v
    }

    /// Set it. Anything that is not a number -- which is what an empty box
    /// on the way through JSON arrives as -- leaves it where it was.
    pub fn set(&self, gain: f32) {
        if gain.is_nan() {
            return;
        }
        self.0.store(gain.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
}

impl Default for Volume {
    fn default() -> Self {
        Self::new(1.0)
    }
}

/// How many channels the sound is heard in, where that is fewer than the
/// recording has: 0 for the recording's own.
///
/// What a row is written as, heard before it is written. A 5.1 film that the
/// list has been told to fold into stereo is played folded and metered on
/// two bars, so what the cut editor says about the sound is what the output
/// will hold rather than what the recording held. The fold is swresample's
/// with libav's own coefficients, the same one the cutter applies -- see
/// `conform` in [`crate::audio`].
///
/// Shared like [`Volume`], and for the same reason: the answer is changed in
/// the list window while the editor is playing, and the decode loop reads it
/// afresh on every frame.
#[derive(Clone, Default)]
pub struct Fold(Arc<AtomicU32>);

impl Fold {
    pub fn set(&self, channels: u16) {
        self.0.store(u32::from(channels), Ordering::Relaxed);
    }

    pub fn get(&self) -> u16 {
        self.0.load(Ordering::Relaxed) as u16
    }

    /// How many channels a track of `own` is heard in.
    fn of(&self, own: u16) -> u16 {
        match self.get() {
            n if n > 0 && n < own => n,
            _ => own,
        }
    }
}

/// As many channels as the meter has room for. Everything broadcast is one,
/// two or six; a recording with more of them is metered on the first eight
/// and the rest are not drawn. See [`Levels`].
pub const METERED: usize = 8;

/// How loud each channel has been since the meter last looked.
///
/// The editor draws a level meter beside the picture, and what it draws has
/// to be *what is being played*: the loudest the recording reached over the
/// stretch of it the sound card has just been handed. Neither end of the
/// playback path can say that on its own.
///
/// * The **decode** end knows the recording's own channels, but it runs up to
///   a second ahead of the card -- that second is the ring buffer -- so a
///   meter fed from there would show a level before it was heard.
/// * The **output** end knows what has actually been played, but by then the
///   channels are the card's: WASAPI mixes every application at one format,
///   so a 5.1 broadcast on a stereo output arrives here as two channels and
///   a meter fed from there would drop from six bars to two the moment
///   playback started.
///
/// So the two are put together. The decode end measures each frame as the
/// recording holds it and leaves the answer beside the samples it produced
/// ([`Bite`]); the output end, having handed those samples over, says how
/// many frames' worth went and the peaks behind them are what the meter
/// takes. The bars are the recording's channels, and they are the levels of
/// the moment coming out of the speakers.
///
/// Read destructively: asking empties it. A meter is not a running total but
/// the peak over the moment it is drawing, and the window asks about twenty
/// times a second.
///
/// Atomics rather than a lock, for the reason [`Volume`] gives: the output
/// callback must never wait. `fetch_max` works on the bits of an `f32`
/// directly here because every one of these is a magnitude -- for two
/// non-negative floats, the one with the larger IEEE bit pattern is the
/// larger number.
#[derive(Clone, Default)]
pub struct Levels(Arc<Meter>);

#[derive(Default)]
struct Meter {
    /// How many of the peaks below are being written, which is how many bars
    /// the meter draws. The recording's own channel count; see above.
    channels: AtomicU32,
    peak: [AtomicU32; METERED],
}

/// One decoded frame, as the meter sees it: how loud each of the recording's
/// channels was in it, and how many frames of output it turned into.
///
/// The count is in output frames because that is what the card consumes, and
/// what the card has consumed is the only measure of what has been heard.
///
/// It is also where the samples are due. The ring is a run of these, one per
/// decoded frame, and `due` is when the first frame still in it is to be
/// heard, in seconds after playback began -- the clock the pictures are
/// paced on. See [`SLACK`].
#[derive(Clone, Copy)]
struct Bite {
    frames: usize,
    channels: usize,
    peaks: [f32; METERED],
    due: f64,
}

impl Levels {
    /// Take a bite the card has just played some of.
    ///
    /// A frame's peak counts in full as soon as any of it has been heard --
    /// it is a peak, not an average, and a decoded frame is tens of
    /// milliseconds, which is shorter than the meter's own step.
    ///
    /// Measured *before* the volume is applied, because the levels are
    /// applied to the samples on their way out of the ring and these were
    /// measured on the way in: the meter says what the recording holds, and
    /// turning the monitoring down does not make a programme quieter.
    fn eat(&self, bite: &Bite) {
        let channels = bite.channels.clamp(1, METERED);
        self.0.channels.store(channels as u32, Ordering::Relaxed);
        for ch in 0..channels {
            self.0.peak[ch].fetch_max(bite.peaks[ch].to_bits(), Ordering::Relaxed);
        }
    }

    /// What each channel reached since this was last asked, and back to
    /// nothing for the next moment.
    pub fn take(&self) -> Vec<f32> {
        let channels = (self.0.channels.load(Ordering::Relaxed) as usize).min(METERED);
        (0..channels)
            .map(|ch| f32::from_bits(self.0.peak[ch].swap(0, Ordering::Relaxed)))
            .collect()
    }

    /// Nothing is playing, so nothing is being heard. Said at both ends of a
    /// run: a meter left holding the last buffer of the last playback is a
    /// meter reporting a sound that stopped.
    pub fn clear(&self) {
        self.0.channels.store(0, Ordering::Relaxed);
        for p in &self.0.peak {
            p.store(0, Ordering::Relaxed);
        }
    }
}

/// What is waiting for the card: the samples themselves, and the peaks that
/// go with them. One lock covers both, because the output callback takes
/// them together and a callback that takes two locks is a callback with two
/// ways to be late.
///
/// The two are in step: a bite of `frames` frames stands for that many frames
/// of `samples`, in the same order.
#[derive(Default)]
struct Feed {
    samples: VecDeque<f32>,
    bites: VecDeque<Bite>,
    /// What [`settle`] has had to do, for the log. Here rather than beside
    /// the ring because it is written under the same lock.
    tally: Tally,
    /// Errors the output stream has reported since it last asked for a
    /// buffer, and in all. See [`Feed::failed`].
    failures: u32,
    errors: u32,
    /// Set once the output has stopped for good, with what it said.
    lost: Option<String>,
}

impl Feed {
    /// When the frame at the head of the ring is due, if there is one.
    fn due(&self) -> Option<f64> {
        self.bites.front().map(|b| b.due)
    }

    /// Move the bites on by `frames`, handing each one to `heard` as any of
    /// it goes. The samples are the caller's to take.
    fn pass(&mut self, mut frames: usize, rate: u32, mut heard: impl FnMut(&Bite)) {
        while frames > 0 {
            let Some(front) = self.bites.front_mut() else { break };
            let took = front.frames.min(frames);
            heard(front);
            front.frames -= took;
            front.due += took as f64 / rate as f64;
            frames -= took;
            if front.frames == 0 {
                self.bites.pop_front();
            }
        }
    }

    /// Throw `frames` away unheard.
    fn skip(&mut self, frames: usize, rate: u32, channels: usize) {
        let n = (frames * channels).min(self.samples.len());
        self.samples.drain(..n);
        self.pass(frames, rate, |_| {});
    }

    /// The output stream reported an error.
    ///
    /// **A device that has gone is not one error but an endless run of
    /// them.** cpal's ALSA worker answers a failed write by reporting it and
    /// writing again, at once, for as long as the stream lives -- an unplugged
    /// headset or a restarted sound server was a core spinning on this
    /// callback and a line per turn, into the run's log file as well when one
    /// was open. WASAPI and CoreAudio say `DeviceNotAvailable` once and stop
    /// asking for buffers. Either way nothing drains the ring again, and the
    /// decode side waited on it in silence until the pictures ended.
    ///
    /// So the first few are said, and a device that is gone -- said so, or a
    /// long run of errors with no buffer asked for between them -- ends the
    /// playback with the reason, which the window shows.
    ///
    /// The lines to say are handed back rather than said here, so that they
    /// are said with the ring's lock let go.
    fn failed(&mut self, e: &cpal::StreamError) -> Vec<String> {
        /// Errors in a row, with no buffer between, that are a device gone.
        const GONE: u32 = 100;
        /// How many are said at all.
        const SAID: u32 = 3;
        let mut say = Vec::new();
        self.failures = self.failures.saturating_add(1);
        self.errors = self.errors.saturating_add(1);
        if self.errors <= SAID {
            say.push(format!("audio output error: {e}"));
        }
        if self.lost.is_none()
            && (matches!(e, cpal::StreamError::DeviceNotAvailable) || self.failures >= GONE)
        {
            say.push(format!("audio output lost after {} error(s): {e}", self.errors));
            self.lost = Some(e.to_string());
        }
        say
    }
}

/// How far the sound may stray from the pictures before it is put back.
///
/// **Left to the card, the sound started late and stayed late.** The card
/// was opened and started before the recording was, and played silence
/// through the device's own opening, the demuxer's, the seek and the first
/// decode. Every sample after that was heard that much after the picture it
/// belonged to. Measured from the moment 再生 was pressed to the first
/// sample reaching the card: 0.55 to 0.8 s on a PipeWire desktop, a quarter
/// of it opening the device. The pictures are on the wall clock and drop
/// what is late; the sound had nothing to measure lateness against. A
/// buffer the decode fell behind on added its silence to the delay, and a
/// gap in the recording's own audio took time out of it.
///
/// So the clock does not start until the sound is ready (see [`Start`]), and
/// each buffer compares the head of the ring with the moment it will leave
/// the speaker: now, plus what the host says it still holds. Anything further
/// out than this is set right in one go -- late samples are thrown away,
/// early ones wait behind silence. Only past this, because every correction
/// is heard: 40 ms is under what anyone notices of sound against a face
/// (ITU-R BT.1359 puts that at 45 ms early), and wide enough that the card
/// and the wall clock drifting apart comes to one correction every several
/// minutes rather than one a buffer.
///
/// **What the host holds is not always said.** ALSA's PulseAudio plugin
/// reports a delay of zero, on PipeWire and on PulseAudio alike, so there the
/// sound is heard later than this reckons by the server's own buffer -- 70 ms
/// on the PipeWire desktop above. That is about what the window takes to put
/// a picture on screen once it has it, so the two are left to cancel.
const SLACK: f64 = 0.040;

/// What [`settle`] has had to do over one run, for the log.
#[derive(Default)]
struct Tally {
    /// Frames thrown away because they were late, and how many times.
    dropped: usize,
    drops: usize,
    /// Frames of silence waited because the sound was early.
    waited: usize,
    waits: usize,
}

impl Tally {
    fn say(&self, rate: u32) {
        if self.drops + self.waits > 0 {
            let ms = |n: usize| n as f64 * 1000.0 / rate as f64;
            crate::say!(
                "audio sync: {:.0} ms dropped in {}, {:.0} ms waited in {}",
                ms(self.dropped),
                self.drops,
                ms(self.waited),
                self.waits,
            );
        }
    }
}

/// Bring the head of the ring to `now`, the moment the next buffer will be
/// heard, and say how many frames of silence it should open with.
///
/// Late samples are dropped here, as many bites deep as it takes -- a gap in
/// the recording's timestamps is a bite whose `due` jumps ahead, and that one
/// is then early. Early ones are waited for, up to the whole buffer. See
/// [`SLACK`].
fn settle(q: &mut Feed, now: f64, rate: u32, channels: usize, frames: usize) -> usize {
    let mut dropped = 0;
    while let Some(due) = q.due() {
        let late = now - due;
        if late <= SLACK {
            break;
        }
        let front = q.bites.front().map_or(0, |b| b.frames);
        let n = ((late * rate as f64).round() as usize).clamp(1, front.max(1));
        q.skip(n, rate, channels);
        dropped += n;
    }
    if dropped > 0 {
        q.tally.drops += 1;
        q.tally.dropped += dropped;
    }
    match q.due() {
        Some(due) if due - now > SLACK => {
            let lead = (((due - now) * rate as f64).round() as usize).min(frames);
            q.tally.waits += 1;
            q.tally.waited += lead;
            lead
        }
        _ => 0,
    }
}

/// The instant playback begins at: the one the pictures are paced from and
/// the sound is due against.
///
/// Set by whichever side is ready last to be able to say so -- the sound,
/// when its first samples are in the ring. Taken any earlier and those
/// samples are already late when they get there, and the first half second
/// of every playback is thrown away to catch up; a preview is started from
/// just before a cut more often than not, and that half second is the part
/// being listened to.
///
/// The pictures wait for it, but not forever: see [`Start::wait`].
#[derive(Clone, Default)]
pub struct Start(Arc<Gate>);

#[derive(Default)]
struct Gate {
    at: OnceLock<Instant>,
    lock: Mutex<()>,
    ready: Condvar,
}

impl Start {
    /// It begins now, unless it already has.
    pub fn mark(&self) -> Instant {
        if let Some(at) = self.get() {
            return at;
        }
        let at = *self.0.at.get_or_init(Instant::now);
        let _held = self.0.lock.lock().unwrap();
        self.0.ready.notify_all();
        at
    }

    /// When it began, if it has. Never waits, so the output callback may ask.
    fn get(&self) -> Option<Instant> {
        self.0.at.get().copied()
    }

    /// When it begins, waiting at most `longest` for the other side to say --
    /// after which it begins now. A sound that never comes (a card that will
    /// not open, a stretch with no audio in it) does not hold the pictures
    /// up for longer than that.
    pub fn wait(&self, longest: Duration) -> Instant {
        let held = self.0.lock.lock().unwrap();
        let _held = self
            .0
            .ready
            .wait_timeout_while(held, longest, |_| self.0.at.get().is_none())
            .unwrap();
        *self.0.at.get_or_init(Instant::now)
    }
}

/// Marks a [`Start`] when dropped, however the function holding it returns.
struct Marks<'a>(&'a Start);

impl Drop for Marks<'_> {
    fn drop(&mut self) {
        self.0.mark();
    }
}

/// Block until there is room, or `stop` says to give up. Never blocks forever
/// on a chunk bigger than `cap`: one decoded frame is at most a few thousand
/// samples, far under a second's worth.
fn push(
    ring: &Mutex<Feed>,
    cap: usize,
    stop: &impl Fn() -> bool,
    samples: Vec<f32>,
    bite: Bite,
) -> bool {
    loop {
        if stop() {
            return false;
        }
        {
            let mut q = ring.lock().unwrap();
            // Nothing will ever take it. See [`Feed::failed`].
            if q.lost.is_some() {
                return false;
            }
            if q.samples.len() + samples.len() <= cap || q.samples.is_empty() {
                q.samples.extend(samples);
                q.bites.push_back(bite);
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The slice of a decoded frame, in samples-per-channel, that falls inside
/// `[start, end)` of the source clock. `t` is the frame's own presentation
/// time, and `rate` the rate the samples are in by the time they get here --
/// resampling changes how many there are, not how long they last.
fn frame_window(n: usize, rate: u32, t: f64, start: f64, end: f64) -> Option<(usize, usize)> {
    let dur = n as f64 / rate as f64;
    if t + dur <= start || t >= end {
        return None;
    }
    let lo = (((start - t).max(0.0)) * rate as f64).round() as usize;
    let hi = ((end - t).min(dur) * rate as f64).round().min(n as f64) as usize;
    if hi <= lo {
        None
    } else {
        Some((lo, hi))
    }
}

/// The samples of a packed (interleaved) float frame, as `ffmpeg-next`'s own
/// `plane()` cannot be trusted with: it hands back a slice of `samples()`
/// elements regardless of packing, which for anything but mono is short by a
/// factor of the channel count. The frame is always produced by `resample`
/// below, so its shape is under this module's own control.
fn packed_f32(frame: &ff::frame::Audio, channels: usize) -> &[f32] {
    let n = frame.samples() * channels;
    unsafe { std::slice::from_raw_parts((*frame.as_ptr()).data[0] as *const f32, n) }
}

/// The loudest each of a decoded frame's own channels gets, as a fraction of
/// full scale, and how many channels that was.
///
/// Measured on the frame as the recording holds it -- before the resampling
/// that puts it into whatever shape the card takes -- because that is what
/// the meter is about: a 5.1 broadcast has six bars whether or not the
/// machine can play six channels.
///
/// `ffmpeg-next`'s own `plane()` cannot be used for the same reason
/// [`packed_f32`] exists: it hands back a slice of `samples()` elements
/// whatever the packing, which for an interleaved frame is short by the
/// channel count. The lengths are worked out here instead.
fn frame_peaks(frame: &ff::frame::Audio, out: &mut [f32; METERED]) -> usize {
    use ff::format::sample::Sample;
    // What the samples are laid out in, and what is metered: the first eight
    // of them. The two are not the same number on a recording with more
    // channels than the meter has bars, and an interleaved frame has to be
    // strided by the layout's count or every bar reads the wrong channel.
    let laid = (frame.channels() as usize).max(1);
    let channels = laid.min(METERED);
    out.fill(0.0);
    // A frame can claim more planes than an `AVFrame` has pointers to hold:
    // eight is all there are, and a corrupt header in an off-air recording is
    // enough to ask for a ninth. See `cm::frame_peak`, which learned it the
    // hard way.
    let planar = frame.is_planar();
    let planes = if planar { frame.planes().min(channels) } else { 1 };
    for p in 0..planes {
        let n = if planar {
            frame.samples()
        } else {
            frame.samples() * laid
        };
        // The channel a sample belongs to: the plane itself where the frame
        // is planar, and its place in the interleaving where it is not.
        let of = |i: usize| if planar { p } else { i % laid };
        unsafe {
            let data = (*frame.as_ptr()).data[p];
            if data.is_null() {
                continue;
            }
            match frame.format() {
                Sample::F32(_) => {
                    scan(std::slice::from_raw_parts(data as *const f32, n), of, out, |v| v.abs())
                }
                Sample::F64(_) => {
                    scan(std::slice::from_raw_parts(data as *const f64, n), of, out, |v| {
                        v.abs() as f32
                    })
                }
                Sample::I16(_) => {
                    scan(std::slice::from_raw_parts(data as *const i16, n), of, out, |v| {
                        v.unsigned_abs() as f32 / 32768.0
                    })
                }
                Sample::I32(_) => {
                    scan(std::slice::from_raw_parts(data as *const i32, n), of, out, |v| {
                        v.unsigned_abs() as f32 / 2147483648.0
                    })
                }
                // Eight-bit PCM (a .wav or an old AVI), which is unsigned
                // around 128 -- read as anything else its silence is half
                // scale, and as nothing at all it was a full-scale bar.
                Sample::U8(_) => scan(std::slice::from_raw_parts(data as *const u8, n), of, out, |v| {
                    (f32::from(v) - 128.0).abs() / 128.0
                }),
                // A format nothing here decodes to. Metered as full scale
                // rather than as silence: a meter that reads zero says the
                // recording is silent, which is a worse lie than one that
                // reads loud.
                _ => out[..channels].fill(1.0),
            }
        }
    }
    channels
}

/// One plane's samples, into the peaks they belong to.
fn scan<T: Copy>(
    data: &[T],
    of: impl Fn(usize) -> usize,
    out: &mut [f32; METERED],
    mag: impl Fn(T) -> f32,
) {
    for (i, &v) in data.iter().enumerate() {
        let ch = of(i);
        let m = mag(v);
        if ch < METERED && m > out[ch] {
            out[ch] = m;
        }
    }
}

/// What the ring buffer holds, and what the output stream is asked for.
const PACKED_F32: ff::format::Sample = ff::format::Sample::F32(ff::format::sample::Type::Packed);

/// Convert a decoded frame to interleaved f32 in the format the sound card
/// took. Two conversions in one, and swresample does both.
///
/// The sample format has to be converted whatever the card takes: broadcast
/// audio decodes to whatever its codec's native format is (`audio.rs`'s
/// `Reencoder`, which feeds an AAC-only path, can assume float; a general
/// playback path cannot -- MPEG-1 Layer II, common on Japanese terrestrial
/// broadcasts, does not decode to float here). Letting swresample do it is
/// simpler and safer than hand-rolling one conversion per sample format.
///
/// The rate and the channel layout only have to be converted when the card
/// would not take the source's own, which is the ordinary case on Windows and
/// never happens on Linux -- see `candidates`.
///
/// **The shape it converts from is the frame's, not the track's, and it is
/// asked again of every frame.** A broadcast recording changes shape
/// part-way through: a tuner told to start early opens on the end of the
/// programme before, and a bulletin read in mono ahead of a documentary in
/// stereo is an ordinary evening's television. swresample will not take a
/// frame that is not the shape its context was built for, and the refusal
/// arrived here as an error that ended the playback thread -- so the sound
/// stopped at the instant the programme began, with the picture playing on.
/// A fresh context at the change costs one allocation and carries on. See
/// [`crate::audio::settled_shape`], which is the same fact answered for the
/// side that writes.
fn resample<'a>(
    resampler: &mut Option<ff::software::resampling::Context>,
    out: &'a mut ff::frame::Audio,
    frame: &ff::frame::Audio,
    rate: u32,
    layout: ff::channel_layout::ChannelLayout,
) -> Result<&'a [f32]> {
    // See `unmap_layout`: the layout is copied into the resampler's note of
    // what it was built for, and a custom one is a pointer into this frame.
    crate::audio::unmap_layout(frame);
    crate::audio::name_layout(frame);
    let arriving = ff::software::resampling::context::Definition {
        format: frame.format(),
        channel_layout: frame.channel_layout(),
        rate: frame.rate(),
    };
    if resampler
        .as_ref()
        .is_some_and(|ctx| *ctx.input() != arriving)
    {
        *resampler = None;
    }
    let ctx = match resampler {
        Some(ctx) => ctx,
        None => {
            let ctx = ff::software::resampling::Context::get(
                frame.format(),
                frame.channel_layout(),
                frame.rate(),
                PACKED_F32,
                layout,
                rate,
            )?;
            resampler.insert(ctx)
        }
    };
    // Size the output frame here rather than leave it to `run`, which asks
    // for room for as many samples as went in -- short by the ratio of the
    // rates whenever the card runs faster than the source. Nothing is lost
    // when it is short, swresample keeping what will not fit, but what it
    // keeps never comes back out: the backlog simply grows for as long as
    // playback lasts.
    let room = (frame.samples() * rate as usize).div_ceil(frame.rate().max(1) as usize) + 32;
    *out = ff::frame::Audio::new(PACKED_F32, room, layout);
    ctx.run(frame, out)?;
    Ok(packed_f32(out, out.channels() as usize))
}

/// Where each of the card's channels takes its sample from, for the counts
/// the card and libav put in different orders.
///
/// libav writes a layout's channels in the order of their bits -- front
/// left, front right, centre, LFE, back left, back right, then the sides --
/// and so do Windows and macOS. ALSA does not: its 5.1 is front left, front
/// right, rear left, rear right, centre, LFE, and its 7.1 adds the sides
/// after that, and every ALSA device a desktop routes to (the PulseAudio and
/// PipeWire plugins included) reads interleaved samples that way. Handed
/// libav's order, a 5.1 recording played its centre from the rear left and
/// its surrounds from the centre and the LFE -- and a sound server folding it
/// to two speakers put the dialogue on one side at a fraction of its level.
fn card_order(channels: u16) -> Option<&'static [usize]> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    match channels {
        5 => Some(&[0, 1, 3, 4, 2]),
        6 => Some(&[0, 1, 4, 5, 2, 3]),
        8 => Some(&[0, 1, 4, 5, 2, 3, 6, 7]),
        _ => None,
    }
}

/// The layout the card is fed in, for a count of channels.
///
/// libav's four is 4.0 -- front left, front right, centre, back centre --
/// and ALSA's is quad, front and rear pairs, with no centre in it to reorder
/// into. So four channels are mixed to quad on the way, which keeps the
/// centre in the front pair and the back centre in the rear one rather than
/// playing the dialogue from the rear left. Everywhere else, and for every
/// other count, it is libav's default and [`card_order`] does the rest.
fn card_layout(channels: u16) -> ff::channel_layout::ChannelLayout {
    if cfg!(target_os = "linux") && channels == 4 {
        return ff::channel_layout::ChannelLayout::QUAD;
    }
    ff::channel_layout::ChannelLayout::default(i32::from(channels))
}

/// The timestamp a seek aims at to land at or before `landing`, in rebased
/// seconds: the front of the file where that is the start of the recording.
/// See `front_or` in [`crate::thumbs`] and `place` in [`crate::preview`].
fn front_of(src: &Source, landing: f64) -> i64 {
    if landing > 0.0 {
        ((landing + src.start_time) * ff::ffi::AV_TIME_BASE as f64) as i64
    } else {
        crate::input::HEAD_SEEK
    }
}

/// A decoder that can read `src`'s track from wherever the reading starts,
/// given the first of its frames read (`data`): one opened again with the
/// track's program config element, where its frames name their channels in
/// one carried only now and then ([`crate::aac::decodable`]), as the writers
/// open theirs. Opened from the middle of such a track (2.1 AAC made by
/// FFmpeg), every frame failed to decode and the preview played silence.
/// `None` for every other track, which is every broadcast's: its decoder is
/// kept as it is.
fn reopened_for(params: &ff::codec::Parameters, data: &[u8], src: &Source, idx: usize) -> Option<ff::decoder::Audio> {
    if params.id() != ff::codec::Id::AAC {
        return None;
    }
    let f = crate::adts::AdtsFormat::parse(data).filter(|f| f.channel_config == 0)?;
    // SAFETY: read, not kept.
    let given = if unsafe { (*params.as_ptr()).extradata_size } > 0 {
        // What `aac::decodable` gives back unchanged.
        params.clone()
    } else {
        let asc = head_pce_of(src, idx).and_then(|pce| crate::adts::asc_with_pce(&f, &pce))?;
        with_extradata(params, &asc)?
    };
    ff::codec::context::Context::from_parameters(given).ok()?.decoder().audio().ok()
}

/// Whether [`reopened_for`] has had its answer from `data`: from any frame
/// of a track that is not AAC, or that states its own configuration, and
/// from the first whose ADTS header can be read on one that does not. A
/// first frame read with a damaged header -- the reading can start on one --
/// left the decoder as it was, and a track naming its channels in a program
/// config element was heard without them from there (2.1 made by FFmpeg
/// played on two channels, its LFE silent).
fn looked_at(params: &ff::codec::Parameters, data: &[u8]) -> bool {
    params.id() != ff::codec::Id::AAC
        // SAFETY: read, not kept.
        || unsafe { (*params.as_ptr()).extradata_size } > 0
        || crate::adts::AdtsFormat::parse(data).is_some()
}

/// [`crate::aac::head_pce`] of `src`'s track `idx`, read once per recording
/// for the process: by its name, length and time of writing, as `--verify`
/// keeps an MPEG-4 record. Asked afresh, every meter reading of the editor
/// (one a picture step) and every play start opened the recording again and
/// read up to 512 of the track's frames for the element. A recording that
/// cannot be weighed is read every time, as before.
fn head_pce_of(src: &Source, idx: usize) -> Option<Vec<u8>> {
    let url = &src.input.url;
    let Some(weight) = std::fs::metadata(url).ok().and_then(|m| Some((m.len(), m.modified().ok()?))) else {
        return crate::aac::head_pce(url, idx);
    };
    remembered_pce((url.clone(), weight.0, weight.1, idx), || crate::aac::head_pce(url, idx))
}

type PceKey = (String, u64, std::time::SystemTime, usize);

/// The answer kept under `key`, or `read`'s, kept. Eight recordings at most;
/// a recording that has changed replaces its own entry.
fn remembered_pce(key: PceKey, read: impl FnOnce() -> Option<Vec<u8>>) -> Option<Vec<u8>> {
    type Kept = Vec<(PceKey, Option<Vec<u8>>)>;
    static KEPT: Mutex<Kept> = Mutex::new(Vec::new());
    if let Some((_, pce)) = KEPT.lock().ok()?.iter().find(|(k, _)| *k == key) {
        return pce.clone();
    }
    let pce = read();
    if let Ok(mut all) = KEPT.lock() {
        all.retain(|(k, _)| !(k.0 == key.0 && k.3 == key.3));
        if all.len() >= 8 {
            all.remove(0);
        }
        all.push((key, pce.clone()));
    }
    pce
}

/// `params` with `asc` for its extradata, as [`crate::aac::decodable`] gives
/// them.
fn with_extradata(params: &ff::codec::Parameters, asc: &[u8]) -> Option<ff::codec::Parameters> {
    let mut params = params.clone();
    // SAFETY: the copy is this function's own; the buffer is allocated the
    // way libavcodec frees it, with the padding it expects.
    unsafe {
        let p = params.as_mut_ptr();
        let pad = ff::ffi::AV_INPUT_BUFFER_PADDING_SIZE as usize;
        let buf = ff::ffi::av_mallocz(asc.len() + pad) as *mut u8;
        if buf.is_null() {
            return None;
        }
        std::ptr::copy_nonoverlapping(asc.as_ptr(), buf, asc.len());
        ff::ffi::av_freep(std::ptr::addr_of_mut!((*p).extradata) as *mut std::ffi::c_void);
        (*p).extradata = buf;
        (*p).extradata_size = asc.len() as i32;
    }
    Some(params)
}

/// Put interleaved samples in libav's order into the card's. See
/// [`card_order`].
fn to_card_order(samples: &mut [f32], channels: u16) {
    let Some(order) = card_order(channels) else {
        return;
    };
    let n = channels as usize;
    let mut held = [0f32; 8];
    for frame in samples.chunks_exact_mut(n) {
        held[..n].copy_from_slice(frame);
        for (to, &from) in frame.iter_mut().zip(order) {
            *to = held[from];
        }
    }
}

/// Devices to fall back on, best first, when the host default will not open.
/// All of them are ALSA names: this is the Linux problem below, and on hosts
/// that have no such PCMs the list simply finds nothing.
const FALLBACKS: [&str; 3] = ["pipewire", "pulse", "sysdefault"];

/// Hand the ring buffer to the sound card, padding with silence whenever the
/// decode has not kept up, and at whatever [`Volume`] says.
///
/// The level is walked from the one the last buffer ended at to the one
/// standing now, across the buffer, rather than applied whole. A gain that
/// steps is a step in the waveform, and a step in a waveform is a click --
/// which is exactly what ミュート would otherwise be, in the middle of the
/// loudest moment of a programme. Twenty milliseconds is far too short to
/// hear as a fade and quite long enough to not hear as a click.
fn build_stream(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    ring: &Arc<Mutex<Feed>>,
    volume: &Volume,
    levels: &Levels,
    start: &Start,
) -> Result<cpal::Stream, cpal::BuildStreamError> {
    let feed = ring.clone();
    let failing = ring.clone();
    let level = volume.clone();
    let meter = levels.clone();
    let start = start.clone();
    let channels = config.channels.max(1) as usize;
    let rate = config.sample_rate.0;
    let mut was = level.get();
    device.build_output_stream(
        config,
        move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
            let want = level.get();
            let frames = (data.len() / channels).max(1);
            let mut q = feed.lock().unwrap();
            // Asked for a buffer, so whatever went wrong before has passed.
            q.failures = 0;
            // Kept to the clock once there is one. Until then nothing has
            // been handed over, and there is nothing to keep in time.
            let lead = match start.get() {
                Some(began) => {
                    // When this buffer will be heard: now, and behind what
                    // the host says it still holds. See [`SLACK`].
                    let stamp = info.timestamp();
                    let held = stamp.playback.duration_since(&stamp.callback).unwrap_or_default();
                    let now = (began.elapsed() + held).as_secs_f64();
                    settle(&mut q, now, rate, channels, frames)
                }
                None => 0,
            };
            // What was actually there to play. A buffer the decode did not
            // keep up with is padded with silence below, and silence nobody
            // recorded is not something to meter.
            let had = (q.samples.len() / channels).min(frames - lead);
            for (i, out) in data.iter_mut().enumerate() {
                // Per frame, not per sample: the two channels of one instant
                // are one instant, and they are scaled by the one number.
                let frame = i / channels;
                let at = frame as f32 / frames as f32;
                let s = if frame < lead { 0.0 } else { q.samples.pop_front().unwrap_or(0.0) };
                *out = s * (was + (want - was) * at);
            }
            // Under the same lock, and before it is let go: the peaks behind
            // the samples just played are what the meter is about.
            q.pass(had, rate, |bite| meter.eat(bite));
            drop(q);
            was = want;
        },
        move |e| {
            let said = failing.lock().map(|mut q| q.failed(&e)).unwrap_or_default();
            for line in said {
                crate::say!("{line}");
            }
        },
        None,
    )
}

/// ~20ms of frames. See `play_audio` for why the period is chosen here rather
/// than left to the host to answer.
fn fixed_period(rate: u32) -> cpal::BufferSize {
    cpal::BufferSize::Fixed((rate / 50).max(256))
}

/// A stream the sound card took, and the format it took it in -- which is not
/// necessarily the source's.
struct Output {
    stream: cpal::Stream,
    sample_rate: u32,
    channels: u16,
}

/// The configurations worth offering `device`, best first.
///
/// The source's own rate and layout come first, playing them untouched being
/// one conversion fewer. Linux takes them: cpal's default output is ALSA's
/// `default`, which is a `plug` chain, and `plug` converts whatever the card
/// itself cannot do.
///
/// **Windows does not.** WASAPI's shared mode mixes every application at one
/// format, and an `IAudioClient` will only be initialised in that format --
/// `IsFormatSupported` answers anything else with `S_FALSE` and the nearest
/// match, which cpal reports as `StreamConfigNotSupported`. That format is
/// whatever the machine's sound settings say, so a 48 kHz broadcast is silent
/// on an output set to 44.1 kHz, and a 5.1 broadcast is silent on any stereo
/// output. Asking the device what it mixes at and meeting it there is the
/// whole of the fix; `resample` is then given one more thing to convert.
///
/// The last candidates give up the fixed period. That is an ALSA workaround
/// (see `play_audio`), and `snd_pcm_hw_params_set_buffer_size` refuses an
/// exact size the card cannot take -- 44.1 kHz lands on 882 frames, which a
/// power-of-two card will not have.
fn candidates(device: &cpal::Device, want: (u32, u16)) -> Vec<cpal::StreamConfig> {
    let mut formats = vec![want];
    if let Ok(mixed) = device.default_output_config() {
        let mixed = (mixed.sample_rate().0, mixed.channels());
        if mixed != want {
            formats.push(mixed);
        }
    }
    let sized = |&(rate, channels): &(u32, u16), buffer_size| cpal::StreamConfig {
        channels,
        sample_rate: cpal::SampleRate(rate),
        buffer_size,
    };
    let fixed = formats.iter().map(|f| sized(f, fixed_period(f.0)));
    let default = formats.iter().map(|f| sized(f, cpal::BufferSize::Default));
    fixed.chain(default).collect()
}

/// The first of those `device` will take, if any.
fn open_on(
    device: &cpal::Device,
    want: (u32, u16),
    ring: &Arc<Mutex<Feed>>,
    volume: &Volume,
    levels: &Levels,
    start: &Start,
    why: &mut Option<cpal::BuildStreamError>,
) -> Option<Output> {
    for config in candidates(device, want) {
        match build_stream(device, &config, ring, volume, levels, start) {
            Ok(stream) => {
                return Some(Output {
                    stream,
                    sample_rate: config.sample_rate.0,
                    channels: config.channels,
                })
            }
            Err(e) => *why = Some(e),
        }
    }
    None
}

/// Open an output stream on the first device that will take one.
///
/// The host default is the right answer nearly everywhere, but not always.
/// On Linux it is whatever the machine's `alsa.conf` chain resolves
/// `default` to, and a PipeWire desktop that never installed `pipewire-alsa`
/// leaves that chain pointing at the bare sound card -- which PipeWire itself
/// holds open. The card comes back `EBUSY`, cpal turns `EBUSY` into
/// `DeviceNotAvailable`, and the user is told their sound card "has been
/// unplugged" while it is sitting there playing everything else on the
/// desktop. Asking the sound server for its own PCM by name gets us the same
/// device every other application on that desktop is already using.
fn open_output(
    want: (u32, u16),
    ring: &Arc<Mutex<Feed>>,
    volume: &Volume,
    levels: &Levels,
    start: &Start,
) -> Result<Output> {
    let host = cpal::default_host();
    let mut why = None;

    if let Some(device) = host.default_output_device() {
        if let Some(out) = open_on(&device, want, ring, volume, levels, start, &mut why) {
            return Ok(out);
        }
    }

    // Only now, having failed, is it worth enumerating: cpal opens every PCM
    // the ALSA hints mention in order to list it, which is not something to
    // do on the path that works.
    let mut named: Vec<cpal::Device> = host
        .output_devices()
        .map(|ds| {
            ds.filter(|d| matches!(d.name(), Ok(n) if FALLBACKS.contains(&n.as_str())))
                .collect()
        })
        .unwrap_or_default();
    named.sort_by_key(|d| {
        let name = d.name().unwrap_or_default();
        FALLBACKS
            .iter()
            .position(|n| *n == name)
            .unwrap_or(usize::MAX)
    });
    for device in named {
        if let Some(out) = open_on(&device, want, ring, volume, levels, start, &mut why) {
            let name = device.name().unwrap_or_default();
            crate::say!("audio output: default would not open, playing through {name}");
            return Ok(out);
        }
    }

    // Name what was tried: on the failures this guards against, the error
    // cpal hands back describes neither the device nor the format it refused.
    let (rate, channels) = want;
    let tried = FALLBACKS.join(", ");
    Err(match why {
        Some(e) => {
            anyhow!(
                "cannot open audio output for {rate}Hz/{channels}ch (tried default, {tried}): {e}"
            )
        }
        None => anyhow!("no audio output device"),
    })
}

/// Play the audio under `ranges` (the edited timeline's source ranges, same
/// as the video gets), starting at `from`, until `stop()` answers true or the
/// ranges run out, at whatever `volume` says at each moment.
///
/// `from` is heard at `start`, the instant the caller's pictures are paced
/// from, and the rest in step with it. This marks it, once the first of the
/// sound is ready to go -- or on the way out, if it never is. See [`Start`].
///
/// Runs entirely on the calling thread. The `cpal::Stream` it opens is not
/// guaranteed `Send` on every backend, so nothing here may cross a thread
/// boundary once created -- the caller is expected to give this its own
/// thread and simply join it.
#[allow(clippy::too_many_arguments)]
pub fn play_audio(
    src: &Source,
    ranges: &[(f64, f64)],
    from: f64,
    start: &Start,
    volume: &Volume,
    levels: &Levels,
    fold: &Fold,
    stop: impl Fn() -> bool,
) -> Result<()> {
    play_audio_across(
        &[Heard {
            src,
            ranges: ranges.to_vec(),
            from,
            // The cut editor plays the recording as it is. What a fade at a
            // seam does to it is a question with more in it than one pair of
            // numbers -- see `Heard::fades`.
            fades: (0.0, 0.0),
        }],
        start,
        volume,
        levels,
        fold,
        stop,
    )
}

/// One recording's share of a run of playback.
///
/// `ranges` are that recording's own source ranges and `from` the instant
/// within them to begin at, which is what the picture side is already given.
pub struct Heard<'a> {
    pub src: &'a Source,
    pub ranges: Vec<(f64, f64)>,
    pub from: f64,
    /// How long the sound takes to come back at the head of each of those
    /// ranges and to leave at its tail, in seconds. `(0.0, 0.0)` for neither,
    /// which is what an ordinary playback is.
    ///
    /// **What this is for is the seam preview.** A fade at a join is settled
    /// in a window that exists to be judged by ear, and a fade that is only
    /// in the written file cannot be judged at all -- the same argument that
    /// put the pictures of a crossing on screen there rather than six rows
    /// of settings. The curve is [`crate::audio::fade_shape`], which is the
    /// curve the cut writes, so what is heard here is what is written.
    ///
    /// One pair for the whole part rather than one per range: the preview
    /// hands over one range per clip, and the ends of a *cut's* ranges are a
    /// question with more in it -- the two ends of the output fade at
    /// neither, and the pair differs per seam. See `cut::fade_lengths`.
    pub fades: (f64, f64),
}

/// Play several recordings' sound, one after another, through one output.
///
/// What a seam preview needs: the clip before the join, then the clip after
/// it, heard as the joined file will be heard. **Nothing is mixed.** A
/// transition shows two pictures at once but the sound of a join is the one
/// clip and then the other, which is what the cutter writes -- see
/// `crate::cut` -- so this plays them in turn.
///
/// One device for the lot, opened once against the first recording that has
/// any sound. A device opened and closed per clip clicks at the join and
/// costs a fraction of a second's silence there, which on a two second
/// preview is the part being listened to. A second recording at another rate
/// or another channel count is resampled into the open device's format, the
/// way a recording that does not match the card already is.
pub fn play_audio_across(
    parts: &[Heard],
    start: &Start,
    volume: &Volume,
    levels: &Levels,
    fold: &Fold,
    stop: impl Fn() -> bool,
) -> Result<()> {
    // Whatever way this ends, the pictures are not left waiting on it.
    let _mark = Marks(start);
    // The format is the first one with sound in it. A silent clip contributes
    // nothing to play and nothing to open a device for.
    let Some(first) = parts.iter().find(|p| p.src.audio.is_some()) else {
        return Ok(());
    };
    let audio = first.src.audio.clone().expect("just found");
    crate::init()?;

    // `BufferSize::Default` would leave the period to cpal, which asks the
    // device for one. On Linux that question goes through the ALSA-over-
    // PulseAudio plugin most desktops route "default" through, and the answer
    // it gives sends cpal's poll loop into a busy spin -- the output thread
    // pins a core at 100% CPU forever, just to copy a few hundred samples a
    // callback. That CPU is stolen from the video decode this is playing
    // alongside, which is what makes playback heavy, and a thread spinning
    // instead of sleeping between callbacks is what makes the audio itself
    // glitch. Picking a period ourselves sidesteps the plugin's answer
    // entirely; ~20ms is short enough nobody previewing a cut would notice
    // the added latency. `candidates` heads its ladder with that.
    //
    // At the count it is heard in, so a fold asked for before playing opens
    // the card at that count. One asked for part-way through is folded all
    // the same and spread back over the card's channels.
    let want = (audio.sample_rate, fold.of(audio.channels));
    let ring = Arc::new(Mutex::new(Feed::default()));
    let out = open_output(want, &ring, volume, levels, start)?;
    let (rate, channels) = (out.sample_rate, out.channels);
    if (rate, channels) != want {
        crate::say!(
            "audio output: {}Hz/{}ch source played at {rate}Hz/{channels}ch",
            want.0, want.1
        );
    }
    let cap = capacity(rate, channels);
    out.stream
        .play()
        .map_err(|e| anyhow!("cannot start audio output: {e}"))?;

    // Where on the output's clock each part begins: the one after the other,
    // as the pictures are laid out.
    let mut base = 0.0;
    let lost = || ring.lock().unwrap().lost.clone();
    for part in parts {
        if stop() || lost().is_some() {
            break;
        }
        feed_from(part, rate, channels, cap, &ring, fold, &mut base, start, &stop)?;
    }

    // Let the tail play out rather than cutting it off the instant decoding
    // catches up with the ranges.
    while !stop() {
        {
            let q = ring.lock().unwrap();
            if q.samples.is_empty() || q.lost.is_some() {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    // Nothing is coming out of the card any more, whichever way this ended.
    // The meter is left holding whatever the last buffer reached otherwise,
    // which reads as a sound that is still playing.
    levels.clear();
    ring.lock().unwrap().tally.say(rate);
    match lost() {
        Some(why) => Err(anyhow!("the audio output stopped: {why}")),
        None => Ok(()),
    }
}

/// Decode one recording's ranges into an output that is already open.
///
/// The body [`play_audio`] used to be. It is a function of its own so that
/// [`play_audio_across`] can run it twice over one device.
#[allow(clippy::too_many_arguments)]
fn feed_from(
    part: &Heard,
    rate: u32,
    channels: u16,
    cap: usize,
    ring: &Arc<Mutex<Feed>>,
    fold: &Fold,
    base: &mut f64,
    clock: &Start,
    stop: &impl Fn() -> bool,
) -> Result<()> {
    let layout = card_layout(channels);
    let Heard { src, ranges, from, fades } = part;
    let (from, fades) = (*from, *fades);
    let Some(audio) = src.audio.clone() else {
        // Nothing to hear, but the time still passes: a part with no sound
        // takes up its ranges of the output as one with sound does, and the
        // part after it is due that much later. Returned without this, the
        // next clip's sound played from the head of a seam preview.
        for &(a, b) in ranges.iter() {
            let start = a.max(from);
            if start < b - 1e-9 {
                *base += b - start;
            }
        }
        return Ok(());
    };
    let mut ictx = crate::input::demux(&src.input.url)?;
    let idx = audio.stream_index;
    let in_tb = audio.time_base;
    // This track, and the pictures only to know how far the reading has got:
    // a track the programme before this one had and this one does not is
    // otherwise read for to the end of the file, once per range. See
    // [`crate::input::keep_with_pictures`].
    crate::input::keep_with_pictures(&mut ictx, &[idx]);
    let params = ictx
        .stream(idx)
        .ok_or_else(|| anyhow!("stream {idx} vanished"))?
        .parameters();
    let mut decoder = ff::codec::context::Context::from_parameters(params.clone())?
        .decoder()
        .audio()?;
    // Whether the track's frames have been looked at. See [`looked_at`].
    let mut looked = false;
    let mut resampled = ff::frame::Audio::empty();
    let mut folded = ff::frame::Audio::empty();

    'ranges: for &(a, b) in ranges.iter() {
        if stop() {
            break;
        }
        let start = a.max(from);
        if start >= b - 1e-9 {
            continue;
        }
        // Counted the way the pictures count it (see `play` in the GUI):
        // this range takes up `b - start` of the output however much of it
        // the file turns out to hold.
        let here = *base;
        *base += b - start;
        // The frame decoded last, not yet in the ring, and where the frame
        // before it ended. See [`stray_stamp`].
        let mut held: Option<Held> = None;
        let mut heard_to: Option<f64> = None;
        // A frame stamped past the range's end after a gap, waiting on the
        // frame after it: where the sound before it ended, its stamp and its
        // length. See `past_end` below.
        let mut past: Option<(Option<f64>, f64, f64)> = None;
        // Seek a little early rather than exactly on the target: the
        // container's seek is only approximate, and landing late would lose
        // the beginning of the range outright, where landing early just
        // means a moment more gets decoded and trimmed away below.
        //
        // A range from the front is read from the file's front, as the
        // picture side's `place` reads it: a seek aimed at the container's
        // own start lands on a picture, and a broadcast's sound starts before
        // its first one -- the head of a preview from nought played silence.
        let landing = (start - src.seek_margin).max(0.0);
        // Sought again by the track where the first read began past the
        // range's start. See [`by_the_track`].
        let mut by_track = false;
        let mut tried = false;
        'seek: loop {
            if !(by_track && by_the_track(&mut ictx, src, idx, landing)) {
                let target = front_of(src, landing);
                let _ = ictx.seek(target, ..target);
            }
            decoder.flush();
            let again = !tried;
            let mut met = false;
            let mut ends = crate::sound::TrackStop::default();
            // And the conversions after it: a resampler keeps the last few
            // samples it was given to filter the next ones against, and kept
            // across the seek it put the end of the range before at the head of
            // this one, every later sample of it that much late.
            let mut resampler: Option<ff::software::resampling::Context> = None;
            let mut folder: Option<ff::software::resampling::Context> = None;

            let mut frame = ff::frame::Audio::empty();
            let mut packets = ictx.read_packets();
            let mut ahead = VecDeque::new();
            let mut came: Option<f64> = None;
            while let Some((stream, packet)) = next_in_place(&mut packets, &mut ahead, &mut came, src, idx, in_tb, start) {
                if stop() {
                    break 'ranges;
                }
                if stream.index() != idx {
                    // Well past the range with nothing of this track in it.
                    // Leeway, because a transport stream carries its pictures a
                    // little ahead of the sound that goes with them -- and
                    // more where they have run further ahead. See
                    // [`crate::sound::TrackStop`].
                    if ends.picture(crate::audio::read_reached(&stream, &packet, src.start_time), b) {
                        if again && !met {
                            by_track = true;
                            tried = true;
                            continue 'seek;
                        }
                        break;
                    }
                    continue;
                }
                ends.sound(packet.pts().map(|p| p as f64 * in_tb - src.start_time));
                if !met {
                    met = true;
                    let t = packet.pts().map(|p| p as f64 * in_tb - src.start_time);
                    if again && t.is_some_and(|t| t > start) {
                        by_track = true;
                        tried = true;
                        continue 'seek;
                    }
                    // See [`far_back`].
                    if by_track && t.is_some_and(|t| far_back(t, landing)) {
                        by_track = false;
                        continue 'seek;
                    }
                }
                if !looked {
                    if let Some(data) = packet.data() {
                        looked = looked_at(&params, data);
                        if let Some(d) = reopened_for(&params, data, src, idx) {
                            decoder = d;
                        }
                    }
                }
                if decoder.send_packet(&packet).is_err() {
                    continue;
                }
                let mut past_end = false;
                while decoder.receive_frame(&mut frame).is_ok() {
                    let Some(pts) = frame.pts() else { continue };
                    // Resampled for the card, such a frame is hundreds of
                    // megabytes. See `crate::audio::implausible_rate`.
                    if crate::audio::implausible_rate(frame.rate(), rate) {
                        continue;
                    }
                    let t = pts as f64 * in_tb - src.start_time;
                    // **Not on a frame whose stamp alone is past the range**
                    // (see [`stray_stamp`]): taken for the range's end, the
                    // rest of the range played as silence. Such a frame is
                    // left out once the frame after it turns out to be back
                    // inside the range, where the sound goes on; anything
                    // else past the end ends the range, as it always did.
                    if let Some((heard, ahead, lasts)) = past.take() {
                        if !(t < b && stray_stamp(heard, ahead, lasts, t)) {
                            past_end = true;
                            break;
                        }
                    }
                    if t >= b {
                        // Where nothing of the track came before (a range
                        // from the head of the file), from the range's start,
                        // as the cut and `take_range` ask it.
                        let heard = held.as_ref().map(|h| h.at + h.lasts).or(heard_to).or(Some(start));
                        let lasts = frame.samples() as f64 / f64::from(frame.rate().max(1));
                        if heard.is_some_and(|end| t - end > lasts / 2.0 + 1e-3) {
                            past = Some((heard, t, lasts));
                            continue;
                        }
                        past_end = true;
                        break;
                    }
                    // Folded first, where the row is written in fewer channels:
                    // both what is heard and what is metered are the output's.
                    //
                    // A damaged frame the decoder read as some other number of
                    // channels in no order -- 53, at a broadcast's join into a
                    // commercial -- cannot be folded or brought to the card's:
                    // swresample answers EINVAL, and that ended the playback
                    // with the pictures playing on in silence. It is passed over
                    // as a hole, which the next frame's `due` waits out, as the
                    // cut leaves it one (`crate::audio::decode_on`).
                    let unread = |e: anyhow::Error| if frame.channels() != audio.channels { Ok(()) } else { Err(e) };
                    let heard_as = match fold_frame(&mut folder, &mut folded, &frame, fold) {
                        Ok(heard_as) => heard_as,
                        Err(e) => {
                            unread(e)?;
                            continue;
                        }
                    };
                    // Measured before the resampling, so the meter answers for
                    // the recording's channels rather than the card's.
                    let mut peaks = [0f32; METERED];
                    let heard = frame_peaks(heard_as, &mut peaks);
                    let data = match resample(&mut resampler, &mut resampled, heard_as, rate, layout) {
                        Ok(data) => data,
                        Err(e) => {
                            unread(e)?;
                            continue;
                        }
                    };
                    let n = data.len() / channels as usize;
                    if let Some((lo, hi)) = frame_window(n, rate, t, start, b) {
                        let mut samples =
                            data[lo * channels as usize..hi * channels as usize].to_vec();
                        let at = t + lo as f64 / rate as f64;
                        ride_fade(&mut samples, channels, at, rate, (a, b), fades);
                        to_card_order(&mut samples, channels);
                        let due = here + (at - start);
                        let bite = Bite { frames: hi - lo, channels: heard, peaks, due };
                        let lasts = (hi - lo) as f64 / rate as f64;
                        // Handed on once the frame after it is known: see
                        // [`stray_stamp`].
                        if let Some(before) = held.replace(Held { samples, bite, at, lasts }) {
                            if !hand_on(before, at, &mut heard_to, here, start, ring, cap, &stop) {
                                break 'ranges;
                            }
                            // The first of it is in, and the clock can start.
                            clock.mark();
                        }
                    } else if held.is_none() && t + n as f64 / rate as f64 <= start {
                        // Where the sound passed over before the range ends:
                        // the range's first frame is tried against it, as
                        // every later one is against the frame before it (the
                        // rule `take_range` in [`crate::sound`] keeps for the
                        // frame a range opens on).
                        heard_to = Some(t + n as f64 / rate as f64);
                    }
                }
                if past_end {
                    break;
                }
            }
            if again && !met {
                by_track = true;
                tried = true;
                continue 'seek;
            }
            break;
        }
        // The range's last frame, which no frame follows in it.
        if let Some(last) = held.take() {
            if !hand_on(last, f64::INFINITY, &mut heard_to, here, start, ring, cap, &stop) {
                break 'ranges;
            }
            clock.mark();
        }
    }
    Ok(())
}

/// The next packet read, `ahead` before `packets`: of the sound track `idx`
/// of a transport stream, with the frames of one packet of sound stamped
/// ahead together put back where they belong, as the writers put them (see
/// [`crate::sound::knocked_together`]). `came` is where the track's last
/// frame ended, `from` the instant the read is for. [`stray_stamp`] answers
/// for one frame alone: six stamped 2.9 s ahead played as 2.9 s of silence,
/// and past the range's end they silenced the rest of it.
fn next_in_place<'a>(
    packets: &mut crate::input::Packets<'a>,
    ahead: &mut VecDeque<(ff::format::stream::Stream<'a>, ff::Packet)>,
    came: &mut Option<f64>,
    src: &Source,
    idx: usize,
    tb: f64,
    from: f64,
) -> Option<(ff::format::stream::Stream<'a>, ff::Packet)> {
    use crate::sound::{knocked_together, put_back, Knocked};
    let (stream, mut packet) = ahead.pop_front().or_else(|| packets.next())?;
    if !src.on_a_ts || stream.index() != idx {
        return Some((stream, packet));
    }
    let time = |p: &ff::Packet| p.pts().map(|q| (q as f64 * tb - src.start_time, p.duration() as f64 * tb));
    let reach = came.unwrap_or(from);
    if let Some(here) = time(&packet).filter(|&(t, dur)| dur > 0.0 && t - reach > dur / 2.0 + 1e-3) {
        let mut run = vec![here];
        run.extend(ahead.iter().filter(|p| p.0.index() == idx).map_while(|p| time(&p.1)));
        loop {
            match knocked_together(*came, &run) {
                Knocked::Unknown if ahead.len() < 64 * crate::index::REORDERED => {
                    let Some(item) = packets.next() else { break };
                    let at = (item.0.index() == idx).then(|| time(&item.1));
                    ahead.push_back(item);
                    match at {
                        Some(Some(at)) => run.push(at),
                        Some(None) => break,
                        None => {}
                    }
                }
                Knocked::Back(n, by) => {
                    let rest = ahead.iter_mut().filter(|p| p.0.index() == idx).map(|p| &mut p.1);
                    std::iter::once(&mut packet).chain(rest).take(n).for_each(|p| put_back(p, by, tb));
                    break;
                }
                _ => break,
            }
        }
    }
    *came = time(&packet).map(|(t, dur)| t + dur);
    Some((stream, packet))
}

/// A frame ready for the card, held back until the one after it is decoded.
struct Held {
    samples: Vec<f32>,
    bite: Bite,
    /// Where its first sample sits on the recording's clock, and how long it
    /// lasts.
    at: f64,
    lasts: f64,
}

/// **One frame stamped out of place.** A frame whose time alone was knocked
/// ahead -- a bit of its PES header flipped in reception, by a tenth of a
/// second or by hours -- with the frame after it where the sound carries on:
/// due at its stamp, the card waited out the whole of it in silence, the ring
/// full and the decode held, and then threw away everything after it as late
/// (a second of silence per second it was knocked ahead). A real gap in the
/// sound is followed by frames that carry on from the frame after it, and is
/// still waited out (see [`settle`]). The rule `take_range` in
/// [`crate::sound`] and the cut keep: a frame after a gap, whose next frame
/// starts before its middle, goes down end to end.
///
/// `heard_to` is where the frame before it ended, on the recording's clock;
/// `next` where the frame after it starts.
fn stray_stamp(heard_to: Option<f64>, at: f64, lasts: f64, next: f64) -> bool {
    heard_to.is_some_and(|end| at - end > lasts / 2.0 + 1e-3) && next < at + lasts / 2.0
}

/// Put `held` in the ring, due where it belongs given that the frame after it
/// starts at `next` (see [`stray_stamp`]), and move `heard_to` on past it.
/// Whether it went in.
#[allow(clippy::too_many_arguments)]
fn hand_on(
    mut held: Held,
    next: f64,
    heard_to: &mut Option<f64>,
    here: f64,
    start: f64,
    ring: &Mutex<Feed>,
    cap: usize,
    stop: &impl Fn() -> bool,
) -> bool {
    // Where a frame stamped out of place belongs, where it is put there.
    let mut placed = None;
    match *heard_to {
        Some(end) if stray_stamp(*heard_to, held.at, held.lasts, next) => {
            // A whole frame before the frame after it, as the cut and
            // `take_range` lay it: end to end, unless the sound had a real
            // gap before that (the first frame after a dropout, its stamp
            // knocked ahead), which is still waited out.
            let at = if next - held.lasts - end > held.lasts / 2.0 + 1e-3 { next - held.lasts } else { end };
            *heard_to = Some(at + held.lasts);
            placed = Some(at);
        }
        // Where nothing of the track came before it (a range from the head
        // of the file), the frame after it says where it belongs: a whole
        // frame before that one, which starts at least half a frame before
        // this one's stamp -- as `take_range` in [`crate::sound`] lays it.
        // Due at its stamp, the first sound frame of a broadcast knocked
        // 0.73 s ahead held the card in silence for 0.73 s, and the sound
        // behind it was thrown away as late. Where it belongs before the
        // range, it is passed over, as there.
        None if next.is_finite() && next <= held.at - held.lasts / 2.0 => {
            let at = next - held.lasts;
            *heard_to = Some(next);
            if at + held.lasts / 2.0 <= start {
                return true;
            }
            placed = Some(at);
        }
        _ => *heard_to = Some(heard_to.map_or(held.at + held.lasts, |end| end.max(held.at + held.lasts))),
    }
    // Put where it belongs, and only from the range's start: its samples
    // were cut to the range by its stamp, and a frame that belongs across
    // the start played its part before it, the rest of the range that much
    // late.
    if let Some(at) = placed {
        let frames = held.bite.frames;
        let skip = if at < start && held.lasts > 0.0 {
            (((start - at) / held.lasts * frames as f64).round() as usize).min(frames)
        } else {
            0
        };
        if skip > 0 {
            let per = held.samples.len() / frames.max(1);
            held.samples.drain(..skip * per);
            held.bite.frames -= skip;
        }
        held.bite.due = here + (at - start).max(0.0);
        if held.bite.frames == 0 {
            return true;
        }
    }
    push(ring, cap, stop, held.samples, held.bite)
}

/// A decoded frame in the channels it is heard in. See [`Fold`].
///
/// The frame itself where there is nothing to fold -- the ordinary case. A
/// frame whose decoder named no layout (PCM in an .mkv) is folded all the
/// same: `conform` gives it the ordinary layout for its count first, as it
/// does on the way into the cut, and a preview that left such a frame at six
/// channels was playing and metering what the output does not hold. The
/// sample format is kept: the conversion to the card's is [`resample`]'s.
fn fold_frame<'a>(
    folder: &mut Option<ff::software::resampling::Context>,
    folded: &'a mut ff::frame::Audio,
    frame: &'a ff::frame::Audio,
    fold: &Fold,
) -> Result<&'a ff::frame::Audio> {
    let own = frame.channels();
    let to = fold.of(own);
    if to >= own {
        return Ok(frame);
    }
    let layout = ff::channel_layout::ChannelLayout::default(i32::from(to));
    crate::audio::conform(folder, folded, frame, layout, frame.format())
}

/// Ride the fades over one frame's worth of interleaved samples.
///
/// `at` is where the first of them sits on the recording's own clock, and
/// `range` is the stretch being played: the head fade runs from its start and
/// the tail fade back from its end. The two are taken together and the
/// quieter wins, so a range shorter than its two fades has one answer
/// wherever they overlap -- the same rule [`crate::audio`] applies to the
/// frames a cut rewrites.
fn ride_fade(
    samples: &mut [f32],
    channels: u16,
    at: f64,
    rate: u32,
    range: (f64, f64),
    fades: (f64, f64),
) {
    if fades.0 <= 0.0 && fades.1 <= 0.0 {
        return;
    }
    // Neither end takes more than half the range, as `fades_for` holds a
    // written one to; the curve over a short range is otherwise another one.
    let half = ((range.1 - range.0) / 2.0).max(0.0);
    let fades = (fades.0.min(half), fades.1.min(half));
    let channels = channels.max(1) as usize;
    let step = 1.0 / rate as f64;
    for (k, frame) in samples.chunks_mut(channels).enumerate() {
        let t = at + k as f64 * step;
        let gain = crate::audio::fade_shape(t - range.0, fades.0)
            .min(crate::audio::fade_shape(range.1 - t, fades.1));
        if gain < 1.0 {
            for s in frame.iter_mut() {
                *s *= gain;
            }
        }
    }
}

/// How loud each channel is at `time`, over a window `window` seconds long.
///
/// What the meter shows while nothing is playing. The level under the
/// playhead is as much a part of judging where to cut as the picture is --
/// the quiet between a programme and a break is what a commercial boundary
/// sounds like -- and stepping a frame at a time with a meter stuck at zero
/// says nothing at all.
///
/// The recording's own channels rather than the sound card's, because
/// nothing here goes near a card: a 5.1 broadcast has six bars whatever the
/// machine would play it through.
///
/// One seek and a short decode. The caller is expected to hold off until the
/// playhead has settled -- this is a read of the file, and at a frame a
/// keystroke it would be one read per keystroke.
///
/// In the channels the row is heard in, where it is folded: the resampling
/// below lays every frame out at `channels`, and that is a fold whenever it
/// is fewer than the frame's. See [`Fold`].
pub fn peaks_at(src: &Source, time: f64, window: f64, fold: &Fold) -> Result<Vec<f32>> {
    let Some(audio) = src.audio.as_ref() else {
        return Ok(Vec::new());
    };
    crate::init()?;
    let channels = (fold.of(audio.channels) as usize).clamp(1, METERED);
    let mut peaks = vec![0f32; channels];

    let mut ictx = crate::input::demux(&src.input.url)?;
    let idx = audio.stream_index;
    // With the pictures, as `feed_from` reads. See
    // [`crate::input::keep_with_pictures`].
    crate::input::keep_with_pictures(&mut ictx, &[idx]);
    let params = ictx
        .stream(idx)
        .ok_or_else(|| anyhow!("stream {idx} vanished"))?
        .parameters();
    let mut decoder = ff::codec::context::Context::from_parameters(params.clone())?
        .decoder()
        .audio()?;
    // See [`reopened_for`].
    let mut looked = false;

    // Early, as `play_audio` seeks: landing past the moment asked about would
    // meter the wrong instant, and landing early only costs a few frames of
    // decoding that are then passed over.
    let landing = (time - src.seek_margin).max(0.0);
    let layout = ff::channel_layout::ChannelLayout::default(channels as i32);
    let mut resampler: Option<ff::software::resampling::Context> = None;
    let mut resampled = ff::frame::Audio::empty();
    let mut frame = ff::frame::Audio::empty();
    let end = time + window.max(0.0);
    // Sought again by the track where the first read began past the moment
    // asked about. See [`by_the_track`].
    let mut by_track = false;
    let mut tried = false;
    'seek: loop {
        if !(by_track && by_the_track(&mut ictx, src, idx, landing)) {
            let target = front_of(src, landing);
            let _ = ictx.seek(target, ..target);
        }
        decoder.flush();
        let again = !tried;
        let mut met = false;

        let mut ends = crate::sound::TrackStop::default();
        // Where the last frame read ended, and a frame stamped past the
        // window waiting on the one after it. See `past` in `feed_from`.
        let mut ended: Option<f64> = None;
        let mut past: Option<(Option<f64>, f64, f64)> = None;
        let mut packets = ictx.read_packets();
        let mut ahead = VecDeque::new();
        let mut came: Option<f64> = None;
        'packets: while let Some((stream, packet)) =
            next_in_place(&mut packets, &mut ahead, &mut came, src, idx, audio.time_base, time)
        {
            if stream.index() != idx {
                // See [`crate::sound::TrackStop`].
                if ends.picture(crate::audio::read_reached(&stream, &packet, src.start_time), end) {
                    if again && !met {
                        by_track = true;
                        tried = true;
                        continue 'seek;
                    }
                    break;
                }
                continue;
            }
            ends.sound(packet.pts().map(|p| p as f64 * audio.time_base - src.start_time));
            if !met {
                met = true;
                let t = packet.pts().map(|p| p as f64 * audio.time_base - src.start_time);
                if again && t.is_some_and(|t| t > time) {
                    by_track = true;
                    tried = true;
                    continue 'seek;
                }
                // See [`far_back`].
                if by_track && t.is_some_and(|t| far_back(t, landing)) {
                    by_track = false;
                    continue 'seek;
                }
            }
            if !looked {
                if let Some(data) = packet.data() {
                    looked = looked_at(&params, data);
                    if let Some(d) = reopened_for(&params, data, src, idx) {
                        decoder = d;
                    }
                }
            }
            if decoder.send_packet(&packet).is_err() {
                continue;
            }
            while decoder.receive_frame(&mut frame).is_ok() {
                let Some(pts) = frame.pts() else { continue };
                if crate::audio::implausible_rate(frame.rate(), audio.sample_rate) {
                    continue;
                }
                let t = pts as f64 * audio.time_base - src.start_time;
                // At the frame's own rate, as `feed_from` counts it: a frame
                // of another rate than the track states lasts its own length,
                // and counted at the track's it ended early or late -- a frame
                // reaching into the window taken for one wholly before it.
                let own = if frame.rate() > 0 { frame.rate() } else { audio.sample_rate.max(1) };
                let dur = frame.samples() as f64 / f64::from(own);
                // **Not ended by one frame whose stamp alone is past the
                // window** (see [`stray_stamp`]): the frame after it, back
                // inside, says the sound goes on, as `feed_from` asks it at a
                // range's end. Ended there, a broadcast frame knocked ahead by
                // a damaged header left the meter at nothing for the moment.
                if let Some((heard, ahead, lasts)) = past.take() {
                    if !(t < end && stray_stamp(heard, ahead, lasts, t)) {
                        break 'packets;
                    }
                }
                if t >= end {
                    let heard = ended.or(Some(time));
                    if heard.is_some_and(|e| t - e > dur / 2.0 + 1e-3) {
                        past = Some((heard, t, dur));
                        continue;
                    }
                    break 'packets;
                }
                ended = Some(t + dur);
                // Wholly before the window: seeking lands early on purpose.
                if t + dur <= time {
                    continue;
                }
                // A damaged frame read as some other number of channels is
                // passed over, as `feed_from` passes it over: answered with the
                // error, the meter said nothing at all for that moment.
                let data = match resample(&mut resampler, &mut resampled, &frame, audio.sample_rate, layout) {
                    Ok(data) => data,
                    Err(_) if frame.channels() != audio.channels => continue,
                    Err(e) => return Err(e),
                };
                // Only the samples inside the window, not every sample of every
                // frame that overlaps it. A frame of AAC is 21 milliseconds and a
                // picture is 33, so two or three frames reach into one picture's
                // window and each of them brings sound from either side of it.
                // The meter beside the picture read that sound as the picture's
                // own, which is what a mark at a junction was being judged
                // against: half a frame of level that belongs to the frame before
                // and half that belongs to the frame after.
                let rate = audio.sample_rate.max(1) as f64;
                let from = (((time - t) * rate).ceil().max(0.0) as usize).min(data.len() / channels);
                let to = (((end - t) * rate).ceil().max(0.0) as usize).min(data.len() / channels);
                for (i, &s) in data[from * channels..to * channels].iter().enumerate() {
                    let ch = i % channels;
                    let m = s.abs();
                    if m > peaks[ch] {
                        peaks[ch] = m;
                    }
                }
            }
        }
        if again && !met {
            by_track = true;
            tried = true;
            continue 'seek;
        }
        break;
    }
    Ok(peaks)
}

/// Whether a read sought by the track ([`by_the_track`]) for `landing` met
/// its first frame, at `t`, so far before it that the track has nothing
/// near there: it ended long before the pictures do, or stops for minutes.
/// Read on from there, a meter reading or a playback after the end of a
/// recording's sound went through everything from its last frame on; it is
/// read as the first time instead. Sound stored ahead of its pictures is found within a frame
/// (or a cluster) of `landing`. As `tried` in [`crate::sound`].
fn far_back(t: f64, landing: f64) -> bool {
    t < landing - crate::index::OUT_OF_PLACE
}

/// Seek `ictx` by the sound track `idx` itself, to land at or before
/// `landing` (rebased seconds) on its own clock; whether it did.
///
/// **For a read whose seek by the pictures began past what it was for.** A
/// seek is made by the pictures' decode times, and in a recording whose sound
/// is not stored beside the pictures it goes with that lands past the sound
/// wanted, or past all of it: an `ffmpeg`-made slide show in a transport
/// stream or a Matroska file (x264 holds a dozen pictures back to the end of
/// the encode) carries every frame of its sound ahead of its first picture,
/// and played from anywhere but its head the preview was silent and its
/// meter read nothing. A read that reaches back far enough the first time --
/// every other recording -- is never sought this way. As `by_track` in
/// [`crate::sound`].
fn by_the_track(ictx: &mut crate::input::Demux, src: &Source, idx: usize, landing: f64) -> bool {
    let Some(tb) = ictx.stream(idx).map(|s| f64::from(s.time_base())) else { return false };
    let Ok(index) = std::os::raw::c_int::try_from(idx) else { return false };
    if !tb.is_finite() || tb <= 0.0 {
        return false;
    }
    let ts = ((landing + src.start_time) / tb) as i64;
    if std::env::var("SMARTCUT_DEBUG").is_ok() {
        crate::say!("  playback sound sought by the track from {landing:.4}");
    }
    // SAFETY: the context is open and nothing else is reading it.
    unsafe { ff::ffi::av_seek_frame(ictx.as_mut_ptr(), index, ts, ff::ffi::AVSEEK_FLAG_BACKWARD) >= 0 }
}

#[cfg(test)]
mod tests {
    /// The element is read once per recording and track, and again once
    /// the recording has changed.
    #[test]
    fn a_head_pce_is_read_once_per_recording() {
        use std::cell::Cell;
        let reads = Cell::new(0);
        let read = || {
            reads.set(reads.get() + 1);
            Some(vec![0xa0])
        };
        let at = std::time::SystemTime::UNIX_EPOCH;
        let key = |len, idx| ("/no/such/pce-test.ts".to_string(), len, at, idx);
        assert_eq!(super::remembered_pce(key(10, 1), read), Some(vec![0xa0]));
        assert_eq!(super::remembered_pce(key(10, 1), read), Some(vec![0xa0]));
        assert_eq!(reads.get(), 1);
        // Another track of it, and then the recording grown.
        super::remembered_pce(key(10, 2), read);
        assert_eq!(reads.get(), 2);
        super::remembered_pce(key(11, 1), read);
        super::remembered_pce(key(11, 1), read);
        assert_eq!(reads.get(), 3);
        // Nothing found is kept as well.
        let none = || {
            reads.set(reads.get() + 1);
            None
        };
        assert_eq!(super::remembered_pce(key(5, 3), none), None);
        assert_eq!(super::remembered_pce(key(5, 3), none), None);
        assert_eq!(reads.get(), 4);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn surround_goes_out_in_alsa_order() {
        // libav's 5.1: FL FR FC LFE BL BR, numbered for what they are.
        let mut s = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
        super::to_card_order(&mut s, 6);
        // ALSA's: FL FR RL RR FC LFE.
        assert_eq!(s, [1.0, 2.0, 5.0, 6.0, 3.0, 4.0, 1.0, 2.0, 5.0, 6.0, 3.0, 4.0]);
        // 7.1: FL FR FC LFE BL BR SL SR -> FL FR RL RR FC LFE SL SR.
        let mut s: Vec<f32> = (1..=8).map(|c| c as f32).collect();
        super::to_card_order(&mut s, 8);
        assert_eq!(s, [1.0, 2.0, 5.0, 6.0, 3.0, 4.0, 7.0, 8.0]);
        // Stereo is the same everywhere.
        let mut s = vec![1.0, 2.0];
        super::to_card_order(&mut s, 2);
        assert_eq!(s, [1.0, 2.0]);
    }

    use super::*;

    const RATE: u32 = 48_000;

    /// A ring of stereo bites, each `frames` long and due at the given times.
    fn ring(bites: &[(f64, usize)]) -> Feed {
        let mut q = Feed::default();
        for &(due, frames) in bites {
            q.samples.extend(std::iter::repeat_n(1.0, frames * 2));
            q.bites.push_back(Bite { frames, channels: 2, peaks: [0.0; METERED], due });
        }
        q
    }

    #[test]
    fn a_late_start_is_dropped_up_to_now() {
        // The first sound arrived 300 ms after playback began.
        let mut q = ring(&[(0.0, 1024), (1024.0 / 48e3, 24_000)]);
        let lead = settle(&mut q, 0.3, RATE, 2, 960);
        assert_eq!(lead, 0);
        assert!((q.due().unwrap() - 0.3).abs() < 1.0 / 48e3);
        assert_eq!(q.samples.len(), q.bites.iter().map(|b| b.frames * 2).sum::<usize>());
        assert_eq!(q.tally.dropped, 14_400);
    }

    #[test]
    fn inside_the_slack_nothing_moves() {
        let mut q = ring(&[(0.0, 1024)]);
        assert_eq!(settle(&mut q, 0.030, RATE, 2, 960), 0);
        assert_eq!(settle(&mut q, -0.030, RATE, 2, 960), 0);
        assert_eq!(q.bites.front().unwrap().frames, 1024);
    }

    #[test]
    fn a_frame_stamped_ahead_alone_is_put_back() {
        let f = 1024.0 / 48e3;
        // Knocked 0.364 s ahead, the frame after it where the sound goes on.
        assert!(stray_stamp(Some(10.0), 10.0 + 0.364, f, 10.0 + f));
        // A real gap: the frame after carries on from it.
        assert!(!stray_stamp(Some(10.0), 10.5, f, 10.5 + f));
        // Frames end to end, a stamp a millisecond off, the head of a range,
        // and the last frame of one.
        assert!(!stray_stamp(Some(10.0), 10.0, f, 10.0 + f));
        assert!(!stray_stamp(Some(10.0), 10.001, f, 10.001 + f));
        assert!(!stray_stamp(None, 10.364, f, 10.0 + f));
        assert!(!stray_stamp(Some(10.0), 10.364, f, f64::INFINITY));
    }

    #[test]
    fn a_frame_stamped_ahead_goes_where_the_next_says() {
        let f = 1024.0 / 48e3;
        let held = |at: f64| Held {
            samples: vec![0.0; 1024 * 2],
            bite: Bite { frames: 1024, channels: 2, peaks: [0.0; METERED], due: at - 9.0 },
            at,
            lasts: f,
        };
        let due = |heard: f64, at: f64, next: f64| {
            let ring = Mutex::new(Feed::default());
            let mut heard_to = Some(heard);
            assert!(hand_on(held(at), next, &mut heard_to, 0.0, 9.0, &ring, 1 << 20, &|| false));
            let due = ring.lock().unwrap().due().unwrap();
            (due, heard_to.unwrap())
        };
        // End to end, where the sound carries on.
        let (d, h) = due(10.0, 10.364, 10.0 + f);
        assert!((d - 1.0).abs() < 1e-9 && (h - (10.0 + f)).abs() < 1e-9);
        // After a real gap of half a second (the first frame after a
        // dropout, its stamp knocked ahead): after the gap, not before it.
        let (d, h) = due(10.0, 10.864, 10.5 + f);
        assert!((d - 1.5).abs() < 1e-9 && (h - (10.5 + f)).abs() < 1e-9);
    }

    #[test]
    fn a_gap_in_the_recording_is_waited_out() {
        // 100 ms missing between two frames: the second is early by that much.
        let mut q = ring(&[(0.2, 480)]);
        assert_eq!(settle(&mut q, 0.1, RATE, 2, 960), 960);
        assert_eq!(settle(&mut q, 0.18, RATE, 2, 960), 0);
    }

    #[test]
    fn a_device_that_keeps_failing_is_gone() {
        let glitch = || {
            cpal::StreamError::BackendSpecific {
                err: cpal::BackendSpecificError { description: "glitch".into() },
            }
        };
        // A stray error between buffers is not a device gone.
        let mut q = Feed::default();
        for _ in 0..1000 {
            q.failed(&glitch());
            q.failures = 0; // a buffer asked for, as the output callback does
        }
        assert!(q.lost.is_none());
        // An unbroken run of them is: ALSA's worker retries at once, forever.
        for _ in 0..100 {
            q.failed(&glitch());
        }
        assert!(q.lost.is_some());
        // And a device that says so is gone at the first word.
        let mut q = Feed::default();
        q.failed(&cpal::StreamError::DeviceNotAvailable);
        assert!(q.lost.is_some());
    }

    #[test]
    fn the_pictures_wait_for_the_sound_but_not_forever() {
        let start = Start::default();
        let other = start.clone();
        let marked = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            other.mark()
        });
        let waited = start.wait(Duration::from_secs(5));
        assert_eq!(waited, marked.join().unwrap());

        let alone = Start::default();
        let asked = Instant::now();
        alone.wait(Duration::from_millis(20));
        assert!(asked.elapsed() >= Duration::from_millis(20));
        assert_eq!(alone.mark(), alone.get().unwrap());
    }
}
