//! A coarse thumbnail track and a scene index, both built in one pass.
//!
//! Hovering the scrubber has to put a picture on screen as fast as the
//! pointer moves, which rules out decoding on demand -- a seek plus a GOP is
//! a few hundred milliseconds and the requests would queue up behind the
//! pointer. So the pictures are decoded once, up front, and kept.
//!
//! Scene detection wants the same pass. Comparing successive key pictures is
//! what finds a cut, and the key pictures are exactly what is being decoded
//! for the thumbnails, so the scene index costs a few hundred bytes on top of
//! work already being done.
//!
//! Only intra pictures are touched: about eight times cheaper than a full
//! decode, and broadcast material carries one every half second, which is
//! finer than either job needs.

use anyhow::{anyhow, bail, Result};
use ffmpeg_next as ff;
use crate::input::ReadPackets;

use crate::Source;

pub struct ThumbOptions {
    /// Shortest spacing between kept thumbnails. Every key picture is
    /// compared, but only pictures this far apart are held as images.
    ///
    /// A floor, not the spacing. What is kept are key pictures, and a
    /// recording puts those where it likes, so the pictures land wherever
    /// the material's own entry points are and the floor is merely what
    /// they are never closer together than. What they turned out to be is
    /// [`Track::interval`], and that is the number a caller wants.
    ///
    /// Zero means "keep every key picture", which is what a scroll search
    /// wants: dragging across the film strip shows the held pictures, so
    /// their spacing is the granularity of the scroll.
    pub interval: f64,
    /// Ceiling on what the held pictures may come to, in bytes, whatever
    /// `interval` says. A recording whose entry points would not fit widens
    /// its own spacing rather than filling memory.
    ///
    /// **In bytes rather than in pictures**, which is what it used to be. The
    /// two are the same thing only where a picture is always the same size,
    /// and a 192-pixel JPEG runs from 3 KB on a disc's clean 1080p to 8 KB on
    /// a noisy broadcast. Counted in pictures the ceiling stopped being about
    /// memory and became about *length*: 4000 of them is a floor of the
    /// recording's length over 4000, which is nothing on half an hour and
    /// 2.1 s on a 2 h 20 m film -- coarser than the film strip's own cells,
    /// so every cell of it missed the track and was decoded out of the
    /// recording instead. Measured on a VC-1 disc that was every refresh, at
    /// a quarter to three quarters of a second each.
    ///
    /// What the number is worth is therefore read off the pictures as they
    /// are made; see [`Collector::min_gap`].
    pub max_bytes: usize,
    /// Thumbnail width, in pixels.
    pub width: u32,
    /// Picture difference below which nothing counts as a cut, however quiet
    /// the recording is. Without it, a still programme would report a scene
    /// change at every twitch.
    pub floor: f64,
    /// How far above the recording's own typical difference a cut has to
    /// stand. Read from the material because a talk show and a music video
    /// disagree by an order of magnitude about what "typical" is.
    pub over_typical: f64,
    /// Never report scenes closer together, on average, than this. A guard
    /// against material where the whole picture churns.
    pub min_spacing: f64,
    /// How many cores the pass may decode on. Zero, the default, is all of
    /// them.
    ///
    /// Said only by the clip list, whose passes run behind an open cut
    /// editor and must leave it something to decode with. What it buys is a
    /// decoder apiece rather than threads inside one; see
    /// [`crate::entrypool::width`], which is also where a large picture
    /// brings the number down again.
    pub threads: usize,
}

impl Default for ThumbOptions {
    fn default() -> Self {
        Self {
            interval: 0.0,
            // Enough that every entry point of anything anyone opens here is
            // held: the longest recording in question is a disc title, and
            // three hours of one carries around 20 000 of them. Past that the
            // spacing widens, which is the old behaviour and the right one --
            // it is simply no longer reached by an ordinary film.
            max_bytes: 256 << 20,
            width: 192,
            floor: 0.055,
            over_typical: 3.0,
            min_spacing: 3.0,
            threads: 0,
        }
    }
}

pub struct Thumb {
    pub time: f64,
    pub jpeg: Vec<u8>,
}

pub struct Track {
    pub width: u32,
    /// The spacing the held pictures actually sit at -- the median gap
    /// between neighbours -- which is what a caller must assume when
    /// deciding whether they are fine enough for its purpose.
    ///
    /// **Measured, not asked for.** [`ThumbOptions::interval`] and the budget
    /// they have to fit in only set a floor -- usually none at all; what is
    /// held are key pictures, so the spacing is the material's. On a 2 m 46 s
    /// BS Fuji recording the floor is zero and the pictures land 0.50 s apart
    /// -- and a caller told the floor would answer a scrub from held pictures
    /// that are nowhere near fine enough for it.
    pub interval: f64,
    /// How far into the recording the track speaks for. A finished one speaks
    /// for the whole of it; one handed over while it is still being built
    /// speaks only for what has been decoded, and the caller has to stop
    /// asking past here -- `nearest` is happy to answer with the last picture
    /// it has, which is the wrong picture rather than no picture.
    pub covered: f64,
    /// Held images, in time order.
    pub thumbs: Vec<Thumb>,
    /// Times of the key pictures that open a new scene, in time order.
    pub scenes: Vec<f64>,
    /// The difference that had to be exceeded to make that list, and the
    /// recording's typical difference -- both reported so the choice can be
    /// judged rather than trusted.
    pub threshold: f64,
    pub typical: f64,
}

impl Track {
    /// The held picture nearest `time`, for a hover preview.
    pub fn nearest(&self, time: f64) -> Option<&Thumb> {
        if self.thumbs.is_empty() {
            return None;
        }
        let i = self.thumbs.partition_point(|t| t.time < time);
        let cand = [i.wrapping_sub(1), i];
        cand.iter()
            .filter_map(|&j| self.thumbs.get(j))
            .min_by(|a, b| (a.time - time).abs().total_cmp(&(b.time - time).abs()))
    }

    /// The spacing the held pictures sit at *between `a` and `b`*, or `None`
    /// where there are fewer than two of them in that stretch to measure
    /// from.
    ///
    /// [`Self::interval`] is the same measurement over the whole recording,
    /// and on broadcast material the two are the same number: a GOP is half a
    /// second wherever you look. A disc is not like that. It puts an entry
    /// point at every scene change on top of one a second or so, so a minute
    /// of fast cutting holds pictures twice as thickly as a minute of
    /// dialogue, and the recording's median says nothing about either. A
    /// caller asking "are these fine enough to answer me with" is asking
    /// about the stretch it is drawing, so it is that stretch that has to
    /// answer.
    ///
    /// A stretch that is not one -- backwards, or either end not a number --
    /// is nothing to measure rather than a slice to panic on.
    pub fn spacing_over(&self, a: f64, b: f64) -> Option<f64> {
        if !(a <= b) {
            return None;
        }
        let i = self.thumbs.partition_point(|t| t.time < a - 1e-6);
        let j = self.thumbs.partition_point(|t| t.time <= b + 1e-6);
        // Out of order only in a damaged cache, where the two searches can
        // cross; that too is nothing to measure.
        spacing(self.thumbs.get(i..j)?)
    }

    pub fn scene_after(&self, time: f64) -> Option<f64> {
        self.scenes.iter().copied().find(|&s| s > time + 1e-3)
    }

    pub fn scene_before(&self, time: f64) -> Option<f64> {
        self.scenes.iter().rev().copied().find(|&s| s < time - 1e-3)
    }
}

/// The spacing a run of held pictures sits at, or `None` when there are
/// fewer than two of them and nothing can be told.
pub fn spacing(thumbs: &[Thumb]) -> Option<f64> {
    median_gap(
        &thumbs
            .windows(2)
            .map(|w| w[1].time - w[0].time)
            .collect::<Vec<_>>(),
    )
}

/// What a run of gaps amounts to as a spacing: their median.
///
/// The median rather than the mean, or the smallest. Key pictures are not
/// evenly spaced -- a recording carries one every half second and then an
/// extra one wherever the picture changes enough to be worth it, and a
/// damaged or abandoned stretch leaves a gap of seconds. The mean is dragged
/// up by the long gaps and the minimum is decided by a single short one;
/// neither is the spacing anything on screen actually sees. On a BS Fuji
/// recording the gaps run from 0.27 s to 6.5 s and the median is 0.50 s,
/// which is what the film strip is really drawn at.
///
/// Shared with the callers who have to weigh a spacing they are *asking*
/// for against the one the pictures sit at, so that the two numbers are
/// arrived at the same way.
pub fn median_gap(gaps: &[f64]) -> Option<f64> {
    if gaps.is_empty() {
        return None;
    }
    let mut sorted = gaps.to_vec();
    sorted.sort_by(f64::total_cmp);
    Some(sorted[sorted.len() / 2])
}

/// Width and height of the picture signature, in cells.
const SIG_W: usize = 16;
const SIG_H: usize = 9;
const SIG: usize = SIG_W * SIG_H;

/// What a picture is reduced to for the scene index; see [`signature`].
pub type Signature = [u8; SIG];

/// Reduce a picture to a grid of block averages of its luma.
///
/// Coarse on purpose: a scene change moves whole regions of the picture, and
/// anything finer would answer camera shake as loudly.
fn signature(frame: &ff::frame::Video) -> [u8; SIG] {
    let (w, h) = (frame.width() as usize, frame.height() as usize);
    let mut out = [0u8; SIG];
    // Eight bits a sample whatever the picture was decoded in. See
    // [`crate::Luma8`].
    let luma = crate::Luma8::of(frame);
    if !luma.holds(w, h) {
        return out;
    }
    for cy in 0..SIG_H {
        let y0 = cy * h / SIG_H;
        let y1 = (((cy + 1) * h) / SIG_H).max(y0 + 1);
        for cx in 0..SIG_W {
            let x0 = cx * w / SIG_W;
            let x1 = (((cx + 1) * w) / SIG_W).max(x0 + 1);
            let (mut sum, mut n) = (0u32, 0u32);
            // Sampling every fourth pixel: the block mean is all that is
            // wanted and reading them all costs sixteen times as much.
            let mut y = y0;
            while y < y1 {
                let mut x = x0;
                while x < x1 {
                    sum += luma.at(x, y) as u32;
                    n += 1;
                    x += 4;
                }
                y += 4;
            }
            out[cy * SIG_W + cx] = (sum / n.max(1)) as u8;
        }
    }
    out
}

fn distance(a: &[u8; SIG], b: &[u8; SIG]) -> f64 {
    let sum: u32 = a.iter().zip(b).map(|(x, y)| x.abs_diff(*y) as u32).sum();
    sum as f64 / (SIG as f64 * 255.0)
}

/// What one entry picture amounts to once it has been looked at, and all that
/// is kept of it: its signature, for the picture after it to be measured
/// against, and its image where one was made.
///
/// The split exists so the expensive half can happen anywhere. Reducing a
/// picture and encoding it are per-picture work that nothing else depends on,
/// so they run on whichever core decoded it -- see [`crate::entrypool`] --
/// while [`Collector::take`], which has to see the pictures in the order the
/// file holds them, stays on the one thread and is cheap.
pub struct Made {
    pub time: f64,
    pub sig: Signature,
    /// `None` where the picture was not worth holding an image of, which the
    /// caller decides with [`Collector::wants`].
    pub jpeg: Option<Vec<u8>>,
}

/// Reduce a picture, and encode it where it is going to be kept.
pub fn look(
    time: f64,
    frame: &ff::frame::Video,
    sar: f64,
    width: u32,
    keeping: bool,
) -> Result<Made> {
    Ok(Made {
        time,
        sig: signature(frame),
        jpeg: match keeping {
            true => Some(crate::preview::encode_jpeg(frame, sar, width)?),
            false => None,
        },
    })
}

/// Somewhere to hand key pictures as they come out of a decoder.
///
/// Split out from [`build`] because there are two ways to arrive at the same
/// pictures. Building the proxy decodes the whole recording anyway and knows
/// which pictures are its access points, so it feeds them straight in and the
/// track costs nothing beyond the JPEGs; opening a recording that already has
/// a proxy runs [`build`] over the proxy instead. Either way the track is
/// made the same, which is what lets the two be used interchangeably.
pub struct Collector<'a> {
    opts: &'a ThumbOptions,
    /// The recording's sample aspect, applied when a picture is encoded so
    /// that a 4:3 recording comes back 4:3 whatever its coded width says.
    sar: f64,
    /// How long the recording is, as well as it is known -- which at the head
    /// of a one-pass read is only what the container claimed. See
    /// [`Self::min_gap`].
    duration: f64,
    /// The gap between each kept picture and the one before it, which is
    /// what the spacing is measured from. Kept here rather than read back
    /// off the pictures because [`Self::take_new`] moves those out.
    gaps: Vec<f64>,
    /// The time of the last picture kept, for the gap to the next one.
    last_kept: Option<f64>,
    thumbs: Vec<Thumb>,
    diffs: Vec<(f64, f64)>,
    prev: Option<[u8; SIG]>,
    keep_from: f64,
    /// The last time fed in, which is how far the pictures held so far
    /// speak for.
    seen: f64,
    /// How many key pictures have been offered, and how many of those were
    /// kept and what they came to. The first is the recording's own rate of
    /// entry points and the other two are what one of them weighs; between
    /// them they say whether holding all of them would fit. See
    /// [`Self::min_gap`].
    ///
    /// Counted here rather than read off `thumbs`, which [`Self::take_new`]
    /// moves out from under them.
    fed: usize,
    kept: usize,
    bytes: usize,
}

/// What one held picture is assumed to weigh until some have been made.
///
/// Only the first second or so of a read goes by on this, and what it decides
/// is whether that second is held finely or not at all -- so it is set where
/// a wrong guess is harmless: broadcast material, the heavier of the two.
const SEED_BYTES: usize = 8 << 10;

impl<'a> Collector<'a> {
    pub fn new(src: &'a Source, opts: &'a ThumbOptions) -> Self {
        Self::about(src.duration, src.video.sample_aspect_ratio, opts)
    }

    /// As [`Self::new`], for a caller that has no [`Source`] yet.
    ///
    /// The one-pass read has none: the index is what a `Source` is mostly
    /// made of, and it does not exist until the read that this is collecting
    /// during has finished. What the collector actually wants of a recording
    /// is these two numbers. See [`crate::scan_with_pictures`].
    pub fn about(duration: f64, sar: f64, opts: &'a ThumbOptions) -> Self {
        Self {
            opts,
            sar,
            duration,
            gaps: Vec::new(),
            last_kept: None,
            thumbs: Vec::new(),
            diffs: Vec::new(),
            prev: None,
            keep_from: f64::NEG_INFINITY,
            seen: 0.0,
            fed: 0,
            kept: 0,
            bytes: 0,
        }
    }

    /// What one held picture weighs, as well as it is known.
    fn each(&self) -> f64 {
        if self.kept == 0 {
            SEED_BYTES as f64
        } else {
            (self.bytes as f64 / self.kept as f64).max(1.0)
        }
    }

    /// Nothing is kept closer together than this. A floor only -- see
    /// [`Track::interval`] for why it is not the answer to "how far apart
    /// are the pictures".
    ///
    /// Worked out afresh each time rather than once, because none of the three
    /// numbers it rests on is known at the start. The length may still be
    /// wrong -- a program stream does not record its own, and libavformat has
    /// been seen to work out eight seconds for an hour of DVD -- so the longer
    /// of what the container claimed and what has actually gone past is used,
    /// which makes the floor correct itself as the read goes on: the first few
    /// seconds are held too finely and everything after them is held right.
    /// What a picture weighs and how thickly the recording carries entry
    /// points are likewise only learnt by reading it.
    ///
    /// **Nothing is thinned at all where holding all of it would fit.** That
    /// is the case worth getting right, because it is the one the film strip
    /// lives in: its cells stand on the recording's own entry points, so a
    /// track missing any of them is a strip that has to decode. Only once the
    /// budget will not stretch to every entry point does a floor appear, and
    /// then it spreads what is left of the budget over what is left of the
    /// recording.
    ///
    /// The projection counts the pictures *offered* rather than the ones kept.
    /// Thinning lowers the rate they are kept at, so a projection made from
    /// that would report the budget safe again the moment it began thinning,
    /// and the floor would come and go by turns.
    fn min_gap(&self) -> f64 {
        let known = self.duration.max(self.seen);
        let each = self.each();
        // Too early to have measured a rate; the first second is held whole.
        if self.fed < 2 || self.seen < 1.0 {
            return self.opts.interval;
        }
        let entry_points = self.fed as f64 * (known / self.seen);
        if entry_points * each <= self.opts.max_bytes as f64 {
            return self.opts.interval;
        }
        let left = self.opts.max_bytes.saturating_sub(self.bytes) as f64;
        // A read that has gone past the length the container claimed has no
        // idea how much is left: taken as nothing, the floor came out zero
        // and every picture was held however far past the budget it went.
        // As much again as has been read is assumed instead, which keeps
        // what is held within the budget whatever the real length turns out
        // to be.
        let ahead = if self.duration > self.seen { known - self.seen } else { self.seen };
        self.opts.interval.max(ahead / (left / each).max(1.0))
    }

    /// The spacing images are actually being kept at, falling back to the
    /// floor while there are too few of them to have measured anything.
    pub fn interval(&self) -> f64 {
        median_gap(&self.gaps).unwrap_or(self.min_gap())
    }

    /// The pictures collected since this was last called.
    ///
    /// For handing a track over while it is still being made: the film strip
    /// and the scroll search want held pictures long before the pass that is
    /// producing them has reached the end of the file. Taken rather than
    /// copied, so the pictures are not held twice -- what [`Self::finish`]
    /// returns is then only the tail, and whoever has been taking the rest
    /// owns them and must put the two back together.
    pub fn take_new(&mut self) -> Batch {
        Batch {
            thumbs: std::mem::take(&mut self.thumbs),
            width: self.opts.width,
            interval: self.interval(),
            covered: self.seen,
        }
    }

    /// Whether a picture at `time` is far enough from the last one held to be
    /// worth an image of its own.
    ///
    /// Asked before the picture is encoded, so that a pass which is thinning
    /// does not pay for images it is about to drop. A caller that cannot ask
    /// -- one encoding on another thread, which does not know where the
    /// thinning has got to -- encodes anyway and [`Self::take`] drops it.
    pub fn wants(&self, time: f64) -> bool {
        time >= self.keep_from
    }

    /// Whether this picture is worth looking at at all.
    pub fn open_to(&self, time: f64) -> bool {
        time >= -1.0
    }

    /// Offer a key picture, presented at `time`.
    pub fn feed(&mut self, time: f64, frame: &ff::frame::Video) -> Result<()> {
        if !self.open_to(time) {
            return Ok(());
        }
        let made = look(time, frame, self.sar, self.opts.width, self.wants(time))?;
        self.take(made);
        Ok(())
    }

    /// Offer a key picture that has already been looked at.
    ///
    /// The order-dependent half of [`Self::feed`], and the only half that has
    /// to happen on one thread: a picture is measured against the one before
    /// it, and how finely they are held depends on what the ones already held
    /// have come to.
    pub fn take(&mut self, made: Made) {
        let Made { time, sig, jpeg } = made;
        if !self.open_to(time) {
            return;
        }
        self.seen = time;
        self.fed += 1;
        if let Some(p) = &self.prev {
            self.diffs.push((time, distance(p, &sig)));
        }
        self.prev = Some(sig);

        if let Some(jpeg) = jpeg.filter(|_| self.wants(time)) {
            if let Some(prev) = self.last_kept {
                self.gaps.push(time - prev);
            }
            self.last_kept = Some(time);
            self.kept += 1;
            self.bytes += jpeg.len();
            // After the picture is counted, not before: what the floor is
            // worth depends on what the pictures have turned out to weigh,
            // and this one is now part of that answer.
            self.keep_from = time + self.min_gap();
            self.thumbs.push(Thumb { time, jpeg });
        }
    }

    /// The finished track. `duration` is the recording's real length, which
    /// the one-pass read only learns when the read is over -- see
    /// [`crate::index::Index::end`] -- and which is what the scene marks are spaced
    /// against.
    pub fn finish(self, duration: f64) -> Track {
        let interval = self.interval();
        let (scenes, threshold, typical) = mark_scenes(&self.diffs, duration, self.opts);
        Track {
            width: self.opts.width,
            interval,
            // The pass is over, so the track speaks for the whole recording
            // -- including any tail with no key picture in it at all.
            covered: f64::INFINITY,
            thumbs: self.thumbs,
            scenes,
            threshold,
            typical,
        }
    }
}

/// Pictures collected since the last hand-over, and what a track made of them
/// would have to say about itself.
pub struct Batch {
    pub thumbs: Vec<Thumb>,
    pub width: u32,
    /// The spacing measured over everything kept so far, not just over
    /// these: the pictures already handed over are the same pass and the
    /// same material, and a whole run is a steadier measurement than a
    /// half-second of one.
    pub interval: f64,
    /// How far into the recording the pass producing these has read.
    pub covered: f64,
}

impl Batch {
    /// A track holding just these.
    ///
    /// It speaks only for what has been read so far, and it has no scene
    /// index: a scene is a difference between two key pictures measured
    /// against what is typical of the whole recording, and that is not known
    /// until the pass ends.
    pub fn into_track(self) -> Track {
        Track {
            width: self.width,
            interval: self.interval,
            covered: self.covered,
            thumbs: self.thumbs,
            scenes: Vec::new(),
            threshold: 0.0,
            typical: 0.0,
        }
    }
}

/// How often the pictures collected so far are handed to a `share` callback.
///
/// The point of handing them over at all is that whatever is waiting for the
/// track -- the film strip, the scroll search, the mark cards -- stops having
/// to decode the recording, so this wants to be short. It is a `Vec` moved
/// across a callback, so short costs nothing.
pub const SHARE_EVERY: std::time::Duration = std::time::Duration::from_millis(500);

/// Decode every key picture once: keep some as images, compare them all.
pub fn build(
    src: &Source,
    opts: &ThumbOptions,
    progress: Option<Box<dyn FnMut(f64) + Send>>,
) -> Result<Track> {
    build_with(src, opts, progress, None, None)
}

/// As [`build`], but handing the pictures over as they are made and stopping
/// when asked.
///
/// The pass runs for around ten seconds on half an hour of 1440x1080 MPEG-2,
/// and until it finishes there is nothing but the recording to answer the
/// film strip from -- a seek and a GOP for every cell. These are the same
/// pictures, decoded in order from the start, so the part already gone past
/// answers instantly while the rest is still being read. **They are moved,
/// not copied**: what comes back then holds only the tail, and a caller that
/// took some owns them and must put the two halves back together.
///
/// **The pictures are decoded on every core the pass is allowed**, which is
/// what [`crate::entrypool`] is for and where the ten seconds above comes
/// from: an entry picture decodes on its own, so which core it decodes on is
/// nobody's business but the pool's. What is still done here, on this thread
/// and in the order the file holds them, is [`Collector::take`] -- the
/// measuring against the picture before, and the thinning.
///
/// `stop` is asked between packets; answering true abandons the pass.
pub fn build_with(
    src: &Source,
    opts: &ThumbOptions,
    progress: Option<Box<dyn FnMut(f64) + Send>>,
    share: Option<Box<dyn FnMut(Batch) + Send>>,
    stop: Option<Box<dyn Fn() -> bool + Send>>,
) -> Result<Track> {
    build_with_sound(src, opts, progress, share, stop, false).map(|(track, _)| track)
}

/// As [`build_with`], and where `sound` is asked for, the outline of the
/// first audio track out of the same read (see [`crate::wave::WaveBuilder`]).
///
/// None where the recording has no sound to outline, or where the decoder
/// for it could not be opened: the pictures are what this pass is for, and
/// the outline can still be read on its own later.
pub fn build_with_sound(
    src: &Source,
    opts: &ThumbOptions,
    mut progress: Option<Box<dyn FnMut(f64) + Send>>,
    mut share: Option<Box<dyn FnMut(Batch) + Send>>,
    stop: Option<Box<dyn Fn() -> bool + Send>>,
    sound: bool,
) -> Result<(Track, Option<crate::wave::Wave>)> {
    crate::init()?;
    let mut ictx = crate::input::demux(&src.input.url)?;
    let idx = src.video.stream_index;
    let mut wave = if sound && src.audio.is_some() {
        crate::wave::WaveBuilder::new(src, &ictx).ok()
    } else {
        None
    };
    // From the head as the cut reads it: read on from the open, except where
    // the open has already lost some of it -- a Matroska file with a WebVTT
    // block libavformat cannot parse, whose first two seconds of pictures and
    // sound the open's look ahead threw away. See
    // [`crate::sound::sought_at_head`]; before the discards, as there.
    //
    // Where the outline rides along, as [`crate::wave::read_wave`] reads the
    // head: also from the cluster the sound starts in where that is ahead of
    // the first key picture's (see [`crate::sound::sound_from_head`]), or the
    // ride-along outline of such a file drew its first 0.85 s as silence and
    // the outline read on its own did not. That cluster is the pictures'
    // first one or comes before it -- the same one where the sound starts
    // ahead of the key picture inside it -- and read from its first block it
    // hands over the pictures the same either way.
    match &wave {
        Some(w) => {
            let _ = crate::sound::sound_from_head(&mut ictx, &src.input.url, w.stream_index);
        }
        None => {
            if crate::sound::sought_at_head(&ictx, &src.input.url) {
                let target = crate::input::head_seek(&ictx);
                let _ = ictx.seek(target, ..target);
            }
        }
    }
    // The pass reads the pictures and nothing else, and a stream left on
    // costs the pictures on some recordings. See [`crate::input::keep_only`].
    // The sound, where it is being outlined, is the one exception: it is
    // what saves the outline a read of its own.
    match &wave {
        Some(w) => crate::input::keep_only(&mut ictx, &[idx, w.stream_index]),
        None => crate::input::keep_only(&mut ictx, &[idx]),
    }
    let params = ictx
        .stream(idx)
        .ok_or_else(|| anyhow!("video stream vanished"))?
        .parameters();

    let mut collector = Collector::new(src, opts);
    // With the entry points the index lists that libavformat does not flag:
    // an AVCHD disc entering on plain I pictures had no thumbnail at all. See
    // [`crate::EntryPictures::of`].
    let mut entries = crate::EntryPictures::of(src);
    // Each entry picture may go to any decoder of the pool, and one opened
    // past the IDR a splice's second encode restated its sets on decoded it
    // by the first encode's: see [`crate::preview::InForce`].
    let mut in_force = crate::preview::InForce::pool(&params, &src.video);
    in_force.opens_at_head();
    // And the MPEG-4 Part 2 VOL in force: see [`crate::preview::VolInForce`].
    let mut vols = crate::preview::VolInForce::pool(&params);
    let mut told = -1.0;
    let mut shared = std::time::Instant::now();

    let (sar, width) = (src.video.sample_aspect_ratio, opts.width);
    let mut pool = crate::entrypool::Pool::new(
        params,
        &src.video,
        src.start_time,
        crate::entrypool::width(opts.threads, &src.video),
        // Behind the rest of the machine. Nobody is watching this pass
        // picture by picture -- what waits on it is a film strip that fills
        // in as it goes, and a list that will say 完了 whenever it says it --
        // so it takes the cores that are going spare rather than the cores.
        // See [`crate::nice`].
        crate::entrypool::Standing::Behind,
        // The worker cannot ask how far the thinning has got -- that answer
        // depends on the pictures in front of this one, which may still be
        // being decoded elsewhere -- so it makes the image every time and
        // `take` drops the ones it turns out not to want. Nothing is thinned
        // at all unless the recording's entry points would not fit in memory;
        // see [`Collector::min_gap`].
        move |t, frame| look(t, frame, sar, width, true),
    )?;

    // A picture that has come back, measured against its neighbours and
    // either held or dropped. The progress and the hand-over both belong
    // here rather than beside the decode: they are about how much of the
    // recording has been *collected*, and that is this thread's business.
    let mut take = |collector: &mut Collector, made: Made| {
        let t = made.time;
        collector.take(made);
        if let Some(f) = progress.as_mut() {
            let done = (t / src.duration.max(1e-9)).clamp(0.0, 1.0);
            if done - told >= 0.01 {
                told = done;
                f(done);
            }
        }
        if let Some(f) = share.as_mut() {
            if shared.elapsed() >= SHARE_EVERY {
                shared = std::time::Instant::now();
                f(collector.take_new());
            }
        }
    };

    // One picture's packets: the key packet, and the one behind it where the
    // material is field coded and the picture is two.
    let mut pending: Vec<ff::Packet> = Vec::new();
    // Which stretch of a recorder's clip the pictures are in, so that an
    // entry picture the cut never writes is not held either: see
    // [`crate::preview::Stretches`].
    let mut stretches = crate::preview::Stretches::new(src);
    // An entry picture whose packet carries no time -- an IDR of an H.264
    // `.mpg` that the index lists -- is given the time the cut gives it:
    // passed over, it had no thumbnail and no scene change could be found
    // on it. See [`crate::preview::Untimed`].
    let mut untimed = crate::preview::Untimed::new(&src.video);
    let mut strays = crate::preview::Strays::new(src);
    let mut reading = untimed.paired(ictx.read_packets(), idx);
    while let Some((stream, mut packet, doubted)) = strays.read(&mut reading) {
        if let Some(f) = stop.as_ref() {
            if f() {
                bail!("abandoned");
            }
        }
        if stream.index() != idx {
            if let Some(w) = wave.as_mut() {
                if stream.index() == w.stream_index {
                    w.feed(&packet);
                }
            }
            continue;
        }
        // Non-key packets are not merely discarded but never handed over:
        // the decoder would still have to parse them to throw them away.
        //
        // Skipping is done here rather than with `skip_frame`, which would be
        // wrong: that switch is per *picture*, and an interlaced access unit
        // is not always one picture. Broadcast MPEG-2 switches between frame
        // and field coding as it goes, and a field-coded entry point is an I
        // top field followed by a *P* bottom field -- one packet, two
        // pictures. AVDISCARD_NONKEY throws the bottom field's slices away
        // for being P, leaving half a picture decoded or none at all. On a
        // BS Fuji recording that lost 351 of 3371 entry points in runs tens
        // of seconds long, and the film strip filled the holes with whatever
        // picture happened to be nearest.
        //
        // Which packets those are is [`crate::EntryPictures`]: a key packet
        // is the whole of an entry picture until the material is PAFF, where
        // it is the first field of one and the packet behind it is the rest.
        // A half held from the stretch before is a field whose partner the
        // recorder never wrote: what follows is the next stretch, whose first
        // packet is no picture's second half. Dropped, as [`crate::preview`]'s
        // walk drops it there.
        untimed.place(&mut packet, doubted);
        // A key picture whose own time is damage, at the time the walk put
        // it back: see [`crate::preview::Strays`].
        strays.mend(src, &mut packet, src.video.time_base, &mut reading);
        in_force.see(&packet);
        if stretches.reach(packet.position()) {
            pending.clear();
            entries.broke();
        }
        let step = entries.step(&packet);
        if step != crate::Step::Skip {
            in_force.mend(&mut packet, &mut |at, record| {
                Some(crate::preview::sets_before(src, at, record))
            });
            vols.mend(&mut packet, src, src.video.time_base);
        }
        match step {
            crate::Step::Skip => continue,
            // Half a picture: nothing can come out until its partner goes in,
            // and the partner is the next packet, so the pair is one job.
            crate::Step::Half => pending.push(packet),
            crate::Step::Whole => {
                pending.push(packet);
                // Timed by the first of its packets that says, as the strip's
                // entry runs time it; one that says nothing is decoded and
                // timed by what comes out, as before.
                let at = pending
                    .iter()
                    .find_map(|p| p.pts())
                    .map(|pts| pts as f64 * src.video.time_base - src.start_time);
                if at.is_some_and(|t| stretches.outside(t)) {
                    pending.clear();
                    continue;
                }
                pool.push(std::mem::take(&mut pending));
                // Whatever the pool has finished in the meantime, in the
                // order the file holds it -- which is what the drain below
                // each picture used to buy, and buys here still. A decoder
                // orders what it hands back by the picture order count, and
                // the counts of pictures that were not consecutive in the
                // stream say nothing about which of them comes first: fed the
                // entry pictures of a Blu-ray alone, one h.264 decoder handed
                // back 1814 of the disc's 1992, a tenth of them out of order
                // and one of them eight seconds early. Both halves of that
                // are damage -- a picture arriving before one already
                // collected is measured against the wrong neighbour, and one
                // arriving behind the spacing is dropped for being too close
                // to it.
                while let Some(made) = pool.ready() {
                    for m in made? {
                        take(&mut collector, m);
                    }
                }
            }
        }
    }
    for made in pool.drain() {
        for m in made? {
            take(&mut collector, m);
        }
    }
    if let Some(f) = progress.as_mut() {
        f(1.0);
    }

    Ok((collector.finish(src.duration), wave.map(|w| w.finish())))
}

/// Turn the per-key-picture differences into a list of scene starts.
fn mark_scenes(diffs: &[(f64, f64)], duration: f64, opts: &ThumbOptions) -> (Vec<f64>, f64, f64) {
    if diffs.is_empty() {
        return (Vec::new(), opts.floor, 0.0);
    }
    let mut sorted: Vec<f64> = diffs.iter().map(|d| d.1).collect();
    sorted.sort_by(f64::total_cmp);
    let typical = sorted[sorted.len() / 2];

    let mut threshold = (typical * opts.over_typical).max(opts.floor);
    // Material where everything moves would otherwise report a cut every
    // half second; raise the bar until the marks are at least plausibly far
    // apart, taking the threshold straight off the distribution.
    let cap = (duration / opts.min_spacing).max(1.0) as usize;
    let over = |th: f64| sorted.iter().filter(|&&d| d >= th).count();
    if over(threshold) > cap {
        threshold = sorted[sorted.len().saturating_sub(cap).min(sorted.len() - 1)];
    }
    if std::env::var_os("SMARTCUT_DEBUG_SCENES").is_some() {
        let q = |p: f64| sorted[((sorted.len() - 1) as f64 * p) as usize];
        crate::say!(
            "diffs n={} p50={:.4} p75={:.4} p90={:.4} p95={:.4} p99={:.4} max={:.4}",
            sorted.len(),
            q(0.50),
            q(0.75),
            q(0.90),
            q(0.95),
            q(0.99),
            q(1.0)
        );
    }
    let scenes = diffs
        .iter()
        .filter(|d| d.1 >= threshold)
        .map(|d| d.0)
        .collect();
    (scenes, threshold, typical)
}

/// The picture a cut happens on, nearest `at`.
///
/// Not "the nearest mark in the scene index": that index is built from key
/// pictures half a second apart, and a commercial has cuts of its own, so the
/// nearest mark to an estimated boundary is as likely to be one of those as
/// the one at the edge. This decodes the window itself and takes the largest
/// change between consecutive pictures, which is the cut -- and answers with
/// `at` unchanged when there is no cut in the window worth the name.
pub fn cut_near(src: &Source, at: f64, window: f64, floor: f64) -> Result<f64> {
    let seen = differences_near(src, at, window)?;
    Ok(cut_from(&seen, at, floor))
}

/// Does the picture change on any frame within `window` of `at`?
///
/// The question `cut_near` answers with a time, asked of an instant that is
/// only a candidate. A commercial junction is a place the picture is
/// replaced, so a silence with no change on it is a pause in a programme and
/// not the head of a break.
pub fn cut_within(src: &Source, at: f64, window: f64, floor: f64) -> Result<bool> {
    Ok(differences_near(src, at, window)?
        .iter()
        .any(|&(_, d)| d >= floor))
}

/// The difference between each pair of consecutive pictures around `at`.
///
/// Split out of [`cut_near`] so that what the rule is applied to can be
/// looked at on its own; `examples/cutdiag.rs` is what does the looking.
pub fn differences_near(src: &Source, at: f64, window: f64) -> Result<Vec<(f64, f64)>> {
    crate::init()?;
    let fd = src.video.frame_duration();
    let from = (at - window).max(0.0);
    let entry = src
        .points
        .iter()
        .rev()
        .find(|p| p.time <= from + 1e-9)
        .map(|p| p.time)
        .unwrap_or(0.0);
    // Not from inside a stretch no cut writes: see [`before_the_hole`].
    let entry = before_the_hole(src, entry);
    let until = at + window;

    let mut ictx = crate::input::demux(&src.input.url)?;
    let idx = src.video.stream_index;
    // Straight to the byte the entry point starts at where the index has it.
    // Failing that, a transport stream seeks by byte position of its own
    // reckoning and can land a GOP late, so aim early and read forward.
    // Never on the entry point itself for an H.264 program stream: see
    // [`crate::preview::Untimed::reads_back`].
    let landed = if crate::preview::Untimed::reads_back(src) {
        None
    } else {
        crate::index::seek_to_entry(&mut ictx, src, entry)
    };
    // From the open at the head where the pictures are not the stream the
    // seek goes by: see [`crate::preview::read_from_the_open`].
    let head = src.points.first().is_none_or(|p| entry - src.seek_margin <= p.time);
    if landed.is_none() && !(head && crate::preview::read_from_the_open(&ictx, src)) {
        let target = front_or(src, entry - src.seek_margin);
        let _ = ictx.seek(target, ..target);
        crate::index::past_stamp(&mut ictx);
    }
    let landed = landed.and_then(|at| crate::preview::Landed::at(src, at));
    // After the seek, for the reason [`crate::input::keep_only`] gives.
    crate::input::keep_only(&mut ictx, &[idx]);
    let params = ictx
        .stream(idx)
        .ok_or_else(|| anyhow!("video stream vanished"))?
        .parameters();
    let mut decoder = crate::video_context(params)?.decoder().video()?;

    let mut seen: Vec<(f64, [u8; SIG])> = Vec::new();
    // The last picture before the window, on a recording with seams: where a
    // seam lies between it and the window's first picture, that pair is the
    // junction the cut writes, and it is measured. The recorder left no
    // pictures in the clock between the two stretches -- half a second and
    // more -- so a window opening in that hole held only the next stretch's
    // pictures, and the change at the seam, the one a CM boundary or a
    // silence there is asking about, was not in it: `cut_near` answered a
    // change half a second into the programme and `cut_within` none at all.
    // Read straight on (0.8.26) the seam's broken leading pictures stood in
    // for it. Nothing changes on a recording without seams.
    let mut before: Option<(f64, [u8; SIG])> = None;
    let ahead = if landed.is_none() { crate::preview::Ahead::new(src, entry) } else { None };
    decode_on(src, &mut ictx, &mut decoder, landed, ahead, |t, frame| {
        if t > until + fd {
            return false;
        }
        if t >= from - fd {
            if seen.is_empty() {
                if let Some((b, sig)) = before.take() {
                    if src.joins.iter().any(|j| j.time > b && j.time <= t + fd / 4.0) {
                        seen.push((b, sig));
                    }
                }
            }
            seen.push((t, signature(frame)));
        } else if !src.joins.is_empty() {
            before = Some((t, signature(frame)));
        }
        true
    });
    seen.sort_by(|a, b| a.0.total_cmp(&b.0));
    Ok(seen
        .windows(2)
        .map(|w| (w[1].0, distance(&w[0].1, &w[1].1)))
        .collect())
}

/// Decode the pictures from wherever `ictx` stands, handing each one and its
/// instant to `visit` in the order they are shown, until it answers false or
/// the read ends. A window ending in a hole in the recording lost the last
/// picture before it, which the decoder hands over behind the first ones past
/// it: see [`crate::preview::ShownOrder`].
///
/// **A recorder's seam is read across as [`crate::preview`]'s walk reads
/// it**: the decoder is drained of the stretch before it, and a picture
/// outside the stretch it was read in is passed over -- one of the stretch
/// before that runs past where the plan ends it, or a leading picture of the
/// stretch after that is stamped before it begins, whose references were
/// never recorded. See [`crate::preview::Stretches`]. Read straight on, the
/// two stretches' pictures met on the joined clock, sorted in among each
/// other, and the wreckage of those leading pictures was the largest change
/// in the window: the scene search (↑↓) and a CM boundary put on a picture
/// stood in the clock no cut writes (a SONY title, 1755.049 between a
/// stretch that ends at 1754.619 and the next one's first picture at
/// 1755.111). Nothing changes on a recording without seams.
///
/// `landed` is the entry point a seek by byte put the read at, whose picture
/// a program stream can hand over mistimed; see [`crate::preview::Landed`].
/// `ahead`, what the read takes in before the entry point it was sought
/// back from, for the order alone; see [`crate::preview::Ahead`].
fn decode_on(
    src: &Source,
    ictx: &mut crate::input::Demux,
    decoder: &mut ff::decoder::Video,
    mut landed: Option<crate::preview::Landed>,
    mut ahead: Option<crate::preview::Ahead>,
    mut visit: impl FnMut(f64, &ff::frame::Video) -> bool,
) {
    let idx = src.video.stream_index;
    let time = |frame: &ff::frame::Video| {
        frame
            .pts()
            .map(|pts| pts as f64 * src.video.time_base - src.start_time)
    };
    let mut frame = ff::frame::Video::empty();
    let mut stretches = crate::preview::Stretches::new(src);
    // The sets in force where the read opens, for a key picture that carries
    // none: see [`crate::preview::InForce`]. `decoder` is fresh from the
    // stream's parameters.
    let mut in_force = match ictx.stream(idx) {
        Some(stream) => crate::preview::InForce::single(&stream.parameters(), &src.video),
        None => crate::preview::InForce::off(),
    };
    // And the MPEG-4 Part 2 VOL in force: see [`crate::preview::VolInForce`].
    let mut vols = match ictx.stream(idx) {
        Some(stream) => crate::preview::VolInForce::single(&stream.parameters()),
        None => crate::preview::VolInForce::off(),
    };
    let mut order = crate::preview::ShownOrder::of(src);
    // Whether the decoder holds anything a drain would hand back.
    let mut fed = false;
    // A picture whose packet carries no time, given the one the cut gives
    // it: see [`crate::preview::Untimed`]. Knowing the record's sets, as
    // the read opens at a seek: an x264 `.mp4` remuxed to `.mpg` states them
    // at its head alone.
    let mut untimed = match ictx.stream(idx) {
        Some(stream) => crate::preview::Untimed::knowing(&src.video, &stream.parameters()),
        None => crate::preview::Untimed::new(&src.video),
    };
    // **The three things [`crate::preview`]'s walk does to the packets before
    // the decoder, done here too**, so that the window is the pictures the
    // cut writes and the editor shows: an MPEG-4 Part 2 picture with no time
    // ([`crate::cut::Mpeg4Untimed`]), the B-VOPs an interlaced MPEG-4 Part 2
    // read opens on ([`crate::cut::Mpeg4LeadingB`]), and an AVCHD disc's
    // entry picture that is an I picture libavcodec will not show from (see
    // `walk`). Without the last, nothing came out of a read on such a disc:
    // the window never filled, and the read went on to the end of the title
    // -- a minute and a half of decoding for one `--cut-near` on an hour's
    // title, and once per candidate for the commercial detection. Each acts
    // on that shape alone; every other recording is read as before.
    let record = ictx.stream(idx).map(|s| s.parameters());
    let mut vol_untimed = crate::cut::Mpeg4Untimed::default();
    let mut leading_b = record.as_ref().map(crate::cut::Mpeg4LeadingB::new);
    let mut keyed_in = false;
    let mut shown_any = false;
    let mut strays = crate::preview::Strays::new(src);
    let mut reading = untimed.paired(ictx.read_packets(), idx);
    while let Some((stream, mut packet, doubted)) = strays.read(&mut reading) {
        if stream.index() != idx {
            continue;
        }
        // See [`crate::preview::Landed`].
        crate::preview::Landed::mend(&mut landed, &mut packet, src);
        untimed.place(&mut packet, doubted);
        // See [`crate::preview::Strays`].
        strays.mend(src, &mut packet, src.video.time_base, &mut reading);
        if let Some(pts) = vol_untimed.pts_of(src, &packet, src.video.time_base, || {
            record.as_ref().and_then(crate::cut::mpeg4_config)
        }) {
            packet.set_pts(Some(pts));
        }
        in_force.see(&packet);
        if crate::preview::Ahead::before(&mut ahead, &packet, src) {
            continue;
        }
        let was = stretches.clone();
        if stretches.reach(packet.position()) && fed {
            fed = false;
            let _ = decoder.send_eof();
            while decoder.receive_frame(&mut frame).is_ok() {
                shown_any = true;
                let Some(t) = time(&frame) else { continue };
                if was.outside(t) {
                    continue;
                }
                if !order.push(t, &frame, &mut visit) {
                    return;
                }
            }
            if !order.finish(&mut visit) {
                return;
            }
            order = crate::preview::ShownOrder::of(src);
            decoder.flush();
        }
        if leading_b.as_mut().is_some_and(|b| b.skip(&packet)) {
            continue;
        }
        in_force.mend(&mut packet, &mut |at, record| Some(crate::preview::sets_before(src, at, record)));
        vols.mend(&mut packet, src, src.video.time_base);
        if !keyed_in
            && !shown_any
            && !packet.is_key()
            && src.video.codec == "h264"
            && crate::bitstream::h264_unmarked_intra(packet.data().unwrap_or(&[]), src.video.framing)
        {
            unsafe {
                (*decoder.as_mut_ptr()).flags2 |= ff::ffi::AV_CODEC_FLAG2_SHOW_ALL;
            }
        }
        keyed_in |= packet.is_key();
        if decoder.send_packet(&packet).is_err() {
            continue;
        }
        fed = true;
        while decoder.receive_frame(&mut frame).is_ok() {
            shown_any = true;
            let Some(t) = time(&frame) else { continue };
            if stretches.outside(t) {
                continue;
            }
            if !order.push(t, &frame, &mut visit) {
                return;
            }
        }
    }
    // The end of the file, and what the decoder still holds for reordering:
    // the recording's last pictures, which a window reaching the end asks
    // about as much as any other. Left in, a change on one of them was never
    // measured, and a scene search or a CM boundary near the end of a
    // recording with B pictures stopped a picture or two short of it.
    if fed {
        let _ = decoder.send_eof();
        while decoder.receive_frame(&mut frame).is_ok() {
            let Some(t) = time(&frame) else { continue };
            if stretches.outside(t) {
                continue;
            }
            if !order.push(t, &frame, &mut visit) {
                return;
            }
        }
        order.finish(&mut visit);
    }
}

/// The entry point a read that wants the pictures up to `entry` and on
/// starts from: `entry` itself, unless it lies in a stretch no cut writes
/// ([`Source::unwritten`]), and then the last one before that stretch.
///
/// **Two recordings of one channel whose reservations overlapped**, joined:
/// the stretch the later one holds again is left in the file, entry points
/// and all, and the read leaves every picture of it out (it is outside its
/// stretch, see [`crate::preview::Stretches`]). Started on one of those
/// points, a read met nothing before the hole: a window opening in it
/// ([`differences_near`]) lost the picture the cut writes before the join,
/// which the window was built to pair with the first one after it, and a
/// scene the thumbnails found on the first entry picture after the join was
/// searched for in the pictures after the join alone ([`refine`]) -- the
/// change, on the pictures before it, was never seen, and the scene search
/// stood on the join instead. A recorder's seam leaves no entry point in its
/// hole, so nothing changes there.
fn before_the_hole(src: &Source, entry: f64) -> f64 {
    let tol = src.video.frame_duration() * 1e-3;
    match src.unwritten().into_iter().find(|&(a, b)| entry >= a - tol && entry < b - tol) {
        Some((a, _)) => src
            .points
            .iter()
            .rev()
            .find(|p| p.time < a - tol)
            .map_or(entry, |p| p.time),
        None => entry,
    }
}

/// The timestamp a seek aims at to land at or before `landing`, in rebased
/// seconds.
///
/// At or before the first entry point that is the front of the file, as in
/// `preview::place`: a seek aimed at the container's own start lands *past*
/// the first entry picture on a transport stream, and what the read then
/// found was missing the opening pictures.
fn front_or(src: &Source, landing: f64) -> i64 {
    if src.points.first().is_none_or(|p| landing <= p.time) {
        crate::input::HEAD_SEEK
    } else {
        ((landing + src.start_time) * ff::ffi::AV_TIME_BASE as f64) as i64
    }
}

/// Which picture of a window the cut is on, or `at` where none of them is.
fn cut_from(seen: &[(f64, f64)], at: f64, floor: f64) -> f64 {
    // The *nearest* cut, not the strongest. A commercial cuts between images
    // as unlike each other as anything at its edges, so "the biggest change
    // in the window" reaches past the boundary and lands inside the break --
    // measured at a second's reach, where it moved a boundary a full second
    // the wrong way. The estimate coming in is already close; all this has to
    // do is put it on the picture the change happens on.
    let mut best: Option<(f64, f64)> = None;
    let show = std::env::var_os("SMARTCUT_DEBUG_CUT").is_some();
    for &(t, d) in seen {
        if show && d >= floor / 3.0 {
            crate::say!(
                "    {:9.3}  差 {:.3}{}",
                t,
                d,
                if d >= floor { "" } else { "  (床未満)" }
            );
        }
        if d < floor {
            continue;
        }
        let away = (t - at).abs();
        if best.is_none_or(|(o, _)| away < (o - at).abs()) {
            best = Some((t, d));
        }
    }
    best.map(|(t, _)| t).unwrap_or(at)
}

/// Find the exact picture a scene starts on, given the key picture that
/// first showed it.
///
/// The key pictures are half a second apart, so the change is somewhere in
/// the GOP before the one that reported it. Decoding that GOP in full -- a
/// dozen or so pictures -- puts the boundary on the right frame.
pub fn refine(src: &Source, at: f64) -> Result<f64> {
    crate::init()?;
    let fd = src.video.frame_duration();
    let from = src
        .points
        .iter()
        .rev()
        .find(|p| p.time < at - fd / 2.0)
        .map(|p| p.time)
        .unwrap_or(0.0);
    // Not from inside a stretch no cut writes: see [`before_the_hole`].
    let from = before_the_hole(src, from);
    if from >= at - fd / 2.0 {
        return Ok(at);
    }

    let mut ictx = crate::input::demux(&src.input.url)?;
    let idx = src.video.stream_index;
    // Straight to the byte the entry point starts at where the index has it;
    // otherwise start well before the picture wanted and read forward, since
    // a transport stream's own seeking can land a GOP late.
    // As in [`differences_near`].
    let landed = if crate::preview::Untimed::reads_back(src) {
        None
    } else {
        crate::index::seek_to_entry(&mut ictx, src, from)
    };
    // From the open at the head where the pictures are not the stream the
    // seek goes by: see [`crate::preview::read_from_the_open`].
    let head = src.points.first().is_none_or(|p| from - src.seek_margin <= p.time);
    if landed.is_none() && !(head && crate::preview::read_from_the_open(&ictx, src)) {
        let target = front_or(src, from - src.seek_margin);
        let _ = ictx.seek(target, ..target);
        crate::index::past_stamp(&mut ictx);
    }
    let landed = landed.and_then(|at| crate::preview::Landed::at(src, at));
    // After the seek, for the reason [`crate::input::keep_only`] gives.
    crate::input::keep_only(&mut ictx, &[idx]);
    let params = ictx
        .stream(idx)
        .ok_or_else(|| anyhow!("video stream vanished"))?
        .parameters();
    let mut decoder = crate::video_context(params)?.decoder().video()?;

    let mut seen: Vec<(f64, [u8; SIG])> = Vec::new();
    let ahead = if landed.is_none() { crate::preview::Ahead::new(src, from) } else { None };
    decode_on(src, &mut ictx, &mut decoder, landed, ahead, |t, frame| {
        if t > at + fd / 2.0 {
            return false;
        }
        if t >= from - fd / 2.0 {
            seen.push((t, signature(frame)));
        }
        true
    });
    seen.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut best = (at, -1.0);
    for w in seen.windows(2) {
        let d = distance(&w[0].1, &w[1].1);
        if d > best.1 {
            best = (w[1].0, d);
        }
    }
    Ok(best.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(times: &[f64]) -> Vec<Thumb> {
        times
            .iter()
            .map(|&time| Thumb {
                time,
                jpeg: Vec::new(),
            })
            .collect()
    }

    #[test]
    fn nothing_to_measure_says_so() {
        assert_eq!(spacing(&at(&[])), None);
        assert_eq!(spacing(&at(&[1.0])), None);
        assert_eq!(spacing(&at(&[1.0, 1.5])), Some(0.5));
    }

    /// The shape of a real recording: half a second between entry points,
    /// one short GOP where the picture changed, and a stretch with none at
    /// all. Neither outlier is allowed to become the answer -- the mean of
    /// these is 1.08 and the smallest is 0.27, and what the film strip is
    /// drawn at is 0.50.
    #[test]
    fn outliers_do_not_become_the_spacing() {
        let mut times = vec![0.0];
        for _ in 0..8 {
            times.push(times.last().unwrap() + 0.5);
        }
        times.push(times.last().unwrap() + 0.27);
        times.push(times.last().unwrap() + 6.5);
        let s = spacing(&at(&times)).unwrap();
        assert!((s - 0.5).abs() < 1e-9, "spacing came out {s}");
    }

    fn track_at(times: &[f64]) -> Track {
        Track {
            width: 192,
            interval: spacing(&at(times)).unwrap_or(0.0),
            covered: f64::INFINITY,
            thumbs: at(times),
            scenes: Vec::new(),
            threshold: 0.0,
            typical: 0.0,
        }
    }

    /// The shape a disc has and broadcast material does not: a stretch of
    /// fast cutting, where the entry points come more than twice as thickly
    /// as they do over the recording as a whole. The film strip draws that
    /// stretch out of pictures it holds every one of, so what it has to be
    /// told is the spacing *there* -- the recording's own median is a number
    /// about somewhere else.
    #[test]
    fn a_busy_stretch_is_measured_where_it_is() {
        let mut times = Vec::new();
        let mut t = 0.0;
        for _ in 0..20 {
            times.push(t);
            t += 1.0;
        }
        for _ in 0..20 {
            times.push(t);
            t += 0.4;
        }
        for _ in 0..20 {
            times.push(t);
            t += 1.0;
        }
        let track = track_at(&times);
        assert!(
            (track.interval - 1.0).abs() < 1e-9,
            "over all it is {}",
            track.interval
        );
        let busy = track.spacing_over(22.0, 28.0).unwrap();
        assert!((busy - 0.4).abs() < 1e-9, "over the cutting it is {busy}");
        let quiet = track.spacing_over(2.0, 8.0).unwrap();
        assert!(
            (quiet - 1.0).abs() < 1e-9,
            "over the dialogue it is {quiet}"
        );
    }

    /// A stretch too short to hold two pictures cannot be measured, and says
    /// so rather than making a number up: the caller falls back on the
    /// recording's own, and a request that fine is one meant to be decoded.
    #[test]
    fn a_stretch_with_nothing_in_it_says_nothing() {
        let track = track_at(&[0.0, 1.0, 2.0, 3.0]);
        assert_eq!(track.spacing_over(1.1, 1.9), None);
        assert_eq!(track.spacing_over(0.9, 2.1), Some(1.0));
        assert_eq!(track.spacing_over(2.0, 1.0), None);
        assert_eq!(track.spacing_over(f64::NAN, 1.0), None);
    }

    /// A minute into a 2 h 20 m disc title: two entry points a second, six
    /// kilobytes a picture, so holding all of them comes to around a hundred
    /// megabytes.
    fn a_film<'a>(opts: &'a ThumbOptions) -> Collector<'a> {
        let mut c = Collector::about(8460.0, 1.0, opts);
        c.seen = 60.0;
        c.fed = 120;
        c.kept = 120;
        c.bytes = 120 * 6144;
        c
    }

    /// The point of the budget: a recording whose entry points fit inside it
    /// keeps every one of them, because every one is a cell the film strip
    /// can be asked for. The old ceiling was a count, and 4000 of them over a
    /// film is a floor of 2.1 s -- coarser than the strip's own cells, so
    /// every cell missed and was decoded out of the recording.
    #[test]
    fn a_recording_that_fits_is_not_thinned_at_all() {
        let opts = ThumbOptions::default();
        assert_eq!(a_film(&opts).min_gap(), 0.0);
    }

    /// And one that does not fit spreads what is left of the budget over what
    /// is left of the recording, rather than over the whole of it: the part
    /// already read has been paid for.
    #[test]
    fn a_recording_that_does_not_fit_spreads_what_is_left() {
        let opts = ThumbOptions {
            max_bytes: 8 << 20,
            ..ThumbOptions::default()
        };
        let c = a_film(&opts);
        let room = ((8 << 20) - 120 * 6144) as f64 / 6144.0;
        let want = (8460.0 - 60.0) / room;
        let got = c.min_gap();
        assert!(
            (got - want).abs() < 1e-9,
            "floor came out {got}, wanted {want}"
        );
    }

    /// Nothing is dropped before there is anything to judge on. A rate read
    /// off one picture is not a rate.
    #[test]
    fn the_first_moment_is_held_whole() {
        let opts = ThumbOptions {
            max_bytes: 1 << 10,
            ..ThumbOptions::default()
        };
        let mut c = Collector::about(8460.0, 1.0, &opts);
        assert_eq!(c.min_gap(), 0.0);
        c.seen = 0.5;
        c.fed = 2;
        assert_eq!(c.min_gap(), 0.0);
    }

    /// Over the budget, what is held stays near it whether the length the
    /// container claimed was right or far too short (a program stream has
    /// been read as eight seconds for an hour): an hour of entry points
    /// every half second, a kilobyte apiece, against 64 KB.
    #[test]
    fn the_budget_holds_whatever_the_claimed_length() {
        let opts = ThumbOptions {
            max_bytes: 64 << 10,
            ..ThumbOptions::default()
        };
        for claimed in [3600.0, 8.0, 0.0] {
            let mut c = Collector::about(claimed, 1.0, &opts);
            for k in 0..7200 {
                let time = k as f64 * 0.5;
                let jpeg = c.wants(time).then(|| vec![0u8; 1024]);
                c.take(Made { time, sig: [0; SIG], jpeg });
            }
            let held: usize = c.thumbs.iter().map(|t| t.jpeg.len()).sum();
            assert!(held <= (64 + 16) << 10, "claimed {claimed}: {} KB held", held >> 10);
            assert!(c.thumbs.len() >= 32, "claimed {claimed}: only {} held", c.thumbs.len());
        }
    }

    /// No differences is no scenes and the floor as the bar; a recording
    /// shorter than the spacing still reports its one strongest change, and
    /// only that.
    #[test]
    fn scenes_on_nothing_and_on_a_short_recording() {
        let opts = ThumbOptions::default();
        let (scenes, threshold, typical) = mark_scenes(&[], 100.0, &opts);
        assert!(scenes.is_empty());
        assert_eq!((threshold, typical), (opts.floor, 0.0));
        let diffs = [(0.5, 0.01), (1.0, 0.9), (1.5, 0.8), (2.0, 0.02), (2.5, 0.01)];
        let (scenes, _, _) = mark_scenes(&diffs, 1.0, &opts);
        assert_eq!(scenes, vec![1.0]);
        // A length that is not a number is held to one mark, not a panic.
        let (scenes, _, _) = mark_scenes(&diffs, f64::NAN, &opts);
        assert_eq!(scenes, vec![1.0]);
    }

    /// The nearest change over the floor, not the strongest; none over it
    /// leaves the estimate where it was.
    #[test]
    fn the_cut_is_the_nearest_change_over_the_floor() {
        let seen = [(9.0, 0.9), (10.2, 0.3), (10.4, 0.05), (11.0, 0.8)];
        assert_eq!(cut_from(&seen, 10.5, 0.2), 10.2);
        assert_eq!(cut_from(&seen, 10.5, 0.95), 10.5);
        assert_eq!(cut_from(&[], 3.0, 0.2), 3.0);
    }

    /// The nearest held picture either side of the instant, and none from an
    /// empty track; past either end, the end.
    #[test]
    fn nearest_from_either_side() {
        let track = track_at(&[0.0, 1.0, 2.0]);
        assert_eq!(track.nearest(1.4).map(|t| t.time), Some(1.0));
        assert_eq!(track.nearest(1.6).map(|t| t.time), Some(2.0));
        assert_eq!(track.nearest(-5.0).map(|t| t.time), Some(0.0));
        assert_eq!(track.nearest(50.0).map(|t| t.time), Some(2.0));
        assert!(track_at(&[]).nearest(1.0).is_none());
    }
}
