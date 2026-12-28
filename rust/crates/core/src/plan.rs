//! Turn a keep-range into a list of copy / re-encode segments.
//!
//! ```text
//! ... I ....... I=========================I ....... I ...
//!       ^t_in   ^k_first                  ^k_term   ^t_out
//!     |<-head->|<--------- body --------->|<-tail->|
//!      re-encode      stream copy          re-encode
//! ```
//!
//! Open GOPs make both ends narrower than they look. A picture that follows
//! an I picture in decode order but presents *before* it -- a leading picture
//! -- references the previous GOP. So:
//!
//! * the copy may start at `k_first`, but that entry point's own leading
//!   pictures cannot come with it (they belong to the head, which is
//!   re-encoded anyway) -- and cutting them away is only safe when none of
//!   them is itself a reference;
//! * the copy must stop before `k_term`, so it cannot deliver the pictures
//!   presenting in `[k_term.lead_start, k_term.time)` either -- those are
//!   decoded after `k_term`. The body's display coverage ends at
//!   `k_term.lead_start`, not at `k_term.time`.
//!
//! For a closed GOP `lead_start == time` and both collapse to the simple case.

use crate::restamp::Seam;
use crate::input::ReadPackets;
use crate::{AccessPoint, VideoInfo};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentKind {
    Copy,
    Reencode,
}

impl SegmentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SegmentKind::Copy => "copy",
            SegmentKind::Reencode => "reencode",
        }
    }
}

/// What a transition does to one stretch of pictures.
///
/// Hung off the segment rather than off the range, because a transition is
/// a stretch *within* a range and the range is what the sound is cut
/// against: a range split in two to make room for a fade would put a seam in
/// the sound where the picture has none. See [`crate::transition`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Retouch {
    /// Taken down to a colour across this segment, or brought up out of one.
    Tint {
        shade: crate::transition::Shade,
        /// True where the pictures go into the colour, false where they
        /// come out of it.
        going_in: bool,
        easing: crate::transition::Easing,
    },
    /// Shown together with the reel that follows, whose own pictures from
    /// `theirs` onwards are read alongside these.
    Cross {
        kind: crate::transition::Crossing,
        easing: crate::transition::Easing,
        theirs: f64,
    },
}

#[derive(Debug, Clone)]
pub struct Segment {
    pub kind: SegmentKind,
    /// Display coverage, inclusive.
    pub start: f64,
    /// Display coverage, exclusive.
    pub end: f64,
    /// Pictures this segment contributes to the output.
    pub frames: usize,
    /// Copy only: presentation time of the access point that ends the copy.
    /// The cutter reads until it reaches that picture. `None` means "to end
    /// of file".
    ///
    /// A decode-order packet count would do the same job, but only an index
    /// built by walking every packet can supply one. Blu-ray's CLIPINF EP map
    /// -- and any other precomputed index -- gives times, so times are what
    /// the plan carries.
    pub copy_until: Option<f64>,
    /// Re-encode only: start decoding here, then discard forward. Seeking
    /// straight to the first wanted frame can land in a GOP that cannot be
    /// decoded on its own.
    pub seek_from: f64,
    /// Set where this stretch is a transition. Always a re-encode: a
    /// transition asks for pictures that are in neither recording, so there
    /// is nothing here a copy could carry. `None` for every segment of an
    /// ordinary cut.
    pub retouch: Option<Retouch>,
}

impl Segment {
    pub fn duration(&self) -> f64 {
        self.end - self.start
    }
}

#[derive(Debug, Clone)]
pub struct RangePlan {
    pub t_in: f64,
    pub t_out: f64,
    pub segments: Vec<Segment>,
}

impl RangePlan {
    pub fn copied(&self) -> f64 {
        self.sum(SegmentKind::Copy)
    }

    pub fn reencoded(&self) -> f64 {
        self.sum(SegmentKind::Reencode)
    }

    fn sum(&self, kind: SegmentKind) -> f64 {
        self.segments
            .iter()
            .filter(|s| s.kind == kind)
            .map(Segment::duration)
            .sum()
    }
}

/// An access point far enough before `target` to decode into it cleanly.
fn safe_seek(points: &[AccessPoint], target: f64, back: usize) -> f64 {
    let earlier: Vec<f64> = points
        .iter()
        .filter(|p| p.time <= target + 1e-6)
        .map(|p| p.time)
        .collect();
    match earlier.len() {
        0 => 0.0,
        n => earlier[n.saturating_sub(1 + back)],
    }
}

#[derive(Debug, Clone)]
pub struct PlanOptions {
    /// Allow open-GOP access points to start a copy when their leading
    /// pictures are droppable.
    pub allow_open_gop: bool,
    /// Shorter copies buy nothing but a seam; re-encode instead.
    pub min_copy: Option<f64>,
    /// How much more of a range to re-encode to reach an entry point a copy
    /// can be joined onto cleanly, in seconds.
    ///
    /// **Off unless asked for, because what it buys is smaller than what it
    /// costs.** See [`clean_the_join`] for both halves of that.
    pub clean_join: Option<f64>,
}

impl Default for PlanOptions {
    fn default() -> Self {
        Self {
            allow_open_gop: true,
            min_copy: None,
            clean_join: None,
        }
    }
}

/// A range with nothing copied in it: one segment, written afresh from end
/// to end.
///
/// **What a plan is for does not arise here.** Everything above divides a
/// range into the stretch that can be copied and the partial GOPs at its
/// ends, because the copy is the point and the re-encoding is the price. A
/// clip being written into another recording's shape has no copy available
/// at any point of it -- every picture has to be decoded and made again --
/// so there is nothing to divide and no entry point to reach for. See
/// [`crate::conform`].
///
/// The seek still goes back two entry points, for the same reason it does
/// anywhere: the first picture wanted may not be one that can be decoded on
/// its own.
pub fn reencode_range(points: &[AccessPoint], t_in: f64, t_out: f64) -> RangePlan {
    let t_in = t_in.max(points.first().map_or(0.0, |p| p.time));
    // Nothing left once the start is where the pictures start -- a range
    // wholly in front of the first entry point, or one [`plan_range`] had
    // already found empty. A segment of no length asks the cutter for
    // pictures that are not there, and it stops the whole run saying so.
    if t_out <= t_in {
        return RangePlan {
            t_in,
            t_out,
            segments: Vec::new(),
        };
    }
    RangePlan {
        t_in,
        t_out,
        segments: vec![Segment {
            kind: SegmentKind::Reencode,
            start: t_in,
            end: t_out,
            // Counted by the caller where it is counted at all: how many
            // pictures this comes to is a question about the rate of the
            // file it is going into, not about the recording being read.
            frames: 0,
            copy_until: None,
            seek_from: safe_seek(points, t_in, 2),
            retouch: None,
        }],
    }
}

/// How many pictures are on screen from `a` up to `b`, not counting a picture
/// that begins at `b`.
///
/// Counted on the grid the pictures really sit on, which is the one the
/// nearest entry point is on. A recording's pictures start wherever its clock
/// started, not on multiples of the frame duration, and rounding each bound
/// to the nearest multiple instead miscounts by one whenever the two bounds
/// round different ways -- a re-encode of fourteen pictures reported as
/// thirteen on the output screen, measured against the file written.
///
/// `duration` is the recording's length. A range asked for to the end of it
/// runs past the start of a picture that is not there -- the last one began a
/// frame before the end -- so the count stops half a frame short of it.
///
/// `video` says how finely the container keeps time: see [`coarse_tick`].
fn frames_in(
    video: &VideoInfo,
    points: &[AccessPoint],
    fps: f64,
    a: f64,
    b: f64,
    duration: f64,
) -> usize {
    let b = if duration > 0.0 { b.min(duration - 0.5 / fps) } else { b };
    if b <= a || fps <= 0.0 {
        return 0;
    }
    let phase = phase_near(points, a);
    // A bound within a hundredth of a picture of one is taken as that
    // picture, which is what a time read off a picture comes back as after a
    // trip through floating point. On a coarse clock, within a tick and a
    // half: an entry point's stored time -- where a copy starts or stops --
    // and the phase are each rounded to a tick, so a picture sits up to a
    // tick either side of the grid, and the bounds [`on_the_pictures`] moved
    // are two ticks ahead of it. With a hundredth, a Matroska file's
    // leading picture stored 33 ms before its entry point (0.989 of a frame
    // at 29.97) was counted as the entry point's own, a tail holding just
    // that picture counted none, and [`plan_range`] dropped it from the cut.
    let slack = coarse_tick(video).map_or(0.01, |tick| (1.5 * tick * fps).max(0.01));
    // The first picture at or after `t`.
    let first = |t: f64| ((t - phase) * fps - slack).ceil();
    (first(b) - first(a)).max(0.0) as usize
}

/// The container's tick, where it keeps time too coarsely for a picture's
/// stored time to be told from a bound a fraction of a millisecond away.
/// See [`on_the_pictures`]. `None` on a fine clock, and on a recording whose
/// pictures do not come at a rate.
fn coarse_tick(video: &VideoInfo) -> Option<f64> {
    let fd = video.frame_duration();
    // Capped so that the two ticks either side of a grid point stay well
    // inside a frame: the picture before has to be clear of the moved bound.
    let tick = video.time_base.min(fd / 12.0);
    if video.variable_rate || !(tick.is_finite() && fd.is_finite()) || tick <= fd * 0.01 {
        return None;
    }
    Some(tick)
}

/// The recording's pictures as the planner is to take them: on the clock
/// their times were really kept in, where that is coarser than the
/// container's.
///
/// **A remux does not make a time finer.** `ffmpeg -i x.mkv -c copy x.mp4`
/// -- OBS's own "Remux Recordings", and the first thing anybody does to a
/// Matroska a player will not take -- counts in sixteenths of a millisecond,
/// and a `.ts` made that way in 90 kHz, but every picture is still where the
/// Matroska had it: on a whole millisecond. Taken at the container's word, a
/// range opening on the last picture before an entry point lost it (stored
/// 33 ms ahead of the entry point where a frame is 33.37), and a bound the
/// editor worked out from the rate fell a third of a millisecond to the wrong
/// side of its picture two times in three, so the range opened or ended a
/// picture late. Everything in this file that settles that for a Matroska
/// file settles it here once it is told the clock.
///
/// Asked of the pictures themselves, and only where it could be so: at a rate
/// whose frame is not a whole number of milliseconds, in a recording whose
/// entry points are all a whole number of them apart. A true 30 with one
/// every second or two is that as well, so the pictures of the first few
/// tenths of a second are read, once a recording, and decide it: on a
/// millisecond every one, and off the rate by more than the container's own
/// clock would put them.
///
/// And at the rate they come at, as the declared one, where the average is
/// not it: see [`rate_the_pictures_keep`].
pub(crate) fn on_its_own_clock(src: &crate::Source) -> std::borrow::Cow<'_, VideoInfo> {
    let video = on_the_clock_kept(src);
    match rate_the_pictures_keep(src, &video) {
        Some(rate) => std::borrow::Cow::Owned(VideoInfo { base_rate: rate, ..video.into_owned() }),
        None => video,
    }
}

/// Where a recording's entry points were read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IndexRead {
    /// Off the pictures themselves, by a walk of the whole recording.
    Pictures,
    /// Off the map a disc keeps beside its clip, 512 ticks coarse.
    DiscMap,
    /// Off the container's own table, which says nothing of where the last
    /// picture ends.
    SeekTable,
}

/// Which of them `src` was opened on, now or when its saved index was made.
///
/// **Not by [`crate::Source::index_name`] alone**: a saved index answers to
/// its own name whatever it was made from, and the second open of a file was
/// then planned by other rules than the first. An `.mp4` whose last picture
/// begins where its length ends lost it, and a pressed disc's coarse map was
/// taken for a camera's stamps, its bounds moved 2 ms ahead of what was asked.
/// What a saved one does keep is whether the pictures were read
/// ([`crate::Source::leading_known`]: only the walk says so), and a transport
/// stream has no table of its own ([`crate::index::ContainerIndex`]): what was
/// not walked there is a disc's map. Not by where the file lies now: a clip
/// copied out of its disc is opened on the index made there.
fn index_read(src: &crate::Source) -> IndexRead {
    read_from(src.index_name, src.leading_known, src.on_a_ts)
}

/// [`index_read`], of what it asks.
fn read_from(name: &str, leading_known: bool, on_a_ts: bool) -> IndexRead {
    match name {
        "disc index" => IndexRead::DiscMap,
        "container seek table" => IndexRead::SeekTable,
        "seek index" if !leading_known && on_a_ts => IndexRead::DiscMap,
        "seek index" if !leading_known => IndexRead::SeekTable,
        _ => IndexRead::Pictures,
    }
}

/// [`on_its_own_clock`], the clock alone.
fn on_the_clock_kept(src: &crate::Source) -> std::borrow::Cow<'_, VideoInfo> {
    use std::borrow::Cow;
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    let video = &src.video;
    // Not of a disc's own map, which keeps its times 512 ticks coarse.
    if index_read(src) != IndexRead::DiscMap && stamps_wander(video, &src.points) {
        return Cow::Owned(VideoInfo { time_base: MILLISECOND, ..video.clone() });
    }
    let fd = video.frame_duration();
    let (tick, off) = (video.time_base, (fd / MILLISECOND - (fd / MILLISECOND).round()).abs());
    // Fine enough to be told from a millisecond, at a rate that can show it.
    if !(tick > 0.0 && tick < MILLISECOND / 4.0 && off > 0.01) {
        return Cow::Borrowed(video);
    }
    let Some(first) = src.points.first().map(|p| p.time) else {
        return Cow::Borrowed(video);
    };
    if !src.points.iter().all(|p| on_a_millisecond(p.time - first)) {
        return Cow::Borrowed(video);
    }
    type Key = (String, u64);
    static SEEN: OnceLock<Mutex<HashMap<Key, bool>>> = OnceLock::new();
    let key: Key = (src.input.url.clone(), walked_as(src));
    let seen = SEEN.get_or_init(Default::default);
    let known = seen.lock().ok().and_then(|s| s.get(&key).copied());
    let coarse = known.unwrap_or_else(|| {
        // Not kept where the pictures could not be read: that may pass.
        let Some(starts) = picture_starts(src, first, first + 12.5 * fd) else {
            return false;
        };
        let found = kept_in_milliseconds(&starts, fd, tick);
        if let Ok(mut seen) = seen.lock() {
            seen.insert(key, found);
        }
        found
    });
    if coarse {
        Cow::Owned(VideoInfo { time_base: MILLISECOND, ..video.clone() })
    } else {
        Cow::Borrowed(video)
    }
}

const MILLISECOND: f64 = 1e-3;

/// What tells the recording an answer was read from apart from another one
/// now standing under its name, for the answers kept while the program runs:
/// its length and every entry point, by time and by byte. One exported again
/// over the old one can have the same length and as many entry points.
fn walked_as(src: &crate::Source) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    (src.duration.to_bits(), src.start_time.to_bits()).hash(&mut h);
    for p in &src.points {
        (p.time.to_bits(), p.pos).hash(&mut h);
    }
    h.finish()
}

/// The tick a recording's bounds are settled with ([`plan_on`]), in seconds,
/// for the window, which has to call a picture beside a bound kept or cut away
/// as the cut does. Reads the head of the recording at the most, once.
pub fn picture_tick(src: &crate::Source) -> f64 {
    on_its_own_clock(src).time_base
}

/// Whether a recording at a constant rate has its pictures' times off that
/// rate by more than its container's clock rounds them, as a camera that
/// stamps each picture when it took it has: a tenth of a millisecond here,
/// half of one there.
///
/// Its clock is as good as one of milliseconds however finely the container
/// counts, and is taken for one. A bound the editor worked out from the rate
/// lands a fraction of a millisecond after the picture it means as often as
/// before it, and the range opened or ended a picture late.
///
/// Asked of the entry points, each against the one before it, at the average
/// rate and at the declared one (an average is only as good as the length it
/// was worked out from), and on fields, since a repeated one moves what
/// follows by half a frame and is no wandering. More than one in twenty has
/// to be off: a splice or a dropout is off once.
fn stamps_wander(video: &VideoInfo, points: &[AccessPoint]) -> bool {
    let tick = video.time_base;
    if video.variable_rate || !(tick > 0.0 && tick < MILLISECOND / 4.0) {
        return false;
    }
    let slack = 2.5 * tick + 5e-5;
    let steady_at = |rate: f64| {
        let field = 0.5 / rate;
        let off = points
            .windows(2)
            .filter(|w| {
                let gap = w[1].time - w[0].time;
                (gap - (gap / field).round() * field).abs() > slack
            })
            .count();
        off * 20 <= points.len().saturating_sub(1)
    };
    let known = |rate: f64| rate.is_finite() && rate > 0.0 && rate < 1000.0;
    known(video.frame_rate)
        && !steady_at(video.frame_rate)
        && !(known(video.base_rate) && steady_at(video.base_rate))
}

/// Within what arithmetic on seconds leaves of a whole number of them.
fn on_a_millisecond(t: f64) -> bool {
    let n = t / MILLISECOND;
    (n - n.round()).abs() < 2e-3
}

/// Whether pictures `fd` apart that begin at `starts` had their times rounded
/// to a millisecond before a clock of `tick` got them. See
/// [`on_its_own_clock`].
fn kept_in_milliseconds(starts: &[f64], fd: f64, tick: f64) -> bool {
    let Some(&first) = starts.first() else {
        return false;
    };
    starts.len() >= 4
        && starts.iter().all(|t| on_a_millisecond(t - first))
        && starts.windows(2).any(|w| {
            let gap = w[1] - w[0];
            (gap - (gap / fd).round().max(1.0) * fd).abs() > 1.5 * tick
        })
}

/// The time of the entry point nearest `t`, which is the phase of the grid
/// the pictures around `t` sit on. 0 where there are none.
fn phase_near(points: &[AccessPoint], t: f64) -> f64 {
    let at = points.partition_point(|p| p.time < t);
    [at.checked_sub(1), Some(at)]
        .into_iter()
        .flatten()
        .filter_map(|i| points.get(i))
        .map(|p| p.time)
        .min_by(|x, y| (x - t).abs().total_cmp(&(y - t).abs()))
        .unwrap_or(0.0)
}

/// How far apart the pictures of a recording at a constant rate come, for the
/// grid [`on_the_pictures`] lays: a frame of the average, or of the declared
/// rate where the entry points stand whole numbers of that apart and not of
/// the average.
///
/// An MP4's average is its pictures over its length, and one gap in the
/// recording brings it down: 29.97 with a third of a second missing in thirty
/// averages 29.6, and a grid of that is a picture's rounding off within three
/// pictures of an entry point. The bounds near no entry point were left where
/// they were, a fraction of a millisecond past the picture after OUT, and the
/// cut took that picture too.
///
/// More of them have to stand on the declared rate than on the average, not
/// only most of them: two entry points close together are a whole number of
/// either apart, and an encoder that puts one at every change of scene has as
/// many of those as of the long ones that tell the two.
///
/// Where the recording declares its average as well, [`on_its_own_clock`] has
/// put the rate its pictures were found to come at in its place.
fn pictures_apart(video: &VideoInfo, points: &[AccessPoint], tick: f64) -> f64 {
    let fd = video.frame_duration();
    let declared = 1.0 / video.base_rate;
    let stands = || {
        let average = points_on(points, fd, tick);
        stand_on(points, declared, tick).is_some_and(|n| n > average)
    };
    if !video.variable_rate && !video.pulldown && finer(declared, fd) && stands() {
        declared
    } else {
        fd
    }
}

/// Whether pictures `step` apart come closer than `fd`, and not as the fields
/// of its frames do.
fn finer(step: f64, fd: f64) -> bool {
    step.is_finite() && fd.is_finite() && step < fd && step > fd * 0.51
}

/// How many of the gaps between entry points are whole numbers of `step`.
fn points_on(points: &[AccessPoint], step: f64, tick: f64) -> usize {
    let on = |w: &&[AccessPoint]| {
        let gap = w[1].time - w[0].time;
        (gap - (gap / step).round() * step).abs() < 1.1 * tick
    };
    points.windows(2).filter(on).count()
}

/// [`points_on`], where that is two in three of them or more.
fn stand_on(points: &[AccessPoint], step: f64, tick: f64) -> Option<usize> {
    let gaps = points.len().saturating_sub(1);
    Some(points_on(points, step, tick)).filter(|&n| n > 0 && n * 3 >= gaps * 2)
}

/// The rate the pictures of a recording at a constant one come at, where its
/// average is under it and nothing declares it: 0 where they come at none
/// that [`pictures_apart`] may use. `None` where there is nothing to say,
/// which is nearly everywhere: on a fine clock, on an average every entry
/// point stands on, beside a declared rate that is the pictures' own.
///
/// **A remux of an MP4 with a gap in it into Matroska or .flv declares its
/// average**, and nothing of the rate its pictures come at is left but where
/// they stand. So the rates recordings are made at are asked of the entry
/// points in the same way as a declared one is, **and then of the pictures**:
/// an entry point every second stands on 24, 25 and 30 alike, and on 15 where
/// the pictures come ten a second. The first half a second of them says which
/// it is, or that it is none of those.
fn rate_the_pictures_keep(src: &crate::Source, video: &VideoInfo) -> Option<f64> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    let fd = video.frame_duration();
    let tick = coarse_tick(video)?;
    let points = &src.points;
    // One gap is a whole number of some rate's frames by chance too often.
    // And where the pictures come at no rate, the declared one is what
    // [`on_the_varying_pictures`] goes by.
    if video.pulldown || video.variable_rate || points.len() < 3 {
        return None;
    }
    let average = points_on(points, fd, tick);
    let declared = 1.0 / video.base_rate;
    let stands = |step: f64| finer(step, fd) && stand_on(points, step, tick).is_some_and(|n| n > average);
    if average + 1 == points.len() || (declared > fd * 0.9 && stands(declared)) {
        return None;
    }
    let usual = USUAL_RATES.iter().map(|(n, d)| d / n);
    let mut steps: Vec<f64> = usual.chain([declared]).filter(|&s| stands(s)).collect();
    if steps.is_empty() {
        return None;
    }
    // And the average, where most of them stand on it: one gap a splice left
    // a tick or two short fits the rate next to it, 30 beside 29.97, and is
    // all that speaks for that one.
    steps.extend(stand_on(points, fd, tick).map(|_| fd));
    type Key = (String, u64);
    static SEEN: OnceLock<Mutex<HashMap<Key, f64>>> = OnceLock::new();
    let key: Key = (src.input.url.clone(), walked_as(src));
    let seen = SEEN.get_or_init(Default::default);
    if let Some(known) = seen.lock().ok().and_then(|s| s.get(&key).copied()) {
        return Some(known);
    }
    // Not kept where the pictures could not be read: that may pass.
    let first = points[0].time;
    let Some(starts) = picture_starts(src, first, first + (12.5 * fd).max(0.5)) else {
        return Some(0.0);
    };
    let step = step_of(&starts, &steps, points, tick).filter(|&step| step < fd);
    let found = step.map_or(0.0, |step| 1.0 / step);
    if let Ok(mut seen) = seen.lock() {
        seen.insert(key, found);
    }
    Some(found)
}

/// Which of `steps` the pictures that begin at `starts` come at, if one: the
/// usual gap between them, measured over all of those, and of two as near as
/// 29.97 and 30 the one the entry points do not run away from: what each was
/// rounded by is gone from the sum of the gaps, and what the rate is out by
/// is not.
fn step_of(starts: &[f64], steps: &[f64], points: &[AccessPoint], tick: f64) -> Option<f64> {
    let gaps: Vec<f64> = starts.windows(2).map(|w| w[1] - w[0]).collect();
    let mut sorted = gaps.clone();
    sorted.sort_by(f64::total_cmp);
    let middle = *sorted.get(sorted.len() / 2)?;
    let near: Vec<f64> = gaps.iter().copied().filter(|g| (g - middle).abs() < 1.6 * tick).collect();
    if near.len() * 3 < gaps.len() * 2 {
        return None;
    }
    let apart = near.iter().sum::<f64>() / near.len() as f64;
    // What the first and the last were rounded by, over all of them.
    let slack = (tick / near.len() as f64).max(apart * 5e-3);
    let off = |step: f64| -> f64 {
        let gaps = points.windows(2).map(|w| w[1].time - w[0].time);
        let over = gaps.map(|gap| gap - (gap / step).round() * step);
        over.filter(|over| over.abs() < 1.1 * tick).sum::<f64>().abs()
    };
    let likely = steps.iter().copied().filter(|s| (s - apart).abs() <= slack);
    likely.min_by(|&a, &b| off(a).total_cmp(&off(b)))
}

/// The rates recordings are made at, slowest first.
const USUAL_RATES: [(f64, f64); 14] = [
    (15.0, 1.0),
    (20.0, 1.0),
    (24000.0, 1001.0),
    (24.0, 1.0),
    (25.0, 1.0),
    (30000.0, 1001.0),
    (30.0, 1.0),
    (48.0, 1.0),
    (50.0, 1.0),
    (60000.0, 1001.0),
    (60.0, 1.0),
    (100.0, 1.0),
    (120000.0, 1001.0),
    (120.0, 1.0),
];

/// How far apart the pictures come, in seconds, on a recording at a constant
/// rate whose clock is a coarse one, where that is not a frame of the average
/// it states: see [`pictures_apart`]. For the window, whose cut ends a picture
/// past the last one it takes, and for the clock an output is written on.
/// `None` everywhere else, where the average is as good.
pub fn picture_step(src: &crate::Source) -> Option<f64> {
    let video = &on_its_own_clock(src);
    let step = pictures_apart(video, &src.points, coarse_tick(video)?);
    (step < video.frame_duration()).then_some(step)
}

/// The ranges, with every bound that sits on a picture moved to just ahead
/// of it, where the container keeps time too coarsely for the picture's
/// stored time and the bound to be told apart.
///
/// **Matroska and WebM count in milliseconds**, and so does an MP4 written
/// with a timescale of 1000. A picture whose true time is 10.0544 is stored
/// as 10.054, and a bound worked out from the picture before it -- the
/// editor ends a cut one frame after the picture it was stood on, which is
/// 10.021 + 1/29.97 = 10.054367 -- lands a third of a millisecond *past* the
/// picture it means. Everything after this compares the two with a slack
/// meant for a 90 kHz clock (a thousandth of a frame in the cutter and the
/// check, a hundredth in [`frames_in`]), so the picture fell out of the range
/// about half the time, and the check, asking the same question the same
/// way, agreed with the loss.
///
/// So the question is settled once, here, for every one of them: a bound
/// within two ticks of the clock (`tick` below) of where a picture sits on
/// the grid the pictures are on is that picture's bound, and is moved to two
/// ticks ahead of the grid point. A stored time is the true one rounded to a
/// tick, and the grid's phase is an entry point's stored time, so the
/// picture is within a tick of the grid point either way: two ticks ahead of
/// the grid point is ahead of the picture by at least one, and behind the
/// picture before it by most of a frame. Every comparison after this one
/// then has a clear answer at its own slack, and the same answer. A bound
/// further from the grid than that was between two pictures already.
///
/// Only where the clock is coarser than a hundredth of a frame, which a
/// transport stream's, a disc's and an ordinary MP4's are not: their bounds
/// are passed through as they are. Nor on a recording whose pictures do not
/// come at a rate (the grid is not where they are), nor at or past the end
/// of the recording, which means "to the end" and is held to as that.
///
/// What moves with the bound is the sound, which is anchored to it: by at
/// most three ticks against the picture, three milliseconds on Matroska.
fn on_the_pictures(
    video: &VideoInfo,
    duration: f64,
    points: &[AccessPoint],
    ranges: &[(f64, f64)],
) -> Vec<(f64, f64)> {
    let Some(tick) = coarse_tick(video) else {
        return ranges.to_vec();
    };
    let fd = pictures_apart(video, points, tick);
    // The grid is of fields wherever a picture can be held for three of
    // them: soft telecine (which a remux of MPEG-2 film need not say -- an
    // index read off the container leaves `pulldown` unset), and an
    // interlaced broadcast that repeats a field now and then. After such a
    // picture the ones that follow sit half a frame off the frame grid, and
    // a bound on one of them was left where it was -- a fraction of a
    // millisecond past the picture after OUT, which the cut then lost (137
    // of 1004 OUT positions on a soft-telecine clip remuxed to Matroska).
    // A field point no picture sits on is half a frame from every picture,
    // so a bound moved off it by two ticks stays between the same two.
    let fields = video.pulldown
        || video.interlaced()
        || matches!(video.codec.as_str(), "mpeg1video" | "mpeg2video");
    let step = if fields { fd / 2.0 } else { fd };
    let near = |t: f64| {
        if !t.is_finite() || (duration > 0.0 && t >= duration) {
            return t;
        }
        let phase = phase_near(points, t);
        let grid = phase + ((t - phase) / step).round() * step;
        if (t - grid).abs() < 2.0 * tick {
            grid - 2.0 * tick
        } else {
            t
        }
    };
    ranges.iter().map(|&(a, b)| (near(a), near(b))).collect()
}

/// [`on_the_pictures`] for a recording whose pictures do not come at a rate,
/// where no grid can say which picture a bound beside one means and the
/// pictures are asked: a bound within a tick and a half of one is that
/// picture's, and is put on its stored time.
///
/// **Most of what is called varying is a constant recording with a few
/// pictures missing**, and a time worked out from its rate is as good there
/// as in one with none: `--keep` at the thousandth picture of 29.97 is a third
/// of a millisecond off what a remuxed Matroska stored. Left there, the
/// picture went to the range on the other side of the cut.
///
/// Read only where that can be so: not of a bound on a whole tick, which was
/// read off a picture (the editor's are) or typed as one, and not of one the
/// declared rate puts no picture near. Bounds that lie close together in the
/// file are read for at once: an open costs more than the pictures between.
fn on_the_varying_pictures(
    src: &crate::Source,
    video: &VideoInfo,
    ranges: &[(f64, f64)],
) -> Vec<(f64, f64)> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    let (tick, gap) = (video.time_base, video.least_gap());
    let known = |rate: f64| rate.is_finite() && rate > 0.0 && rate < 1000.0;
    let first = src.points.first().map(|p| p.time);
    let (Some(first), true) = (
        first,
        video.variable_rate
            && known(video.base_rate)
            && src.joins.is_empty()
            && tick.is_finite()
            && tick > gap * 0.01,
    ) else {
        return ranges.to_vec();
    };
    let reach = (1.5 * tick).min(gap / 4.0);
    let step = 1.0 / video.base_rate;
    let asked = |t: f64| {
        if !t.is_finite() || t <= first || (src.duration > 0.0 && t >= src.duration) {
            return false;
        }
        let ticks = (t - first) / tick;
        let phase = phase_near(&src.points, t);
        let off = (t - phase) - ((t - phase) / step).round() * step;
        (ticks - ticks.round()).abs() >= 2e-3 && off.abs() < 2.0 * tick
    };
    let mut bounds: Vec<f64> = ranges.iter().flat_map(|&(a, b)| [a, b]).filter(|&t| asked(t)).collect();
    if bounds.is_empty() {
        return ranges.to_vec();
    }
    // Kept as [`plan_range_on`]'s are, and for the same reason.
    type Key = (String, u64, u64);
    static SEEN: OnceLock<Mutex<HashMap<Key, f64>>> = OnceLock::new();
    let seen = SEEN.get_or_init(Default::default);
    let walked = walked_as(src);
    let key = |t: f64| -> Key { (src.input.url.clone(), walked, t.to_bits()) };
    let mut put: HashMap<u64, f64> = HashMap::new();
    if let Ok(seen) = seen.lock() {
        put.extend(bounds.iter().filter_map(|&t| Some((t.to_bits(), *seen.get(&key(t))?))));
    }
    bounds.retain(|t| !put.contains_key(&t.to_bits()));
    bounds.sort_by(f64::total_cmp);
    bounds.dedup();
    let entry = |t: f64| {
        src.points.partition_point(|p| p.time <= t - reach + 1e-6).checked_sub(1).map(|i| &src.points[i])
    };
    let together = |a: f64, b: f64| match (entry(a), entry(b)) {
        (Some(x), Some(y)) => {
            x.time == y.time || (x.pos >= 0 && (x.pos..=x.pos + READ_ON).contains(&y.pos))
        }
        _ => false,
    };
    for near in bounds.chunk_by(|&a, &b| together(a, b)) {
        let read = |near: &[f64]| picture_starts(src, near[0] - reach, near[near.len() - 1] + reach);
        // Not kept where the pictures could not be read: that may pass.
        let Some(starts) = read(near) else { continue };
        // One picture with no time leaves the whole read without an answer.
        let alone = starts.is_empty() && near.len() > 1;
        for &t in near {
            let own = if alone { read(&[t]) } else { None };
            if alone && own.is_none() {
                continue;
            }
            let at = own
                .as_ref()
                .unwrap_or(&starts)
                .iter()
                .copied()
                .filter(|x| (x - t).abs() <= reach)
                .min_by(|x, y| (x - t).abs().total_cmp(&(y - t).abs()))
                .unwrap_or(t);
            put.insert(t.to_bits(), at);
            if let Ok(mut seen) = seen.lock() {
                seen.insert(key(t), at);
            }
        }
    }
    let near = |t: f64| put.get(&t.to_bits()).copied().unwrap_or(t);
    ranges.iter().map(|&(a, b)| (near(a), near(b))).collect()
}

/// How far apart in the file, in bytes, two entry points may lie for the
/// bounds after them to be read for in one go by [`on_the_varying_pictures`]:
/// about what opening the recording once more reads.
const READ_ON: i64 = 512 << 10;

/// The start of the picture on screen at `t`, as a bound: where a stretch
/// written after a range's body has to begin for the two to meet on a
/// picture. `t` itself where it is on one already, and on a recording whose
/// pictures do not come at a rate.
///
/// **Two segments that meet part-way through a picture both write it**,
/// because they ask different questions of it. The body of a range writes
/// the pictures that *begin* inside it -- a re-encoded tail stops short of
/// its end, a copy stops at an entry point's leading pictures -- and a
/// transition written after it ([`crate::cut_conform`] laying out a crossing
/// or a fade) opens on the picture *on screen* at its first instant. A bound
/// inside a picture is both: the body wrote it last and the transition wrote
/// it first, every picture of the transition after it came a frame late, and
/// the range's own last picture was the one left out. That is every
/// transition whose length is not a whole number of frames on a range the
/// editor ended on a picture -- the default second at 29.97 is 29.97 frames.
/// And where a copy then ended on an entry point just past the bound, the
/// crossing came out a frame shorter than the clip after it gives up, and a
/// picture of that clip was lost instead.
///
/// On the grid [`frames_in`] counts on, with the coarse-clock margin
/// [`on_the_pictures`] gives a bound on a picture. Soft telecine puts its
/// pictures on field points; everything else is on frames.
pub(crate) fn on_screen_at(video: &VideoInfo, points: &[AccessPoint], t: f64) -> f64 {
    let fd = video.frame_duration();
    if video.variable_rate || !(fd.is_finite() && fd > 0.0) || !t.is_finite() {
        return t;
    }
    let tick = coarse_tick(video);
    // The grid [`on_the_pictures`] put the bound on.
    let apart = tick.map_or(fd, |k| pictures_apart(video, points, k));
    let step = if video.pulldown { apart / 2.0 } else { apart };
    let phase = phase_near(points, t);
    // A bound already on a picture -- within a thousandth of a frame of one,
    // or the two ticks ahead of it [`on_the_pictures`] puts one -- stays.
    let ahead = tick.map_or(fd * 1e-3, |k| 2.5 * k);
    let grid = phase + ((t - phase + ahead) / step).floor() * step;
    let on = match tick {
        Some(k) => grid - 2.0 * k,
        None => grid,
    };
    if on >= t - fd * 1e-3 {
        t
    } else {
        on
    }
}

/// `t` as a bound on the picture nearest it, as [`on_the_pictures`] moves a
/// range's bounds: for an instant meant to be on a picture that was worked
/// out rather than read off one -- the start of a clip moved on by a whole
/// number of its own pictures, which is where the clip after an overlapping
/// crossing resumes (see `ranges_with_transitions` in [`crate::cut`]). On a
/// coarse clock its picture's stored time can land either side of it; moved
/// two ticks ahead of the picture, every comparison after this has one
/// answer. Left as it is on a fine clock.
pub(crate) fn on_a_picture(
    video: &VideoInfo,
    duration: f64,
    points: &[AccessPoint],
    t: f64,
) -> f64 {
    on_the_pictures(video, duration, points, &[(t, t)])[0].0
}

/// Whether the pictures of a recording can sit off any grid a bound could be
/// worked out on, so that a transition's bounds have to be read off the
/// pictures themselves; see [`picture_on_screen`].
///
/// **A picture held for three fields moves every picture after it half a
/// frame.** Soft telecine does it two pictures in four, an interlaced
/// broadcast now and then, a DVD of a film all through, a Blu-ray's VC-1
/// where the disc says so -- and a remux of any of them need not say
/// `pulldown` (see [`on_the_pictures`]), so MPEG-2 and VC-1 are read off
/// their pictures always. A field point is not a picture's start there:
/// [`on_screen_at`] put the body of a range before a dissolve on one in the
/// middle of a 3-field picture, the body wrote that picture and the
/// crossing opened on it again (a soft-telecine clip joined to itself, a
/// one-second dissolve: output pictures 350 and 351 both its picture 84).
/// And a recording whose pictures do not come at a rate has no grid at all,
/// and kept the doubling [`on_screen_at`] was written to end.
pub(crate) fn pictures_off_the_grid(video: &VideoInfo) -> bool {
    video.pulldown
        || video.variable_rate
        || matches!(video.codec.as_str(), "mpeg1video" | "mpeg2video" | "vc1")
}

/// Whether a field coded on its own, shown at `at`, is the second of the
/// frame whose first was shown at `first`: half a frame on, or with no time to
/// tell by. A recording that lost one field of a frame was read a field out of
/// step from there on, every frame begun on its second: a cut ending in the
/// hole ran on half a frame too far and took the picture after it as well.
fn fields_of_one(first: Option<f64>, at: Option<f64>, fd: f64) -> bool {
    match (first, at) {
        (Some(first), Some(at)) => (at - first).abs() < 0.75 * fd,
        _ => true,
    }
}

/// Which of the pictures read, `coded` in decode order with whether each came
/// as a field, are the second field of a frame.
///
/// By [`fields_of_one`], and then again where that cannot tell: the B pictures
/// of a run come one after another, so where the **first** field of one was
/// lost the second is half a frame before the next picture's first, as a pair
/// is. Read as one, every B picture up to the next reference began on its
/// second field, and the one after the damage was not there to be found.
/// The fields that follow one another by half a frame are an odd number then;
/// and they begin half a frame out of step with the frames beside them, which
/// tells it from a run whose last field was lost. Not asked of the last run,
/// which the read may have ended in the middle of, nor where the frames
/// beside it are not in step themselves: film holds every other picture for
/// three fields.
fn second_fields(coded: &[(f64, bool)], fd: f64) -> Vec<bool> {
    let mut second = vec![false; coded.len()];
    // Where each run begins, and how many fields it has.
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (i, &(t, field)) in coded.iter().enumerate().filter(|(_, c)| c.1) {
        let before = i.checked_sub(1).filter(|&j| coded[j].1).map(|j| (j, coded[j].0));
        second[i] = field && before.is_some_and(|(j, b)| !second[j] && fields_of_one(Some(b), Some(t), fd));
        match runs.last_mut() {
            Some(run) if before.is_some_and(|(_, b)| t > b && fields_of_one(Some(b), Some(t), fd)) => run.1 += 1,
            _ => runs.push((i, 1)),
        }
    }
    let whole = |run: &&(usize, usize)| run.1.is_multiple_of(2);
    for (k, &(from, long)) in runs.iter().enumerate() {
        if long < 3 || long.is_multiple_of(2) || k + 1 == runs.len() || second[from] {
            continue;
        }
        let out_of_step = |run: &(usize, usize)| {
            let frames = (coded[from].0 - coded[run.0].0) / fd;
            (frames - frames.floor() - 0.5).abs() < 0.2
        };
        let beside = [runs[..k].iter().rev().find(whole), runs[k + 1..].iter().find(whole)];
        if beside.iter().any(Option::is_some) && beside.into_iter().flatten().all(out_of_step) {
            for (n, second) in second[from..from + long].iter_mut().enumerate() {
                *second = n > 0 && n.is_multiple_of(2);
            }
        }
    }
    second
}

/// The stored times of the pictures that begin between `lo` and `hi`, read
/// off the recording's packets, in order. Empty where none does, or where one
/// has no time to say so by (a DVD's); `None` where the recording could not
/// be read just now, which may pass, and which is not remembered as the
/// other two are ([`plan_range_on`]).
pub(crate) fn picture_starts(src: &crate::Source, lo: f64, hi: f64) -> Option<Vec<f64>> {
    picture_starts_hearing(src, lo, hi, None)
}

/// [`picture_starts`], with the times of the sound's packets met on the way
/// put in `sound` where it is given. That reads no further than the pictures
/// need, but where they stop for longer than [`Sound::stretch`] answers for
/// by itself: then on to where every track has come past the stretch, or 3 s
/// of pictures past it.
fn picture_starts_hearing(
    src: &crate::Source,
    lo: f64,
    hi: f64,
    mut sound: Option<&mut Sound>,
) -> Option<Vec<f64>> {
    let mut ictx = crate::input::demux(&src.input.url).ok()?;
    let idx = src.video.stream_index;
    let mut keep = vec![idx];
    keep.extend(sound.iter().flat_map(|s| s.tracks.iter().map(|t| t.stream)));
    crate::input::keep_only(&mut ictx, &keep);
    if crate::index::seek_to_entry(&mut ictx, src, lo).is_none() {
        // As the cutter seeks where the index has no byte for the entry:
        // a margin early, and read forwards from there.
        let at = src
            .points
            .iter()
            .rev()
            .find(|p| p.time <= lo + 1e-6)
            .map_or(0.0, |p| p.time);
        let landing = at - src.seek_margin;
        let target = if landing <= 0.0 {
            crate::input::head_seek(&ictx)
        } else {
            ((landing + src.start_time) * ffmpeg_next::ffi::AV_TIME_BASE as f64) as i64
        };
        ictx.seek(target, ..target).ok()?;
    }
    let tb = src.video.time_base;
    let fd = src.video.frame_duration();
    // A field coded on its own is half a picture, and the second of a pair
    // begins nothing: a recorder's 1080i stamps it half a frame into the
    // picture, and taken for a start it put the picture on screen half a
    // frame late and the clip after a crossing resuming in the middle of
    // one. Told apart as [`crate::index`] tells them, counted in pairs from
    // the entry point's own picture.
    let codec = src.video.codec.as_str();
    let framing = src.video.framing;
    let mut shape = src.video.field_shape;
    let mut half_open: Option<Option<f64>> = None;
    let mut opened = false;
    // Set while the read is among the pictures coded after the recording's
    // first key picture and shown before it: the open-GOP leading pictures a
    // remux leaves in front of the first entry point, which nothing can
    // decode and no range shows (a range begins at the first entry point at
    // the earliest; see [`plan_range`]). Matroska cannot time a block before
    // 0, so libavformat hands them over with no time at all -- `ffmpeg -i
    // x.ts -c copy x.mkv` of a broadcast writes exactly that -- and taken for
    // a picture that could not be read, they made every read from the head
    // of such a file answer nothing. The clip after a crossing then resumed
    // on a grid worked out from seconds, a picture late, and one of its
    // pictures was never shown (a remuxed recording joined whole after a
    // half-second slide: its picture 15 lost, the rest a frame early against
    // the sound).
    let mut head_leading: Option<f64> = None;
    // **The pictures read, in decode order, with their decode times and
    // whether each is one the answer may hold**, so that a picture whose
    // shown time alone is damage is put back where the walk and the cut put
    // it ([`crate::index::stray_at`]) before it is asked about. Taken at its
    // time it was missing from every answer near it: the clip after a
    // crossing that ended on the picture before resumed on the picture after
    // (one picture lost from the output), and a range opening on it had its
    // sound a frame late. Only where one is met is anything more read: see
    // below.
    let mut read: Vec<(f64, Option<f64>, bool)> = Vec::new();
    // Whether each came as a field: see [`second_fields`].
    let mut coded: Vec<(f64, bool)> = Vec::new();
    let mut stray_met = false;
    let mut past_stop = crate::index::PastStop::default();
    let mut reading = ictx.read_packets();
    for (stream, packet) in reading.by_ref() {
        if stream.index() != idx {
            if let Some(sound) = sound.as_mut() {
                sound.take(stream.index(), &packet, src.start_time);
            }
            continue;
        }
        let mut in_a_field = false;
        if !opened {
            if !packet.is_key() {
                // **Not read on past `hi` waiting for a key picture,** by
                // the test below: a key picture met there would end the read
                // with nothing in it anyway. An AVCHD disc's map enters on I
                // pictures that are not IDR and carry no recovery point,
                // which libavformat does not mark as key pictures, and every
                // read from one of them went on to the end of the title --
                // the sound of a five-second keep of a seminar disc took
                // eleven minutes to place, and then the cut was refused.
                let at = |v: Option<i64>| v.map(|p| p as f64 * tb - src.start_time);
                let (pts, dts) = (at(packet.pts()), at(packet.dts()));
                if dts.map_or(pts.is_some_and(|t| t > hi + 1.0), |t| t > hi + 2.0 * fd) {
                    break;
                }
                continue;
            }
            opened = true;
            let first = src.points.first().map(|p| p.time);
            head_leading = packet
                .pts()
                .map(|p| p as f64 * tb - src.start_time)
                .filter(|&t| first.is_some_and(|f| (t - f).abs() < fd / 2.0));
            // The key picture itself is read below as any other.
        } else if let (Some(key), Some(p)) = (head_leading, packet.pts()) {
            // The first picture shown after the key picture ends them.
            if p as f64 * tb - src.start_time > key {
                head_leading = None;
            }
        }
        // Nor one an edit list hides between the pictures it shows, whose
        // time says nothing of when anything is shown, or past its end.
        let past_the_end = || {
            let t = packet.pts().map(|p| p as f64 * tb - src.start_time);
            src.duration > 0.0 && t.is_some_and(|t| t >= src.duration - fd * 1e-3)
        };
        if (!src.edits.is_empty() || past_the_end()) && crate::hidden_by_edit(&packet) {
            continue;
        }
        let second_half = src.video.field_shape.is_some() && {
            if let Some(restated) = packet
                .data()
                .and_then(|d| crate::bitstream::restated_field_shape(codec, d, framing))
            {
                shape = restated;
            }
            let field = packet.data().is_some_and(|d| {
                crate::bitstream::is_field_picture(d, codec, framing, shape.as_ref())
            });
            in_a_field = field;
            let at = packet.pts().map(|p| p as f64 * tb - src.start_time);
            let second = field && half_open.is_some_and(|first| fields_of_one(first, at, fd));
            half_open = (field && !second).then_some(at);
            second
        };
        // In decode order: once a picture is decoded past `hi` -- a little
        // past, for a field coded on its own -- nothing after it is shown
        // before `hi`.
        let pts = packet.pts().map(|p| p as f64 * tb - src.start_time);
        let dts = packet.dts().map(|p| p as f64 * tb - src.start_time);
        // Without a decode time to go by (Matroska), on presentation times
        // a generous way past, for the pictures reordered behind one. Not on
        // one B picture whose time alone is damage, which a transport stream
        // hands over as its decode time too ([`crate::index::PastStop`]): it
        // is judged below with the rest.
        //
        // **A second, or four frames where that is more**: the pictures of
        // a recording of stills are seconds apart, and a P picture is sent
        // up to four of them ahead of the B pictures shown before it. Past a
        // second, a Matroska of half a second a picture with B pictures,
        // read for a range opening 1.26 s in, stopped on the P picture 8 s
        // on before the pictures at 2 and 4 s came: the range's sound
        // started where it was asked to, and its pictures a quarter second
        // before, on whole fields ([`crate::cut::still_up_from`]).
        let stop = if dts.is_some() { hi + 2.0 * fd } else { hi + (4.0 * fd).max(1.0) };
        if dts.or(pts).is_some_and(|t| past_stop.ends(t, stop, t > stop)) {
            if let Some(t) = pts.filter(|_| stray_met) {
                read.push((t, dts, false));
            }
            break;
        }
        if second_half {
            if let Some(t) = pts {
                read.push((t, dts, false));
                coded.push((t, true));
            }
            continue;
        }
        // Only a packet with no time of either kind: a program stream (a
        // DVD) leaves its reference pictures without a presentation time
        // all through and libavformat gives them a decode time, and one of
        // those skipped here would be a picture missing from the answer.
        let t = match pts {
            Some(t) => t,
            None if head_leading.is_some() && dts.is_none() => continue,
            None => return Some(Vec::new()),
        };
        stray_met |= read.last().is_some_and(|&(before, _, _)| crate::index::far_from(t, before));
        read.push((t, dts, true));
        coded.push((t, in_a_field));
    }
    // Asked again with what came after each. Not where a time is damage: a
    // field with one is out of step with its own frame.
    if !stray_met {
        for (picture, second) in read.iter_mut().zip(second_fields(&coded, fd)) {
            picture.2 = !second;
        }
    }
    // What a picture met here is judged by: the pictures decoded after it,
    // as many as the walk asks of (or the end of the recording), bounded by
    // the packets as the cut's own read-ahead is (`stray_place` in
    // [`crate::cut`]). Nothing of it is answered for.
    if stray_met {
        use crate::index::REORDERED;
        let mut more = 0;
        let mut packets = 0;
        for (stream, packet) in reading.by_ref() {
            packets += 1;
            if more >= REORDERED || packets > 64 * REORDERED {
                break;
            }
            if stream.index() != idx {
                if let Some(sound) = sound.as_mut() {
                    sound.take(stream.index(), &packet, src.start_time);
                }
                continue;
            }
            let at = |v: Option<i64>| v.map(|p| p as f64 * tb - src.start_time);
            if let Some(t) = at(packet.pts()) {
                read.push((t, at(packet.dts()), false));
                more += 1;
            }
        }
    }
    // The sound of a stretch lies after its pictures in most files, by what
    // the multiplexer sends the pictures ahead.
    if let Some(sound) = sound {
        let mut shown: Vec<f64> = read.iter().filter(|r| r.2).map(|r| r.0).collect();
        shown.sort_by(f64::total_cmp);
        if let Some((_, next)) = sound.stretch(&shown) {
            while !sound.past(next) {
                let Some((stream, packet)) = reading.next() else { break };
                if stream.index() != idx {
                    sound.take(stream.index(), &packet, src.start_time);
                } else if packet
                    .dts()
                    .or(packet.pts())
                    .is_some_and(|t| t as f64 * tb - src.start_time > next + 3.0)
                {
                    break;
                }
            }
        }
    }
    reading.finished().ok()?;
    let mut starts = Vec::new();
    let mut recent: std::collections::VecDeque<f64> = std::collections::VecDeque::new();
    for (i, &(mut t, dts, answered)) in read.iter().enumerate() {
        if recent.front().is_some_and(|&before| crate::index::far_from(t, before)) {
            use crate::index::REORDERED;
            let after: Vec<f64> = read[i + 1..].iter().take(REORDERED).map(|r| r.0).collect();
            // As the walk asks it ([`crate::index`]'s `strays`).
            let in_place = crate::index::decoded_in_place(
                i.checked_sub(1).and_then(|j| read[j].1),
                dts,
                read.get(i + 1).map(|r| r.1.unwrap_or(r.0)),
            );
            let recent: Vec<f64> = recent.iter().copied().collect();
            if let Some(at) = crate::index::stray_at(t, dts, in_place, fd, &recent, &after) {
                t = at;
            }
        }
        recent.push_front(t);
        recent.truncate(crate::index::REORDERED);
        if answered && t >= lo && t <= hi {
            starts.push(t);
        }
    }
    starts.sort_by(f64::total_cmp);
    starts.dedup();
    Some(starts)
}

/// A picture's stored time as a bound on it: itself on a fine clock, two of
/// the clock's ticks ahead of it on a coarse one, where everything after this
/// tells a picture from a bound with a slack of a few ticks; see
/// [`on_the_pictures`].
fn as_a_bound(video: &VideoInfo, t: f64) -> f64 {
    let fd = video.frame_duration();
    let tick = video.time_base.min(fd / 12.0);
    if tick.is_finite() && fd.is_finite() && tick > fd * 0.01 {
        t - 2.0 * tick
    } else {
        t
    }
}

/// [`on_screen_at`] read off the pictures rather than worked out on a grid:
/// the start of the picture on screen at `t`, as a bound. For a recording
/// [`pictures_off_the_grid`] answers for; `None` where its pictures could not
/// be read there, and the caller falls back on the grid.
pub(crate) fn picture_on_screen(src: &crate::Source, t: f64) -> Option<f64> {
    let video = &src.video;
    let fd = video.frame_duration();
    if !(fd.is_finite() && fd > 0.0) || !t.is_finite() {
        return None;
    }
    shown_at(video, &picture_starts(src, t - 2.0 * fd, t + fd)?, t)
}

/// [`picture_on_screen`] among the pictures read round `t`.
fn shown_at(video: &VideoInfo, starts: &[f64], t: f64) -> Option<f64> {
    let fd = video.frame_duration();
    // A bound already on a picture -- two ticks ahead of it on a coarse
    // clock -- is that picture's.
    let ahead = (3.0 * video.time_base).min(fd / 3.0).max(fd * 1e-3);
    let on = starts.iter().rev().find(|&&p| p <= t + ahead)?;
    // A picture is shown for three fields at the most; one further back
    // than that is not the one on screen, whatever was read.
    (*on > t - 2.0 * fd).then(|| as_a_bound(video, *on).min(t))
}

/// The start of the first picture to begin after `t` -- after `t + slack`,
/// the slack a picture on screen at `t` is looked for with -- as a bound:
/// where a clip resumes whose picture on screen at `t` has been shown. Any
/// recording: what is on screen at `t` depends on where its pictures really
/// are, which a grid knows only where `t` was put on one. `None` where its
/// pictures could not be read there.
pub(crate) fn picture_after(src: &crate::Source, t: f64, slack: f64) -> Option<f64> {
    let video = &src.video;
    let fd = video.frame_duration();
    if !(fd.is_finite() && fd > 0.0) || !t.is_finite() {
        return None;
    }
    first_after(video, &picture_starts(src, t - fd, reach_after(fd, t))?, t, slack)
}

/// How far past `t` [`picture_after`] looks.
fn reach_after(fd: f64, t: f64) -> f64 {
    // **Two frames, with room for the clock.** A recorder's 1080i of a film
    // (PAFF) holds a picture for two whole frames every few pictures, and
    // the picture after one that a crossing ended on the first frame of is
    // exactly two frames on: at the edge of a reach of two, kept or not by
    // the last bit of the sum. Missed, the clip resumed on the picture the
    // crossing had ended on and showed it again (a recorder's film joined to
    // itself with a half-second dissolve: its picture 13 on output frames 70
    // and 71). A quarter of a frame more holds a coarse clock's rounding and
    // still stops short of the next picture of one held longer, which is
    // left to the caller's arithmetic, as it was.
    t + 2.25 * fd
}

/// [`picture_after`] among the pictures read round `t`.
fn first_after(video: &VideoInfo, starts: &[f64], t: f64, slack: f64) -> Option<f64> {
    let next = starts.iter().find(|&&p| p > t + slack)?;
    (*next <= reach_after(video.frame_duration(), t)).then(|| as_a_bound(video, *next))
}

/// [`picture_on_screen`] at `on` and [`picture_after`] of `t` and `slack`, in
/// that order, for an `on` at `t` or up to a frame before it. Each what the
/// other two answer, and off one read of the recording where one serves both.
///
/// It does where both would read from the same entry point, which is nearly
/// everywhere. Within two frames after one they may not, and then each is
/// read by itself: from further back, what is met on the way can change what
/// is said of the pictures near `t`.
pub(crate) fn picture_on_and_after(
    src: &crate::Source,
    on: f64,
    t: f64,
    slack: f64,
) -> (Option<f64>, Option<f64>) {
    let video = &src.video;
    let fd = video.frame_duration();
    let entry = |t: f64| crate::index::entry_before(&src.points, t, 1e-6).map(|p| p.time);
    let (first, second) = (on - 2.0 * fd, t - fd);
    let one = fd.is_finite()
        && fd > 0.0
        && t.is_finite()
        && on <= t
        && on >= t - fd
        && entry(first) == entry(second);
    if !one {
        return (picture_on_screen(src, on), picture_after(src, t, slack));
    }
    let Some(starts) = picture_starts(src, first, reach_after(fd, t)) else {
        return (None, None);
    };
    (shown_at(video, &starts, on), first_after(video, &starts, t, slack))
}

/// `cuts` with each that ends in a dropout, on a recording that keeps to a
/// rate, run on to the picture after it: where the picture on screen is one
/// the cut took out.
///
/// **What is on screen where a range opens is put back there**, and in such
/// a stretch that is the last picture before it. A cut of pictures 90 to 100
/// ends a frame past picture 100, and with 101 to 127 missing the range after
/// it opened on picture 100 again and held it for the 0.9 s of the dropout.
/// The sound of the stretch goes with the cut, as the editor's own ✂ has it
/// (`lookForHole` in main.js); this is for the cuts it never saw: `--cut`, a
/// project saved before it did that, a Del pressed ahead of its answer.
///
/// **A stretch is a dropout where it is [`SHORT_STRETCH`] or less, or the
/// sound stopped there as well** ([`Sound::stops`]). A still in a recording
/// that keeps to a rate otherwise (a screen recorder's, 10 s of it) has its
/// sound whole, and 5.3 s of that went with a cut ending inside it. There,
/// and where there is no sound to ask, a cut ends where it was asked to.
///
/// Asked of the cuts, not of the ranges they leave: a range somebody named
/// (`--keep`) opens where they said, on what is on screen there. And a cut
/// that begins in the stretch as well took no picture out of it, so the one
/// on screen is still wanted. Left alone too: a rate that varies, where the
/// editor's ends are on the pictures; a recording of stills, all of them
/// held; and a stretch across a recorder's seam.
pub fn cuts_over_holes(src: &crate::Source, cuts: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut merged: Vec<(f64, f64)> = Vec::with_capacity(cuts.len());
    let mut sorted: Vec<(f64, f64)> = cuts.iter().copied().filter(|(a, b)| b > a).collect();
    sorted.sort_by(|x, y| x.0.total_cmp(&y.0));
    for (a, b) in sorted {
        match merged.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => merged.push((a, b)),
        }
    }
    let video = &src.video;
    let fd = video.frame_duration();
    if video.variable_rate || !(fd.is_finite() && fd > 0.0) || crate::cut::comes_as_stills(video) {
        return merged;
    }
    let slack = crate::cut::on_a_picture_slack(video);
    merged
        .into_iter()
        .map(|(a, b)| (a, picture_over_a_hole(src, a, b, fd, slack).unwrap_or(b)))
        .collect()
}

/// Where the cut `a`..`b` has to end for [`cuts_over_holes`], if not at `b`.
fn picture_over_a_hole(src: &crate::Source, a: f64, b: f64, fd: f64, slack: f64) -> Option<f64> {
    if !b.is_finite() || (src.duration > 0.0 && b >= src.duration - slack) {
        return None;
    }
    // The stretch is inside one GOP, or between its last picture and the
    // next one's first: from the entry point before the end to the one after.
    let after = src.points.partition_point(|p| p.time < b - slack);
    let from = src.points.get(after.checked_sub(1)?)?.time;
    let to = src.points.get(after).map_or(src.duration, |p| p.time);
    if to - b <= slack {
        return None;
    }
    let hearing = |from: f64| {
        let tracks = src.audios.iter().map(Track::of).collect();
        Sound { b: b - slack, fd, from, tracks }
    };
    let mut sound = hearing(from);
    let starts = picture_starts_hearing(src, from - slack, to + slack, Some(&mut sound))?;
    let (up, next) = around(&starts, b - slack)?;
    // A picture with a repeated field is up for a frame and a half.
    let hole = next - b > slack && next - up > 1.6 * fd;
    let seam = src.joins.iter().any(|s| s.time > up && s.ends.min(s.time) <= next + slack);
    if !hole || up < a - slack || seam {
        return None;
    }
    if sound.stretch(&starts).is_none() {
        return Some(next);
    }
    // An entry point close before the stretch is past where the sound may have
    // stopped: with GOPs of a quarter of a second, a break that began just
    // before the entry point was not in what was read, and the stretch was
    // taken for a still. Only here, at a long stretch, is it read again from
    // ahead of where a break that counts can begin, by the measure it is
    // judged by ([`breaks_from`]): with less read for a stretch of five
    // seconds, it was a still or a dropout by where the entry points lay. And
    // once more from further back ([`SOUND_LOST`]) where even there nothing
    // was heard before the middle of the stretch: that is sound that had
    // stopped long before, or that only begins, and what begins is kept.
    let (lo, half) = (up + fd, (next - up - fd) / 2.0);
    let near = lo - breaks_from(lo, next) + GATHERED;
    let mut place = after - 1;
    for further in [Some(near), Some(SOUND_LOST), None] {
        // Not heard again, there is nothing to tell by.
        if !sound.heard().any(|at| at >= next) {
            return None;
        }
        if sound.stops(lo, next) {
            return Some(next);
        }
        let back = heard_from(&src.points, &src.joins, up, lo - further?, slack);
        let lost = further == Some(SOUND_LOST);
        if back >= place || (lost && sound.heard().any(|at| at < lo + half)) {
            continue;
        }
        place = back;
        sound = hearing(src.points[place].time);
        // A picture with no time ends the read, and what was heard with it:
        // nothing says the sound stopped, then.
        picture_starts_hearing(src, sound.from - slack, to + slack, Some(&mut sound))?;
    }
    None
}

/// The last entry point at or before `since`, by its place among `points`,
/// but none behind the first one the recording has before the stretch the
/// picture up through which began at `up`.
///
/// That is, not across a recorder's seam. The sound is not known to have run
/// up to the first entry point after one, as it is not at the recording's
/// own: a track that begins a second late there has lost nothing.
fn heard_from(points: &[AccessPoint], joins: &[Seam], up: f64, since: f64, slack: f64) -> usize {
    let joined = joins.iter().rev().find(|s| s.ends.min(s.time) <= up).map(|s| s.time);
    let opens = joined.map_or(0, |at| points.partition_point(|p| p.time < at - slack));
    points.partition_point(|p| p.time <= since).saturating_sub(1).max(opens)
}

/// The longest stretch with no picture taken for a dropout by its length
/// alone, in seconds from where the picture before it would have ended to the
/// next one: six pictures of a broadcast. Held so short, what is on screen is
/// no still anybody meant to keep. See [`cuts_over_holes`].
const SHORT_STRETCH: f64 = 0.2;

/// How long before a stretch with no pictures the sound lost with them can
/// have ended. A burst of lost packets takes pictures and sound sent
/// together, and a broadcast sends its pictures ahead: by 0.04 to 0.73 s in
/// eight recordings of as many stations, so that of a dropout of half a
/// second the sound of the stretch itself was there but for a tenth or two.
const SOUND_BEHIND: f64 = 1.0;

/// How long before a stretch with no pictures sound that is not there is
/// looked for: lost for longer than that, it is no longer told from a track
/// that begins.
const SOUND_LOST: f64 = 10.0;

/// How far the first sound met can be past the entry point a read began at
/// with none of it lost: a multiplexer gathers a low-rate track's frames into
/// packets of up to a third of a second.
const GATHERED: f64 = 0.35;

/// The earliest a break in the sound beside the stretch `lo`..`hi` can begin
/// and still be the stretch's own: as one as long as the stretch does that
/// ends [`SOUND_BEHIND`] before it, but no further back than [`SOUND_LOST`].
/// What [`Sound::stops`] judges by, and what is read for it.
fn breaks_from(lo: f64, hi: f64) -> f64 {
    lo - (SOUND_BEHIND + hi - lo).min(SOUND_LOST)
}

/// The pictures of `starts`, in order, either side of `b`.
fn around(starts: &[f64], b: f64) -> Option<(f64, f64)> {
    let after = starts.partition_point(|&p| p < b);
    Some((*starts.get(after.checked_sub(1)?)?, *starts.get(after)?))
}

/// The sound beside the end `b` of a cut, on a recording of `fd` a picture:
/// what [`picture_starts_hearing`] met of every track.
struct Sound {
    b: f64,
    fd: f64,
    /// The entry point the read began at. A track's last packets before a
    /// pause can be sent when it resumes: with nothing read of the time
    /// between, they say nothing of what the others sent there.
    from: f64,
    tracks: Vec<Track>,
}

/// One track's packets: when each begins, and how long each is said to last.
struct Track {
    stream: usize,
    tb: f64,
    at: Vec<f64>,
    lasts: Vec<f64>,
}

impl Track {
    fn of(audio: &crate::AudioInfo) -> Track {
        Track { stream: audio.stream_index, tb: audio.time_base, at: Vec::new(), lasts: Vec::new() }
    }

    /// How long its usual packet lasts. Not each one's own length: an .mp4 has
    /// the one before a hole last as long as the hole.
    fn frame(&self) -> f64 {
        let middle = |mut of: Vec<f64>| {
            of.retain(|&d| d > 0.0);
            of.sort_by(f64::total_cmp);
            of.get(of.len().saturating_sub(1) / 2).copied()
        };
        let mut at = self.at.clone();
        at.sort_by(f64::total_cmp);
        let steps = middle(at.windows(2).map(|w| w[1] - w[0]).collect());
        let lasts = middle(self.lasts.clone());
        steps.into_iter().chain(lasts).reduce(f64::min).unwrap_or(0.0)
    }
}

impl Sound {
    fn take(&mut self, stream: usize, packet: &ffmpeg_next::Packet, start: f64) {
        let Some(track) = self.tracks.iter_mut().find(|t| t.stream == stream) else { return };
        let at = packet.pts().map(|pts| pts as f64 * track.tb - start);
        if let Some(at) = at.filter(|&at| at >= self.from) {
            track.at.push(at);
            track.lasts.push(packet.duration() as f64 * track.tb);
        }
    }

    /// The pictures of `starts` either side of the cut's end, where the
    /// stretch between them is too long to be a dropout by that alone.
    fn stretch(&self, starts: &[f64]) -> Option<(f64, f64)> {
        around(starts, self.b)
            .filter(|(up, next)| next - up - self.fd > SHORT_STRETCH + 1e-3)
    }

    /// Whether every track has been met past `t`, by enough packets to know
    /// the usual one by.
    fn past(&self, t: f64) -> bool {
        self.tracks.iter().all(|track| track.at.iter().filter(|&&at| at >= t).count() >= 4)
    }

    /// When each packet of it that was met begins, by track.
    fn heard(&self) -> impl Iterator<Item = f64> + '_ {
        self.tracks.iter().flat_map(|t| t.at.iter().copied())
    }

    /// Whether the sound stopped at the stretch `lo`..`hi`: whether there is a
    /// time **no track** was heard in, half as long as the stretch or more and
    /// more than one frame, that ends [`SOUND_BEHIND`] before the stretch at
    /// the earliest. One longer than the stretch may not begin earlier than one
    /// as long as it could ([`breaks_from`]), unless it takes in half of the
    /// stretch: sound gone for five seconds and back before a still is another
    /// loss, and the still's own is whole.
    ///
    /// Of all the tracks together: a second one that runs on has its sound
    /// whole, and a broadcast that goes from one to the other at a commercial
    /// sends every second of it. And only where a track was heard on both
    /// sides: sound that begins there, or ends, did not break off, nor did one
    /// track that ends where another begins, whose last packets FFmpeg writes
    /// at the end of a `.ts`.
    ///
    /// By the times the packets are stamped with, so a packet that arrives
    /// late is no hole and a silent programme, sent like any other, is none
    /// either. And by the longest hole, not by all of them together: a codec
    /// that sends nothing in a silence (Opus with DTX) leaves one of under
    /// half a second after another.
    fn stops(&self, lo: f64, hi: f64) -> bool {
        let packets = |t: &Track| {
            let frame = t.frame();
            t.at.iter().map(|&at| (at, frame)).collect::<Vec<_>>()
        };
        let mut heard: Vec<(f64, f64)> = self.tracks.iter().flat_map(packets).collect();
        heard.sort_by(|a, b| a.0.total_cmp(&b.0));
        let (mut from, mut spare) = (f64::INFINITY, 0.0);
        let resumed = |from: f64, to: f64| {
            let both = |t: &Track| t.at.iter().any(|&at| at < from) && t.at.iter().any(|&at| at >= to);
            self.tracks.iter().any(both)
        };
        heard.iter().any(|&(at, frame)| {
            let (gap, half) = (at - from, (hi - lo) / 2.0);
            let there = at.min(hi) - from.max(lo) >= half;
            let beside = gap >= half
                && from < hi
                && at > lo - SOUND_BEHIND
                && from > breaks_from(lo, hi);
            let broke = gap > 1.6 * spare && (there || beside) && resumed(from, at);
            if from.is_infinite() || at + frame > from {
                (from, spare) = (at + frame, frame);
            }
            broke
        })
    }
}

pub fn plan_range(
    video: &VideoInfo,
    duration: f64,
    points: &[AccessPoint],
    t_in: f64,
    t_out: f64,
    opts: &PlanOptions,
) -> RangePlan {
    plan_asking(video, duration, points, t_in, t_out, opts, &|_, _| false)
}

/// [`plan_range`] with the recording in hand, so that a window too short to
/// be sure of a picture by the rate is asked for one.
///
/// **A camera's own stamps wander.** An Android phone's 60 a second in 90 kHz
/// has a picture 16.57 ms before an entry point here and there, and a
/// hand-held clock's thirty a second half a millisecond either side: less
/// than a frame by more than any rounding, and the range opening on that
/// picture began on the entry point after it. No slack is right for all of
/// them -- the same window opened a little way into the picture holds none,
/// and asking the cutter for one there is an error -- so the pictures say.
/// Only a window between half a frame and a whole one is asked about, which
/// a bound on a picture of an ordinary recording never leaves.
pub(crate) fn plan_range_on(
    src: &crate::Source,
    video: &VideoInfo,
    points: &[AccessPoint],
    t_in: f64,
    t_out: f64,
    opts: &PlanOptions,
) -> RangePlan {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    // The slack the cutter takes a picture into a segment with.
    let tol = src.video.frame_duration() * 1e-3;
    // Kept for as long as the program runs, as [`stretch_last_picture`]'s
    // answers are: the editor plans every range again on every edit.
    type Key = (String, u64, u64, u64);
    static SEEN: OnceLock<Mutex<HashMap<Key, bool>>> = OnceLock::new();
    let seen = SEEN.get_or_init(Default::default);
    let begins = |a: f64, b: f64| {
        let key: Key = (src.input.url.clone(), walked_as(src), a.to_bits(), b.to_bits());
        if let Some(known) = seen.lock().ok().and_then(|s| s.get(&key).copied()) {
            return known;
        }
        // Not kept where the pictures could not be read: that may pass.
        let Some(starts) = picture_starts(src, a - tol, b) else {
            return false;
        };
        let found = starts.iter().any(|&p| p < b - tol);
        if let Ok(mut seen) = seen.lock() {
            seen.insert(key, found);
        }
        found
    };
    let mut plan = plan_asking(video, src.duration, points, t_in, t_out, opts, &begins);
    not_across_an_edit(&src.edits, points, video, src.duration, &mut plan, opts);
    plan
}

/// Writes the pictures either side of an edit afresh, where a copy was
/// planned across it: from the last entry point before to the first after
/// that a copy can start on. The hidden pictures between are decoded and not
/// shown. See [`crate::Source::edits`].
fn not_across_an_edit(
    edits: &[(f64, Option<f64>)],
    points: &[AccessPoint],
    video: &VideoInfo,
    duration: f64,
    plan: &mut RangePlan,
    opts: &PlanOptions,
) {
    let fd = video.frame_duration();
    let eps = fd / 2.0;
    let min_copy = opts.min_copy.unwrap_or_else(|| (2.0 * fd).max(0.5));
    let fps = if video.frame_rate > 0.0 { video.frame_rate } else { 30.0 };
    for &(before, after) in edits {
        let Some(i) = plan.segments.iter().position(|s| {
            s.kind == SegmentKind::Copy
                && s.start <= before + eps
                && s.end > before + eps
                && s.copy_until.is_none_or(|u| u > before + eps)
        }) else {
            continue;
        };
        let was = plan.segments[i].clone();
        let lead = points
            .iter()
            .find(|p| (p.time - before).abs() < 1e-9)
            .map_or(before, |p| p.lead_start);
        let count = |a: f64, b: f64| frames_in(video, points, fps, a, b, duration).max(1);
        // Copies too short to be worth a seam go in with what is written
        // afresh, and that with the head or the tail beside it.
        let left = (lead - was.start >= min_copy).then(|| Segment {
            end: lead,
            frames: count(was.start, lead),
            copy_until: Some(before),
            ..was.clone()
        });
        let right = after.filter(|&a| was.end - a >= min_copy).map(|a| Segment {
            start: a,
            frames: count(a, was.end),
            seek_from: a,
            ..was.clone()
        });
        let (mut lo, mut hi) = (i, i + 1);
        let mut from = left.as_ref().map_or(was.start, |s| s.end);
        let mut to = right.as_ref().map_or(was.end, |s| s.start);
        let afresh = |s: &Segment| s.kind == SegmentKind::Reencode && s.retouch.is_none();
        if left.is_none() && i.checked_sub(1).is_some_and(|k| afresh(&plan.segments[k])) {
            lo -= 1;
            from = plan.segments[lo].start;
        }
        if right.is_none() && plan.segments.get(hi).is_some_and(afresh) {
            to = plan.segments[hi].end;
            hi += 1;
        }
        let between = Segment {
            kind: SegmentKind::Reencode,
            start: from,
            end: to,
            frames: count(from, to),
            copy_until: None,
            seek_from: safe_seek(points, from, 2),
            retouch: None,
        };
        plan.segments.splice(lo..hi, left.into_iter().chain([between]).chain(right));
    }
}

/// `begins` answers whether a picture begins between two instants, for a
/// window the rate alone finds none in.
fn plan_asking(
    video: &VideoInfo,
    duration: f64,
    points: &[AccessPoint],
    t_in: f64,
    t_out: f64,
    opts: &PlanOptions,
    begins: &dyn Fn(f64, f64) -> bool,
) -> RangePlan {
    // Snap onto the frame grid first. At fractional rates (30000/1001) a
    // request stated in seconds sits between frames, and head/tail durations
    // then round to a different frame count than the caller expects.
    //
    // The requested bounds are used as given. Snapping them to multiples of
    // the frame duration used to be necessary for the frame arithmetic, but
    // that arithmetic no longer drives anything: the cutter measures each
    // segment's span from the pictures it actually emits. Snapping now only
    // does harm -- a stream's pictures sit at an arbitrary phase, so moving a
    // bound by up to half a frame can drop the picture that should have ended
    // the range.
    let fps = if video.frame_rate > 0.0 {
        video.frame_rate
    } else {
        30.0
    };

    // Nothing before the file's first access point can be decoded -- a
    // recording that begins mid-GOP, or any byte-sliced stream, simply has no
    // pictures there. Asking for them yields an empty re-encode, so start
    // where the pictures start.
    let t_in = t_in.max(points.first().map_or(0.0, |p| p.time));

    let fd = video.frame_duration();
    // How close two pictures can come, which on a recording whose pictures
    // do not come at a rate is not the average; see [`VideoInfo::least_gap`]. Half of
    // it is the rounding every bound below is allowed: half a frame of a
    // screen recording's average is a whole picture of it, and an entry
    // point that far past OUT, or before IN, put that picture in the cut.
    let gap = video.least_gap();
    // **Not on a recording of stills**, whose closest two pictures are
    // seconds apart: there half of it moved a range's start onto the entry
    // point 5 s after it, and its end onto the one 5 s past it, and what lay
    // between went with its sound. A bound there is a picture's within the
    // slack a bound on one is, and a head is any part of the picture on
    // screen before the entry point. See [`crate::cut::comes_as_stills`].
    let stills = crate::cut::comes_as_stills(video);
    let eps = if stills { crate::cut::on_a_picture_slack(video) } else { gap / 2.0 };
    let min_copy = opts.min_copy.unwrap_or_else(|| (2.0 * fd).max(0.5));
    // The least a window with a whole picture in it runs. On a variable
    // recording kept in a coarse clock -- a `.mkv` or `.webm`, in
    // milliseconds -- two pictures a sixtieth apart are stored 16 or 17 ms
    // apart, and the closest they come is not always the 16: held to 16.67,
    // a range opening on the last picture before an entry point lost it.
    //
    // **And on a fine clock at any rate it does not divide evenly**: 23.976
    // is 3753.75 ticks of 90 kHz and 59.94 is 1501.5, so one interval in four
    // of a `.ts` or an MP4 at the first, and one in two at the second, is
    // stored a fraction of a tick under a frame, and a range opening there
    // lost its first picture the same way. By a tick, and never by more than
    // the cutter's own slack of a bound on a picture (a thousandth of a
    // frame): 29.97 in an MP4 of 10000 to the second is 333.67 ticks, stored
    // two thirds of one short here and there, but a window that much under a
    // frame is as often one opened a fraction of a tick after its picture,
    // which the range ending there has written. `begins` is asked which. A
    // constant recording on a coarse clock has had its bounds moved ahead of
    // the pictures already: see [`on_the_pictures`].
    let tick = video.time_base;
    let coarse = tick.is_finite() && tick > gap * 0.01;
    let whole = gap - if coarse && video.variable_rate {
        (1.5 * tick).min(gap / 4.0)
    } else if !coarse && tick.is_finite() && tick > 0.0 {
        tick.min(gap * 1e-3).max(1e-9)
    } else {
        1e-9
    };

    let finish = |mut segments: Vec<Segment>| -> RangePlan {
        for s in &mut segments {
            s.frames = frames_in(video, points, fps, s.start, s.end, duration);
            // Counted again at the closest the pictures come, where the
            // average found none: a re-encode of the one or two pictures
            // before an entry point, a third of the average apart on a screen
            // recording, is not the empty window `retain` below is for.
            if s.frames == 0 && gap < fd {
                s.frames = frames_in(video, points, 1.0 / gap, s.start, s.end, duration);
            }
            // And on a coarse clock, where that window was found wide enough
            // for a picture and is a tick short of one by the rate.
            if s.frames == 0 && video.variable_rate && s.end - s.start >= whole {
                s.frames = 1;
            }
            // A still is up through any window wider than a bound's slack,
            // and that picture is what a re-encode of it writes.
            if s.frames == 0 && stills && s.end - s.start > eps {
                s.frames = 1;
            }
            // Nor is the whole range one such rounding because it is short:
            // an `.avi`'s slack is three tenths of a picture, and 2.9 s asked
            // for inside a slide of ten was left out, sound and all.
            if s.frames == 0 && stills && (s.start, s.end) == (t_in, t_out) && t_out - t_in > eps.min(0.01) {
                s.frames = 1;
            }
            // And a picture the rate left no room for: see [`plan_range_on`].
            if s.frames == 0
                && s.kind == SegmentKind::Reencode
                && s.end - s.start > eps
                && begins(s.start, s.end)
            {
                s.frames = 1;
            }
        }
        // A re-encode window with no picture in it is not a small piece of
        // work, it is an error: the cutter decodes the window, finds nothing
        // to put in it and says so, and the whole run stops. It arises where
        // a bound lands within a rounding of an entry point -- the copy ends
        // a hair short of the bound and the sliver left over is thinner than
        // the gap between two pictures. The bounds below keep those out; this
        // is the net under them, and it also keeps the plan honest, since a
        // segment that reports no frames is not one the output needs.
        segments.retain(|s| s.kind != SegmentKind::Reencode || s.frames > 0);
        RangePlan {
            t_in,
            t_out,
            segments,
        }
    };
    let full_reencode = || {
        finish(vec![Segment {
            kind: SegmentKind::Reencode,
            start: t_in,
            end: t_out,
            frames: 0,
            copy_until: None,
            seek_from: safe_seek(points, t_in, 2),
                        retouch: None,
                    }])
    };

    if t_out <= t_in {
        return RangePlan {
            t_in,
            t_out,
            segments: Vec::new(),
        };
    }

    let usable: Vec<&AccessPoint> = points
        .iter()
        .filter(|p| opts.allow_open_gop || !p.open_gop())
        .collect();

    // Any access point can *end* a copy, but starting one at an open GOP is
    // only possible when its leading pictures can be cut away.
    let Some(k_first) = usable
        .iter()
        .find(|p| p.time >= t_in - eps && p.time <= t_out + eps && (!p.open_gop() || p.droppable))
    else {
        return full_reencode();
    };

    // (display coverage end, terminating packet index)
    let mut stops: Vec<(f64, Option<f64>)> = usable
        .iter()
        .filter(|p| p.time > k_first.time + eps && p.lead_start <= t_out + eps)
        .map(|p| (p.lead_start, Some(p.time)))
        .collect();
    if duration > 0.0 && t_out >= duration - eps {
        stops.push((t_out, None));
    }
    let Some(&(copy_end, copy_until)) = stops
        .iter()
        .max_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal))
    else {
        return full_reencode();
    };

    if copy_end - k_first.time < min_copy {
        return full_reencode();
    }

    let mut segments = Vec::new();
    let body_start = k_first.time;
    // A head only exists if a whole picture fits before the entry point.
    // Pictures sit one frame duration apart ending at `k_first.time`, so a
    // gap shorter than that contains none -- and asking the cutter to
    // re-encode an empty window is an error, not an empty segment.
    //
    // Where there is none, the range simply begins at the entry point
    // instead, and the audio is anchored there with it: that is what
    // `effective_in` below reports back.
    if body_start - t_in >= whole
        || (stills && body_start - t_in > eps)
        || (body_start - t_in > eps && begins(t_in, body_start))
    {
        segments.push(Segment {
            kind: SegmentKind::Reencode,
            start: t_in,
            end: body_start,
            frames: 0,
            copy_until: None,
            seek_from: safe_seek(points, t_in, 2),
                          retouch: None,
                      });
    }
    segments.push(Segment {
        kind: SegmentKind::Copy,
        start: body_start,
        end: copy_end,
        frames: 0,
        copy_until,
        seek_from: k_first.time,
                      retouch: None,
                  });
    // Half a frame, for the same reason the head asks for a whole one: the
    // pictures the tail would have to supply sit `fd` apart, so a window
    // thinner than that holds one only if the phase is right, and one
    // thinner than half of it is a rounding rather than a picture. The
    // reference implementation draws the line in the same place.
    if t_out - copy_end > eps {
        segments.push(Segment {
            kind: SegmentKind::Reencode,
            start: copy_end,
            end: t_out,
            frames: 0,
            copy_until: None,
            seek_from: safe_seek(points, copy_end, 2),
                          retouch: None,
                      });
    }
    // Report the bounds the output actually covers, so audio lines up with
    // the video that was really produced -- after `finish`, which drops a
    // tail with no picture in it: taken before, the range's sound ran on to
    // where that tail would have ended.
    let mut plan = finish(segments);
    plan.t_in = plan.segments.first().map_or(t_in, |s| s.start);
    plan.t_out = plan.segments.last().map_or(t_out, |s| s.end);
    plan
}

pub fn plan(
    video: &VideoInfo,
    duration: f64,
    points: &[AccessPoint],
    ranges: &[(f64, f64)],
    opts: &PlanOptions,
) -> Vec<RangePlan> {
    ranges
        .iter()
        .map(|&(a, b)| plan_range(video, duration, points, a, b, opts))
        .collect()
}

/// As [`plan`], and then moved off the entry points a copy cannot be joined
/// onto cleanly.
///
/// The reading of the recording is what [`plan`] cannot do for itself: which
/// entry points restart the coded video sequence is not in the index, and on
/// a disc the index was never walked at all -- it came off the disc's own
/// table. So this is the entry point for a caller that has the recording in
/// hand, and [`plan`] stays the arithmetic.
pub fn plan_on(src: &crate::Source, ranges: &[(f64, f64)], opts: &PlanOptions) -> Vec<RangePlan> {
    let seams = seam_times(&src.joins);
    let video = &on_its_own_clock(src);
    let ranges = on_the_varying_pictures(src, video, ranges);
    let ranges = on_the_pictures(video, src.duration, &src.points, &ranges);
    let ranges = at_the_seams(&ranges, &src.joins, &src.points, video);
    let ranges = no_sliver_before_a_seam(src, ranges);
    let ranges = past_the_seam(&ranges, &seams, &src.points, video);
    let mut plans: Vec<RangePlan> = ranges
        .iter()
        .map(|&(a, b)| {
            let mut plan = plan_range_on(src, video, &src.points, a, b, opts);
            let over = past_the_stated_end(src, &plan);
            let b = over.unwrap_or(b);
            if over.is_some() {
                plan = plan_range_on(src, video, &src.points, a, b, opts);
            }
            match own_points(src, &plan) {
                Some(own) => plan_range_on(src, video, &own, a, b, opts),
                None => plan,
            }
        })
        .collect();
    for p in &mut plans {
        clean_the_join(src, p, opts);
    }
    plans
}

/// Where the recording's last picture is over, where that begins at the end
/// its container states and `plan` re-encodes up to there; `None` otherwise.
///
/// **`ffmpeg -t` with `-c copy` stops in decode order**: the last picture an
/// `.mp4` with B pictures was given can be a P whose own B pictures were not,
/// and the length, a frame for each picture kept, ends where that P begins.
/// The walk takes its end off the pictures; the container's table cannot. A
/// copy to the end writes whatever is there, but a re-encode stops at the end
/// it is given: `--cut 0-4.7` left that picture out where `--keep 4.7-99` of
/// the same file had it. Read once a recording, and only for such a range.
fn past_the_stated_end(src: &crate::Source, plan: &RangePlan) -> Option<f64> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    let (fd, end) = (src.video.frame_duration(), src.duration);
    if index_read(src) != IndexRead::SeekTable
        || src.video.has_b_frames <= 0
        || src.video.variable_rate
        || end <= 0.0
        || (plan.t_out - end).abs() > 1e-6
        || plan.segments.last().is_none_or(|s| s.kind != SegmentKind::Reencode)
    {
        return None;
    }
    type Key = (String, u64);
    static SEEN: OnceLock<Mutex<HashMap<Key, Option<f64>>>> = OnceLock::new();
    let seen = SEEN.get_or_init(Default::default);
    let key: Key = (src.input.url.clone(), walked_as(src));
    if let Some(known) = seen.lock().ok().and_then(|s| s.get(&key).copied()) {
        return known;
    }
    // Not kept where the pictures could not be read: that may pass.
    let starts = picture_starts(src, end - fd * 1e-3, end + 4.0 * fd)?;
    let over = starts.last().map(|t| t + fd);
    if let Ok(mut seen) = seen.lock() {
        seen.insert(key, over);
    }
    over
}

/// The entry points of the stretch `plan` lies in, where its copy was
/// planned to end on an entry point of the next stretch and leave a
/// re-encode behind it; `None` otherwise, which is every recording without
/// seams and nearly every range of one with them.
///
/// **A copy never reaches an entry point of the next stretch.** The cutter
/// stops reading a stretch at the seam's byte (`stretch_bytes` in
/// [`crate::cut`]), so a copy told to run to such a point runs to the seam
/// instead. The next stretch can open on leading pictures stamped in front
/// of its seam, though, and its first entry point then ends a copy by
/// coverage: the copy was planned to end at those pictures and a re-encode
/// to fill from there to the seam. On a recorder BD-RE whose stretch stops
/// half a second before its seam, that re-encode had none of the stretch's
/// pictures to write and wrote the one already up a second time -- after
/// the copy had written it -- and the check found a picture more than the
/// recording has. Where the stretch does run on to the seam, the copy and
/// the re-encode would both write its last pictures. Planned on its own
/// entry points, the copy ends on its last one and the re-encode holds the
/// pictures after it, once.
///
/// A copy that runs to the seam with nothing after it is planned the same
/// way where the stretch runs on past the seam's time. Stopping at the
/// seam's byte is not stopping at the seam's time: a recorder's stretch can
/// hold pictures stamped up to a third of a second past the time the next
/// one begins at on the joined clock, and the copy wrote them all -- three
/// pictures past the end of the range, in front of the next stretch's first,
/// and the check found three more than were asked for. Ended on the
/// stretch's own last entry point, the re-encode after it stops where the
/// range does. Where the stretch ends where its seam says, the copy to the
/// seam's byte is the range's own pictures and nothing else, and is left as
/// it is: re-planned, the last GOP before every seam was re-encoded for
/// nothing (5.45 s of a recorder title became 8.67 s).
fn own_points(src: &crate::Source, plan: &RangePlan) -> Option<Vec<AccessPoint>> {
    let fd = src.video.frame_duration();
    let eps = fd / 2.0;
    let k = src.joins.iter().position(|j| j.time >= plan.t_out - eps)?;
    let seam = &src.joins[k];
    let wall = seam.at;
    let beyond = |p: &AccessPoint| p.pos >= 0 && p.pos as u64 >= wall;
    let reaches = |s: &Segment| {
        s.kind == SegmentKind::Copy
            && s.copy_until
                .is_some_and(|u| src.points.iter().any(|p| p.time == u && beyond(p)))
    };
    let foreign_tail = plan
        .segments
        .windows(2)
        .any(|w| reaches(&w[0]) && w[1].kind == SegmentKind::Reencode);
    let to_the_wall = !foreign_tail && plan.segments.iter().any(reaches);
    if !foreign_tail && !to_the_wall {
        return None;
    }
    if to_the_wall {
        let lo = k.checked_sub(1).map_or(0, |i| src.joins[i].at);
        let stop = seam.ends.min(seam.time);
        // Unread is taken as running past: a GOP re-encoded that need not
        // have been costs less than pictures written past the range.
        let last = stretch_last_picture(src, lo, wall);
        // A quarter of a frame and not half: what is read is the last
        // *packet's* time, and a field-coded recording (a recorder's 1080i)
        // stamps a frame's second field a tick past half a frame into it. A
        // stretch that ends exactly where its seam says has its last frame's
        // second field there, and at half a frame that was taken for a
        // picture past the seam and the last GOP re-encoded for nothing.
        if last.is_some_and(|t| t < stop - fd / 4.0) {
            return None;
        }
    }
    Some(src.points.iter().filter(|p| !beyond(p)).cloned().collect())
}

/// How much of a stretch's end is read for its last picture; as
/// `crate::index`'s own reading of a stretch's tail.
const TAIL_BYTES: u64 = 8 << 20;

/// The instant of the last picture of the stretch `lo..hi` (bytes), read off
/// its tail; `None` where it could not be read.
///
/// Kept per clip and stretch for as long as the program runs: the editor
/// plans on every edit, and the answer is the same every time.
fn stretch_last_picture(src: &crate::Source, lo: u64, hi: u64) -> Option<f64> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    type Key = (String, u64, u64, usize, u64);
    static SEEN: OnceLock<Mutex<HashMap<Key, Option<f64>>>> = OnceLock::new();
    let key: Key = (
        src.input.url.clone(),
        lo,
        hi,
        src.points.len(),
        src.duration.to_bits(),
    );
    let seen = SEEN.get_or_init(Default::default);
    if let Some(&known) = seen.lock().ok()?.get(&key) {
        return known;
    }
    let found = (|| {
        let mut ictx = crate::input::demux(&src.input.url).ok()?;
        let idx = src.video.stream_index;
        crate::input::keep_only(&mut ictx, &[idx]);
        let from = hi.saturating_sub(TAIL_BYTES).max(lo);
        if !crate::index::seek_byte(&mut ictx, from as i64) {
            return None;
        }
        let tb = src.video.time_base;
        let mut last = f64::NEG_INFINITY;
        // Placed by the picture track's own packets, as `crate::index`'s
        // StretchRead places them: keep_only does not stop the demuxer
        // handing over the other tracks, and the sound after the seam comes
        // out ahead of the stretch's last pictures. Stopped at the first
        // packet of any track past `hi`, the read lost them -- the second
        // field of the last frame and the picture the recorder cut short.
        let mut video_at = from;
        // A picture after one marked corrupt is a picture the recorder cut
        // short (the demuxer stamps the flag on the picture in front of it;
        // see `crate::index`'s CutShort). Its time says nothing -- it can be
        // stamped before the stretch's last whole picture -- but a copy to
        // the seam's byte writes it, and a decoder breaks on it and on what
        // follows. A stretch that holds one is answered as running past, so
        // that the copy ends on its own last entry point and the re-encode
        // stops at `ends` and leaves the fragment out.
        let mut flagged = false;
        let mut cut_short = false;
        let mut reading = ictx.read_packets();
        for (stream, packet) in reading.by_ref() {
            if stream.index() != idx {
                if packet.position() >= 0 && packet.position() as u64 >= hi.saturating_add(TAIL_BYTES) {
                    break;
                }
                continue;
            }
            if packet.position() >= 0 {
                video_at = packet.position() as u64;
            }
            if video_at >= hi {
                break;
            }
            if video_at < from {
                continue;
            }
            if std::mem::replace(&mut flagged, packet.is_corrupt()) {
                cut_short = true;
            }
            if let Some(pts) = packet.pts() {
                last = last.max(pts as f64 * tb - src.start_time);
            }
        }
        if reading.finished().is_err() {
            return None;
        }
        if cut_short {
            return Some(f64::INFINITY);
        }
        last.is_finite().then_some(last)
    })();
    if let Ok(mut seen) = seen.lock() {
        seen.insert(key, found);
    }
    found
}

/// Cut every kept range at the seams the recording carries.
///
/// **A seam is a cut somebody else already made.** A recorder that stops and
/// starts writes each stretch with a clock of its own, and joining them --
/// see [`crate::restamp`] -- puts the times in one line but not the pictures:
/// the first pictures of a stretch reference pictures from before the
/// recorder stopped, which are minutes of broadcast away and were never
/// written down. Copied straight across, a decoder shows the wreckage until
/// the next picture that restarts it, which on a recorder's own stream can be
/// a minute later.
///
/// So the seam is planned as a cut. That is the operation this program
/// already does correctly at every boundary a person draws: the far side
/// opens with a re-encoded head that starts a coded video sequence of its
/// own, and the output timeline closes up behind it because a segment
/// occupies the fields it writes and not the times it came from.
///
/// Costs a second or two of re-encoding per seam, which is what a cut costs
/// anywhere. A recording with no seams is planned exactly as it was.
fn at_the_seams(
    ranges: &[(f64, f64)],
    joins: &[Seam],
    points: &[AccessPoint],
    video: &VideoInfo,
) -> Vec<(f64, f64)> {
    if joins.is_empty() {
        return ranges.to_vec();
    }
    let eps = video.frame_duration() / 2.0;
    let near = seam_slack(video);
    let mut out = Vec::new();
    for &(a, b) in ranges {
        let mut at = a;
        // Whether the range ends in a seam's pictureless clock, and so has
        // been written up to where its pictures stop.
        let mut stopped = false;
        for seam in joins {
            let stops = seam.ends.min(seam.time);
            // A range that ends in the clock between where a stretch's
            // pictures stop and its seam -- after `ends`, at or before
            // `time` -- ends where the pictures do, as the range that runs
            // on past the seam below does. Left to its OUT it was planned
            // into clock the recording holds nothing at: one picture more
            // than the sound cut from the same range (`--verify` said
            // MISMATCH) and a plan line longer than what was written. Asked
            // as [`Source::unwritten`] asks it, so that a seam it does not
            // count as one is not one here either. A range that opens in that
            // clock as well holds no picture and is no range.
            if seam.time >= b && stops < b {
                let first = points
                    .iter()
                    .find(|p| p.time >= seam.time - eps)
                    .map_or(seam.time, |p| p.time);
                if first - stops > eps {
                    if stops > at {
                        out.push((at, stops));
                    }
                    stopped = true;
                    break;
                }
            }
            // Every seam inside the range, however near either end of it. A
            // range left whole across a seam a few pictures from its end
            // copied or re-encoded straight over it, and wrote the next
            // stretch's leading pictures -- the ones whose references were
            // never recorded -- as the wreckage they decode to. An OUT on the
            // last picture of a stretch is drawn a picture past the seam and
            // was exactly that. The piece in front of a seam is kept however
            // short (it is pictures the person chose); the piece behind one
            // is dropped below when it ends before the stretch's first entry
            // point, since what lies there ahead of it cannot be decoded.
            if seam.time > at + 1e-3 && seam.time < b {
                // `ends` and `time` are the same instant on every recording
                // whose sequence table describes the pictures it has. Where
                // they are not, what lies between them is a stretch of the
                // joined clock the recording holds nothing at -- see
                // [`crate::restamp::Seam`] -- and the range stops at the last
                // picture rather than reaching past it.
                let stops = seam.ends.min(seam.time);
                // A mend can pull `ends` back past the start of the piece
                // being cut -- a whole stretch whose pictures end before the
                // range reached it. There is nothing to keep there, and a
                // range of no length is not one: the cutter would be asked
                // for a segment with no picture in it.
                if stops > at {
                    out.push((at, stops));
                }
                at = seam.time;
            }
        }
        // Kept from the stretch's first entry point on where that is inside
        // it, as [`past_the_seam`] then begins it: an OUT on the second or
        // third picture after a seam is those pictures, and they decode.
        // Asked of the entry point rather than of the piece's length -- a
        // piece a few pictures long was dropped whole, and with it the
        // pictures from the entry point to the OUT. Half a picture of it at
        // least, so that an OUT drawn on the entry point itself is no piece.
        let decodes = || {
            points
                .iter()
                .find(|p| p.time >= at - near)
                .is_some_and(|p| p.time < b - near)
        };
        if !stopped && (at == a || decodes()) {
            out.push((at, b));
        }
    }
    out
}

/// How near a seam a bound counts as on it, for [`at_the_seams`]' piece
/// behind a seam and [`past_the_seam`]'s range that begins in front of one:
/// half a picture, which on any ordinary rate is well under a picture's
/// worth of anything a person draws.
///
/// **Not on a recording of stills** ([`crate::cut::comes_as_stills`]), where
/// half a picture is half a still: half a second at one picture a second,
/// two and a half at a fifth. Recordings of stills joined end to end (a
/// camera's split files, two timelapses, `cat`) lost the next recording's
/// first picture and its sound to an OUT within half a still after the
/// join, the earlier recording's last picture to an IN within half a still
/// before it, and a range wholly within that of the join was refused as
/// keeping nothing; the same pictures as one file kept them. There a bound
/// is on a picture within the cutter's own slack, as everywhere else on
/// such a recording ([`crate::cut::on_a_picture_slack`]): the piece behind a
/// seam opens on its entry picture, and the piece in front of one holds the
/// earlier recording's last picture up to the seam.
fn seam_slack(video: &VideoInfo) -> f64 {
    if crate::cut::comes_as_stills(video) {
        crate::cut::on_a_picture_slack(video)
    } else {
        video.frame_duration() / 2.0
    }
}

/// Leave out, on a recording of stills, a piece in front of a seam that holds
/// no picture of its own and is too thin for the cutter to place the still
/// already up there ([`crate::cut::still_up_from`] says none).
///
/// **The one-clock rule, at a join.** [`seam_slack`] keeps the piece in
/// front of a seam however short, so that an IN a few tenths of a second
/// before the join keeps the earlier recording's last still, as the same
/// pictures in one file keep it. But a range opening under half a field
/// before a picture opens on that picture in one file, and the parts of a
/// camera or `cat` with sound join a few milliseconds off the frame grid
/// (40.021): an IN on the join's frame (40.0) kept a 21 ms piece, the cutter
/// laid the earlier recording's last still there for a whole field over the
/// later recording's opening sound, and then played that sound again
/// (`cam3n.ts --keep 40-50`: 10.50 s where 0.9.3 and the one-clock twin give
/// 10.00 s). Such a piece is dropped, as 0.9.3 emptied it, and the range
/// opens on the later recording. Nothing changes on any other recording.
fn no_sliver_before_a_seam(src: &crate::Source, ranges: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    if src.joins.is_empty() || !crate::cut::comes_as_stills(&src.video) {
        return ranges;
    }
    let slack = crate::cut::on_a_picture_slack(&src.video);
    ranges
        .into_iter()
        .filter(|&(a, b)| {
            let in_front = src
                .joins
                .iter()
                .any(|s| (s.ends.min(s.time) - b).abs() < 1e-9);
            let own_picture = src.points.iter().any(|p| p.time >= a - slack && p.time < b - slack);
            !in_front || own_picture || crate::cut::still_up_from(src, a, b).is_some()
        })
        .collect()
}

/// The seams, as the times the planner works in.
fn seam_times(joins: &[Seam]) -> Vec<f64> {
    joins.iter().map(|s| s.time).collect()
}

/// Begin a range that begins at a seam at the first entry point past it.
///
/// **What a stretch holds in front of its first entry point cannot be
/// decoded.** Those are the pictures the recorder wrote before it had coded
/// anything to predict them from -- they reference pictures from before it
/// stopped, which are minutes of broadcast away and were never written down.
/// Where a stretch begins is read off an index that does not state that
/// window, so the seam lands inside it or a little in front of it, and either
/// way there is nothing between the seam and the entry point that this can
/// re-encode.
///
/// Planned as an ordinary head, that window asked the cutter for pictures
/// that are not there, and the cut stopped with nothing decoded in it. So the
/// range starts at the first entry point instead.
///
/// A player shows no more of it than this does: a disc's own play item starts
/// at an entry point for the same reason. What the range gives up with them
/// is the sound recorded alongside -- a third of a second on the recordings
/// measured here -- because sound kept past the picture it belongs with is
/// sound the rest of the range is out of step with.
fn past_the_seam(
    ranges: &[(f64, f64)],
    joins: &[f64],
    points: &[AccessPoint],
    video: &VideoInfo,
) -> Vec<(f64, f64)> {
    if joins.is_empty() {
        return ranges.to_vec();
    }
    let eps = seam_slack(video);
    ranges
        .iter()
        .map(|&(a, b)| {
            // The seam of the stretch this range begins in. Not only a range
            // that begins on the seam: one that begins a few frames past it,
            // still in front of the stretch's first entry point, has nothing
            // there to write either. The decoder drops those pictures, the
            // head's first picture is the entry point's, and the range's
            // sound and captions -- anchored where it was asked to begin --
            // ran that much behind its pictures to the end of the range
            // (0.17 s, measured on a recorder's disc).
            let Some(j) = joins.iter().copied().filter(|&j| j - eps <= a).reduce(f64::max) else {
                return (a, b);
            };
            match points.iter().find(|p| p.time >= j - eps) {
                Some(p) if p.time > a && p.time < b => (p.time, b),
                // The whole of the range is in that window: a range ended
                // within a GOP of the seam. Nothing in it can be written, and
                // left as it was it asked the cutter for those pictures and
                // stopped the run. Of no length, it plans to nothing, as a
                // range shorter than a picture does.
                Some(p) if p.time > a && p.time >= b => (b, b),
                _ => (a, b),
            }
        })
        .collect()
}

/// Move the start of a range's copied body onto an entry point that restarts
/// the coded video sequence, re-encoding the little more that takes.
///
/// **What this fixes is a picture out of order at the seam.** A decoder hands
/// its pictures back in picture-order-count order, and the counts either side
/// of a splice are not one another's: the re-encoded head opens a coded video
/// sequence of its own and counts from nought, while a copied segment that
/// begins on an I picture with a recovery point -- which is what a Blu-ray
/// mostly puts at an entry point -- carries the counts the recording gave it
/// and restarts nothing. Where the head's last count lands above the copied
/// picture's, the two come out of the decoder the wrong way round. Joining
/// onto an IDR instead settles it, because an IDR restarts the counting. On
/// one disc that took a set of twelve cuts from five pictures out of order to
/// two, the two being joins with no IDR within reach.
///
/// **What it costs is exactness.** The stretch between the two entry points
/// stops being copied and starts being re-encoded, and measured against a
/// decode of the same pictures with their own references, a copy of them is
/// bit-exact where a re-encode of them is 51 dB. That is a good re-encode and
/// it is still not the recording. A program whose whole purpose is to copy
/// what it can does not pay that by default -- and the picture the copy makes
/// is *right*, checked against the recording, so the pictures after a
/// recovery point are not mispredicted the way the seam suggests. All that is
/// wrong is the order one of them comes out in.
///
/// So this is off unless the caller asks, and then only while the reach is
/// short: see [`PlanOptions::clean_join`]. Where the next clean entry point is
/// further off than that -- on one disc of the four measured, the whole title
/// held a single IDR and the median wait was thirteen minutes -- the join is
/// left as it was.
///
/// Only a range whose head is already being re-encoded is moved. A range the
/// caller placed exactly on an entry point is a range the caller meant, and
/// re-encoding where none was asked for would be a surprise.
pub(crate) fn clean_the_join(src: &crate::Source, plan: &mut RangePlan, opts: &PlanOptions) {
    let Some(budget) = opts.clean_join.filter(|b| *b > 0.0) else {
        return;
    };
    if plan.segments.len() < 2
        || plan.segments[0].kind != SegmentKind::Reencode
        || plan.segments[1].kind != SegmentKind::Copy
    {
        return;
    }
    let was = plan.segments[1].start;
    let Some(clean) = clean_start(src, was, was + budget) else {
        return;
    };
    if clean <= was + 1e-6 {
        return;
    }
    // A body shortened past what a copy is worth is a body that should have
    // been re-encoded whole, and that is [`plan_range`]'s decision, not this
    // one's. Left alone rather than second-guessed.
    let fd = src.video.frame_duration();
    let min_copy = opts.min_copy.unwrap_or_else(|| (2.0 * fd).max(0.5));
    if plan.segments[1].end - clean < min_copy {
        return;
    }
    let fps = if src.video.frame_rate > 0.0 {
        src.video.frame_rate
    } else {
        30.0
    };
    let frames = |a: f64, b: f64| frames_in(&src.video, &src.points, fps, a, b, src.duration);
    plan.segments[0].end = clean;
    plan.segments[0].frames = frames(plan.segments[0].start, clean);
    plan.segments[1].start = clean;
    plan.segments[1].frames = frames(clean, plan.segments[1].end);
}

/// The first entry point in `from..=until` that a copy can be joined onto
/// cleanly, if there is one.
///
/// Reads the recording, one entry point at a time and no more of it than the
/// pictures at those points: the byte each of them begins at is in the index,
/// so this is a handful of seeks rather than a pass. See
/// [`crate::bitstream::starts_a_sequence`] for what makes a start clean.
pub fn clean_start(src: &crate::Source, from: f64, until: f64) -> Option<f64> {
    let eps = src.video.frame_duration() / 2.0;
    let wanted: Vec<f64> = src
        .points
        .iter()
        .filter(|p| p.time >= from - eps && p.time <= until + eps)
        .map(|p| p.time)
        .collect();
    if wanted.is_empty() {
        return None;
    }
    let mut ictx = crate::input::demux(&src.input.url).ok()?;
    let idx = src.video.stream_index;
    // Only the pictures are read, and the seeks below are aimed by them.
    // See [`crate::input::keep_only`].
    crate::input::keep_only(&mut ictx, &[idx]);
    let tb = src.video.time_base;
    for want in wanted {
        // By the byte where the index holds one, and by the clock where it
        // does not -- an MP4 or a Matroska file. Asked with `?`, as this used
        // to be, the first entry point without a byte ended the search, and
        // `--clean-joins` did nothing at all on those containers.
        let mut landed = match crate::index::seek_to_entry(&mut ictx, src, want) {
            // A program stream's entry picture read from its byte can come
            // with the next picture's time, and was judged a misread. Not a
            // transport stream's: see `Reader::on_entry` in
            // [`crate::crossview`] and [`crate::preview::Landed`].
            Some(entry) if !src.on_a_ts => crate::preview::Landed::at(src, entry),
            Some(_) => None,
            None => {
                let target =
                    ((want + src.start_time) * ffmpeg_next::ffi::AV_TIME_BASE as f64) as i64;
                if ictx.seek(target, ..target).is_err() {
                    continue;
                }
                None
            }
        };
        let mut clean = false;
        for (stream, mut packet) in ictx.read_packets() {
            if stream.index() != idx {
                continue;
            }
            crate::preview::Landed::mend(&mut landed, &mut packet, src);
            let Some(pts) = packet.pts() else { continue };
            let t = pts as f64 * tb - src.start_time;
            // Past the picture asked about, which means the seek landed late
            // and this entry point cannot be judged. Judged as unclean, so
            // that a misread never moves a boundary.
            if t > want + eps {
                break;
            }
            if (t - want).abs() <= eps && packet.is_key() {
                clean = crate::bitstream::starts_a_sequence(
                    packet.data().unwrap_or(&[]),
                    &src.video.codec,
                    src.video.framing,
                );
                break;
            }
        }
        if clean {
            return Some(want);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bitstream::NalFraming;

    /// Broadcast video: 29.97 fps, interlaced, open GOPs half a second apart.
    fn video() -> VideoInfo {
        VideoInfo {
            chosen_by_size: false,
            among_sizes: false,
            stream_index: 0,
            codec: "mpeg2video".into(),
            width: 1440,
            height: 1080,
            frame_rate: 30000.0 / 1001.0,
            has_b_frames: 1,
            time_base: 1.0 / 90000.0,
            sample_aspect_ratio: 4.0 / 3.0,
            framing: NalFraming::AnnexB,
            shape: Default::default(),
            pulldown: false,
            variable_rate: false,
            closest: 0.0,
            base_rate: 0.0,
            field_order: 2,
            bit_rate: None,
            vc1: None,
            field_shape: None,
        }
    }

    /// Entry points on a half-second grid, each with one leading picture --
    /// which is what puts `lead_start` one frame ahead of `time` and lets a
    /// copy stop a frame short of an entry point.
    fn points(n: usize, fd: f64) -> Vec<AccessPoint> {
        (0..n)
            .map(|i| {
                let time = i as f64 * 15.0 * fd;
                AccessPoint {
                    time,
                    lead_start: if i == 0 { time } else { time - fd },
                    lead_indices: if i == 0 { Vec::new() } else { vec![1] },
                    droppable: true,
                    pos: -1,
                    measured: true,
                }
            })
            .collect()
    }

    #[test]
    fn a_stretch_is_a_dropout_where_the_sound_stopped_too() {
        let frame = 1024.0 / 48000.0;
        // Sound from 10 s to 20 s but for the stretches left out.
        let track = |out: &[(f64, f64)]| {
            let at: Vec<f64> = (0..470)
                .map(|n| 10.0 + n as f64 * frame)
                .filter(|t| !out.iter().any(|o| *t >= o.0 && *t < o.1))
                .collect();
            Track { stream: 1, tb: 1.0, lasts: vec![frame; at.len()], at }
        };
        let sound = |tracks| Sound { b: 12.1, fd: 0.04, from: 10.0, tracks };
        let (lo, hi) = (12.0, 12.6);
        let stops = |out: &[(f64, f64)]| sound(vec![track(out)]).stops(lo, hi);
        // Whole, with one frame lost, with a hole far shorter than the stretch.
        assert!(!stops(&[]));
        assert!(!stops(&[(12.2, 12.22)]));
        assert!(!stops(&[(12.1, 12.3)]));
        // Sent with it, a little before it, all of it before; long before.
        assert!(stops(&[(12.0, 12.6)]));
        assert!(stops(&[(11.6, 12.15)]));
        assert!(stops(&[(11.3, 11.9)]));
        assert!(!stops(&[(10.2, 10.8)]));
        assert!(!stops(&[(12.7, 13.3)]));
        // One far longer, over before it, and on into it.
        assert!(!stops(&[(10.3, 11.8)]));
        assert!(!stops(&[(10.3, 12.2)]));
        assert!(stops(&[(10.3, 12.4)]));
        // Whether it counts, and what is read for it, by one measure.
        assert!((breaks_from(lo, hi) - 10.4).abs() < 1e-9);
        assert!((breaks_from(12.0, 17.0) - 6.0).abs() < 1e-9);
        assert!((breaks_from(100.0, 160.0) - 90.0).abs() < 1e-9);
        // One that sends nothing in a silence.
        let dtx: Vec<_> = (0..20).map(|n| (10.05 + 0.4 * n as f64, 10.41 + 0.4 * n as f64)).collect();
        assert!(!sound(vec![track(&dtx)]).stops(11.0, 19.0));
        // An .mp4's packet before the hole, as long as the hole.
        let mut held = track(&[(12.0, 12.6)]);
        held.lasts[93] = 0.6;
        assert!(sound(vec![held]).stops(lo, hi));
        // One that ends there, or begins: before it, in it or with its end.
        assert!(!stops(&[(11.0, 30.0)]));
        for begins in [11.5, 12.3, 12.6] {
            assert!(!stops(&[(0.0, begins)]));
        }
        // Two tracks: lost together, a third that ended before; one lost.
        let hole = || track(&[(11.7, 12.3)]);
        assert!(sound(vec![hole(), hole(), track(&[(11.0, 30.0)])]).stops(lo, hi));
        assert!(!sound(vec![hole(), track(&[])]).stops(lo, hi));
        assert!(!sound(vec![]).stops(lo, hi));
        // From one track to another just before it, there and back too, and
        // where the second one was lost with the first.
        let (to, by) = (track(&[(0.0, 11.7)]), track(&[(11.7, 30.0)]));
        assert!(!sound(vec![to, by]).stops(lo, hi));
        // The last of the first one's packets not met.
        let (to, by) = (track(&[(0.0, 11.7)]), track(&[(11.3, 30.0)]));
        assert!(!sound(vec![to, by]).stops(lo, hi));
        let (to, by) = (track(&[(10.8, 11.7)]), track(&[(0.0, 10.8), (11.7, 30.0)]));
        assert!(!sound(vec![to, by]).stops(lo, hi));
        assert!(sound(vec![track(&[(11.0, 12.3)]), track(&[(0.0, 12.3)])]).stops(lo, hi));
        // Length alone: six pictures missing at 29.97, and seven.
        let fd = 1001.0 / 30000.0;
        let sound = Sound { b: 5.0 + fd, fd, from: 0.0, tracks: Vec::new() };
        assert_eq!(sound.stretch(&[5.0, 5.0 + 7.0 * fd]), None);
        assert!(sound.stretch(&[5.0, 5.0 + 8.0 * fd]).is_some());
    }

    /// Read from ahead of where a break that counts can end, and from no
    /// further than the recorder's seam before it.
    #[test]
    fn the_sound_before_a_stretch_is_read_from_far_enough_back() {
        let fd = 1001.0 / 30000.0;
        let mut points = points(60, fd);
        for (i, p) in points.iter_mut().enumerate() {
            p.time = i as f64 * 0.25;
        }
        let from = |joins: &[Seam], up: f64, ago: f64| heard_from(&points, joins, up, up - ago, 1e-3);
        assert_eq!(from(&[], 10.2, 1.35), 35);
        assert_eq!(from(&[], 10.2, 10.0), 0);
        assert_eq!(from(&[], 1.1, 1.35), 0);
        let seam = |time: f64, ends: f64| Seam { at: 1, time, ends };
        assert_eq!(from(&[seam(5.0, 5.0), seam(9.5, 9.4)], 10.2, 1.35), 38);
        assert_eq!(from(&[seam(5.0, 5.0), seam(12.0, 12.0)], 10.2, 1.35), 35);
        assert_eq!(from(&[seam(5.0, 5.0), seam(12.0, 12.0)], 10.2, 10.0), 20);
    }

    #[test]
    fn a_field_whose_partner_was_lost_closes_no_pair() {
        let fd = 1001.0 / 30000.0;
        assert!(fields_of_one(Some(5.0), Some(5.0 + fd / 2.0), fd));
        // Bottom field first, one time for the two, or none at all.
        assert!(fields_of_one(Some(5.0), Some(5.0), fd));
        assert!(fields_of_one(Some(5.0), None, fd));
        assert!(fields_of_one(None, Some(5.0), fd));
        // The next picture in decode order, a frame away or more.
        assert!(!fields_of_one(Some(5.0), Some(5.0 + fd), fd));
        assert!(!fields_of_one(Some(5.0), Some(5.0 + 7.0 * fd), fd));
        assert!(!fields_of_one(Some(5.0), Some(5.0 - fd), fd));
    }

    /// Six frames as they are decoded, a reference ahead of two B pictures:
    /// with a field lost, the pictures after it still begin on their first.
    #[test]
    fn a_lost_first_field_moves_no_picture_after_it() {
        let fd = 1001.0 / 30000.0;
        let order = [3.0, 1.0, 2.0, 6.0, 4.0, 5.0];
        let whole: Vec<(f64, bool)> =
            order.iter().flat_map(|&n| [(n * fd, true), ((n + 0.5) * fd, true)]).collect();
        let begin = |coded: &[(f64, bool)]| -> Vec<f64> {
            let second = second_fields(coded, fd);
            let first = coded.iter().zip(second).filter(|(_, second)| !second);
            first.map(|(c, _)| (c.0 / fd * 2.0).round() / 2.0).collect()
        };
        assert_eq!(begin(&whole), order);
        // Not in the last run, which a read may end in the middle of.
        for lost in 0..whole.len() - 4 {
            let mut coded = whole.clone();
            coded.remove(lost);
            let mut want = order.to_vec();
            if lost % 2 == 0 {
                want[lost / 2] += 0.5;
            }
            assert_eq!(begin(&coded), want, "field {lost}");
        }
        // Film in fields: every other picture is held for three.
        let mut at = 0.0;
        let film: Vec<(f64, bool)> = (0..20)
            .flat_map(|n| {
                let first = at;
                at += [1.0, 1.5][n % 2] * fd;
                [(first, true), (first + fd / 2.0, true)]
            })
            .collect();
        assert!(second_fields(&film, fd).iter().enumerate().all(|(i, &s)| s == (i % 2 == 1)));
        // Frames among them.
        let frames = [(0.0, false), (fd, false), (2.0 * fd, true), (2.5 * fd, true), (3.0 * fd, false)];
        assert_eq!(second_fields(&frames, fd), [false, false, false, true, false]);
    }

    /// A saved index is asked by the rules of what it was made from.
    #[test]
    fn a_saved_index_is_read_as_the_open_that_made_it() {
        for (name, known, on_a_ts) in [
            ("container seek table", false, false),
            ("disc index", false, true),
            ("packet scan", true, false),
            ("packet scan", true, true),
        ] {
            assert_eq!(read_from("seek index", known, on_a_ts), read_from(name, known, on_a_ts), "{name} {on_a_ts}");
        }
        assert_eq!(read_from("seek index", false, true), IndexRead::DiscMap);
        assert_eq!(read_from("seek index", false, false), IndexRead::SeekTable);
        assert_eq!(read_from("no index", false, false), IndexRead::Pictures);
    }

    /// An `.avi` of a picture every ten seconds: a range shorter than its
    /// slack, inside one of them, is a range all the same.
    #[test]
    fn a_short_range_inside_a_slide_is_kept() {
        let slides = VideoInfo { frame_rate: 0.1, base_rate: 0.1, time_base: 10.0, field_order: 1, ..video() };
        assert!(crate::cut::comes_as_stills(&slides));
        let points: Vec<AccessPoint> = (0..4)
            .map(|n| f64::from(n) * 10.0)
            .map(|time| AccessPoint {
                time,
                lead_start: time,
                lead_indices: Vec::new(),
                droppable: true,
                pos: -1,
                measured: true,
            })
            .collect();
        let plan = |a, b| plan_range(&slides, 40.0, &points, a, b, &PlanOptions::default());
        let short = plan(12.0, 14.9);
        assert_eq!(short.segments.len(), 1);
        assert_eq!((short.t_in, short.t_out, short.segments[0].frames), (12.0, 14.9, 1));
        assert!(plan(12.0, 12.005).segments.is_empty());
    }

    /// No copy goes across an edit, or on into what one hides at the end, and
    /// the pieces still cover the range.
    #[test]
    fn a_copy_stops_at_an_edit() {
        let video = video();
        let fd = video.frame_duration();
        // The point between the two of an edit is gone, as `take_hidden` has it.
        let mut points = points(39, fd);
        points.remove(21);
        let length = 600.0 * fd;
        let edits = [(points[20].time, Some(points[21].time)), (points[37].time, None)];
        let opts = PlanOptions::default();
        for (a, b) in [(0, 600), (7, 593), (290, 340), (301, 329), (0, 300), (331, 560), (310, 599)] {
            let (t_in, t_out) = (a as f64 * fd, b as f64 * fd);
            let mut plan = plan_asking(&video, length, &points, t_in, t_out, &opts, &|_, _| true);
            let whole = plan.clone();
            not_across_an_edit(&edits, &points, &video, length, &mut plan, &opts);
            let (first, last) = (plan.segments.first().unwrap(), plan.segments.last().unwrap());
            assert_eq!(first.start, whole.segments[0].start);
            assert_eq!(last.end, whole.segments.last().unwrap().end);
            assert!(plan.segments.windows(2).all(|w| (w[0].end - w[1].start).abs() < 1e-9 && w[0].kind != w[1].kind));
            for s in plan.segments.iter().filter(|s| s.kind == SegmentKind::Copy) {
                assert!(s.end <= points[20].time + 1e-9 || s.start >= points[21].time - 1e-9);
                assert!(s.end <= points[37].time + 1e-9);
            }
        }
        // And one that meets no edit is left alone.
        let mut plan = plan_asking(&video, length, &points, 0.0, 200.0 * fd, &opts, &|_, _| true);
        let was = format!("{plan:?}");
        not_across_an_edit(&edits, &points, &video, length, &mut plan, &opts);
        assert_eq!(was, format!("{plan:?}"));
    }

    /// The bug this guards against: a bound landing a rounding away from
    /// where the copy has to stop left a re-encode segment with no picture
    /// in it, and the cutter -- rightly -- refuses a window it can decode
    /// nothing out of, so the whole run stopped.
    #[test]
    fn a_bound_a_hair_past_the_copy_leaves_no_empty_segment() {
        let video = video();
        let fd = video.frame_duration();
        let points = points(40, fd);
        // Ends 1/1000 of a frame after an entry point's leading picture,
        // which is where the copy's coverage ends.
        let t_out = points[10].lead_start + fd / 1000.0;
        let plan = plan_range(&video, 300.0, &points, 0.0, t_out, &PlanOptions::default());
        assert!(
            plan.segments.iter().all(|s| s.frames > 0),
            "{:?}",
            plan.segments
        );
        assert_eq!(plan.segments.last().unwrap().kind, SegmentKind::Copy);
        // And the range is said to end where its pictures do.
        assert_eq!(plan.t_out, plan.segments.last().unwrap().end);
    }

    /// A range in front of the first entry point has nothing to write afresh
    /// either, and says so with no segment rather than one of no length.
    #[test]
    fn a_range_before_the_pictures_is_not_written_afresh() {
        let video = video();
        let fd = video.frame_duration();
        let mut points = points(40, fd);
        for p in &mut points {
            p.time += 0.5;
            p.lead_start += 0.5;
        }
        assert!(reencode_range(&points, 0.0, 0.2).segments.is_empty());
        assert_eq!(reencode_range(&points, 0.0, 2.0).segments.len(), 1);
    }

    /// And the tail is still written where there is a picture in it.
    #[test]
    fn a_bound_a_picture_past_the_copy_still_gets_its_tail() {
        let video = video();
        let fd = video.frame_duration();
        let points = points(40, fd);
        let t_out = points[10].lead_start + 2.0 * fd;
        let plan = plan_range(&video, 300.0, &points, 0.0, t_out, &PlanOptions::default());
        let tail = plan.segments.last().unwrap();
        assert_eq!(tail.kind, SegmentKind::Reencode);
        assert!(tail.frames > 0, "{tail:?}");
        assert!((plan.t_out - t_out).abs() < 1e-9);
    }

    /// Entry points as Matroska stores them: the true time rounded to the
    /// millisecond, with the phase the remuxed broadcast had (0.011).
    fn stored_points(n: usize, fd: f64) -> Vec<AccessPoint> {
        let ms = |t: f64| (t * 1000.0).round() / 1000.0;
        points(n, fd)
            .into_iter()
            .map(|mut p| {
                p.time = ms(p.time + 0.011);
                p.lead_start = ms(p.lead_start + 0.011);
                p
            })
            .collect()
    }

    /// A bound a fraction of a millisecond past a picture's stored time --
    /// the editor's one-frame-after-the-picture bound on a Matroska file --
    /// is that picture's, at both ends of a range, and the plan counts it so.
    #[test]
    fn a_bound_on_a_coarse_clock_is_the_pictures() {
        let mut video = video();
        video.time_base = 1.0 / 1000.0;
        let fd = video.frame_duration();
        let points = stored_points(40, fd);
        // Pictures sit at 0.011 + n*fd, stored rounded to the millisecond.
        let stored = |n: usize| ((0.011 + n as f64 * fd) * 1000.0).round() / 1000.0;
        // 46 is a picture whose stored time is below its true one; the bound
        // the editor makes for it is the picture before plus a frame.
        let bound = stored(45) + fd;
        assert!(bound > stored(46));
        let moved = on_the_pictures(&video, 300.0, &points, &[(bound, 3.0), (1.0, bound)]);
        let (a, b) = (moved[0].0, moved[1].1);
        // Ahead of the picture by at least a tick, behind the one before by
        // most of a frame: every comparison after this has a clear answer.
        for t in [a, b] {
            assert!(t < stored(46) - 0.0009 && t > stored(45) + fd / 2.0, "{t}");
        }
        // Counted from the picture it means, and to it at the other end.
        let first = plan_range(&video, 300.0, &points, a, 3.0, &PlanOptions::default());
        let last = plan_range(&video, 300.0, &points, 1.0, b, &PlanOptions::default());
        let count = |p: &RangePlan| p.segments.iter().map(|s| s.frames).sum::<usize>();
        // The first picture at or after a time that is not one.
        let from = |t: f64| ((t - 0.011) / fd).ceil() as usize;
        assert_eq!(count(&first), from(3.0) - 46);
        assert_eq!(count(&last), 46 - from(1.0));
        // The picture's own stored time is the same bound.
        let same = on_the_pictures(&video, 300.0, &points, &[(stored(46), 3.0)]);
        assert_eq!(same[0].0, a);
        // A bound between two pictures, and one at or past the end, stay.
        // (A quarter of a frame: MPEG-2's grid is of fields, see above.)
        let between = stored(46) + fd / 4.0;
        assert_eq!(on_the_pictures(&video, 300.0, &points, &[(between, 300.0)]), [(between, 300.0)]);
    }

    /// An instant worked out to be on a picture -- a clip's start moved on by
    /// whole frames -- is put two ticks ahead of the picture on a coarse
    /// clock whichever side of it the arithmetic landed, so that the picture
    /// is the first one at or after it; and left alone on a fine clock.
    #[test]
    fn an_instant_on_a_picture_is_the_pictures() {
        let mut video = video();
        video.time_base = 1.0 / 1000.0;
        let fd = video.frame_duration();
        let points = stored_points(40, fd);
        let grid = |n: usize| 0.011 + n as f64 * fd;
        let stored = |n: usize| (grid(n) * 1000.0).round() / 1000.0;
        for n in [37usize, 46, 100, 233] {
            for t in [grid(n), stored(n), grid(n) - 0.0019, grid(n) + 0.0015] {
                let at = on_a_picture(&video, 300.0, &points, t);
                assert!(at <= stored(n) - 0.0009, "{n} {t}: {at}");
                assert!(at > stored(n - 1) + fd / 2.0, "{n} {t}: {at}");
            }
        }
        // A fine clock compares a bound on a picture as the picture.
        let fine = super::tests::video();
        assert_eq!(on_a_picture(&fine, 300.0, &points, grid(46)), grid(46));
    }

    /// A tail of one picture -- an entry point's leading picture, the range
    /// ending on it -- is counted as one on a coarse clock too, and kept.
    #[test]
    fn a_one_picture_tail_on_a_coarse_clock_is_kept() {
        let mut video = video();
        video.time_base = 1.0 / 1000.0;
        let fd = video.frame_duration();
        let points = stored_points(40, fd);
        for k in 2..39 {
            // The editor's bound for the leading picture: one frame after it.
            let t_out = points[k].lead_start + fd;
            let ranges = on_the_pictures(&video, 300.0, &points, &[(0.0, t_out)]);
            let plan = plan_range(&video, 300.0, &points, ranges[0].0, ranges[0].1, &PlanOptions::default());
            let tail = plan.segments.last().unwrap();
            assert_eq!(tail.kind, SegmentKind::Reencode, "point {k}: {:?}", plan.segments);
            assert_eq!(tail.frames, 1, "point {k}: {tail:?}");
            let count: usize = plan.segments.iter().map(|s| s.frames).sum();
            assert_eq!(count, 15 * k, "point {k}: {:?}", plan.segments);
        }
    }

    /// An MP4 remuxed from a Matroska with a gap in it: its average is under
    /// the rate its pictures come at, which its entry points stand on.
    #[test]
    fn a_gap_in_the_recording_does_not_move_the_grid() {
        let fd = 1001.0 / 30000.0;
        let ms = |t: f64| (t * 1e3).round() / 1e3;
        // Thirty seconds of pictures and a third of a second missing halfway.
        let at = |n: usize| ms((n + if n >= 480 { 10 } else { 0 }) as f64 * fd);
        let mut points = points(60, fd);
        for (i, p) in points.iter_mut().enumerate() {
            p.time = at(i * 15);
            p.lead_start = p.time;
        }
        let average = 29.6;
        let mut video = VideoInfo {
            codec: "h264".into(),
            frame_rate: average,
            base_rate: 1.0 / fd,
            time_base: 1e-3,
            field_order: 1,
            ..video()
        };
        // As the editor ends a range: a frame of the average past a picture.
        for n in 100..400 {
            let moved = on_the_pictures(&video, 40.0, &points, &[(1.0, at(n - 1) + 1.0 / average)])[0].1;
            assert!(moved < at(n) - 5e-4 && moved > at(n - 1) + fd / 2.0, "{n}: {moved} for {}", at(n));
        }
        // Three entry points in four close together, a whole number of either
        // rate's frames apart, and the fourth ten seconds on.
        let mut uneven = points.clone();
        uneven.truncate(29);
        let mut n = 0;
        for (i, p) in uneven.iter_mut().enumerate() {
            p.time = ms(n as f64 * fd);
            n += [9, 12, 15, 260][i % 4];
        }
        let slow = VideoInfo { frame_rate: 29.96, ..video.clone() };
        assert_eq!(pictures_apart(&slow, &uneven, 1e-3), 1.0 / slow.base_rate);
        // Two entry points are enough, one says nothing.
        assert_eq!(pictures_apart(&slow, &uneven[3..5], 1e-3), 1.0 / slow.base_rate);
        assert_eq!(pictures_apart(&slow, &uneven[..1], 1e-3), slow.frame_duration());
        // The average declared too, as a remux of it into Matroska has it.
        let remux = VideoInfo { frame_rate: 28.1, base_rate: 28.1, ..video.clone() };
        assert_eq!(pictures_apart(&remux, &uneven, 1e-3), remux.frame_duration());
        let found = VideoInfo { base_rate: 1.0 / fd, ..remux };
        assert!((pictures_apart(&found, &uneven, 1e-3) - fd).abs() < 1e-12);
        // Not where they stand on the average as well, or no rate is stated.
        video.frame_rate = 1.0 / fd - 1e-3;
        assert_eq!(pictures_apart(&video, &points, 1e-3), video.frame_duration());
        video.base_rate = 0.0;
        assert_eq!(pictures_apart(&video, &points, 1e-3), video.frame_duration());
    }

    /// An entry point every second stands on most rates there are: the
    /// pictures tell which it is, and that it is none of the usual ones.
    #[test]
    fn the_pictures_say_which_rate_the_entry_points_stand_on() {
        let ms = |t: f64| (t * 1e3).round() / 1e3;
        let all: Vec<f64> = USUAL_RATES.iter().map(|(n, d)| d / n).collect();
        let mut keys = points(40, 1.0);
        for (n, d) in USUAL_RATES {
            let fd = d / n;
            for every in [(n / d).round(), (n / d * 2.0).round(), 7.0] {
                for (i, p) in keys.iter_mut().enumerate() {
                    p.time = ms(i as f64 * every * fd);
                }
                let steps: Vec<f64> =
                    all.iter().copied().filter(|&s| stand_on(&keys, s, 1e-3).is_some()).collect();
                let many = (0.5 / fd) as usize + 1;
                let mut starts: Vec<f64> = (0..many).map(|i| ms(i as f64 * fd)).collect();
                assert_eq!(step_of(&starts, &steps, &keys, 1e-3), Some(fd), "{n}/{d} {every}");
                // One of them missing.
                starts.remove(3);
                assert_eq!(step_of(&starts, &steps, &keys, 1e-3), Some(fd), "{n}/{d} {every}");
            }
        }
        for (i, p) in keys.iter_mut().enumerate() {
            p.time = i as f64;
        }
        for rate in [5.0, 8.0, 10.0, 12.0, 12.5, 18.0, 40.0] {
            let starts: Vec<f64> = (0..rate as usize / 2 + 1).map(|i| ms(i as f64 / rate)).collect();
            assert_eq!(step_of(&starts, &all, &keys, 1e-3), None, "{rate}");
        }
        // At 29.97, each gap a tick off a true 30's but for one.
        let own = 1001.0 / 30000.0;
        for (i, p) in keys.iter_mut().enumerate() {
            p.time = ms(i as f64 * 30.0 * own - if i < 20 { 0.0 } else { 0.002 });
        }
        let starts: Vec<f64> = (0..16).map(|i| ms(i as f64 * own)).collect();
        assert!(points_on(&keys, 1.0 / 30.0, 1e-3) > points_on(&keys, own, 1e-3));
        assert_eq!(step_of(&starts, &[1.0 / 30.0, own], &keys, 1e-3), Some(own));
        // 2:3, which is at no one of them, and nothing to go by.
        let film: Vec<f64> = (0..12).map(|i| ms((i * 5 / 2) as f64 / 59.94)).collect();
        assert_eq!(step_of(&film, &all, &keys, 1e-3), None);
        assert_eq!(step_of(&film[..1], &all, &keys, 1e-3), None);
    }

    /// After a picture held for three fields the next ones sit half a frame
    /// off the frame grid; a bound on one of them is that picture's too.
    #[test]
    fn a_bound_half_a_frame_off_the_grid_is_the_pictures() {
        let mut video = video();
        video.time_base = 1.0 / 1000.0;
        let fd = video.frame_duration();
        let points = stored_points(40, fd);
        let ms = |t: f64| (t * 1000.0).round() / 1000.0;
        // A picture at 0.011 + 45.5 frames, and the editor's bound after the
        // picture before it, a frame earlier: past the stored time.
        let picture = ms(0.011 + 45.5 * fd);
        let bound = ms(0.011 + 44.5 * fd) + fd;
        let moved = on_the_pictures(&video, 300.0, &points, &[(1.0, bound)]);
        assert!(moved[0].1 < picture - 0.0009 && moved[0].1 > picture - fd / 2.0, "{moved:?}");
        // Not where the codec has no fields to repeat.
        video.codec = "h264".into();
        video.field_order = 1;
        let kept = on_the_pictures(&video, 300.0, &points, &[(1.0, bound)]);
        assert_eq!(kept[0].1, bound);
    }

    /// Which variable recordings come finer than their average, and what
    /// the closest two of their pictures then are.
    #[test]
    fn off_the_average_and_least_gap() {
        let at = |frame_rate: f64, base_rate: f64, field_order: i32, variable_rate: bool| {
            let mut v = video();
            v.codec = "h264".into();
            v.frame_rate = frame_rate;
            v.base_rate = base_rate;
            v.field_order = field_order;
            v.variable_rate = variable_rate;
            v
        };
        // A screen recording: declares 30, averages 12.8.
        let screen = at(12.8, 30.0, 1, true);
        assert!(screen.off_the_average());
        assert!((screen.least_gap() - 1.0 / 30.0).abs() < 1e-12);
        // A 2:3 pulldown stated as its fields, progressive or not.
        assert!(at(22.76, 59.94, 1, true).off_the_average());
        assert!(at(23.976, 59.94, 2, true).off_the_average());
        // A recorder's PAFF title: interlaced, declares its fields.
        let paff = at(29.97, 59.94, 2, true);
        assert!(!paff.off_the_average());
        assert_eq!(paff.least_gap(), paff.frame_duration());
        // A progressive 60 averaging just under half of it is not fields.
        assert!(at(29.75, 60.0, 1, true).off_the_average());
        // A phone dropping a picture now and then; a constant rate; no base.
        assert!(!at(29.9, 30.0, 1, true).off_the_average());
        assert!(!at(12.8, 30.0, 1, false).off_the_average());
        assert!(!at(29.97, 0.0, 1, true).off_the_average());
        // The Matroska clock turned over: off the average, but no gap of it.
        let mkv = at(29.6, 1000.0, 1, true);
        assert!(mkv.off_the_average());
        assert_eq!(mkv.least_gap(), mkv.frame_duration());

        // Measured: an Android screen capture on a 90 kHz clock, ...
        let mut android = at(18.0, 90000.0, 1, true);
        android.closest = 0.011;
        assert!(android.off_the_average());
        assert_eq!(android.least_gap(), 0.011);
        // ... a screen recording remuxed into Matroska, declaring its average,
        let mut remux = at(8.6, 8.6, 1, true);
        remux.closest = 0.033;
        assert!(remux.off_the_average());
        assert_eq!(remux.least_gap(), 0.033);
        // ... an iPhone's wander: a finer gap, the same grid.
        let mut iphone = at(30.06, 30.0, 1, true);
        iphone.closest = 0.0295;
        assert!(!iphone.off_the_average());
        assert_eq!(iphone.least_gap(), 0.0295);
        // ... a clock that rounds a tick is the average's as it was,
        let mut wander = at(29.97, 29.97, 1, true);
        wander.closest = 0.0333;
        assert_eq!(wander.least_gap(), wander.frame_duration());
        // ... a muxer's nudged timestamp is not a picture,
        wander.closest = 0.0001;
        assert_eq!(wander.least_gap(), 1.0 / 480.0);
        // ... a 2:3 pulldown declared as its fields, no closer than two of
        // them where that was measured (a field where it was not),
        let mut film = at(23.976, 59.94, 1, true);
        assert!((film.least_gap() - 1.0 / 59.94).abs() < 1e-12);
        film.closest = 2.0 / 59.94;
        assert!((film.least_gap() - 2.0 / 59.94).abs() < 1e-12);
        // ... a screen recording measured at its declared rate keeps it,
        let mut moved = at(12.8, 30.0, 1, true);
        moved.closest = 0.0333;
        assert_eq!(moved.least_gap(), 0.0333);
        // ... and a recording at a rate is asked nothing.
        let mut steady = at(29.97, 29.97, 1, false);
        steady.closest = 0.011;
        assert!(!steady.off_the_average());
        assert_eq!(steady.least_gap(), steady.frame_duration());
    }

    /// A variable 60 in Matroska's milliseconds: the last picture before an
    /// entry point is stored 16 ms ahead of it, and a range opening there
    /// keeps it. Not on a clock that would tell 16 ms from a sixtieth, and
    /// not a window with room for no picture.
    #[test]
    fn a_range_opening_on_the_last_picture_before_an_entry_point_keeps_it() {
        let mut video = video();
        video.codec = "h264".into();
        video.field_order = 1;
        video.time_base = 0.001;
        video.frame_rate = 54.0;
        video.base_rate = 60.0;
        video.variable_rate = true;
        let points: Vec<AccessPoint> = [0.0, 1.783, 3.55, 5.317, 7.1]
            .iter()
            .map(|&time| AccessPoint {
                time,
                lead_start: time,
                lead_indices: Vec::new(),
                droppable: true,
                pos: -1,
                measured: true,
            })
            .collect();
        let from = |video: &VideoInfo, t_in: f64| {
            let plan = plan_range(video, 9.0, &points, t_in, 7.1, &PlanOptions::default());
            assert!(plan.segments.iter().all(|s| s.frames > 0), "{:?}", plan.segments);
            (plan.t_in, plan.segments[0].kind)
        };
        assert_eq!(from(&video, 1.767), (1.767, SegmentKind::Reencode));
        assert_eq!(from(&video, 1.766), (1.766, SegmentKind::Reencode));
        assert_eq!(from(&video, 1.773), (1.783, SegmentKind::Copy));
        video.time_base = 1.0 / 90_000.0;
        assert_eq!(from(&video, 1.767), (1.783, SegmentKind::Copy));
        // A constant 59.94 on that clock: 1501 ticks where a frame is 1501.5.
        video.variable_rate = false;
        (video.frame_rate, video.base_rate) = (60_000.0 / 1001.0, 60_000.0 / 1001.0);
        let before = 1.783 - 1501.0 / 90_000.0;
        assert_eq!(from(&video, before), (before, SegmentKind::Reencode));
        assert_eq!(from(&video, 1.783 - 0.0160), (1.783, SegmentKind::Copy));
    }

    /// Every rate on every clock an MP4 or a transport stream counts in:
    /// opened on any of the last pictures before any entry point, a range is
    /// planned from that picture, and opened after the last one it is planned
    /// from the entry point.
    #[test]
    fn a_range_opens_on_its_picture_at_every_rate_and_clock() {
        for fps in [23.976_f64, 24.0, 25.0, 29.97, 30.0, 50.0, 59.94, 60.0, 119.88, 120.0] {
            let fps = if fps * 100.0 % 100.0 != 0.0 { fps.round() * 1000.0 / 1001.0 } else { fps };
            for scale in [10_000.0, 11_988.0, 12_800.0, 15_360.0, 16_000.0, 24_000.0, 30_000.0, 44_100.0, 48_000.0, 60_000.0, 90_000.0, 1e6] {
                let mut video = video();
                video.codec = "h264".into();
                video.field_order = 1;
                video.time_base = 1.0 / scale;
                video.frame_rate = fps;
                if video.time_base > 0.01 / fps {
                    continue;
                }
                let at = |n: usize| (n as f64 / fps * scale + 1e-6).floor() / scale;
                let gop = 37;
                let points: Vec<AccessPoint> = (0..40)
                    .map(|i| AccessPoint {
                        time: at(i * gop),
                        lead_start: at(i * gop),
                        lead_indices: Vec::new(),
                        droppable: true,
                        pos: -1,
                        measured: true,
                    })
                    .collect();
                let tol = 1e-3 / fps;
                let begins = |a: f64, b: f64| {
                    let n = ((a * fps) as usize).saturating_sub(2);
                    (n..n + 6).any(|n| at(n) >= a - tol && at(n) < b - tol)
                };
                let from = |t: f64| {
                    let (end, opts) = (at(39 * gop), PlanOptions::default());
                    let plan = plan_asking(&video, end, &points, t, t + 200.0 / fps, &opts, &begins);
                    (plan.t_in, plan.segments.iter().take_while(|s| s.kind == SegmentKind::Reencode).map(|s| s.frames).sum::<usize>())
                };
                for i in 1..30 {
                    for back in 1..=3 {
                        let t = at(i * gop - back);
                        assert_eq!(from(t), (t, back), "{fps} on {scale}, {back} before {i}");
                    }
                    // And opened after that picture by more than the cutter's
                    // slack, however little, it is the range before's alone.
                    for into in [1.1e-3, 3e-3, 0.2] {
                        let late = at(i * gop - 1) + into / fps;
                        // (Stored a tick over a frame apart, a window of a
                        // whole one is left: planned, as it always was.)
                        if (at(i * gop) - late) * fps >= 0.999 - 1e-9 {
                            continue;
                        }
                        assert_eq!(from(late), (at(i * gop), 0), "{fps} on {scale}, {into} into it");
                    }
                }
            }
        }
    }

    /// Times a Matroska rounded are told from a clock's own rounding, and
    /// from a rate whose frames are whole milliseconds.
    #[test]
    fn a_remux_of_milliseconds_is_told_apart() {
        for fps in [24_000.0 / 1001.0, 24.0, 30_000.0 / 1001.0, 30.0, 60_000.0 / 1001.0, 60.0] {
            for scale in [16_000.0, 90_000.0] {
                let kept = |per: f64| -> Vec<f64> {
                    (0..12)
                        .map(|n| ((n as f64 / fps * per).round() / per * scale).round() / scale)
                        .collect()
                };
                assert!(kept_in_milliseconds(&kept(1000.0), 1.0 / fps, 1.0 / scale), "{fps} {scale}");
                assert!(!kept_in_milliseconds(&kept(scale), 1.0 / fps, 1.0 / scale), "{fps} {scale}");
            }
        }
        let steady: Vec<f64> = (0..12).map(|n| n as f64 * 0.04).collect();
        assert!(!kept_in_milliseconds(&steady, 0.04, 1.0 / 90_000.0));
    }

    /// A picture nearer the entry point than a frame is kept where one is
    /// there, and the window is left alone where none is.
    #[test]
    fn a_window_short_of_a_frame_is_asked_for_its_picture() {
        let mut video = video();
        (video.frame_rate, video.base_rate, video.time_base) = (60.0, 60.0, 1.0 / 90_000.0);
        let points = points(40, 1.0 / 60.0);
        let key = points[10].time;
        let picture = key - 0.01657;
        let begins = |a: f64, b: f64| a <= picture + 1e-5 && picture < b;
        let from = |t_in: f64, begins: &dyn Fn(f64, f64) -> bool| {
            let p = plan_asking(&video, 300.0, &points, t_in, key + 5.0, &PlanOptions::default(), begins);
            assert!(p.segments.iter().all(|s| s.frames > 0), "{:?}", p.segments);
            (p.t_in, p.segments[0].kind)
        };
        assert_eq!(from(picture, &begins), (picture, SegmentKind::Reencode));
        assert_eq!(from(picture, &|_, _| false), (key, SegmentKind::Copy));
        assert_eq!(from(picture + 0.002, &begins), (key, SegmentKind::Copy));
        // A window with a frame of room is planned without asking.
        assert_eq!(from(key - 1.0 / 60.0, &|_, _| unreachable!()).1, SegmentKind::Reencode);
    }

    /// Stamps that wander are told from a clock's rounding, a repeated field,
    /// one splice and an average worked out a little wrong.
    #[test]
    fn stamps_that_wander_are_told_from_rounding() {
        let mut video = video();
        let fps = 30_000.0 / 1001.0;
        (video.frame_rate, video.base_rate, video.time_base) = (fps, fps, 1.0 / 90_000.0);
        let with = |off: &dyn Fn(usize) -> f64| {
            let mut points = points(60, 1.0 / fps);
            for (i, p) in points.iter_mut().enumerate() {
                p.time = ((i as f64 * 15.0 / fps + off(i)) * 90_000.0).round() / 90_000.0;
            }
            points
        };
        let jitter = |i: usize| [0.0, 4e-4, -3e-4, 1e-4, -5e-4][i % 5];
        assert!(stamps_wander(&video, &with(&jitter)));
        assert!(!stamps_wander(&video, &with(&|_| 0.0)));
        assert!(!stamps_wander(&video, &with(&|i| (i / 3) as f64 * 0.5 / fps)));
        assert!(!stamps_wander(&video, &with(&|i| if i > 30 { 0.0071 } else { 0.0 })));
        video.frame_rate = fps * 0.9995;
        assert!(!stamps_wander(&video, &with(&|_| 0.0)));
        video.variable_rate = true;
        assert!(!stamps_wander(&video, &with(&jitter)));
    }

    /// A screen recording declares 30 and averages 12.8: a range opened on
    /// the two pictures before an entry point, and ended on the one just
    /// after the last, keeps them -- a head and a tail are planned, where a
    /// frame of the average had no room for either. The entry points are the
    /// ones of the recording this was measured on.
    #[test]
    fn a_screen_recording_keeps_the_pictures_beside_an_entry_point() {
        let mut video = video();
        video.codec = "h264".into();
        video.field_order = 1;
        video.time_base = 1.0 / 15360.0;
        video.frame_rate = 12.8;
        video.base_rate = 30.0;
        video.variable_rate = true;
        let points: Vec<AccessPoint> = [0.0, 1.6, 9.0, 11.733333, 12.8, 17.066667, 18.666667]
            .iter()
            .map(|&time| AccessPoint {
                time,
                lead_start: time,
                lead_indices: Vec::new(),
                droppable: true,
                pos: -1,
                measured: true,
            })
            .collect();
        let plan = plan_range(&video, 20.0, &points, 17.0, 18.7, &PlanOptions::default());
        let kinds: Vec<_> = plan.segments.iter().map(|s| (s.kind, s.start, s.end)).collect();
        assert_eq!(plan.segments.len(), 3, "{kinds:?}");
        assert_eq!(plan.segments[0].kind, SegmentKind::Reencode);
        assert!(plan.segments.iter().all(|s| s.frames > 0), "{:?}", plan.segments);
        assert_eq!((plan.t_in, plan.t_out), (17.0, 18.7));
        // An entry point a picture past OUT is not OUT.
        let plan = plan_range(&video, 20.0, &points, 1.0, 11.7, &PlanOptions::default());
        assert_eq!(plan.t_out, 11.7, "{:?}", plan.segments);
        // At a rate, a window thinner than a frame of it is still none.
        video.variable_rate = false;
        video.frame_rate = 30.0;
        let plan = plan_range(&video, 20.0, &points, 17.05, 18.68, &PlanOptions::default());
        assert_eq!(plan.segments.len(), 1, "{:?}", plan.segments);
        assert_eq!(plan.segments[0].kind, SegmentKind::Copy);
    }

    /// A clock fine enough to tell a bound from a picture leaves every bound
    /// as it was asked, which keeps every such cut as it was.
    #[test]
    fn a_fine_clock_moves_no_bound() {
        let video = video();
        let fd = video.frame_duration();
        let points = stored_points(40, fd);
        let ranges = [(0.011 + 46.0 * fd + 0.0004, 3.0), (0.5, 0.011 + 10.0 * fd)];
        assert_eq!(on_the_pictures(&video, 300.0, &points, &ranges), ranges);
        let mut varies = video.clone();
        varies.time_base = 1.0 / 1000.0;
        varies.variable_rate = true;
        assert_eq!(on_the_pictures(&varies, 300.0, &points, &ranges), ranges);
    }

    /// A kept range that runs across a seam is planned as two, because a copy
    /// cannot be carried across one. See [`at_the_seams`].
    #[test]
    fn a_range_is_cut_at_the_seams() {
        fn seam(at: u64, time: f64) -> Seam {
            Seam {
                at,
                time,
                ends: time,
            }
        }

        let video = video();
        // An entry point a picture after each seam, as a recorder's stretch
        // opens on leading pictures stamped ahead of its first I.
        let pt = |time: f64| AccessPoint {
            time,
            lead_start: time,
            lead_indices: Vec::new(),
            droppable: true,
            pos: -1,
            measured: true,
        };
        let points = [pt(0.0), pt(10.026), pt(25.026)];
        let at_the_seams = |r: &[(f64, f64)], j: &[Seam]| at_the_seams(r, j, &points, &video);
        let joins = [seam(0, 10.0), seam(0, 25.0)];
        assert_eq!(
            at_the_seams(&[(0.0, 40.0)], &joins),
            vec![(0.0, 10.0), (10.0, 25.0), (25.0, 40.0)]
        );
        // A seam outside the range changes nothing.
        assert_eq!(at_the_seams(&[(12.0, 20.0)], &joins), vec![(12.0, 20.0)]);
        // Nor does one that falls where the range already begins or ends.
        assert_eq!(at_the_seams(&[(10.0, 25.0)], &joins), vec![(10.0, 25.0)]);
        // A recording with no seams is planned exactly as it was.
        assert_eq!(at_the_seams(&[(0.0, 40.0)], &[]), vec![(0.0, 40.0)]);
        // And several ranges are each cut where they need it.
        assert_eq!(
            at_the_seams(&[(5.0, 15.0), (30.0, 35.0)], &joins),
            vec![(5.0, 10.0), (10.0, 15.0), (30.0, 35.0)]
        );
        // An OUT a picture past a seam ends the range at the seam: what lies
        // behind it is the next stretch's undecodable leading pictures.
        assert_eq!(at_the_seams(&[(5.0, 10.026)], &joins), vec![(5.0, 10.0)]);
        // An IN a picture or two before a seam keeps those pictures, and the
        // rest begins at the seam.
        assert_eq!(
            at_the_seams(&[(9.95, 15.0)], &joins),
            vec![(9.95, 10.0), (10.0, 15.0)]
        );
        // A range shorter than a sliver on no seam is still the person's.
        assert_eq!(at_the_seams(&[(12.0, 12.05)], &joins), vec![(12.0, 12.05)]);
        // An OUT on the second picture after a seam keeps the entry point's
        // picture: the piece behind the seam is planned, and begins on it.
        assert_eq!(
            at_the_seams(&[(5.0, 10.06)], &joins),
            vec![(5.0, 10.0), (10.0, 10.06)]
        );
    }

    /// Recordings of stills joined end to end: a bound half a still from a
    /// join is not on it. A 1 fps camera's split files, `cat`: an OUT 0.4 s
    /// after the join keeps the next recording's first picture, an IN 0.3 s
    /// before it keeps the earlier one's last, and a range within half a
    /// still either side of it keeps both -- as the same pictures in one
    /// file do. An ordinary rate is planned as before.
    #[test]
    fn a_still_beside_a_join_is_kept() {
        let broadcast = video();
        let video = VideoInfo {
            codec: "h264".into(),
            frame_rate: 1.0,
            has_b_frames: 0,
            ..broadcast.clone()
        };
        assert!(crate::cut::comes_as_stills(&video));
        let pt = |time: f64| AccessPoint {
            time,
            lead_start: time,
            lead_indices: Vec::new(),
            droppable: true,
            pos: -1,
            measured: true,
        };
        let points: Vec<AccessPoint> = (0..80).map(|i| pt(i as f64)).collect();
        let joins = [Seam {
            at: 1000,
            time: 40.0,
            ends: 40.0,
        }];
        let both = |r: (f64, f64)| {
            let cut = at_the_seams(&[r], &joins, &points, &video);
            past_the_seam(&cut, &[40.0], &points, &video)
        };
        assert_eq!(both((35.0, 40.4)), vec![(35.0, 40.0), (40.0, 40.4)]);
        assert_eq!(both((39.7, 50.0)), vec![(39.7, 40.0), (40.0, 50.0)]);
        assert_eq!(both((39.75, 40.25)), vec![(39.75, 40.0), (40.0, 40.25)]);
        // At 29.97 the same bounds are half a picture from nothing.
        let points: Vec<AccessPoint> = (0..80).map(|i| pt(i as f64 * 0.5)).collect();
        let cut = at_the_seams(&[(35.0, 40.01)], &joins, &points, &broadcast);
        assert_eq!(cut, vec![(35.0, 40.0)]);
    }

    /// A stretch whose sequence table claims more time than it holds
    /// pictures: the range before the seam stops at the last picture, and the
    /// one after it still begins where the next stretch does. What lies
    /// between is a stretch of clock the recording has nothing at.
    /// See [`crate::index::mend_stretches`].
    #[test]
    fn a_stretch_that_ends_early_ends_the_range_early() {
        let video = video();
        let points = [AccessPoint {
            time: 25.0,
            lead_start: 25.0,
            lead_indices: Vec::new(),
            droppable: true,
            pos: -1,
            measured: true,
        }];
        let at_the_seams = |r: &[(f64, f64)], j: &[Seam]| at_the_seams(r, j, &points, &video);
        let joins = [Seam {
            at: 0,
            time: 25.0,
            ends: 22.0,
        }];
        assert_eq!(
            at_the_seams(&[(0.0, 40.0)], &joins),
            vec![(0.0, 22.0), (25.0, 40.0)]
        );
        // A range that ends in that clock ends where the pictures do, as
        // the sound cut from it does ([`crate::sound`]); one that lies in it
        // whole holds no picture. On the seam itself is in it.
        assert_eq!(at_the_seams(&[(0.0, 24.0)], &joins), vec![(0.0, 22.0)]);
        assert_eq!(at_the_seams(&[(20.0, 25.0)], &joins), vec![(20.0, 22.0)]);
        assert_eq!(at_the_seams(&[(23.0, 24.0)], &joins), vec![]);
        assert_eq!(
            at_the_seams(&[(5.0, 10.0), (21.0, 23.0), (24.0, 30.0)], &joins),
            vec![(5.0, 10.0), (21.0, 22.0), (25.0, 30.0)]
        );
        // Two such seams in one range: cut at the first, and ended at the
        // second where the range ends in its clock -- however the range
        // begins, in the first one's clock or before it.
        let two = [
            Seam { at: 0, time: 25.0, ends: 22.0 },
            Seam { at: 0, time: 45.0, ends: 40.0 },
        ];
        let points = [25.0, 45.0].map(|time| AccessPoint {
            time,
            lead_start: time,
            lead_indices: Vec::new(),
            droppable: true,
            pos: -1,
            measured: true,
        });
        let both = |r: &[(f64, f64)]| super::at_the_seams(r, &two, &points, &video);
        assert_eq!(both(&[(0.0, 60.0)]), vec![(0.0, 22.0), (25.0, 40.0), (45.0, 60.0)]);
        assert_eq!(both(&[(0.0, 42.0)]), vec![(0.0, 22.0), (25.0, 40.0)]);
        assert_eq!(both(&[(23.0, 42.0)]), vec![(25.0, 40.0)]);
        assert_eq!(both(&[(41.0, 45.0)]), vec![]);
        assert_eq!(both(&[(30.0, 39.0)]), vec![(30.0, 39.0)]);
        // Never past the seam, whatever a mend came back with.
        let joins = [Seam {
            at: 0,
            time: 25.0,
            ends: 30.0,
        }];
        assert_eq!(
            at_the_seams(&[(0.0, 40.0)], &joins),
            vec![(0.0, 25.0), (25.0, 40.0)]
        );
        // Pulled back past the start of the piece it is cutting, there is
        // nothing to keep in front of the seam and no range is made for it.
        let joins = [Seam {
            at: 0,
            time: 25.0,
            ends: 5.0,
        }];
        assert_eq!(at_the_seams(&[(20.0, 40.0)], &joins), vec![(25.0, 40.0)]);
    }

    /// And the far side of a seam begins at the first entry point, because
    /// the pictures in front of it reference a recording that is not here.
    /// See [`past_the_seam`].
    #[test]
    fn a_range_at_a_seam_begins_at_the_first_entry_point() {
        let video = video();
        let fd = video.frame_duration();
        let points = points(40, fd);
        // A seam a little in front of the fourth entry point, which is where
        // one lands: a stretch is placed by a reading of where it starts that
        // is made wide on purpose.
        let seam = points[4].time - 0.3;
        let joins = [seam];
        assert_eq!(
            past_the_seam(&[(0.0, seam), (seam, 20.0)], &joins, &points, &video),
            vec![(0.0, seam), (points[4].time, 20.0)]
        );
        // A range that ends before the stretch's first entry point keeps
        // nothing, and plans to no segment rather than to pictures that are
        // not there.
        let short = past_the_seam(&[(seam, seam + 0.2)], &joins, &points, &video);
        assert_eq!(short, vec![(seam + 0.2, seam + 0.2)]);
        let (a, b) = short[0];
        assert!(plan_range(&video, 300.0, &points, a, b, &PlanOptions::default())
            .segments
            .is_empty());
        // So does one that begins a few frames past the seam, still in
        // front of that entry point: nothing there can be written either.
        assert_eq!(
            past_the_seam(&[(seam + 0.1, 20.0)], &joins, &points, &video),
            vec![(points[4].time, 20.0)]
        );
        // ...but not one that begins past the entry point.
        assert_eq!(
            past_the_seam(&[(points[4].time + 0.2, 20.0)], &joins, &points, &video),
            vec![(points[4].time + 0.2, 20.0)]
        );
        // A range that begins anywhere else is left where the caller put it,
        // seam or no seam.
        assert_eq!(
            past_the_seam(&[(1.0, 20.0)], &joins, &points, &video),
            vec![(1.0, 20.0)]
        );
        // A recording with no seams is planned exactly as it was.
        assert_eq!(
            past_the_seam(&[(1.0, 20.0)], &[], &points, &video),
            vec![(1.0, 20.0)]
        );
        // A seam already on an entry point moves nothing.
        let on = [points[4].time];
        assert_eq!(
            past_the_seam(&[(points[4].time, 20.0)], &on, &points, &video),
            vec![(points[4].time, 20.0)]
        );
    }
}
