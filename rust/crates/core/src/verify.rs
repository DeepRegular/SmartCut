//! Read a finished cut back and check it against what it was cut from.
//!
//! A smart-rendered cut makes two claims: the output holds exactly the
//! pictures that were asked for, and the ones that were not re-encoded are
//! the recording's own, bit for bit. The test suite has always checked both
//! (`smartcut/verify.py`), by decoding each side to one hash a picture and
//! lining the two lists up. This is the same check, made something a run can
//! ask for after it has written a file rather than something that only
//! happens on the fixtures.
//!
//! **Two decodes, side by side.** The source's kept ranges are decoded on one
//! thread and the output on another, and the pictures are compared as they
//! arrive -- nothing is held but a short queue between the two, so an
//! evening's recording is checked in the memory one picture takes. Each
//! pair is either the same picture exactly (a copied frame) or, where it is
//! not (a re-encoded one), close enough to be the same picture: the luma is
//! compared on a sparse grid and a picture under [`LIKE_DB`] is counted as a
//! different picture, which is what a frame out of place looks like.
//!
//! The output is also read for damage -- a picture the decoder had to
//! conceal -- and for how long each of its sound tracks runs against the
//! pictures.
//!
//! **What it cannot line up, it does not pretend to.** A join whose clips
//! cross by a transition has pictures that belong to neither side, and one
//! whose clips were conformed to the master's shape has pictures written
//! afresh: those are read for damage and length and nothing else, and
//! [`Report::compared`] says so. A file of sound alone is measured against
//! the ranges' length.

use anyhow::{anyhow, Result};
use ffmpeg_next as ff;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use crate::input::ReadPackets;
use crate::Source;

/// Below this, a re-encoded picture is taken for a different picture.
///
/// A re-encode at the quality the cutter writes sits well above 35 dB against
/// the picture it replaces; the next picture over, even in a still scene,
/// comes in far below it once there is any motion or a cut at all. The gap
/// between the two is wide, and this sits in the middle of it.
pub const LIKE_DB: f64 = 25.0;

/// How near a copy decoded under a Theora setup header that differs from
/// its recording's in the loop filter's limits alone must come to its own
/// decode: as near as a re-encoded picture must ([`LIKE_DB`]).
///
/// **Not the 46.6 dB a reel at a middling quality comes to.** The limits
/// differ most at the coarse quantisers, and the filter's difference is
/// carried from picture to picture to the next key: an `.ogv` of
/// libtheora 1.2 at `-q:v 0` joined to one of 1.1 came to 32.3 dB on the
/// grid at worst (38 dB over the whole picture), two plain `ffmpeg -c:v
/// libtheora` 720p files of the two versions (its 200 kbit/s) to 37.2 dB.
/// Held to 40, such joins -- copied as 0.9.13 copied them, the pictures
/// the cut means to write -- read "35 of 293 copied frames differ"
/// MISMATCH. A lost copy is still a copy for the count (`Seen::loose`).
const LOOSE_DB: f64 = LIKE_DB;

/// **A re-encoded picture under [`LIKE_DB`] is still the right one where it
/// is far closer to its own picture than to the pictures either side**, by
/// this many dB, and no further under than [`LIKE_FLOOR`]. A low-bitrate
/// source re-encodes at its own low rate, and noise or a fine pattern is not
/// carried over: an H.264 `.mpg` of moving bands at 300 kbit/s came back at
/// 23-27 dB against its own pictures and 3-11 dB against the next ones -- a
/// correct cut, called a mismatch. A picture a frame out is as close to a
/// neighbour as to its own, and is still counted.
const LIKE_APART: f64 = 6.0;

/// See [`LIKE_APART`]: below this, no picture is taken for its own.
const LIKE_FLOOR: f64 = 20.0;

/// Whether a re-encoded picture `db` from its own source picture, and
/// `before`/`after` from the ones either side (where known), is that picture.
fn alike(db: f64, before: Option<f64>, after: Option<f64>) -> bool {
    db >= LIKE_DB
        || (db >= LIKE_FLOOR
            && (before.is_some() || after.is_some())
            && [before, after].into_iter().flatten().all(|n| db >= n + LIKE_APART))
}

/// How far the sound may run short of or past the pictures before it is
/// mentioned, in seconds. A cut carries whole audio frames, and a track may
/// start a frame or two later than the pictures; half a second is past
/// anything that comes of that.
pub const SOUND_SLACK: f64 = 0.5;

/// How many frames of the recording's rate the output's average picture has to
/// run for that average to say nothing about the last one's length. Past two,
/// which a rate stated in fields comes to.
const SPARSE: f64 = 2.2;

/// How closely the output can be lined up against its sources.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Compare {
    /// Picture by picture: the count, and each picture against its own.
    Pictures,
    /// The count and the damage, and not the pictures themselves. For a run
    /// that wrote every picture back smaller (see [`crate::fit`]): none of
    /// them is the recording's any more, and how far a shrunk picture may
    /// drift from its original is the shrinking's business, not a sign that
    /// it is the wrong picture.
    Count,
    /// Neither: a join that crosses by a transition, whose pictures belong to
    /// no one source.
    Nothing,
}

/// One recording of what was written out, and what of it was kept.
pub struct Piece<'a> {
    pub src: &'a Source,
    pub ranges: &'a [(f64, f64)],
    /// What the cut planned for those ranges, where the caller has it: where
    /// each range really begins and ends, and how many pictures it meant to
    /// re-encode -- every other one should come back bit for bit. Empty
    /// where there is no plan to hold the output to.
    pub plans: &'a [crate::RangePlan],
}

/// How long one of the output's sound tracks runs.
#[derive(Debug, Clone)]
pub struct Sound {
    /// Its stream index in the output.
    pub index: usize,
    pub seconds: f64,
    /// False for a track nothing could be decoded out of. The AC-3 a
    /// Blu-ray's TrueHD is wrapped around is declared as a stream of its own
    /// and has no packets of its own -- they arrive as the TrueHD's -- in the
    /// recording as much as in the cut. Not measured is not the same as
    /// nought seconds long, and it is not reported as that. A track the cut
    /// declared and wrote nothing into is refused by the cut itself.
    pub measured: bool,
    /// How much shorter than the pictures this track may rightly run:
    /// [`Report::sound_short`], and with it every piece of a join whose
    /// recording has no track in this one's place. The cut pairs a clip's
    /// tracks with the master's by their order and leaves a gap where a
    /// clip has fewer (see [`crate::conform::Fit::audio`]): a bilingual
    /// recording joined with a single-track one has a second track that
    /// stops where the first recording does, which is what was asked for.
    ///
    /// Below nought where it has to run on past them: by what the recording's
    /// own sound, or its last picture, runs on for past the output's pictures
    /// ([`Sound::over`]), where that is more than a quarter of a second. Only
    /// allowed that, a cut of a recording with 18 s of sound past its last
    /// picture was OK with 3 s taken out of the middle, and one of a slide
    /// show whose last picture a `.mkv` gives a frame with its last 6 s gone.
    pub short: f64,
    /// How far past the end of the last picture the track's last frame is
    /// placed, by its timestamps, where that is more than nothing.
    ///
    /// **How long a track runs is not where it is laid.** A track whose
    /// frames are stamped a little too far apart holds every sample it
    /// should and still drifts away from the pictures: the TrueHD of a
    /// Matroska file, laid at an average frame length 35 % too long, ran on
    /// 21 s past the last picture of a 60 s range with its length checked
    /// as right. Counted from the timestamps rather than from the samples,
    /// so a track that drifts late is said even where nothing of it was
    /// lost.
    pub past: f64,
    /// How much longer than the pictures this track may rightly run, and be
    /// laid past them: what the recording's own sound runs on for past its
    /// last picture in the output's last range, where its sound outlasts its
    /// pictures and the range keeps some of that.
    pub over: f64,
    /// How far out of step with the pictures the track is laid, where that
    /// is more than [`STEP_SLACK`] (or a frame and a half of the track) past
    /// what the recording itself has: by where its first packet is placed
    /// against the first picture, and its last against the last. Positive
    /// for late.
    ///
    /// **A track laid a tenth of a second off holds every sample it
    /// should**, and both of its ends are inside half a second of the
    /// pictures': a cut whose sound was shifted by 100 ms passed. Its ends
    /// are where the shift shows, and they are measured against the
    /// recording's own -- where its sound begins after the first picture
    /// kept, or ends before the last -- so a track that starts late in the
    /// recording is late in the cut too, and not called out of step.
    pub step: Option<f64>,
}

/// How far a track's ends may lie from where the recording's sound puts
/// them, at the least, before it is called out of step: a cut carries whole
/// audio frames, so an end may fall a frame from the picture's, and 50 ms
/// is a frame and a half of everything at 48 kHz.
pub const STEP_SLACK: f64 = 0.05;

/// What reading the output back found.
#[derive(Debug, Clone, Default)]
pub struct Report {
    /// Whether the output has pictures at all.
    pub pictures: bool,
    /// Whether it should have had them and has none: pictures were to be
    /// lined up or counted, and the output holds no video stream.
    pub pictures_lost: bool,
    /// Whether they were compared with the source's, one by one.
    pub compared: bool,
    /// Pictures decoded out of the output.
    pub produced: usize,
    /// Pictures the kept ranges hold in the source. Only where compared.
    pub expected: usize,
    /// Pictures the same as the source's, bit for bit.
    pub identical: usize,
    /// Pictures compared that were not identical: the re-encoded ones.
    pub reencoded: usize,
    /// Copies that came back near rather than bit for bit, as a join's
    /// Theora clip decoded under a setup header whose loop filter's limits
    /// alone are not its recording's brings them (see `LOOSE_DB`): neither
    /// identical nor re-encoded. With the lowest luma PSNR among them.
    pub loose: usize,
    pub loose_db: Option<f64>,
    /// How many of the source's pictures fall in a stretch the plans copy,
    /// how many of those did not come back bit for bit, and how many such
    /// stretches there are. Only where every piece came with its plan.
    pub planned_copy: Option<usize>,
    pub copy_misses: usize,
    pub stretches: usize,
    /// The output time of the first of those. Pictures are paired in order,
    /// so after one goes missing every pair after it is out by one: this is
    /// where to look.
    pub first_copy_miss: Option<f64>,
    /// How many of those misses lie away from every edge of a copied
    /// stretch, where there is no slack: a picture there that did not come
    /// back bit for bit was damaged on the way, not placed a frame out.
    pub inner_misses: usize,
    /// The lowest luma PSNR among those, in dB.
    pub worst_db: Option<f64>,
    /// How many of them came in under [`LIKE_DB`], and the output time of the
    /// first one.
    pub unlike: usize,
    pub first_unlike: Option<f64>,
    /// Pictures compared that the output shows at the very instant of the one
    /// before, where the source's two stand apart (see [`on_one_instant`]),
    /// and the output time of the first. Every picture is there and right,
    /// but a player that goes by libavformat's times gives up on them there
    /// and shows the rest of the file early.
    pub doubled: usize,
    pub first_doubled: Option<f64>,
    /// Pictures compared whose sizes differ, so that no PSNR could be taken.
    pub unmatched_size: usize,
    /// Pictures of the output the decoder flagged as damaged, and of the
    /// source's kept pictures. A recording that was damaged where it was
    /// kept passes its damage on, and that is not the cut's doing.
    pub damaged: usize,
    pub damaged_in_source: usize,
    /// Pictures compared that differ where a decoder was concealing damage,
    /// from a damaged picture up to the next pair that agrees bit for bit.
    /// Not held against the cut: see where they are counted.
    pub after_damage: usize,
    /// How long the pictures run, in seconds -- or, for sound alone, how long
    /// the ranges are.
    pub seconds: f64,
    /// Every sound track of the output.
    pub sounds: Vec<Sound>,
    /// How much shorter than [`Report::seconds`] the sound may rightly run:
    /// the part of the ranges the recordings' own sound does not reach. A
    /// broadcast's sound stops half a second or so before its last picture,
    /// and a recording with no sound at all adds nothing to a join's.
    pub sound_short: f64,
    /// What the pictures should come to, read off the sources' own pictures
    /// (see [`Held`]), where every source could be read so. Asked of every
    /// output, lined up or not: a join that crosses by a transition or one
    /// conformed to its master's shape has no other count, and a plan that
    /// shared an error with the index it was made from has the source side
    /// of the line-up share it too.
    pub kept: Option<Kept>,
}

impl Report {
    /// Whether the pictures are what was asked for.
    pub fn pictures_ok(&self) -> bool {
        let counted = !self.compared || self.produced == self.expected;
        // Where the pictures are not lined up the source is never decoded,
        // and a recording's own reception errors come through a transition
        // join as much as a cut: damage there is said, and not held against
        // the output.
        let damage = !self.compared || self.damaged <= self.damaged_in_source;
        let present = !self.pictures || self.produced > 0;
        counted
            && damage
            && present
            && !self.pictures_lost
            && self.unlike == 0
            && self.doubled == 0
            && self.copies_came_back()
            && self.runs_as_kept()
    }

    /// Whether the pictures run as long as the sources' do in the kept
    /// ranges, and leave no stretch of them out. See [`Report::kept`].
    pub fn runs_as_kept(&self) -> bool {
        !self.pictures || self.produced == 0 || self.kept.is_none_or(|k| k.fits(self.seconds) && k.whole())
    }

    /// Whether the pictures the plan copied came back as the recording's own.
    ///
    /// The strong half of the check. A picture out of place by a frame or two
    /// in a scene that hardly moves is close enough to its neighbour to pass
    /// for it on a PSNR; it is not the same bits. So every picture that did
    /// not come back bit for bit has to be one the plan re-encoded.
    ///
    /// Asked picture by picture rather than of the plan's counts. A plan
    /// says how many frames a stretch holds from its length, and where the
    /// pictures are not evenly spaced -- a broadcast mixing pictures shown for
    /// three fields with ones shown for two, a phone's recording at 56.6
    /// frames a second -- that count is out by several a stretch on a cut
    /// that is exactly right. So each of the source's pictures is placed in
    /// the plan by its own time, and a picture that falls in a copied stretch
    /// is the one held to its bits. A picture's slack at each stretch is left
    /// for where the two part company at an edge.
    pub fn copies_came_back(&self) -> bool {
        self.planned_copy.is_none() || (self.inner_misses == 0 && self.copy_misses <= self.stretches)
    }

    /// Whether a track is as long as the sources' pictures say, where the
    /// pictures are too far apart for the output's own to say it: a slide
    /// show with a clip joined on, its last picture counted a whole slide long
    /// or cut to the slides' rate, was "68.011s against 70.000s OFF" with all
    /// of the 68.008 s of sound there.
    ///
    /// Held to the whole of them ([`Kept::to`]), the last picture's hold
    /// included: whatever length a container gives that picture, the sound
    /// under it is the recording's. Held to [`Kept::from`], which leaves the
    /// hold out for the pictures' sake, a cut of a slide show ending 6 s into
    /// its last picture passed with those 6 s of sound gone.
    fn as_the_source(&self, s: &Sound) -> bool {
        self.pictures
            && self.seconds >= SOUND_SLACK * self.produced as f64
            && s.step.is_none()
            && self.kept.is_some_and(|k| {
                k.fits(self.seconds)
                    && s.past <= s.over + k.slack
                    && s.seconds >= k.to - s.short - SOUND_SLACK
                    && s.seconds <= k.to + s.over + SOUND_SLACK
            })
    }

    /// The sound tracks that do not run as long as the pictures, with how
    /// far out they are (positive for longer).
    pub fn sound_off(&self) -> Vec<(usize, f64)> {
        self.sounds
            .iter()
            .filter(|s| s.measured && !self.as_the_source(s))
            .filter_map(|s| {
                let d = s.seconds - self.seconds;
                if d < -(s.short + SOUND_SLACK) {
                    // Against what it has to run on for as well: three seconds
                    // lost out of six past the last picture are three short,
                    // not three longer than the pictures.
                    Some((s.index, d + s.short.min(0.0)))
                } else if d > s.over + SOUND_SLACK {
                    Some((s.index, d))
                } else if s.past > s.over + SOUND_SLACK {
                    // Long by where it is laid: see [`Sound::past`].
                    Some((s.index, s.past))
                } else {
                    // Out of step by where its ends are: see [`Sound::step`].
                    s.step.map(|step| (s.index, step))
                }
            })
            .collect()
    }

    /// Whether it all came out as asked.
    pub fn passed(&self) -> bool {
        self.pictures_ok() && self.sound_off().is_empty()
    }

    /// The report as the command line prints it.
    pub fn lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.pictures_lost {
            out.push("frames   : none written, the output has no pictures  MISMATCH".to_string());
        }
        if self.pictures {
            if self.compared {
                out.push(format!(
                    "frames   : {} written, {} expected  {}",
                    self.produced,
                    self.expected,
                    if self.produced == self.expected { "OK" } else { "MISMATCH" }
                ));
                out.push(format!(
                    "identical: {} bit-identical to the source, {} re-encoded{}{}{}{}  {}",
                    self.identical,
                    self.reencoded,
                    if self.loose > 0 {
                        format!(
                            ", {} copied near (under another Theora loop filter{})",
                            self.loose,
                            self.loose_db.map(|db| format!(", lowest {db:.1} dB")).unwrap_or_default()
                        )
                    } else {
                        String::new()
                    },
                    self.planned_copy
                        .map(|p| format!(" ({} of {p} copied frames differ)", self.copy_misses))
                        .unwrap_or_default(),
                    self.first_copy_miss
                        .map(|t| format!(" (first at {t:.3}s)"))
                        .unwrap_or_default(),
                    self.worst_db
                        .map(|db| format!(" (lowest {db:.1} dB)"))
                        .unwrap_or_default(),
                    if self.copies_came_back() { "OK" } else { "MISMATCH" }
                ));
                if self.unlike > 0 {
                    out.push(format!(
                        "unlike   : {} frame(s) do not match the source's, first at {:.3}s  MISMATCH",
                        self.unlike,
                        self.first_unlike.unwrap_or(0.0)
                    ));
                }
                if self.doubled > 0 {
                    out.push(format!(
                        "instants : {} frame(s) at the same time as the one before, not so in the source, first at {:.3}s  MISMATCH",
                        self.doubled,
                        self.first_doubled.unwrap_or(0.0)
                    ));
                }
            } else {
                out.push(format!(
                    "frames   : {} written (not compared with the source)",
                    self.produced
                ));
            }
            if self.damaged > 0 && self.compared {
                out.push(format!(
                    "damaged  : {} frame(s) decoded with errors ({} in the source's kept ranges)",
                    self.damaged, self.damaged_in_source
                ));
            } else if self.damaged > 0 {
                out.push(format!(
                    "damaged  : {} frame(s) decoded with errors (the source was not read to compare)",
                    self.damaged
                ));
            }
            if self.after_damage > 0 {
                out.push(format!(
                    "damaged  : {} frame(s) differ where the decoder was concealing damage (not counted)",
                    self.after_damage
                ));
            }
        }
        if let Some(k) = self.kept.filter(|_| self.pictures && self.produced > 0) {
            let length = if (k.to - k.from).abs() < 0.0005 {
                format!("{:.3}s", k.to)
            } else {
                format!("{:.3}s to {:.3}s", k.from, k.to)
            };
            out.push(format!(
                "length   : {:.3}s of pictures, {length} in the source  {}",
                self.seconds,
                if k.fits(self.seconds) { "OK" } else { "MISMATCH" }
            ));
            if let Some((gone, own)) = k.holes.filter(|_| !k.whole()) {
                out.push(format!(
                    "gaps     : {gone:.3}s with no picture, {own:.3}s in the source  MISMATCH"
                ));
            }
        }
        for s in &self.sounds {
            if !s.measured {
                out.push(format!("sound #{}: not decodable here, not measured", s.index));
                continue;
            }
            let d = s.seconds - self.seconds;
            let fits = self.as_the_source(s);
            let late = !fits && s.past > s.over + SOUND_SLACK;
            let off = !fits
                && (d > s.over + SOUND_SLACK || d < -(s.short + SOUND_SLACK) || late || s.step.is_some());
            out.push(format!(
                "sound #{}: {:.3}s against {:.3}s{}{}{}{}  {}",
                s.index,
                s.seconds,
                self.seconds,
                // Not for a sliver that prints as nought.
                if s.short >= 0.0005 {
                    format!(" ({:.3}s with none of this track in the source)", s.short)
                } else if off && s.short < 0.0 && d < -(s.short + SOUND_SLACK) {
                    format!(" ({:.3}s missing)", -(d + s.short))
                } else {
                    String::new()
                },
                if s.over >= 0.0005 && self.pictures {
                    format!(" ({:.3}s of it past the source's last picture)", s.over)
                } else if s.over >= 0.0005 {
                    // A file of sound alone: past the last picture, or in
                    // front of the first (`lead_told` in [`check_placed`]).
                    format!(" ({:.3}s of it outside the source's pictures)", s.over)
                } else {
                    String::new()
                },
                if late {
                    format!(" (laid {:.3}s past the last picture)", s.past)
                } else {
                    String::new()
                },
                match s.step {
                    Some(step) if step > 0.0 => format!(" ({step:.3}s behind the pictures)"),
                    Some(step) => format!(" ({:.3}s ahead of the pictures)", -step),
                    None => String::new(),
                },
                if off { "OFF" } else { "OK" }
            ));
        }
        out
    }
}

/// What the source side hands over for each picture.
struct Seen {
    /// Whether the plan copied this picture rather than re-encoding it.
    copied: bool,
    /// Whether it is a copy decoded in the output under a Theora setup
    /// header not its recording's, which brings it back near, not bit for
    /// bit (see `loose` in [`check_placed`]).
    loose: bool,
    /// Whether it is close enough to an edge of its copied stretch to be
    /// the one picture there that may have been placed a frame out.
    edge: bool,
    hash: u64,
    grid: Grid,
    damaged: bool,
    /// Where it is shown, in seconds from its range's opening (the picture
    /// already up there counts from the opening, where the cut lays it),
    /// past the ranges before it laid end to end: near where the output
    /// has it. Taken in the recording's own seconds, the step from the last
    /// picture of one range to the first of the next was the gap between
    /// the ranges, and the source pictures a `--keep 1-4 --keep 6-9.5` of a
    /// Theora `.mkv` repeated at the end of the first were paired with the
    /// second's pictures. See `repeats` below.
    t: f64,
    /// Whether it decodes to the very picture handed on before it: what a
    /// Theora still of the recording's own is (see `stills` below).
    same: bool,
    /// Whether it is the picture already up where its range opens, handed
    /// on at the opening, of a recording stamped in whole frames: where the
    /// output has it says nothing of the frame the range's own pictures
    /// come on (see `repeats` below).
    opens_held: bool,
    /// Whether it is the first picture of its range's own (not one already
    /// up at the opening): where that range is re-encoded the encoder starts
    /// it on a key, which is never a repeat of the picture before (see
    /// `repeats` below).
    opens: bool,
}

/// A Theora stream's setup header, from its marker to the end of its record
/// (the setup header comes last), as [`crate::cut::record_unlike`] reads it.
fn theora_setup_of(params: &ff::codec::Parameters) -> Option<Vec<u8>> {
    // SAFETY: the stream's own record, read while its demuxer is open.
    let extradata = unsafe {
        let p = params.as_ptr();
        if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
            return None;
        }
        std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize)
    };
    let at = extradata.windows(7).position(|w| w == b"\x82theora")?;
    Some(extradata[at..].to_vec())
}

/// Whether the output's `frame` is the loose copy `after` rather than
/// `this`, the picture before it: as near `after` as a loose copy must come
/// (`LOOSE_DB`), and nearer it than `this`. What `picture_hash` settles for
/// any other copy, which comes back bit for bit and a loose one never does.
/// Asked by the hash alone, a `.ogv` near-still cut `--keep 3-7` and joined
/// `--master 2` to a libtheora 1.1 recording, whose re-encoded head the
/// encoder held over the copied key after it -- the very packets of the same
/// cut joined to itself, which read OK -- read "698 written, 699 expected
/// ... 656 of 695 copied frames differ" MISMATCH.
fn nearer_after(this: &Seen, after: &Seen, frame: &ff::frame::Video) -> bool {
    after.loose && {
        let out = Grid::of(frame);
        match (after.grid.psnr(&out), this.grid.psnr(&out)) {
            (Some(a), Some(t)) => a >= LOOSE_DB && a > t,
            _ => false,
        }
    }
}

/// Luma on a sparse grid: every fourth sample of every fourth line.
struct Grid {
    width: u32,
    height: u32,
    samples: Vec<u8>,
}

impl Grid {
    fn empty() -> Grid {
        Grid { width: 0, height: 0, samples: Vec::new() }
    }

    fn of(frame: &ff::frame::Video) -> Grid {
        let luma = crate::Luma8::of(frame);
        let (w, h) = (frame.width() as usize, frame.height() as usize);
        let mut samples = Vec::with_capacity(w.div_ceil(4) * h.div_ceil(4));
        for y in (0..h).step_by(4) {
            for x in (0..w).step_by(4) {
                samples.push(luma.at(x, y));
            }
        }
        Grid { width: frame.width(), height: frame.height(), samples }
    }

    /// Luma PSNR against another grid of the same picture size, in dB.
    fn psnr(&self, other: &Grid) -> Option<f64> {
        if self.width != other.width
            || self.height != other.height
            || self.samples.len() != other.samples.len()
            || self.samples.is_empty()
        {
            return None;
        }
        let sum: u64 = self
            .samples
            .iter()
            .zip(&other.samples)
            .map(|(&a, &b)| {
                let d = a.abs_diff(b) as u64;
                d * d
            })
            .sum();
        let mse = sum as f64 / self.samples.len() as f64;
        Some(if mse == 0.0 { 99.0 } else { 10.0 * (255.0 * 255.0 / mse).log10() })
    }
}

/// A hash of every sample of a picture, row by row and plane by plane.
///
/// Not a cryptographic one and not meant to be: two pictures are being asked
/// whether they are the same decode of the same bits, and the thing to avoid
/// is taking half the run's time over it. A word at a time.
fn picture_hash(frame: &ff::frame::Video) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut h: u64 = u64::from(frame.width()) << 32 | u64::from(frame.height());
    let format: ff::ffi::AVPixelFormat = frame.format().into();
    for plane in 0..frame.planes() {
        let row = unsafe { ff::ffi::av_image_get_linesize(format, frame.width() as i32, plane as i32) };
        let row = row.max(0) as usize;
        let stride = frame.stride(plane);
        let data = frame.data(plane);
        let rows = frame.plane_height(plane) as usize;
        for y in 0..rows {
            let start = y * stride;
            let Some(line) = data.get(start..start + row.min(stride)) else { break };
            // `as_chunks` would say this more plainly, and is newer than the
            // Rust this workspace promises to build with.
            #[allow(clippy::chunks_exact_to_as_chunks)]
            let mut words = line.chunks_exact(8);
            for w in &mut words {
                let v = u64::from_le_bytes(w.try_into().unwrap_or([0; 8]));
                h = (h.rotate_left(5) ^ v).wrapping_mul(K);
            }
            for &b in words.remainder() {
                h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(K);
            }
        }
    }
    h
}

/// Whether the decoder says it had to paper over damage in this picture.
// The flag's type is whatever bindgen made of a `#define`, which is not the
// same on every platform this is built for.
#[allow(clippy::unnecessary_cast)]
fn damaged(frame: &ff::frame::Video) -> bool {
    unsafe {
        let f = frame.as_ptr();
        ((*f).flags & ff::ffi::AV_FRAME_FLAG_CORRUPT as i32) != 0 || (*f).decode_error_flags != 0
    }
}

/// Read `output` back and check it against `pieces`, the recordings it was
/// cut from in the order it holds them.
///
/// `compare` is how closely to line the two up; see [`Compare`]. It comes
/// down to [`Compare::Nothing`] here where the pieces do not share one
/// picture shape. `told` hears how far through the output the read
/// has got, as a fraction; `stop` ends it early with an error.
pub fn check(
    output: &str,
    pieces: &[Piece],
    compare: Compare,
    told: Option<Box<dyn FnMut(f64) + Send>>,
    stop: &AtomicBool,
) -> Result<Report> {
    check_crossed(output, pieces, &[], compare, told, stop)
}

/// [`check`], for a file of sound alone joined with transitions: `after[n]`
/// is what follows piece `n`, as [`crate::sound::Piece::after`] has it. A
/// crossing that overlaps the two pieces' sound makes the file that much
/// shorter than the ranges, and the length it is held to is shortened the
/// same way. Pictures are measured off the output and need none of it.
pub fn check_crossed(
    output: &str,
    pieces: &[Piece],
    after: &[crate::transition::Transition],
    compare: Compare,
    told: Option<Box<dyn FnMut(f64) + Send>>,
    stop: &AtomicBool,
) -> Result<Report> {
    check_placed(output, pieces, after, None, compare, told, stop)
}

/// [`check_crossed`], told where the output's sound tracks sit among the
/// master's: `places[k]` is the position in the master's
/// [`Source::audios`] of the output's `k`th track. A join pairs a clip's
/// tracks with the master's by that position, not by the order they come
/// out in: a master whose first track was left out writes its second as
/// the output's first, and a clip with one track has nothing for it -- the
/// track stops where the master does, which is what was asked for. `None`
/// takes the output's order for the master's, which is right whenever no
/// track of the master was left out.
pub fn check_placed(
    output: &str,
    pieces: &[Piece],
    after: &[crate::transition::Transition],
    places: Option<&[usize]>,
    compare: Compare,
    mut told: Option<Box<dyn FnMut(f64) + Send>>,
    stop: &AtomicBool,
) -> Result<Report> {
    crate::init()?;
    let mut ictx = crate::input::demux(output)?;
    let video = crate::input::main_pictures(&ictx).map(|s| s.index());
    let audio: Vec<usize> = ictx
        .streams()
        .filter(|s| s.parameters().medium() == ff::media::Type::Audio)
        .map(|s| s.index())
        .collect();
    let mut report = Report {
        pictures: video.is_some(),
        pictures_lost: video.is_none() && compare != Compare::Nothing,
        ..Default::default()
    };

    // What the ranges come to, which is what a file of sound alone should run
    // for, and what the bar below is drawn against.
    //
    // Each range as far as the recording goes: a range asked for past its
    // end is cut as far as there is anything, and so is the sound alone.
    let within = |p: &Piece, &(a, b): &(f64, f64)| {
        let end = if p.src.duration > 0.0 { b.min(p.src.duration) } else { b };
        (end - a.max(0.0)).max(0.0)
    };
    //
    // And as the cut writes them: less the clock a recorder's seam holds no
    // pictures at ([`Source::unwritten`]), which the cut with pictures and
    // the file of sound alone both leave out. Held to the ranges as asked, a
    // title kept across a seam whose clock runs on for 18.9 s with nothing in
    // it was held to 18.9 s more sound than any cut of it has -- and the
    // sound the recording lacks in that stretch was allowed for as well,
    // which no cut writes either. Everything the sound is measured against
    // below is taken from these.
    let written: Vec<Vec<(f64, f64)>> = pieces.iter().map(written_ranges).collect();
    let heard: Vec<Piece> = pieces
        .iter()
        .zip(&written)
        .map(|(p, w)| Piece { src: p.src, ranges: w, plans: p.plans })
        .collect();
    let heard = &heard[..];
    let kept: f64 = heard
        .iter()
        .flat_map(|p| p.ranges.iter().map(move |r| within(p, r)))
        .sum::<f64>()
        - crossed(heard, after);
    let fps = pieces.first().map(|p| p.src.video.frame_rate).unwrap_or(0.0);
    // Whether a piece's pictures vary, which is when the average says
    // nothing about how long the last of them is up: see `last_length`.
    //
    // **Nor on a constant-rate recording of stills**, whose last picture the
    // cut ends where its range does, on whole fields
    // ([`crate::cut::comes_as_stills`]): a 1 fps cut to `.mp4` ending half a
    // second into its last picture was taken to run a whole frame, and its
    // sound called OFF.
    let varies = pieces
        .iter()
        .any(|p| p.src.video.variable_rate || crate::cut::comes_as_stills(&p.src.video));
    let estimate = (kept * if fps > 0.0 { fps } else { 30.0 }).max(1.0);

    // A join whose clips differ in the pictures -- size, rate, codec, the
    // things `conform` rewrites a clip over -- has clips that were written
    // afresh in the master's shape, which are not their recordings' pictures
    // any more. Every pair is asked, not each clip against the first: the
    // question is not transitive (a clip silent about its colours fits one
    // that says bt709 and one that says bt470bg, which do not fit each
    // other), and the cut asks it of the master, which need not be first.
    //
    // **And clips whose record is not the master's** -- Ut Video / FFV1
    // slices, a Theora setup header -- which the cut writes afresh on the
    // master's frames as it does a clip of another shape
    // ([`crate::cut::record_unlike`]): held to their recordings' pictures, a
    // GStreamer `.ogv` master joined with an ffmpeg-made reel that has holds
    // read "690 written, 645 expected" and MISMATCH on a right output. The
    // two opens that asks are paid only by those three codecs -- and asked
    // of each clip against the first, not of every pair: where every pair
    // fits all are one codec, and records alike are alike in the values
    // that compares, which is transitive. Asked of every pair, a join of 20
    // FFV1 or Theora recordings opened them 380 times (an `.ogv` read 96 MB
    // more for it), and a recording joined to itself is its own record.
    let shaped_alike = pieces.iter().enumerate().all(|(i, a)| {
        pieces[i + 1..].iter().all(|b| !crate::conform::fit(a.src, b.src).video)
    }) && pieces.split_first().is_none_or(|(a, rest)| {
        rest.iter()
            .all(|b| a.src.path == b.src.path || crate::cut::record_unlike(a.src, b.src).is_none())
    });
    report.compared = compare != Compare::Nothing && video.is_some() && !pieces.is_empty() && shaped_alike;
    // Held to the plans only where the pictures are compared as pictures:
    // a run that wrote them all back smaller copied none of them.
    let held = report.compared
        && compare == Compare::Pictures
        && pieces.iter().all(|p| !p.plans.is_empty());
    if held {
        report.planned_copy = Some(0);
        report.stretches = pieces
            .iter()
            .flat_map(|p| p.plans.iter())
            .flat_map(|r| r.segments.iter())
            .filter(|s| s.kind == crate::SegmentKind::Copy)
            .count();
    }

    let mut decoder = match video {
        Some(i) => {
            let params = ictx.stream(i).ok_or_else(|| anyhow!("stream {i} vanished"))?.parameters();
            // As the source side decodes: see [`crate::preview::steady_decoder`].
            Some(crate::preview::steady_decoder(params)?)
        }
        None => None,
    };
    // Stream, decoder, packets read, seconds decoded, and where the last of
    // its frames is placed to (see [`Sound::past`]).
    //
    // A track no decoder here can read is one that cannot be measured, which
    // is not the same as one that is wrong: it is kept with no decoder and
    // reported as not measured rather than at nought seconds. Kept rather
    // than left out, because its packets still make it one of the master's
    // tracks -- left out, every track after it was taken for the one before
    // it among the master's, and held to that one's allowance.
    type Track = (usize, Option<ff::decoder::Audio>, u64, f64, Option<f64>);
    let mut sounds: Vec<Track> = Vec::new();
    for &i in &audio {
        let Some(stream) = ictx.stream(i) else { continue };
        let dec = ff::codec::context::Context::from_parameters(stream.parameters())
            .ok()
            .and_then(|ctx| ctx.decoder().audio().ok());
        sounds.push((i, dec, 0, 0.0, None));
    }
    // Where each track's first packet is placed, and how long a frame of it
    // is: see [`Sound::step`].
    let mut begins: Vec<Option<f64>> = vec![None; sounds.len()];
    // And whether its packets' times rise packet by packet, and the last
    // one's. Where they do not, its ends say nothing about where it is laid.
    // Two on one time are passed over but in an `.avi`: a Matroska clock rounds
    // short frames onto one, and a `.mkv` made of an ffmpeg `.vob` has three
    // such pairs of AC-3 in half a minute, for which the sound of a cut of it
    // laid 0.2 s off was called OK.
    let mut rising: Vec<(bool, Option<i64>)> = vec![(true, None); sounds.len()];
    // And the longest packet of it. **Where the track's frame is not stated**
    // -- FLAC in Matroska states none, and its frames run 96 ms -- a packet
    // is the step its ends are laid on, and the least they may be out by: a
    // cut lays such a track in whole packets ([`crate::cut`]), and a correct
    // cut of a FLAC `.mkv` whose first packet began 74 ms after the first
    // picture, every packet in the recording's own place, was called "0.074s
    // behind the pictures".
    let mut longest: Vec<f64> = vec![0.0; sounds.len()];
    // **An `.mp4` states the packet before a hole in the sound as long as
    // the hole** (see `held_in`), and its end was taken as where the track
    // is laid to: a correct `--keep 5-10.5` of a recording whose sound
    // paused from 9 s to 12 s was called "(laid 1.469s past the last
    // picture)" OFF, the packet before the pause stated to 12 s. There a
    // packet stated past four times what it holds ends where its samples do.
    //
    // **Of Opus, FLAC and ALAC, past the frame the packet itself states**
    // ([`crate::sound::Lengths::own`], as `held_in` holds the source's): a
    // dropout of two packets leaves one stated three long, under four, and
    // at the end of an ALAC `.mp4` cut it was "0.112s behind the pictures"
    // OFF where the `.mkv` of the same cut read OK.
    let mp4_out = {
        let format = ictx.format();
        let name = format.name();
        name.contains("mp4") || name.contains("mov")
    };
    let mut own_out: Vec<Option<crate::sound::Lengths>> = sounds
        .iter()
        .map(|s| {
            ictx.stream(s.0)
                .map(|st| st.parameters())
                .filter(|par| {
                    mp4_out
                        && matches!(
                            par.id(),
                            ff::codec::Id::OPUS | ff::codec::Id::FLAC | ff::codec::Id::ALAC | ff::codec::Id::VORBIS
                        )
                })
                .map(|par| crate::sound::Lengths::new(Some(par)))
        })
        .collect();
    let mut lengths_out = vec![crate::cut::Stated::default(); sounds.len()];
    let frames: Vec<f64> = sounds
        .iter()
        .map(|s| {
            ictx.stream(s.0)
                .map(|st| unsafe {
                    let q = st.parameters().as_ptr();
                    if (*q).frame_size > 0 && (*q).sample_rate > 0 {
                        f64::from((*q).frame_size) / f64::from((*q).sample_rate)
                    } else {
                        0.0
                    }
                })
                .unwrap_or(0.0)
        })
        .collect();
    // **Only where the frame is not stated**, or a packet holds several
    // (TrueHD's access units): elsewhere the longest packet is the one
    // before a hole in the sound, which an `.mp4` gives the hole's length
    // (and where it is counted, it is counted by its samples: see there).
    // A cut of a size-changing broadcast splice whose sound had 0.16 s holes
    // between its parts had its slack made 0.16 s, and a copy of it with the
    // sound laid 0.1 s late or early was called OK.
    let packeted: Vec<bool> = sounds
        .iter()
        .zip(&frames)
        .map(|(s, &frame)| {
            frame <= 0.0
                || ictx.stream(s.0).is_some_and(|st| {
                    matches!(
                        st.parameters().id(),
                        ff::codec::Id::TRUEHD | ff::codec::Id::MLP | ff::codec::Id::OPUS
                    )
                })
        })
        .collect();
    // An Opus packet runs 2.5 to 120 ms and only the packet says which: the
    // track states 20 ms or nothing. Its frame is the longest one met, and it
    // is given a frame and a half as any track is: a right `.ogv` cut of 60 ms
    // packets was "0.062s behind the pictures" OFF.
    let opus: Vec<bool> = sounds
        .iter()
        .map(|s| ictx.stream(s.0).is_some_and(|st| st.parameters().id() == ff::codec::Id::OPUS))
        .collect();
    // **TTA re-encoded with pictures ends in a whole frame**, 256/245 s, with
    // silence after its last sample (see
    // [`crate::audio::Reencoder::whole_frames_only`]): a right cut of an
    // `.mkv` was "laid 0.588s past the last picture" OFF.
    let filled: Vec<f64> = sounds
        .iter()
        .map(|s| {
            let tta = ictx.stream(s.0).is_some_and(|st| st.parameters().id() == ff::codec::Id::TTA);
            if tta && video.is_some() { 256.0 / 245.0 } else { 0.0 }
        })
        .collect();
    // **And ALAC, whose last frame a smart cut writes whole**, silence after
    // the range's last sample: up to half a frame later than its place, as
    // every frame of a range is laid, and a whole one long. A right cut of an
    // ALAC `.mkv` in two ranges was "0.101s behind the pictures" OFF with its
    // last sample 0.043 s past them. Of the tail alone.
    let rounded: Vec<bool> = sounds
        .iter()
        .map(|s| ictx.stream(s.0).is_some_and(|st| st.parameters().id() == ff::codec::Id::ALAC))
        .collect();
    // **And linear PCM in a `.mov` or `.mp4`, which cannot hold a hole**: its
    // samples are of one length each, end to end, whatever their packets
    // said. What the track lacks is silence there, or everything after it is
    // early: a clip of 6 s with 5.4 s of sound joined to itself played its
    // second half 0.6 s early, and was called OK as short by those 0.6 s.
    let unbroken: Vec<bool> = sounds
        .iter()
        .map(|s| mp4_out && ictx.stream(s.0).is_some_and(|st| st.parameters().id().name().starts_with("pcm_")))
        .collect();
    let avi_out = crate::input::is_avi(&ictx);
    // **VC-1 in a `.mkv` keeps decoding times only.** What libavformat makes
    // of them as presentation times is missing or behind for all but the B
    // pictures, so nothing can put this output's pictures in the order they
    // are shown over a hole, and ones only behind read as a hole: right cuts
    // of a disc's film with none in it were "3 of 113 copied frames differ"
    // MISMATCH. So they are taken as the decoder hands them, and the source's
    // too where the cut copied them; what it re-encoded it wrote in order.
    let decoding_times = ictx.format().name().contains("matroska")
        && video
            .and_then(|i| ictx.stream(i))
            .is_some_and(|s| s.parameters().id() == ff::codec::Id::VC1);
    // **A program stream (`.mpg`, `.vob`) has one time to a pack**: of two
    // small pictures that begin in one, libav reads both at it, however they
    // were written. Right cuts of MPEG-4 Part 2 were "1 frame(s) at the same
    // time as the one before" MISMATCH.
    let in_packs = ictx.format().name() == "mpeg";
    let v_tb = video.and_then(|i| ictx.stream(i)).map(|s| f64::from(s.time_base())).unwrap_or(0.0);
    // A frame of the output, by its own rate.
    let a_frame = 1.0 / frame_rate(&ictx, video, fps);
    // **An `.avi` states its tick as its rate**, which is what the gaps
    // between its pictures are measured in below. A cut written into one on
    // a timeline divided finer than a frame -- MPEG-2 or H.264 with B
    // pictures -- has a tick of 1/600 s, and libavformat gives that as the
    // average: every step from one picture to the next was then twenty
    // frames, and a correct cut of a broadcast into `.avi` read "gaps: 9.447s
    // with no picture ... MISMATCH". There the rate the stream itself states
    // is the frame the gaps are counted in. Only the gaps: every other
    // measure keeps the frame it was held to.
    let gap_frame = gap_step(
        a_frame,
        video.and_then(|i| ictx.stream(i)).map(|s| f64::from(s.rate())),
        avi_out,
    );
    // A picture of the output whose packet carries no time is where its
    // order puts it, as the source side has it (see `held_in`): a cut of an
    // H.264 `.mpg` (`ffmpeg -f mpeg`) writes the source's pts-less pictures
    // as they came, 26 of them in a row over a black second, and the gap
    // they left between the timed pictures around them was counted as time
    // with no picture -- "gaps: 0.920s with no picture, 0.000s in the
    // source", a correct cut failed. Off for anything but H.264 in start
    // codes, as there.
    let mut untimed = video.and_then(|i| {
        let stream = ictx.stream(i)?;
        let params = stream.parameters();
        let extradata = unsafe {
            let p = params.as_ptr();
            if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
                &[][..]
            } else {
                std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize)
            }
        };
        // The output's own stream, at its own clock and rate.
        let mut own = pieces.first()?.src.video.clone();
        own.stream_index = i;
        own.time_base = v_tb;
        own.frame_rate = 1.0 / a_frame;
        own.codec = if params.id() == ff::codec::Id::H264 { "h264".into() } else { String::new() };
        own.framing = crate::bitstream::framing_from_extradata("h264", extradata);
        Some(crate::preview::Untimed::knowing(&own, &params))
    });
    // Where the last picture stops being shown: see below.
    let mut pictures_end: Option<f64> = None;
    // And where the first is shown, on the same clock.
    let mut pictures_begin: Option<f64> = None;
    // Time between the output's pictures with none in it, as [`holes`] counts
    // it, and the last picture's time on the way.
    let mut gone = 0.0;
    let mut shown: Option<i64> = None;
    // The pictures of a program stream since then with no time of their own
    // (see `in_packs`), a frame each: an HEVC `.mpg` of small pictures times
    // two in three, and the rest were "1.268s with no picture" MISMATCH.
    let mut untimed_since = 0u32;
    // Where the output's clock starts, which is where a player counts from:
    // a time said in the report is one to go and look at. A transport stream
    // written here opens at 0.05s and an .m2ts at 0.85s, and the raw times
    // put the first mismatch that far past where the player shows it.
    let origin = crate::container_start(&ictx);
    // Why the output could not be read to its end, where it could not.
    let mut unread: Option<anyhow::Error> = None;

    // The source side, on a thread of its own, a picture at a time through a
    // short queue.
    let (tx, rx) = mpsc::sync_channel::<Seen>(32);
    // Where each range really begins and ends. The planner moves an end onto
    // an access point within half a frame of it, so a range asked for from
    // 181.100 is written from the picture at 181.097 -- which, held to the
    // times as asked, is a picture the output has and the source side does
    // not, and every picture after it one out. The plan's own ends where
    // there is a plan.
    //
    // With each range, the stretches of it the plan copies: a picture there
    // is one that should come back bit for bit.
    //
    // And whether the range's copy runs to the end of the recording, which
    // writes every picture there is (`copy_until` in [`crate::plan`]).
    type Range = (f64, f64, Option<f64>, Vec<(f64, f64)>, bool);
    // **A join's Theora clip whose setup header is not the output's**, which
    // its copies are decoded under. The cut copies a clip whose header
    // differs from the master's in the loop filter's limits alone
    // ([`crate::cut::record_unlike`]): libtheora 1.1 and 1.2 write those
    // differently and nothing else, and the pictures come out a little off
    // their own decode, not bit for bit. Held to coming back exact, a 1.2
    // `.ogv` joined with a 1.1 one read "750 of 1000 copied frames differ"
    // MISMATCH on a right output (47.4 dB at worst). Its copies are held to
    // the source by how near they come instead (see `LOOSE_DB`), and are
    // still copies for the rest: a picture lost among them is not taken for
    // an encoder's repeat.
    let output_setup = video.filter(|_| report.compared && pieces.len() > 1).and_then(|i| {
        let params = ictx.stream(i)?.parameters();
        (params.id() == ff::codec::Id::THEORA).then(|| theora_setup_of(&params))?
    });
    let loose: Vec<bool> = pieces
        .iter()
        .map(|p| {
            output_setup.as_ref().is_some_and(|ours| {
                p.src.video.codec == "theora"
                    && crate::input::demux(&p.src.input.url)
                        .ok()
                        .and_then(|c| {
                            let i = crate::input::main_pictures(&c)?.index();
                            theora_setup_of(&c.stream(i)?.parameters())
                        })
                        // Only where nothing but those limits differs: a
                        // clip of other tables is conformed, never copied,
                        // and one copied all the same is wrong.
                        .is_some_and(|theirs| {
                            &theirs != ours
                                && crate::cut::theora_tables(&theirs) == crate::cut::theora_tables(ours)
                        })
            })
        })
        .collect();
    let owned: Vec<(Source, Vec<Range>, bool)> = if report.compared {
        pieces
            .iter()
            .zip(&loose)
            .map(|(p, &loose)| {
                // A plan need not have a range for each one asked for: one
                // that crosses a seam of a recorder's clip is planned as two,
                // and the pictures between the seam and the next entry
                // point, which cannot be decoded, are left out of the cut.
                // The plans are what was written, whenever there are any.
                //
                // A plan with no segments wrote nothing: a range thinner
                // than a picture, or one [`crate::plan::plan_on`] emptied
                // because it lay between a recorder's seam and the next
                // entry point. Asked for its pictures anyway, the source
                // side handed on the picture still up from before it --
                // across the seam, the last of the previous stretch, which
                // the range before already holds -- and the check counted
                // one picture more than the cut wrote.
                let ranges = if !p.plans.is_empty() {
                    p.plans
                        .iter()
                        .filter(|r| !r.segments.is_empty())
                        .map(|r| {
                            let copies = r
                                .segments
                                .iter()
                                .filter(|s| s.kind == crate::SegmentKind::Copy)
                                .map(|s| (s.start, s.end))
                                .collect();
                            // Where the range opens on a re-encode, where that
                            // ends: see [`crate::preview::pictures_in`].
                            let head = r
                                .segments
                                .first()
                                .filter(|s| s.kind == crate::SegmentKind::Reencode)
                                .map(|s| s.end);
                            let to_the_end = r
                                .segments
                                .last()
                                .is_some_and(|s| s.kind == crate::SegmentKind::Copy && s.copy_until.is_none());
                            (r.t_in, r.t_out, head, copies, to_the_end)
                        })
                        .collect()
                } else {
                    p.ranges.iter().map(|&(a, b)| (a, b, None, Vec::new(), false)).collect()
                };
                (p.src.clone(), ranges, loose)
            })
            .collect()
    } else {
        Vec::new()
    };

    let measured: Vec<Option<Held>> = std::thread::scope(|scope| -> Result<Vec<Option<Held>>> {
        // What the ranges hold in the recordings themselves, read beside the
        // two decodes. See [`Held`].
        let measuring = scope.spawn(|| {
            let n = heard.len();
            heard.iter().enumerate().map(|(i, p)| held_in(p, i + 1 == n, stop)).collect::<Vec<_>>()
        });
        let source_side = scope.spawn(move || -> Result<()> {
            // Where each range opens in the output, near enough: the ranges
            // before it, end to end. See `Seen::t`.
            let mut line = 0.0;
            // The last picture handed on, for `Seen::same`.
            let mut was: Option<u64> = None;
            for (src, ranges, loose) in &owned {
                // What the last range's look-back found in force, and where.
                let mut known = None;
                // **H.264 in lengths (MP4, Matroska) and MPEG-4 Part 2 are
                // opened on the range's own entry picture, given the sets or
                // the VOL in force there** -- as the cut gives its copy, and
                // as a still is decoded ([`crate::preview::InForce`],
                // [`crate::preview::VolInForce`]). Opened instead on the key
                // picture that stated them, a range 20 minutes past the
                // change was decoded from the change, on one thread: 6.7 s
                // to check a 15 s range of a spliced `.mp4` the cut wrote in
                // 0.8 s. A transport stream is still opened on the IDR that
                // restated them: see [`opened_by_sets_in_force`].
                let mended = src.video.codec == "mpeg4"
                    || (src.video.codec == "h264"
                        && matches!(src.video.framing, crate::bitstream::NalFraming::Length(_)));
                for (a, b, head, copies, to_the_end) in ranges.iter() {
                    let lent = if mended { None } else { opened_by_sets_in_force(src, *a, &mut known) };
                    let src = lent.as_ref().unwrap_or(src);
                    let mut gone = false;
                    // The grid is only read where the pictures are compared.
                    let grids = compare == Compare::Pictures;
                    let fd = src.video.frame_duration();
                    // Two frames either side of an edge: where uneven pictures
                    // put the plan's time a frame from the picture's.
                    let near = 2.0 * fd;
                    // Where the read stops is asked here rather than by the
                    // read itself where that changes nothing else it does:
                    // see [`Stops`]. Not where a recorder's seam lies at or
                    // past the range's end (the read stops at its byte), nor
                    // on a range of two frames or less (the read's rule for
                    // a range past the last picture asks its end).
                    let eps = fd * 1e-3;
                    let asked = (*to_the_end || *b - *a > 2.0 * fd)
                        && !src.joins.iter().any(|j| j.time >= *b - eps);
                    let least = match src.video.least_gap() {
                        g if g > 0.0 && g.is_finite() => g,
                        _ => fd,
                    };
                    let end = if *to_the_end { f64::INFINITY } else { *b - eps };
                    let mut stops = Stops::new(*a - eps, end, fd, least);
                    let to = if asked { f64::INFINITY } else { *b };
                    // Whether the recording is stamped in whole frames: an
                    // `.ogv`, whose pictures the cut keeps on their own frames
                    // ([`crate::cut`], `on_frames`). See `Seen::opens_held`.
                    let framed = {
                        let tb = src.video.time_base;
                        let n = if tb > 0.0 { fd / tb } else { 0.0 };
                        n.is_finite() && n >= 1.0 - 1e-9 && (n - n.round()).abs() < 1e-6
                    };
                    let mut first = true;
                    let mut hand = |t: f64, frame: &ff::frame::Video| {
                        let opens = t >= *a - eps && std::mem::take(&mut first);
                        let stretch = copies.iter().find(|&&(s, e)| t >= s - 1e-4 && t < e - 1e-4);
                        let hash = picture_hash(frame);
                        let same = was == Some(hash);
                        was = Some(hash);
                        let seen = Seen {
                            hash,
                            same,
                            opens_held: framed && t < *a - eps,
                            opens,
                            grid: if grids { Grid::of(frame) } else { Grid::empty() },
                            damaged: damaged(frame),
                            t: line + (t - *a).max(0.0),
                            copied: stretch.is_some(),
                            loose: *loose && stretch.is_some(),
                            edge: stretch.is_some_and(|&(s, e)| t - s < near || e - t < near),
                        };
                        tx.send(seen).is_ok()
                    };
                    // A range with no plan is all copy, as far as is known.
                    let planned = head.is_some() || !copies.is_empty();
                    let as_decoded = |t: f64| {
                        decoding_times
                            && (!planned || copies.iter().any(|&(s, e)| t >= s - 1e-4 && t < e - 1e-4))
                    };
                    crate::preview::pictures_in(src, *a, to, *head, mended, as_decoded, |t, frame| {
                        let (handed, going) = stops.push(t, || frame.clone());
                        for (t, kept) in handed {
                            if !hand(t, kept.as_ref().unwrap_or(frame)) {
                                gone = true;
                                return false;
                            }
                        }
                        going && !stop.load(Ordering::Relaxed)
                    })?;
                    if !gone {
                        for (t, kept) in stops.finish_with(|t, before| decoded_after(src, t, before)) {
                            if kept.as_ref().is_some_and(|frame| !hand(t, frame)) {
                                gone = true;
                                break;
                            }
                        }
                    }
                    // And the one picture an edit list hides at the very end,
                    // which a copy to the end of the file writes.
                    if *to_the_end && !gone {
                        if let Some((t, frame)) = hidden_last(src) {
                            gone = !hand(t, &frame);
                        }
                    }
                    if gone || stop.load(Ordering::Relaxed) {
                        return Ok(());
                    }
                    if (*b - *a).is_finite() {
                        line += (*b - *a).max(0.0);
                    }
                }
            }
            Ok(())
        });

        let mut frame = ff::frame::Video::empty();
        let mut sound = ff::frame::Audio::empty();
        let mut first_pts: Option<i64> = None;
        let mut last_pts: Option<i64> = None;
        // And of the packets, decoded or not: see `last_length`.
        let mut last_packet: Option<i64> = None;
        let mut said = 0.0;
        let mut tainted = false;
        // Whether a picture came out with no presentation time and was
        // placed by its decode time: then where the pictures begin and end
        // is a guess a frame or two off, and no measure of the sound's step.
        let mut guessed = false;
        // The source picture before the one compared, and a re-encoded
        // picture under [`LIKE_DB`] waiting for the one after: see
        // [`LIKE_APART`]. Its grid, its dB, its time and its dB from the one
        // before.
        let mut before: Option<Grid> = None;
        // Where that pair stood, in the source and in the output's ticks.
        let mut stood: Option<(f64, i64)> = None;
        let mut doubt: Option<(Grid, f64, f64, Option<f64>)> = None;
        let judged = |doubt: (Grid, f64, f64, Option<f64>), after: Option<&Grid>, report: &mut Report| {
            let (out, db, at, earlier) = doubt;
            if !alike(db, earlier, after.and_then(|g| g.psnr(&out))) {
                report.unlike += 1;
                report.first_unlike.get_or_insert(at);
            }
        };
        // **A Theora output leaves out the pictures its encoder repeated.**
        // libtheora codes a picture it finds unchanged as an empty packet,
        // which the cut does not write into Matroska but adds to the picture
        // before, and writes into Ogg as a still ([`crate::cut`]); paired one
        // to one, the output was a picture short and every picture after
        // the first such one was held to the source picture after its own: a
        // correct `--keep 3-7` of a Theora `.ogv` read "59 written, 60
        // expected ... lowest 2.4 dB" MISMATCH. So, Theora only, a source
        // picture is taken as repeated into the output's picture before
        // where the output's step to the next picture is nearer the source's
        // step past it than to it, and it looks like that picture: the
        // source picture after it is the one compared. The source time and
        // output time of the last pair, the output's picture, and a source
        // picture read ahead.
        //
        // **Only a picture the cut re-encoded.** A copied packet is written
        // as it was read -- the demuxers hand over no empty one to copy --
        // so a copied picture missing from the output is one the cut lost,
        // whatever it looks like: in a slow fade the one before is well over
        // [`LIKE_DB`] from it, and a `.mkv` cut with one copied picture
        // taken out by hand read "203 written, 203 expected" OK.
        //
        // Into Matroska, which keeps each picture's own time, and into Ogg,
        // whose pictures are timed by their count but whose every frame has
        // a packet (see `stills` below), which makes the count the time.
        let theora = video
            .and_then(|i| ictx.stream(i))
            .is_some_and(|s| s.parameters().id() == ff::codec::Id::THEORA);
        // **An Ogg Theora output's stills are the picture before, held.** The
        // cut writes every frame of an `.ogv`'s timeline, and each frame a
        // picture is held over -- a recording's own hold, an encoder's
        // repeat, the hold at the end -- as a [`crate::cut::theora_still`],
        // which a decoder shows as the picture before again. Counted as
        // pictures, an ordinary `--keep 0-7` of a Theora `.ogv` read "210
        // written, 87 expected" MISMATCH. So they are not counted -- bar the
        // recording's own, copied (see `on_picture`) -- and only say how long
        // the picture before is up: the superblocks a still of this output
        // codes, where it is one.
        let ogg = ictx.format().name().split(',').any(|n| matches!(n.trim(), "ogg" | "ogv"));
        let stills = video.filter(|_| theora && ogg).and_then(|i| {
            let stream = ictx.stream(i)?;
            let params = stream.parameters();
            let extradata = unsafe {
                let p = params.as_ptr();
                if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
                    return None;
                }
                std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize)
            };
            crate::cut::theora_superblocks(extradata)
        });
        let is_still = |data: &[u8]| {
            stills.is_some_and(|sb| {
                crate::cut::theora_qis(data).is_some_and(|qis| data == crate::cut::theora_still(sb, &qis).as_slice())
            })
        };
        // The last still's time, which the last picture is up to.
        let mut still_last: Option<i64> = None;
        let repeats = theora
            && (stills.is_some() || ictx.format().name().split(',').any(|n| n.trim() == "matroska"));
        let mut paired: Option<(f64, f64)> = None;
        // Whether that pair is a range's opening picture held from before it
        // (see `Seen::opens_held`).
        let mut paired_held = false;
        let mut last_out: Option<Grid> = None;
        let mut ahead: Option<Seen> = None;
        // **And in Ogg only where a still holds that picture over them.**
        // The cut writes one for every frame a picture is held over there
        // (see `stills` above), and a picture the output has lost leaves a
        // gap in the granules and no still: taken in as a repeat wherever it
        // looked like the one before, an `.ogv` cut of a slow fade with one
        // re-encoded picture taken out by hand read "203 written, 203
        // expected" OK. Matroska has no such sign -- a repeat that comes
        // after the picture before has been written is left out, a gap like
        // any other -- and is read as before. Where the last picture is up
        // to, on the output's clock: a frame past it or its last still.
        let mut up_until: Option<f64> = None;
        let mut on_picture = |frame: &ff::frame::Video, report: &mut Report, still: bool| {
            // **A still is passed over -- unless the recording has it too.**
            // A copy of an `.ogv` this cut wrote holds that file's own stills,
            // each its own picture to the source side's decoder (the picture
            // before again, bit for bit), and copied as they are: passed over
            // here, a correct `--keep 0-7` of such a file, every packet the
            // recording's, read "87 written, 210 expected" MISMATCH. So a
            // still is the source's next picture where that one is copied,
            // repeats the picture before it bit for bit, and comes at the
            // still's own time; any other is a hold or a repeat of this
            // output's, passed over as before.
            if still {
                let peek = ahead.take().or_else(|| if report.compared { rx.recv().ok() } else { None });
                let out_at = frame.pts().map(|p| p as f64 * v_tb);
                let own = peek.as_ref().is_some_and(|s| {
                    s.copied
                        && s.same
                        && paired.zip(out_at).is_none_or(|((was_src, was_out), o)| {
                            ((o - was_out) - (s.t - was_src)).abs() < a_frame / 2.0
                        })
                });
                ahead = peek;
                if !own {
                    if let Some(o) = out_at {
                        up_until = Some(up_until.map_or(o + a_frame, |u: f64| u.max(o + a_frame)));
                    }
                    return;
                }
            }
            // The best guess where there is no presentation time: Matroska
            // holds VC-1 by its decode times alone, and every picture of one
            // comes out of the decoder without a pts.
            //
            // Nor where a program stream's go back: libavformat makes up those
            // that lie in one pack with another's (see `in_packs`).
            guessed |= frame.pts().is_none() || in_packs && shown.zip(frame.pts()).is_some_and(|(w, p)| p < w);
            let pts = frame.pts().or_else(|| frame.timestamp());
            let at = pts.map(|p| (p as f64 * v_tb - origin).max(0.0)).unwrap_or(0.0);
            // The time without a picture this one ends, as counted into `gone`.
            let mut counted = 0.0;
            let untold = in_packs && frame.pts().is_none();
            if let Some(p) = pts {
                first_pts = Some(first_pts.map_or(p, |f: i64| f.min(p)));
                last_pts = Some(last_pts.map_or(p, |l: i64| l.max(p)));
                if let Some(was) = shown.filter(|&w| p > w && !untold) {
                    let gap = (p - was) as f64 * v_tb - untimed_since as f64 * gap_frame;
                    if gap > 2.5 * gap_frame {
                        gone += gap - gap_frame;
                        counted = gap;
                    }
                }
                if !untold && shown.is_none_or(|w| p > w) {
                    shown = Some(p);
                    untimed_since = 0;
                }
            }
            untimed_since += u32::from(untold);
            report.produced += 1;
            let broken = damaged(frame);
            if broken {
                report.damaged += 1;
            }
            if report.compared {
                let mut next = ahead.take().or_else(|| rx.recv().ok());
                let out_at = frame.pts().map(|p| p as f64 * v_tb);
                if let (true, Some((was_src, was_out)), Some(out_at), Some(mut this)) =
                    (repeats, paired, out_at, next.take_if(|_| repeats && paired.is_some() && out_at.is_some()))
                {
                    let step_out = out_at - was_out;
                    let mut taken = 0usize;
                    loop {
                        let one = this.t - was_src;
                        if one <= 0.0 || step_out <= 0.0 {
                            break;
                        }
                        let Ok(after) = rx.recv() else { break };
                        let two = after.t - was_src;
                        let repeated = !this.copied
                            && (stills.is_none() || up_until.is_some_and(|u| was_out + one < u - a_frame / 2.0))
                            && two > one
                            && (step_out - two).abs() < (step_out - one).abs()
                            // **Nor where the step cannot tell them apart and
                            // where the output has the picture says it is this
                            // one.** A recording on a millisecond clock cut into
                            // `.ogv` has its pictures snapped onto Ogg's frames,
                            // each range on its own phase: the last picture of
                            // one range half a frame early, the first of the
                            // next on its own place, so the step between them
                            // came out a hair past the midpoint. `scr.mkv`, a
                            // screen recording, cut `--keep 1.517-6.483 --keep
                            // 9.1-13.3` into `.ogv` -- every picture written --
                            // had the second range's first picture taken for a
                            // repeat and read "47 written, 46 expected"
                            // MISMATCH. Into `.mkv` the same cut of a slide
                            // show, `slide64.mkv`, has the opening laid a whole
                            // frame after the last picture before it, exactly
                            // between the two, and read "125 written, 115
                            // expected" -- each range alone OK. So where the
                            // step is within a quarter frame of the midpoint,
                            // the picture is this one where it opens its range
                            // (re-encoded, so a key: never an encoder's repeat)
                            // or where the output has it nearer this one's
                            // place. Never taken for a repeat, a picture is
                            // only ever counted, so this cannot pass a lost one.
                            && !(((step_out - (one + two) / 2.0).abs() < a_frame / 4.0)
                                && (this.opens || (at - this.t).abs() < (at - after.t).abs()))
                            && last_out.as_ref().and_then(|g| g.psnr(&this.grid)).is_some_and(|db| db >= LIKE_DB)
                            // **Nor into a copied picture this one is not.** A
                            // copy comes out bit for bit, so where the picture
                            // after is copied the output's picture is it or
                            // it is not: an `.ogv` screen recording cut in four
                            // ranges, whose last range opens on one re-encoded
                            // picture after the range before was held a still
                            // longer, had that picture taken for a repeat and
                            // the copied key after it paired with the
                            // re-encoded one -- "144 written, 143 expected ...
                            // 21 of 21 copied frames differ" MISMATCH on a
                            // right cut (0.9.12 read it OK).
                            && (!after.copied || picture_hash(frame) == after.hash || nearer_after(&this, &after, frame))
                            // **Nor the first picture after a range's opening
                            // hold, of a recording stamped in frames.** The cut
                            // keeps such a range's pictures on their own frames
                            // and lays the held one at the range's start, so the
                            // step from it is out by up to a frame, not half of
                            // one: `scr.ogv`, a screen recording, cut `--keep
                            // 2.885-9.786 --keep 14.309-26.274 --keep
                            // 28.955-32.502 --keep 33.274-37.131` into `.ogv`,
                            // had the first picture after the third range's 3.4 s
                            // hold come 0.65 of a frame past where that step put
                            // it -- inside the hold's last still -- taken for a
                            // repeat, and read "144 written, 143 expected ... 21
                            // of 21 copied frames differ" MISMATCH on a right cut.
                            // Only where the output's picture comes less than a
                            // frame past this one's step: the picture after, if
                            // re-encoded, comes on its own frame or later, a
                            // whole frame or more past it. A repeat the encoder
                            // made of a re-encoded picture there (a sparse
                            // screen recording's tiny changes, held over by
                            // stills: "7 written, 7 expected") comes further on,
                            // and one that is the held picture bit for bit is
                            // taken anyway; so is one whose picture after is
                            // copied, which the line above has settled bit for
                            // bit (a near-still `.ogv` cut `--keep 3-7`, whose
                            // re-encoded head the encoder held over the next
                            // picture, read "59 written, 60 expected" without
                            // that).
                            && !(stills.is_some()
                                && paired_held
                                && taken == 0
                                && !this.same
                                && !after.copied
                                && step_out - one < 0.95 * a_frame);
                        if repeated {
                            this = after;
                            taken += 1;
                        } else {
                            ahead = Some(after);
                            break;
                        }
                    }
                    // **The time those repeats are up is no gap.** The
                    // picture before stands in for them, so the step to this
                    // one is as long as they are: counted as time with no
                    // picture, a near-still Theora `.ogv` cut in three ranges,
                    // whose re-encoded heads the encoder repeated for 0.3 to
                    // 0.47 s each, read "gaps: 1.467s with no picture"
                    // MISMATCH, every picture in place. Only what they leave.
                    if taken > 0 && counted > 0.0 {
                        gone -= counted - gap_frame;
                        let left = counted - gap_frame * (taken + 1) as f64;
                        if left > 1.5 * gap_frame {
                            gone += left;
                        }
                    }
                    next = Some(this);
                }
                if let Some(seen) = next {
                    if repeats {
                        paired = out_at.map(|o| (seen.t, o));
                        paired_held = seen.opens_held;
                        last_out = Some(Grid::of(frame));
                        up_until = out_at.map(|o| o + a_frame);
                    }
                    if let Some(d) = doubt.take() {
                        judged(d, Some(&seen.grid), report);
                    }
                    report.expected += 1;
                    if seen.damaged {
                        report.damaged_in_source += 1;
                    }
                    if let (Some((src, out)), Some(p)) = (stood, frame.pts()) {
                        if !in_packs && !seen.damaged && !broken && on_one_instant(seen.t - src, p - out, v_tb) {
                            report.doubled += 1;
                            report.first_doubled.get_or_insert(at);
                        }
                    }
                    stood = frame.pts().map(|p| (seen.t, p));
                    let same = seen.hash == picture_hash(frame);
                    // Where either decoder has had to conceal damage, what it
                    // makes of the pictures after it depends on what it had
                    // decoded before -- and the two sides decoded different
                    // things before a copy's first picture. Until the two
                    // agree again, a difference is the damage's, not the cut's.
                    if seen.damaged || broken {
                        tainted = true;
                    } else if same {
                        tainted = false;
                    }
                    if !same && tainted {
                        report.after_damage += 1;
                    }
                    // A copy decoded under another setup header, as near as
                    // that header brings it.
                    let near = seen.loose
                        && !same
                        && seen.grid.psnr(&Grid::of(frame)).is_some_and(|db| db >= LOOSE_DB);
                    if seen.copied {
                        if let Some(n) = report.planned_copy.as_mut() {
                            *n += 1;
                            if !same && !tainted && !near {
                                report.copy_misses += 1;
                                report.first_copy_miss.get_or_insert(at);
                                if !seen.edge {
                                    report.inner_misses += 1;
                                }
                            }
                        }
                    }
                    if same {
                        report.identical += 1;
                    } else if near {
                        report.loose += 1;
                        if let Some(db) = seen.grid.psnr(&Grid::of(frame)) {
                            report.loose_db = Some(report.loose_db.map_or(db, |w| w.min(db)));
                        }
                    } else if compare == Compare::Count {
                        report.reencoded += 1;
                    } else {
                        report.reencoded += 1;
                        let out = Grid::of(frame);
                        match seen.grid.psnr(&out) {
                            Some(db) => {
                                report.worst_db = Some(report.worst_db.map_or(db, |w| w.min(db)));
                                if db < LIKE_DB && !tainted {
                                    let earlier = before.as_ref().and_then(|g| g.psnr(&out));
                                    doubt = Some((out, db, at, earlier));
                                }
                            }
                            None => report.unmatched_size += 1,
                        }
                    }
                    before = Some(seen.grid);
                }
            }
            let f = report.produced as f64 / estimate;
            if let Some(t) = told.as_mut() {
                if f - said >= 0.002 {
                    said = f;
                    t(f.min(1.0));
                }
            }
        };

        // The output's pictures in the order they are shown over a hole it
        // was given with the recording, as the source side has them. By the
        // recordings' own frame: the output's average is stretched by the
        // hole itself, and beside a hole of four seconds a second one of a
        // few pictures was put right on the source side alone.
        let codec = video.and_then(|i| ictx.stream(i)).map_or(ff::codec::Id::None, |s| s.parameters().id());
        let frame_of = |p: &Piece| p.src.video.frame_duration();
        let least = pieces.iter().map(frame_of).filter(|f| f.is_finite() && *f > 0.0).fold(a_frame, f64::min);
        // Nor by times libavformat made up, a P picture's of MPEG-4 Part 2 in
        // a program stream behind the B picture before it: right cuts were "23
        // frame(s) do not match the source's" MISMATCH.
        let made_up = in_packs && codec == ff::codec::Id::MPEG4;
        let codec = if decoding_times || made_up { ff::codec::Id::None } else { codec };
        let mut order = crate::preview::ShownOrder::new(codec, least);
        let mut packets = match &untimed {
            Some(u) => u.paired(ictx.read_packets(), video.unwrap_or(usize::MAX)),
            None => crate::cut::poc_seam::Paired::new(ictx.read_packets(), usize::MAX, false),
        };
        while let Some((stream, mut packet, doubted)) = packets.read() {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let i = stream.index();
            if Some(i) == video {
                let Some(dec) = decoder.as_mut() else { continue };
                if let Some(u) = untimed.as_mut() {
                    u.place(&mut packet, doubted);
                }
                last_packet = last_packet.max(packet.pts());
                // Decoded all the same, which shows the picture before again
                // and changes nothing a decoder keeps, so that `on_picture`
                // can pair it with a still of the recording's own.
                let still = packet.data().is_some_and(is_still);
                if still {
                    if let Some(p) = packet.pts() {
                        still_last = Some(still_last.map_or(p, |l: i64| l.max(p)));
                    }
                }
                if dec.send_packet(&packet).is_err() {
                    // A packet the decoder turns away. Where the pictures are
                    // lined up, a picture it cost is one the count is short
                    // of -- and the source side's decoder turns away the same
                    // packet of a recording damaged there, which is not
                    // counted as damage on that side either. Counted here only
                    // where nothing else would notice.
                    if !report.compared && !still {
                        report.damaged += 1;
                    }
                    continue;
                }
                while dec.receive_frame(&mut frame).is_ok() {
                    let from_still = still && frame.pts() == packet.pts();
                    let mut take = |_: f64, frame: &ff::frame::Video| {
                        on_picture(frame, &mut report, from_still);
                        true
                    };
                    match frame.pts().or_else(|| frame.timestamp()) {
                        Some(p) => order.push(p as f64 * v_tb, &frame, &mut take),
                        None => order.finish(&mut take) && take(0.0, &frame),
                    };
                }
            } else if let Some(k) = sounds.iter().position(|s| s.0 == i) {
                let s = &mut sounds[k];
                s.2 += 1;
                let tb = f64::from(stream.time_base());
                let stated = packet.duration().max(0) as f64 * tb;
                if let Some(p) = packet.pts() {
                    let at = p as f64 * tb - origin;
                    begins[k] = Some(begins[k].map_or(at, |b: f64| b.min(at)));
                    let (up, was) = &mut rising[k];
                    *up &= was.is_none_or(|w| p > w || p == w && !avi_out);
                    *was = Some(p);
                }
                // What this packet holds, by its samples; `None` where
                // nothing decodes it.
                let held = match s.1.as_mut() {
                    Some(dec) => {
                        if dec.send_packet(&packet).is_err() {
                            None
                        } else {
                            let mut held = 0.0;
                            while dec.receive_frame(&mut sound).is_ok() {
                                if sound.rate() > 0 {
                                    held += sound.samples() as f64 / f64::from(sound.rate());
                                }
                            }
                            Some(held)
                        }
                    }
                    None => None,
                };
                // Where it ends: see `mp4_out`.
                if let Some(p) = packet.pts() {
                    let holds = held.unwrap_or(0.0);
                    let blocks = stream.parameters().id() == ff::codec::Id::VORBIS;
                    let own = own_out[k]
                        .as_mut()
                        .and_then(|l| l.own(&packet))
                        .filter(|&o| before_a_hole(stated, o, tb, blocks));
                    // The dropout [`take_audio`](crate::cut) sees, by the rule
                    // it sees it with. Taken for one only past four times
                    // what the packet holds, an HE-AAC `.mp4` cut ending
                    // before a hole of three frames was "0.123s behind the
                    // pictures" OFF. Four still for the codecs whose packets
                    // are not all of one length, asked above.
                    let before = lengths_out[k];
                    lengths_out[k].saw(stated);
                    let dropout = if !mp4_out || holds <= 0.0 {
                        None
                    } else if own_out[k].is_some() {
                        (stated > 4.0 * holds).then_some(holds)
                    } else {
                        before.frame_before_a_hole(stated, holds)
                    };
                    let end = if let Some(own) = own {
                        p as f64 * tb - origin + own
                    } else if let Some(one) = dropout {
                        p as f64 * tb - origin + one
                    } else if stated <= 0.0 {
                        // **A packet that states no length ends where its
                        // samples do**: ALAC in Matroska states none, and its
                        // last frame, 85 ms, was not counted -- a correct cut
                        // of three ranges was "0.092s ahead of the pictures"
                        // OFF.
                        p as f64 * tb - origin + holds
                    } else {
                        (p + packet.duration().max(0)) as f64 * tb - origin
                    };
                    s.4 = Some(s.4.map_or(end, |e: f64| e.max(end)));
                } else if let (Some(e), Some(held)) = (s.4, held) {
                    // **A frame with no time of its own follows the one
                    // before it.** A track that begins some seconds into a
                    // disc's clip is not described by the time the file is
                    // opened, and libavformat then stamps the first frame of
                    // each PES packet alone: a right cut whose sound comes in
                    // at 3.1 s was "0.127s ahead of the pictures" OFF, its end
                    // taken six frames early.
                    s.4 = Some(e + held);
                }
                if let Some(held) = held {
                    s.3 += held;
                    // **By what it holds, not by the length it states**: an
                    // `.mp4` states the packet before a hole in the sound as
                    // long as the hole, whatever the codec. An Opus or FLAC
                    // `.mp4` cut across a 2 s hole had its slack made 2.1 s,
                    // and a copy of it with the sound laid 0.1 s late or early
                    // was called OK.
                    if packeted[k] {
                        longest[k] = longest[k].max(held);
                    }
                }
            }
        }
        // A read that gave up at errors -- a share that went away -- is not
        // a file that is short of pictures: counted as one, the check said a
        // cut it never read to the end had lost them. Said as what it is,
        // once the source side has been let finish below.
        unread = packets.inner().finished().err();
        drop(packets);
        if let Some(dec) = decoder.as_mut() {
            let _ = dec.send_eof();
            let mut take = |_: f64, frame: &ff::frame::Video| {
                on_picture(frame, &mut report, false);
                true
            };
            while dec.receive_frame(&mut frame).is_ok() {
                match frame.pts().or_else(|| frame.timestamp()) {
                    Some(p) => order.push(p as f64 * v_tb, &frame, &mut take),
                    None => order.finish(&mut take) && take(0.0, &frame),
                };
            }
            order.finish(&mut take);
        }
        for s in sounds.iter_mut() {
            let Some(dec) = s.1.as_mut() else { continue };
            let _ = dec.send_eof();
            while dec.receive_frame(&mut sound).is_ok() {
                if sound.rate() > 0 {
                    s.3 += sound.samples() as f64 / f64::from(sound.rate());
                }
            }
        }
        // The last re-encoded picture in doubt has no picture after it.
        if let Some(d) = doubt.take() {
            judged(d, None, &mut report);
        }
        // Whatever the source still has queued is pictures the output does
        // not have. Counted, which also lets the source side finish -- but
        // not after an output that could not be read to its end: the count
        // is not going to be reported, and draining decoded the rest of
        // every range of the source before saying so.
        if report.compared && !stop.load(Ordering::Relaxed) && unread.is_none() {
            // Those a Theora output repeated into its last picture (see
            // `repeats`) first, as long as they look like it and were
            // re-encoded, and as long as the last picture is still up where
            // they come: a repeat stretches the picture before it in
            // Matroska (its track's end says how far) and is a still in Ogg.
            // A Theora `.mkv` whose last two re-encoded pictures were taken
            // off by hand, its length 67 ms short and inside the slack, read
            // "202 written, 202 expected" OK.
            let up_to = if stills.is_some() {
                last_pts.max(still_last).map(|l| l as f64 * v_tb + a_frame)
            } else {
                track_end(&ictx, video)
            };
            let mut tail = repeats;
            for seen in ahead.take().into_iter().chain(std::iter::from_fn(|| rx.recv().ok())) {
                tail &= !seen.copied
                    && paired.zip(up_to).is_none_or(|((was_src, was_out), end)| {
                        seen.t - was_src < end - was_out - a_frame / 2.0
                    })
                    && last_out.as_ref().and_then(|g| g.psnr(&seen.grid)).is_some_and(|db| db >= LIKE_DB);
                if tail {
                    continue;
                }
                report.expected += 1;
                if seen.damaged {
                    report.damaged_in_source += 1;
                }
            }
        } else {
            drop(rx);
        }
        // The stills after the last picture hold it up to the last of them.
        if let (Some(s), Some(l)) = (still_last, last_pts) {
            last_pts = Some(l.max(s));
        }
        // How long the last picture is up: a frame of the average, unless
        // the track says it holds it well past that -- a variable-rate cut
        // ending on a still, whose last picture is written up to where the
        // range ends (see `Writer::ends` in `cut.rs`), which with sound
        // beside it was said to be laid seconds past the pictures. Taken
        // only past half a frame more, so that a constant-rate output reads
        // as it always has.
        //
        // **And on a variable recording, wherever the track says.** There a
        // frame of the average is no measure of the last picture in the
        // other direction either: a screen recording that holds its pictures
        // for seconds averages a picture a second, and a range ending just
        // after one of the pictures that come while the screen moves ends
        // that picture 40 ms on. Counted a whole frame of the average past
        // it, the pictures of a faithful .mp4 cut ran 1.1 s longer than they
        // do and its sound was called OFF.
        //
        // **Nor on pictures that come far slower than the last recording's
        // rate**, for the same reason: a 30 fps recording of a dozen pictures,
        // too few for its holds to call it a variable one, whose last came at
        // 40 s of 60 s of sound, averaged 5.6 s a picture, and a right cut of
        // it was called "5.592s ahead of the pictures" OFF. And a 25 fps one
        // with 2.8 s of its pictures lost, two pieces of 5 s in all, averaged
        // 0.093 s and was "0.059s ahead". What the track says where that is
        // more (an `.mp4` counts its length on the decoding clock, which may
        // end in front of the last picture), or a frame of the recording's.
        let sparse = pieces
            .last()
            .map(|p| p.src.video.frame_rate)
            .filter(|&rate| shaped_alike && rate.is_finite() && rate * a_frame > SPARSE);
        let last_length = match (last_pts, track_end(&ictx, video)) {
            (Some(l), Some(end)) => {
                let held = end - l as f64 * v_tb;
                if held > a_frame * 1.5 || (varies && held > 0.0 && held.is_finite()) {
                    held
                } else {
                    sparse.map_or(a_frame, |rate| if held.is_finite() { held.max(1.0 / rate) } else { a_frame })
                }
            }
            // **Nor, where nothing states an end, the average either.** A
            // transport stream gives its pictures no lengths, and a frame of
            // a screen recording's average is most of a second: a range that
            // ends just after a picture of the screen moving was called a
            // second longer than its sound. The closest the last piece's
            // pictures come is the least it can be up for, which is all the
            // file says; a range ending in a hold, whose last picture a
            // stream of this kind does not hold to the end, still reads as
            // short of its sound.
            //
            // **And past the last picture that decodes, up to the last packet**,
            // which a recording that breaks off in the middle of a picture ends
            // on, copied with the rest: what it holds is counted by its packets
            // (see [`held_in`]), and a right `.m2ts` cut to the end of one was
            // "0.083s behind the pictures" OFF.
            (Some(l), None) => {
                let one = match pieces.last().map(|p| &p.src.video) {
                    Some(v) if v.variable_rate && v.least_gap() > 0.0 => v.least_gap().min(a_frame),
                    _ => sparse.map_or(a_frame, |rate| 1.0 / rate),
                };
                one + broken_off(last_packet.map_or(0.0, |p| (p - l) as f64 * v_tb), one)
            }
            _ => a_frame,
        };
        report.seconds = if report.pictures {
            match (first_pts, last_pts) {
                (Some(f), Some(l)) => (l - f) as f64 * v_tb + last_length,
                _ => 0.0,
            }
        } else {
            kept
        };
        // Where the last picture stops being shown, on the clock the sound's
        // ends are taken on above.
        pictures_end = last_pts.filter(|_| report.pictures).map(|l| {
            l as f64 * v_tb - origin + last_length
        });
        pictures_begin = first_pts.filter(|_| report.pictures && !guessed).map(|f| f as f64 * v_tb - origin);
        source_side.join().map_err(|_| anyhow!("the source side of the check stopped"))??;
        measuring.join().map_err(|_| anyhow!("the source side of the check stopped"))
    })?;

    if stop.load(Ordering::Relaxed) {
        return Err(anyhow!("stopped"));
    }
    if let Some(e) = unread {
        return Err(anyhow!("reading {output} back: {e}"));
    }

    // What the pictures and each track should come to, from the sources'
    // own packets where every one of them could be read.
    let mut held: Option<Vec<Held>> = measured.into_iter().collect::<Option<Vec<_>>>().filter(|h| !h.is_empty());
    // **A last recording written afresh in the master's shape** whose sound
    // outlasts its pictures: the cut holds its last picture to the end of the
    // sound, where a copied one stops on it and the sound runs on. A join
    // ending on 10 s of 120 fps pictures under 14 s of sound was called
    // "18.418s of pictures, 14.371s in the source MISMATCH" with every
    // picture and all of the sound in place. Which recording the others were
    // written to is not told here; the output's own length says whether the
    // picture was held.
    if let Some(h) = held.as_mut().filter(|_| report.pictures && !shaped_alike) {
        let drawn = h.iter().map(|h| h.pictures - h.ahead).sum::<f64>() - crossed(heard, after);
        if let Some(l) = h.last_mut().filter(|l| held_on(report.seconds, drawn, l.outlasted)) {
            l.hold_on();
        }
    }
    if let Some(held) = &held {
        let pictures = held.iter().map(|h| h.pictures).sum::<f64>() - crossed(heard, after);
        let ranges: usize = held.iter().map(|h| h.ranges).sum();
        let last_held = held.last().map_or(0.0, |h| h.last_held);
        // **Not the pictures in front of a recording's first entry point**,
        // which no cut with pictures keeps (see [`Held::ahead`]): a
        // broadcast whose first entry point came 0.77 s after its first
        // picture, cut from its head, was called "19.052s of pictures,
        // 19.820s in the source MISMATCH" with every picture of the range
        // there. Its sound alone starts there as well (see below).
        let drawn = pictures - held.iter().map(|h| h.ahead).sum::<f64>();
        // A join that crosses by a transition, read without being told the
        // crossings, cannot say how much of the pieces an overlap took: held
        // only to running no longer than they do, and to leaving no stretch
        // of them out.
        let crossings_untold = after.is_empty() && compare == Compare::Nothing && pieces.len() > 1;
        report.kept = Some(Kept {
            from: if crossings_untold { 0.0 } else { (drawn - last_held).max(0.0) },
            to: drawn,
            // Half a second, as the sound is given, and a frame at each
            // range for where a picture's edge falls.
            slack: SOUND_SLACK + a_frame * ranges as f64,
            holes: (!varies).then(|| (gone, held.iter().map(|h| h.holes).sum())),
        });
        // A file of sound alone is held to the pictures it was cut on, each
        // recording's from its first entry point, where the file of sound
        // alone starts it as the cut with pictures does: the first one's by
        // `primed_from`, a recording joined on by `joined_lead` (both in
        // [`crate::sound`]). Held to the pictures in front of that, a
        // broadcast joined onto another from its head -- 0.77 s of pictures
        // before its first entry point -- was called "518.123s against
        // 519.786s OFF", and so was every broadcast cut from its head once
        // its sound alone no longer kept the sound in front of the pictures
        // ("19.086s against 19.786s").
        if !report.pictures {
            report.seconds = drawn.max(0.0);
        }
    }
    // Otherwise worked out from the ranges, as far as the files' ends and a
    // recorder's seams say.
    let mut sound_short = 0.0;
    let mut seam_short: Vec<Vec<f64>> = Vec::new();
    let mut own_short: Vec<Vec<f64>> = Vec::new();
    if held.is_none() {
        // How much of that the recordings' own sound does not cover. See
        // [`Report::sound_short`].
        //
        // And what each track lacks at a recorder's seams inside the ranges,
        // per piece, by the track's place among that piece's own. See
        // [`seam_missing`].
        //
        // And what each track lacks where it starts or stops inside a range,
        // the same way. See [`track_ends`].
        for p in heard {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let (missing, span) = sound_missing(p, &within);
            sound_short += missing;
            seam_short.push(seam_missing(p, span));
            own_short.push(track_ends(p, span, stop));
        }
        report.sound_short = sound_short;
    }
    {
        // Each track's place among the master's, for [`Sound::short`]:
        // counted over the tracks that had packets of their own, since the
        // AC-3 a TrueHD track is wrapped around is declared as a stream of
        // its own and is no track of the master's.
        let mut place = 0usize;
        // Whether the output's tracks can be taken for a piece's own by
        // place: told so, or every one of the piece's tracks is here. Where
        // one was left out and nobody said which, a seam's hole is held to
        // the track that lacks the most -- the head and the tail are held to
        // all of them that way too.
        let written = sounds.iter().filter(|s| s.2 > 0).count();
        let with_pictures = report.pictures;
        // Whether a crossing takes sound out of the join, or may.
        let crossings = crossed(heard, after) > 0.0 || (after.is_empty() && compare == Compare::Nothing && pieces.len() > 1);
        // **The last picture held to the end of the last range**, which the
        // output's pictures need not say they are (see [`Held::last_held`]):
        // what of it the output's own length does not show is time the sound
        // rightly runs, and is laid, past them. A slide show read at 25 a
        // second, cut `--keep 3-50 --keep 60-120` into `.mkv`, ends on a
        // slide up from 107 s to 120 s that the file gives 40 ms, and its
        // sound, every frame in place, was called "laid 12.939s past the
        // last picture" OFF. As the pictures' own length is allowed for it.
        // Only past what the sound is given anyway, so that an ordinary
        // cut, whose last picture a `.ts` gives a frame, reads as it did.
        let unheld = match (&held, report.kept) {
            (Some(h), Some(k)) if with_pictures => {
                (k.to - report.seconds).clamp(0.0, h.last().map_or(0.0, |h| h.last_held))
            }
            _ => 0.0,
        };
        let unheld = if unheld > SOUND_SLACK { unheld } else { 0.0 };
        // **A file of sound alone keeps sound in front of a recording's first
        // entry point** (see [`Held::lead`]), each recording of a join its
        // own: as long as the pictures after it and that. Allowed for as
        // sound it may run on with, a second lost anywhere in the file passed
        // wherever a second or more was kept there. It holds one track, in
        // the first place; where which of a recording's tracks that is cannot
        // be told, it is held to the least any of them keeps there. Allowed
        // the whole of those stretches (`lead_told`): a re-encoded file
        // (`.wav`) lays silence where a track starts part-way into one.
        // See [`in_front`].
        let (mut lead_told, mut late) = (0.0, 0.0);
        if let (false, Some(held)) = (with_pictures, &held) {
            let at = places.and_then(|p| p.first().copied()).unwrap_or(0);
            let told: Vec<bool> = heard.iter().map(|p| places.is_some() || written >= p.src.audios.len()).collect();
            let (kept, room) = in_front(held, &told, at);
            report.seconds += kept;
            lead_told = room;
            // And the silence it is given where its sound starts late.
            if told.iter().all(|&t| t) {
                if let Some(gap) = sounds.iter().find(|s| s.2 > 0).and_then(|s| silence_first(output, s.0)) {
                    late = (late_start(held, at) - gap).max(0.0);
                }
            }
        }
        report.sounds = sounds
            .iter()
            .enumerate()
            .map(|(k, s)| {
                let at = places.map_or(place, |p| p.get(place).copied().unwrap_or(place));
                let order = place;
                if s.2 > 0 {
                    place += 1;
                }
                // **A track that opens and yields nothing** is not one that
                // cannot be measured: it had packets, a decoder took them,
                // and not a sample came of them.
                //
                // **Nor is a file of sound alone with not one packet in any
                // of its tracks**: there is nothing in it, which is nought
                // seconds of sound, not a track nothing here can decode. A
                // slide show's `--sound-only --keep 3-50 -o s.m4a` that wrote
                // an AAC track with no frame was called "verify: OK".
                let empty = !with_pictures && written == 0 && kept > SOUND_SLACK;
                let measured = s.3 > 0.0 || (s.2 > 0 && s.1.is_some()) || empty;
                // Its seconds against the pictures, where the sources were
                // read: what each piece holds of the track where its
                // pictures are kept. A piece whose recording has no track in
                // this place holds none of it.
                if let Some(held) = &held {
                    let pictures: f64 = held.iter().map(|h| h.pictures).sum();
                    // With what it lacks in front of a first entry point,
                    // which the output starts after (see
                    // [`Held::ahead_lacks`]).
                    let sound: f64 = heard
                        .iter()
                        .zip(held)
                        .map(|(p, h)| {
                            let n = p.src.audios.len();
                            let with = |(x, lacks): (&f64, &f64)| x + lacks;
                            if places.is_some() || written >= n {
                                // A piece with no track in this place keeps
                                // none of it, and none ahead either.
                                return h.sound.iter().zip(&h.ahead_lacks).nth(at).map_or(h.ahead, with);
                            }
                            // Which of the recording's tracks this is cannot
                            // be told from its place (one was left out and
                            // nobody said which): one of those it can be by
                            // order, the one whose length it comes closest to.
                            let room = n.saturating_sub(written);
                            closest(h, order, room, s.3, !with_pictures)
                                .and_then(|k| h.sound.iter().zip(&h.ahead_lacks).nth(k))
                                .map_or(h.ahead, with)
                        })
                        .sum();
                    // What the last piece's recording runs on for past its
                    // last picture, as this track's own.
                    let over = heard.last().zip(held.last()).map_or(0.0, |(p, h)| {
                        if places.is_some() || written >= p.src.audios.len() {
                            h.over.get(at).copied().unwrap_or(0.0)
                        } else {
                            h.over.iter().skip(order).take(p.src.audios.len().saturating_sub(written) + 1).copied().fold(0.0, f64::max)
                        }
                    });
                    // Out of step, by where its ends are laid: see
                    // [`Sound::step`]. Only where the output's tracks can be
                    // told for the recordings' own.
                    let own = |p: &Piece| places.is_some() || written >= p.src.audios.len();
                    // What of that the output's own pictures do not show, and
                    // its sound has to run on for: see [`Sound::short`].
                    let on = match (report.kept, heard.last()) {
                        (Some(k), Some(p)) if own(p) && !crossings => {
                            over + if with_pictures { k.to - report.seconds } else { 0.0 }
                        }
                        _ => 0.0,
                    };
                    let on = if on > SOUND_SLACK / 2.0 { on } else { 0.0 };
                    let over = over
                        + if with_pictures { unheld } else { lead_told }
                        + filled.get(k).copied().unwrap_or(0.0);
                    // The recordings' own packets as well: see [`Held::grain`].
                    let grain = [held.first(), held.last()]
                        .into_iter()
                        .flatten()
                        .filter(|_| packeted.get(k).copied().unwrap_or(false))
                        .filter_map(|h| h.grain.get(at).copied())
                        .fold(0.0, f64::max);
                    let slack = STEP_SLACK
                        .max(1.5 * frames.get(k).copied().unwrap_or(0.0))
                        .max(longest.get(k).copied().unwrap_or(0.0) * if opus.get(k) == Some(&true) { 1.5 } else { 1.0 })
                        .max(grain);
                    let short = (pictures - sound - late).max(0.0);
                    // Only in an `.avi`, whose clock is a count of what was
                    // written: everywhere else a hole keeps its time, and
                    // the end of the sound is where the recording has it. The
                    // allowance there let a cut of a recording with 0.45 s
                    // of its sound lost pass with the last 0.2 s missing, or
                    // all of it 0.2 s early.
                    let elsewhere = if avi_out && unbroken.get(k) != Some(&true) { short } else { 0.0 };
                    let timed = rising.get(k).is_some_and(|r| r.0);
                    let head = heard.first().zip(held.first()).filter(|(p, _)| timed && own(p)).and_then(|(_, h)| {
                        let (lo, hi) = h.head.get(at).copied().flatten()?;
                        let lead = begins[k]? - pictures_begin?;
                        let wait = h.syncs.get(at).copied().unwrap_or(0.0);
                        if lead > hi + slack + wait {
                            Some(lead - hi)
                        } else if lead < lo - slack {
                            Some(lead - lo)
                        } else if lead < hi - slack
                            && h.opens_late.get(at).copied().unwrap_or(false)
                            && !crossings
                            && !silence_holds(s.3 - sound, hi - lead)
                        {
                            Some(lead - hi)
                        } else {
                            None
                        }
                    });
                    // The tail by the last picture's end, which says nothing
                    // where the pictures vary (see `last_length`). Early by
                    // what the track lacks elsewhere is allowed, as its
                    // length is.
                    //
                    // **But in an `.avi`**, which starts every track at nought
                    // and so says nothing at the head: its pictures lie on a
                    // grid of its own, a frame of the recording's more is
                    // given, and a hold it does not show is `last_held` below
                    // (nor does it say how long its last picture is: a right
                    // cut was "0.055s behind"). ffmpeg leaves one
                    // frame empty after the first picture where MP3 lies
                    // beside it, which makes the recording a varying one, and
                    // a cut of it with the sound 0.4 s early was called OK.
                    let slack_there = if varies {
                        let rate = heard.last().map_or(0.0, |p| p.src.video.frame_rate);
                        slack + a_frame.max(if rate > 0.0 { 1.0 / rate } else { 0.0 })
                    } else {
                        slack
                    };
                    let tail = || {
                        let (_, h) =
                            heard.last().zip(held.last()).filter(|(p, _)| timed && own(p) && (!varies || avi_out))?;
                        let e = h.tail.get(at).copied().flatten()?;
                        let elsewhere = before_the_end(elsewhere, e);
                        pictures_begin?;
                        let lag = s.4? - pictures_end?;
                        // **Late by as much as the recording holds its last
                        // picture past a frame**, which the output need not
                        // say: a `.ts` states no length for its last picture,
                        // taken as a frame, where the recording's is up to the
                        // range's end. A broadcast cut to the end of its
                        // file, whose last two pictures lie 0.133 s apart, was
                        // called "0.096s behind the pictures" with every
                        // packet of both tracks in the recording's own place.
                        let half = longest.get(k).filter(|_| rounded.get(k) == Some(&true)).map_or(0.0, |l| l / 2.0);
                        let up = e + h.last_held;
                        if lag > up + slack_there + half {
                            Some(lag - up)
                        } else if lag < e - elsewhere - h.rest - slack_there {
                            Some(lag - e + elsewhere + h.rest)
                        } else {
                            None
                        }
                    };
                    // **Sound an `.avi` times shorter than it is**: its AC-3
                    // and AAC were once written at a byte rate they do not
                    // have, 12.4 s of it stamped over the first 2.5 s, five
                    // packets to a time, and called OK.
                    let squeezed = || {
                        if !avi_out || timed {
                            return None;
                        }
                        Some(s.4? - begins[k]? - s.3).filter(|&d| d < -SOUND_SLACK)
                    };
                    let step = head.or_else(tail).or_else(squeezed);
                    return Sound {
                        index: s.0,
                        seconds: s.3,
                        measured,
                        over,
                        step,
                        short: short - on,
                        past: match (s.4, pictures_end) {
                            (Some(e), Some(p)) => (e - p).max(0.0),
                            _ => 0.0,
                        },
                    };
                }
                // A recording with no sound at all is in `sound_short`
                // already.
                let gap: f64 = heard
                    .iter()
                    .filter(|p| !p.src.audios.is_empty() && p.src.audios.len() <= at)
                    .flat_map(|p| p.ranges.iter().map(move |r| within(p, r)))
                    .sum();
                let seams: f64 = heard
                    .iter()
                    .zip(&seam_short)
                    .map(|(p, holes)| {
                        if places.is_some() || written >= p.src.audios.len() {
                            holes.get(at).copied().unwrap_or(0.0)
                        } else {
                            holes.iter().fold(0.0, |m: f64, &h| m.max(h))
                        }
                    })
                    .sum();
                // Not the most any track lacks where the output's tracks
                // cannot be told apart: a track that stops half way through
                // the recording is a long stretch, and one left out of the
                // cut would have had it allowed to every track kept. Only
                // what all of them lack, then.
                let own: f64 = heard
                    .iter()
                    .zip(&own_short)
                    .map(|(p, lacks)| {
                        if places.is_some() || written >= p.src.audios.len() {
                            lacks.get(at).copied().unwrap_or(0.0)
                        } else {
                            lacks.iter().copied().reduce(f64::min).unwrap_or(0.0)
                        }
                    })
                    .sum();
                Sound {
                    index: s.0,
                    seconds: s.3,
                    measured,
                    over: 0.0,
                    step: None,
                    short: sound_short + gap + seams + own,
                    // Only against pictures there are: a file of sound alone
                    // has its length and nothing to be laid against.
                    past: match (s.4, pictures_end) {
                        (Some(e), Some(p)) => (e - p).max(0.0),
                        _ => 0.0,
                    },
                }
            })
            .collect();
    }
    // **A file of sound alone with no sound in it at all** -- not one
    // track -- is nought seconds of what was asked for, and is said as a
    // track that runs that long. A slide show's `--sound-only --keep 3-50 -o
    // s.m4a` that wrote a 257-byte file with no stream in it was called
    // "verify: OK".
    if !report.pictures && report.sounds.is_empty() && kept > SOUND_SLACK && !stop.load(Ordering::Relaxed) {
        report.sounds.push(Sound { index: 0, seconds: 0.0, measured: true, short: 0.0, past: 0.0, over: 0.0, step: None });
    }
    if let Some(t) = told.as_mut() {
        t(1.0);
    }
    Ok(report)
}

/// What one piece's ranges hold in its recording, read off the recording's
/// own packets rather than worked out from how long the ranges are.
///
/// **The source itself is the reference.** The ranges' length says nothing
/// about a hole in a recording's sound -- a 4K recorder's title whose track
/// pauses mid-range, a track that ends part-way through a programme -- nor
/// about a track that vanishes from a range it should run through; and the
/// plans' ends are the planner's own, so a plan that dropped pictures along
/// with the index it was made from was held to what it had dropped. Here the
/// pictures each range holds are taken from where they begin and end in the
/// file, and each track's sound from the packets of it there.
struct Held {
    /// Seconds of pictures: in each range, from the first picture to where
    /// the last stops being shown.
    pictures: f64,
    /// How much of that is the last range's last picture held past a frame:
    /// a transport stream gives its pictures no length, and a variable
    /// recording's last picture, held to the range's end in an MP4, is a
    /// frame long in one. See [`Kept`].
    last_held: f64,
    /// Time inside the ranges with no picture: see [`holes`].
    holes: f64,
    /// Seconds of each track, by its place in [`Source::audios`], within the
    /// pictures' stretch of each range.
    sound: Vec<f64>,
    /// How many ranges held a picture.
    ranges: usize,
    /// Seconds of each track past the last picture in the last range, where
    /// the recording's sound outlasts its pictures and the range keeps some
    /// of what it runs on for: see [`Sound::over`].
    over: Vec<f64>,
    /// How far the last range runs on past the recording's last picture,
    /// where [`Held::over`] is asked. See [`Held::hold_on`].
    outlasted: f64,
    /// How much longer the last range's last picture is up than was counted,
    /// where its sound stops inside it. See [`rest_of_the_last`].
    rest: f64,
    /// Where each track's sound begins against the first picture of the
    /// first range that holds one: the earliest the cut may lay it (sound
    /// from where the range opens, ahead of a picture that comes later) and
    /// the latest (where the recording's sound reaches the first picture),
    /// both from the picture. `None` where the range has none of it.
    head: Vec<Option<(f64, f64)>>,
    /// Whether the track has no sound yet where that range opens, nor just
    /// before it: a cut lays it from where it begins, or with silence in
    /// front of it. See [`silence_holds`].
    opens_late: Vec<bool>,
    /// Where each track's sound ends against the end of the last range's
    /// pictures. `None` where the range has none of it.
    tail: Vec<Option<f64>>,
    /// The longest packet read of each track of linear PCM, nought for any
    /// other: the step the cut lays a copy of it on. **An output may hand the
    /// same sound back in shorter packets**: it comes back from a `.mov` 21 ms
    /// at a time whatever it was copied from, and of 20 correct cuts of a
    /// PCM `.mkv` (85 ms a packet) into `.mov` 11 were called "0.053s" to
    /// "0.082s behind the pictures" OFF. Into `.mkv` they were OK.
    grain: Vec<f64>,
    /// The longest stretch between two sync points of each track of TrueHD or
    /// MLP, nought for any other. **The cut opens such a track on one** (always
    /// in an MP4, and at every seam), so its sound begins up to that much
    /// after the pictures: a disc whose sync points lie 0.107 s apart had
    /// right `.mp4` cuts called "0.090s behind the pictures" OFF.
    syncs: Vec<f64>,
    /// Seconds of [`Held::pictures`] in front of the recording's first entry
    /// point, which a range from its head holds and no cut with pictures can
    /// keep: nothing decodes them, and the cut opens on that entry point
    /// ([`crate::plan`]). Nor does the file of sound alone, which starts
    /// the range on that entry point too (`primed_from` in [`crate::sound`]).
    ahead: f64,
    /// Seconds of each track the file of sound alone keeps in front of the
    /// recording's first entry point, where the cut with pictures keeps
    /// nothing: in a range wholly in front of it, and in any but the first
    /// that runs up to it. The first range, where it reaches the entry point,
    /// starts on it (`primed_from`), and adds nothing here.
    lead: Vec<f64>,
    /// How long those stretches are, sound in them or not.
    lead_room: f64,
    /// Seconds of [`Held::ahead`] each track has no sound for: not the
    /// output's to run short by, which starts after them.
    ahead_lacks: Vec<f64>,
    /// Seconds of the pictures, from the first entry point on, before each
    /// track's first sound in the ranges, and whether there is any. See
    /// [`late_start`].
    late: Vec<(f64, bool)>,
}

impl Held {
    /// The last picture held on over what the range runs past it: pictures'
    /// time, and the sound there theirs.
    fn hold_on(&mut self) {
        let on = std::mem::take(&mut self.outlasted);
        self.pictures += on;
        for (sound, over) in self.sound.iter_mut().zip(&mut self.over) {
            *sound += std::mem::take(over);
        }
        for tail in self.tail.iter_mut().flatten() {
            *tail -= on;
        }
    }
}

/// **Whether a track laid `early` seconds ahead of where the recording's
/// begins has silence there**, which a re-encoded one is given: it then runs
/// that much longer than the recording's (`more`). Allowed without asking,
/// a cut of a recording whose sound starts 2.3 s in, with that sound laid a
/// second early, was called OK. By half of it, so that frames lost to damage
/// elsewhere do not say there is none; and a quarter of a second is allowed
/// as it is, which a few of them come to.
fn silence_holds(more: f64, early: f64) -> bool {
    early <= SOUND_SLACK / 2.0 || more >= early / 2.0
}

/// **What the cut shows of a range's last picture past where the range was
/// counted to**, `end`, where its sound stops at `b`, the range's own end: a
/// picture begun just in front of it is written whole, and its sound is
/// carried to the picture's end only where the next one begins within the
/// closest two come (`least`, see [`crate::cut::sound_span`]). In soft
/// telecine it may be half as long again: `--keep 2.2-6.1` of such an MPEG-2
/// `.ts` into `.mp4`, right to the frame, was called "0.061s ahead of the
/// pictures" OFF. Nought for a picture held longer, which the cut ends with
/// the range.
fn rest_of_the_last(last_at: f64, last_end: f64, b: f64, end: f64, least: f64) -> f64 {
    if last_end - last_at <= 1.6 * least && last_end - b >= least * 0.999 {
        (last_end - end).max(0.0)
    } else {
        0.0
    }
}

/// Whether a sound packet an `.mp4` states `stated` seconds long is the one
/// before a hole, where the packet itself says it holds `own`. Of Vorbis
/// (`blocks`) only well past it: a short block after a long one is stamped up
/// to half as long again by what wrote the recording, with nothing missing.
fn before_a_hole(stated: f64, own: f64, tb: f64, blocks: bool) -> bool {
    stated > own + 1.5 * tb && (!blocks || stated > 2.5 * own)
}

/// What a track lacks other than at its end: of `short` seconds in all, less
/// where it stops in front of the last picture's end (`tail`, below nought),
/// which its own end is held to already. Allowed twice, a right cut of an
/// `ffmpeg -t -c copy` file, whose sound stops 0.17 s before its last picture
/// does, was still OK with the last 0.2 s of that sound taken off.
fn before_the_end(short: f64, tail: f64) -> f64 {
    (short + tail.min(0.0)).max(0.0)
}

/// Whether an output `seconds` long, of recordings whose pictures run
/// `drawn`, holds the last of them `outlasted` seconds longer.
fn held_on(seconds: f64, drawn: f64, outlasted: f64) -> bool {
    outlasted > 0.0 && (seconds - drawn - outlasted).abs() < (seconds - drawn).abs()
}

/// What a file of sound alone keeps in front of the recordings' first entry
/// points, of the track in place `at` ([`Held::lead`]), and how much longer
/// those stretches are. `told`: whether a piece's tracks can be told by
/// place; where not, the least any of them keeps.
fn in_front(held: &[Held], told: &[bool], at: usize) -> (f64, f64) {
    let (mut kept, mut room) = (0.0, 0.0);
    for (h, &told) in held.iter().zip(told) {
        let own = if told { h.lead.get(at).copied() } else { h.lead.iter().copied().reduce(f64::min) };
        let Some(own) = own else { continue };
        kept += own;
        room += (h.lead_room - own).max(0.0);
    }
    (kept, room)
}

/// The part of a range `a`..`b` that a file of sound alone keeps in front of
/// the first entry point, `entered`. `first`: the recording's first range.
/// See [`Held::lead`].
fn front_of(a: f64, b: f64, first: bool, entered: f64) -> Option<(f64, f64)> {
    (a < entered && (!first || b <= entered)).then(|| (a, b.min(entered)))
}

/// **The silence a file of sound alone opens with**, where the sound of the
/// track in place `at` starts after the pictures (`LateStart` in
/// [`crate::sound`]): expected of it, not allowed it, so a file missing it
/// is short. Up to the first piece that holds any sound; nothing where none
/// does, and the file is empty. A piece whose recording has no such track is
/// left out of the file, and owes nothing.
fn late_start(held: &[Held], at: usize) -> f64 {
    let mut sum = 0.0;
    for &(secs, began) in held.iter().filter_map(|h| h.late.get(at)) {
        sum += secs;
        if began {
            return sum;
        }
    }
    0.0
}

/// Which of a recording's tracks from place `order` on, `room` places
/// further at most, an output track of `seconds` comes closest to.
///
/// **In a file of sound alone, with the silence it may open with** where the
/// track starts late ([`late_start`]): the second track of a recorder's
/// title, 3.6 s late, came out 52.288 s long with that silence, nearer to the
/// first track's 54.9 s than to its own 48.5, and held to the first one was
/// called OFF.
fn closest(h: &Held, order: usize, room: usize, seconds: f64, alone: bool) -> Option<usize> {
    let off = |k: usize| {
        let bare = (h.sound[k] - seconds).abs();
        match h.late.get(k) {
            Some(late) if alone => bare.min((h.sound[k] + late.0 - seconds).abs()),
            _ => bare,
        }
    };
    (order..h.sound.len().min(order + room + 1)).min_by(|&x, &y| off(x).total_cmp(&off(y)))
}

/// How long a sound packet that states no length was, from the start of the
/// next one, `apart` seconds on: that long, half a second at most. Where that
/// is a hole -- past a tenth of a second and two and a half times how far
/// apart the two before it came (`before`) -- as long as that. Taken for half
/// a second of sound, every hole of a recorder's second track (which states
/// none) was allowed 0.48 s less than the first track's, and a correct cut
/// over two of them was OFF.
fn unstated_length(apart: f64, before: Option<f64>) -> f64 {
    match before {
        Some(b) if apart > 0.1 && apart > 2.5 * b => b,
        _ => apart.min(0.5),
    }
}

/// Whether the output's track is of a kind given that silence: see
/// [`crate::sound::lays_silence_first`]. AAC framed as ADTS is asked by its
/// first frame, whose header says how its channels are named. And how long
/// after that frame the next one waits: an MP4 keeps a dropout as the length
/// of the frame before it, and a range that opens inside one opens on that
/// frame, the time after it kept by the clock and no silence laid.
fn silence_first(output: &str, index: usize) -> Option<f64> {
    let mut ictx = crate::input::demux(output).ok()?;
    let mp4 = ictx.format().name().split(',').any(|n| n == "mp4");
    let par = ictx.stream(index)?.parameters();
    if !crate::sound::lays_silence_first(mp4, &par) {
        return None;
    }
    let aac = par.id() == ff::codec::Id::AAC;
    let tb = f64::from(ictx.stream(index)?.time_base());
    let mut lengths = crate::sound::Lengths::new(Some(par));
    let mut packets = ictx.read_packets().filter(|(s, _)| s.index() == index).map(|(_, p)| p);
    let first = packets.next()?;
    let header = first.data().and_then(crate::adts::AdtsFormat::parse);
    if aac && header.is_some_and(|h| h.profile != 1 || h.channel_config == 0) {
        return None;
    }
    let waits = packets.next().and_then(|next| {
        let apart = (next.pts()? - first.pts()?) as f64 * tb;
        Some((apart - lengths.own(&first)?).max(0.0))
    });
    Some(waits.unwrap_or(0.0))
}

/// How long `spans` leave empty at the head of `[from, to)`, and whether
/// they hold any of it.
fn empty_first(spans: &[(f64, f64)], from: f64, to: f64) -> (f64, bool) {
    match spans.iter().filter(|s| s.1 > from && s.0 < to).map(|s| s.0.max(from)).reduce(f64::min) {
        Some(at) => (at - from, true),
        None => ((to - from).max(0.0), false),
    }
}

/// **Where the source side's read of a range stops**, for [`check_placed`]:
/// at the first picture shown at or past `end` -- the range's end, less the
/// read's own rounding -- unless that picture's time is damage.
///
/// A picture whose time alone is damaged, an I or P picture of a broadcast
/// stamped 4444 s ahead with its decode time left alone, is shown in its
/// place among the others but says it is far past the range, and the read
/// stopped there: the cut puts it back in its slot and goes on
/// (`stray_place` in [`crate::cut`]), and its correct `--keep 30-60` was
/// called "899 written, 300 expected". Judged by the cut's rule
/// ([`crate::cut::stray_slot`]): a picture more than
/// [`crate::index::STRAY`] after the one before it is held, with the
/// pictures after it, until [`crate::index::REORDERED`] of them have come;
/// judged then -- or where the read ends first, on what came -- it is damage
/// when the cut's rule says so, handed on in its slot and the read goes on;
/// else -- a long still, a clock that jumps (the picture after it is shown
/// after it again), the last picture -- the read stops where it would have.
/// A second damaged picture among those after it is one of them: only the
/// first picture after the held one ends the hold.
///
/// **The picture already up where the range opens** (shown before `from`,
/// which the read hands on only where nothing of the range's own begins
/// within the closest two pictures come, `least`: see
/// [`crate::preview::pictures_in`]) is held until the next picture says
/// where that is. Judged by the damaged time, the range began far off; put
/// back, it begins on its opening, and the picture before is not the
/// cut's: `--keep 40.007-60` opening on the damaged picture was one over
/// and every picture after it one out.
///
/// `end` is infinite where the range's copy runs to the end of the recording,
/// which writes every picture there is: a picture shown at or past the
/// recording's stated length (an MPEG-1 `.avi` timed on asking puts its last
/// at 8.000 s of an 8.000 s file) is one the cut writes.
///
/// **Where the recording ends before [`crate::index::REORDERED`] pictures
/// more**, what the rule weighs is how many there are
/// ([`crate::index::TAIL`]), and the cut counts them as packets in decode
/// order: the B pictures shown just ahead of a damaged P are decoded after
/// it, and a picture its decoder does not finish at the end of the file is
/// one too. There the packets are read as the cut reads them, where the
/// caller can ([`Stops::finish_with`], [`decoded_after`]). A broadcast hit
/// 1.1 s before its end, cut `--keep 160-165.8`, had the cut put the picture
/// back (33 packets after it) and this check, counting the 30 pictures
/// decoded after it, stop at it: "174 written, 168 expected" on a correct
/// cut.
struct Stops<T> {
    from: f64,
    end: f64,
    fd: f64,
    least: f64,
    /// The pictures' times handed on, the last first.
    recent: std::collections::VecDeque<f64>,
    /// The picture up before the range opens, until the next one is read.
    up: Option<(f64, T)>,
    /// A picture held as possible damage, and the pictures read after it.
    held: Option<Doubted<T>>,
    /// The times of the packets decoded after the held picture, as the cut
    /// reads them, where [`Stops::finish_with`] was told them.
    told: Option<Vec<f64>>,
}

/// A picture of [`Stops`] held as possible damage, with its time, and the
/// pictures read after it.
type Doubted<T> = ((f64, T), Vec<(f64, T)>);

/// The cut's judgement of a picture at `t` shown more than
/// [`crate::index::STRAY`] after the one before it: its slot where it is
/// damage, `None` where its time is the recording's. `recent` are the
/// pictures before it (the last first), `after` those read after it. Only
/// through here, so that the rule the cut, the walk and this check share is
/// asked in one place ([`crate::cut::stray_slot`]).
fn stray_slot(t: f64, fd: f64, recent: &[f64], after: &[f64]) -> Option<f64> {
    crate::cut::stray_slot(t, None, fd, recent, after)
}

/// What [`Stops::push`] hands on, in order: a picture's time, and `None` for
/// the picture just read, as it is.
type Handed<T> = Vec<(f64, Option<T>)>;

impl<T> Stops<T> {
    fn new(from: f64, end: f64, fd: f64, least: f64) -> Self {
        Stops { from, end, fd, least, recent: std::collections::VecDeque::new(), up: None, held: None, told: None }
    }

    /// A picture at `t` has been read; `keep` makes a copy of it to hold.
    /// Comes back with what is to be handed on and whether the read goes on.
    fn push(&mut self, t: f64, keep: impl FnOnce() -> T) -> (Handed<T>, bool) {
        use crate::index::{REORDERED, STRAY};
        let Some(((s, _), after)) = self.held.as_mut() else {
            if t < self.from && self.up.is_none() && self.recent.is_empty() {
                self.up = Some((t, keep()));
                return (Vec::new(), true);
            }
            if t < self.end {
                let mut out = self.up_too();
                self.handed(t);
                out.push((t, None));
                return (out, true);
            }
            // The picture up before it, if any, waits for where it goes.
            let before = self.up.as_ref().map(|u| u.0).or(self.recent.front().copied());
            if before.is_some_and(|before| t - before > STRAY) {
                self.held = Some(((t, keep()), Vec::new()));
                return (Vec::new(), true);
            }
            return (self.up_too(), false);
        };
        if after.is_empty() && *s - t <= STRAY {
            // Not damage: the read stops where it would have, at the picture
            // held.
            self.held = None;
            return (self.up_too(), false);
        }
        after.push((t, keep()));
        if after.len() < REORDERED {
            return (Vec::new(), true);
        }
        self.judged()
    }

    /// What is still owed once the read has ended: a picture held as
    /// possible damage, judged on what came after it (the recording ended
    /// there: see [`crate::index::is_stray`]), and the picture up before the
    /// range, where nothing came after it.
    fn finish(&mut self) -> Handed<T> {
        if self.held.is_some() {
            return self.judged().0;
        }
        self.up_too()
    }

    /// As [`Self::finish`], with the shown times of the packets decoded after
    /// the held picture read from the recording itself where fewer pictures
    /// came after it than the rule asks for: `decoded_after` is given the
    /// held picture's time and that of the picture shown before it, and says
    /// `None` where it cannot tell. See the type's note.
    fn finish_with(&mut self, decoded_after: impl FnOnce(f64, f64) -> Option<Vec<f64>>) -> Handed<T> {
        let before = self.up.as_ref().map(|u| u.0).or(self.recent.front().copied());
        if let (Some(((s, _), after)), Some(before)) = (&self.held, before) {
            if after.len() < crate::index::REORDERED {
                self.told = decoded_after(*s, before);
            }
        }
        self.finish()
    }

    /// The held picture judged on what was read after it, by the cut's rule:
    /// handed on in its slot with the pictures after it where it is damage,
    /// and the read goes on; else the read stops where it would have.
    fn judged(&mut self) -> (Handed<T>, bool) {
        let Some(((s, item), after)) = self.held.take() else { return (self.up_too(), false) };
        let recent: Vec<f64> = self.up.iter().map(|u| u.0).chain(self.recent.iter().copied()).collect();
        let times: Vec<f64> = self.told.take().unwrap_or_else(|| after.iter().map(|x| x.0).collect());
        let Some(at) = stray_slot(s, self.fd, &recent, &times) else {
            return (self.up_too(), false);
        };
        if at - self.from < self.least {
            self.up = None;
        }
        let mut out = self.up_too();
        if at >= self.end {
            return (out, false);
        }
        self.handed(at);
        out.push((at, Some(item)));
        // The pictures read after it, as if read now: one of them can be
        // damaged as well.
        for (t, item) in after {
            let mut slot = Some(item);
            let (handed, going) = self.push(t, || slot.take().expect("kept once"));
            for (t, x) in handed {
                out.push((t, x.or_else(|| slot.take())));
            }
            if !going {
                return (out, false);
            }
        }
        (out, true)
    }

    /// The picture up before the range, handed on now.
    fn up_too(&mut self) -> Handed<T> {
        match self.up.take() {
            Some((t, x)) => {
                self.handed(t);
                vec![(t, Some(x))]
            }
            None => Vec::new(),
        }
    }

    fn handed(&mut self, t: f64) {
        self.recent.push_front(t);
        self.recent.truncate(crate::index::REORDERED);
    }
}

/// The shown times of the packets decoded after the picture shown at `t` --
/// a picture held as possible damage, shown after one at `before` -- as the
/// cut reads them (`stray_place` in [`crate::cut`]): its video packets in
/// decode order, up to [`crate::index::REORDERED`] of them. `None` where that
/// picture's packet is not met within a few seconds of reading, or where a
/// recorder's seams put the check's times on a joined clock.
fn decoded_after(src: &Source, t: f64, before: f64) -> Option<Vec<f64>> {
    if !src.joins.is_empty() {
        return None;
    }
    let video = src.video.stream_index;
    let fd = src.video.frame_duration();
    let mut ictx = crate::input::demux(&src.input.url).ok()?;
    crate::input::keep_only(&mut ictx, &[video]);
    let tb = f64::from(ictx.stream(video)?.time_base());
    let target = ((before - 1.0 + src.start_time) * ff::ffi::AV_TIME_BASE as f64) as i64;
    ictx.seek(target, ..target).ok()?;
    let mut met = false;
    let mut after = Vec::new();
    for (stream, packet) in ictx.read_packets() {
        if stream.index() != video {
            continue;
        }
        let Some(at) = packet.pts().map(|q| q as f64 * tb - src.start_time) else { continue };
        if !met {
            // Its time is the damaged one: nothing else is shown near it.
            met = (at - t).abs() < fd / 4.0;
            if !met && at > before + 10.0 && at < t - crate::index::STRAY {
                return None;
            }
            continue;
        }
        after.push(at);
        if after.len() >= crate::index::REORDERED {
            break;
        }
    }
    met.then_some(after)
}

/// The recording's last picture where its edit list hides that one and no
/// other at the end: left out of [`Source::edits`], it is copied with the
/// rest of the file, and the decoder drops it here for the mark its packet
/// carries. An `.mp4` whose list ended 1 ms short of its last picture read
/// "203 written, 202 expected" MISMATCH on every right cut that ran to its
/// end. `None` for every other recording.
fn hidden_last(src: &Source) -> Option<(f64, ff::frame::Video)> {
    use ff::packet::Mut;
    if !src.edits.is_empty() || !src.joins.is_empty() {
        return None;
    }
    let video = src.video.stream_index;
    let mut ictx = crate::input::demux(&src.input.url).ok()?;
    let name = ictx.format().name().to_string();
    if !(name.contains("mp4") || name.contains("mov")) {
        return None;
    }
    crate::input::keep_only(&mut ictx, &[video]);
    let stream = ictx.stream(video)?;
    let (tb, params) = (f64::from(stream.time_base()), stream.parameters());
    let target = ((src.points.last()?.time + src.start_time) * ff::ffi::AV_TIME_BASE as f64) as i64;
    ictx.seek(target, ..target).ok()?;
    let (mut last, mut hidden) = (i64::MIN, false);
    for (_, packet) in ictx.read_packets().filter(|(s, _)| s.index() == video) {
        if let Some(pts) = packet.pts().filter(|&q| q > last) {
            (last, hidden) = (pts, crate::hidden_by_edit(&packet));
        }
    }
    if !hidden {
        return None;
    }
    ictx.seek(target, ..target).ok()?;
    let mut decoder = crate::video_decoder(params).ok()?;
    let mut frame = ff::frame::Video::empty();
    let mut found = None;
    let mut take = |decoder: &mut ff::decoder::Video| {
        while decoder.receive_frame(&mut frame).is_ok() {
            if frame.pts() == Some(last) {
                found = Some(frame.clone());
            }
        }
    };
    for (_, mut packet) in ictx.read_packets().filter(|(s, _)| s.index() == video) {
        // SAFETY: the packet is this loop's own.
        unsafe { (*packet.as_mut_ptr()).flags &= !ff::ffi::AV_PKT_FLAG_DISCARD };
        let _ = decoder.send_packet(&packet);
        take(&mut decoder);
    }
    let _ = decoder.send_eof();
    take(&mut decoder);
    found.map(|f| (last as f64 * tb - src.start_time, f))
}

/// Time with no picture in it among pictures starting at `times`, sorted:
/// what each gap is longer than two and a half frames by more than a frame.
/// A picture shown for three fields comes a frame and a half after the one
/// before, and nothing of a recording that comes at a rate leaves more.
fn holes(times: &[f64], fd: f64) -> f64 {
    times
        .windows(2)
        .map(|w| w[1] - w[0])
        .filter(|&g| g > 2.5 * fd)
        .map(|g| g - fd)
        .sum()
}

/// The frame the gaps between an output's pictures are counted in: its
/// average, or in an `.avi` (`avi`) the rate its stream states where that is
/// the longer frame -- see where it is asked.
fn gap_step(a_frame: f64, stated_rate: Option<f64>, avi: bool) -> f64 {
    stated_rate
        .filter(|_| avi)
        .map(|r| 1.0 / r)
        .filter(|f| f.is_finite() && *f > a_frame)
        .unwrap_or(a_frame)
}

/// How long the union of `spans` covers inside `[from, to)`.
fn covered(spans: &mut [(f64, f64)], from: f64, to: f64) -> f64 {
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut sum = 0.0;
    let mut reach = from;
    for &(a, b) in spans.iter() {
        let (a, b) = (a.max(reach), b.min(to));
        if b > a {
            sum += b - a;
            reach = b;
        }
    }
    sum
}

/// Read what `p`'s ranges hold in its recording: see [`Held`]. `None` where
/// the recording cannot be read so, or the check was stopped. `last`: `p` is
/// the last piece of the output.
fn held_in(p: &Piece, last: bool, stop: &AtomicBool) -> Option<Held> {
    let src = p.src;
    let tracks: Vec<usize> = src.audios.iter().map(|a| a.stream_index).collect();
    let video = src.video.stream_index;
    let fd = src.video.frame_duration();
    let least = match src.video.least_gap() {
        g if g > 0.0 && g.is_finite() => g,
        _ => fd,
    };
    let start = src.start_time;
    let mut held = Held {
        pictures: 0.0,
        last_held: 0.0,
        holes: 0.0,
        sound: vec![0.0; tracks.len()],
        ranges: 0,
        over: vec![0.0; tracks.len()],
        outlasted: 0.0,
        rest: 0.0,
        head: vec![None; tracks.len()],
        opens_late: vec![false; tracks.len()],
        tail: vec![None; tracks.len()],
        grain: vec![0.0; tracks.len()],
        syncs: vec![0.0; tracks.len()],
        ahead: 0.0,
        lead: vec![0.0; tracks.len()],
        lead_room: 0.0,
        ahead_lacks: vec![0.0; tracks.len()],
        late: vec![(0.0, false); tracks.len()],
    };
    // Where the first entry point is: see [`Held::ahead`].
    let entered = src.points.first().map_or(0.0, |q| q.time);
    // **Nor a range the cut planned no picture for**: one thinner than a
    // picture, which the planner drops ([`crate::plan`]) and the cut writes
    // nothing of. Counted as the picture up where it opens, a slide show cut
    // `--keep 0.561-16.817 --keep 21.075-21.09` into `.ogv` -- the second
    // range 15 ms inside a hold -- was held to that picture as its last, not
    // to the first range's hold, and read "14.667s of pictures, 16.284s in
    // the source" MISMATCH on the same pictures `--keep 0.561-16.817` reads
    // OK with. Only where the caller handed the plans: a range that no plan
    // with a segment overlaps.
    let planned = |a: f64, b: f64| {
        p.plans.is_empty() || p.plans.iter().any(|q| !q.segments.is_empty() && q.t_in < b && q.t_out > a)
    };
    // The last range that asks for anything, which is where the output ends
    // when `p` is its last piece.
    let final_range = p.ranges.iter().rposition(|&(a, b)| {
        b.partial_cmp(&a.max(0.0)) == Some(std::cmp::Ordering::Greater) && planned(a.max(0.0), b)
    });
    let mut sought: Option<crate::input::Demux> = None;
    for (r, &(a, b)) in p.ranges.iter().enumerate() {
        let a = a.max(0.0);
        // Also a range whose end is not a number.
        if b.partial_cmp(&a) != Some(std::cmp::Ordering::Greater) || !planned(a, b) {
            continue;
        }
        // **Past the stated end where the cut copies to the end of the
        // file**: an `ffmpeg -t -c copy` file ends on a P picture whose B
        // pictures were left behind, and its length counts pictures, not
        // where that one is shown. A range that ends at the length is copied
        // with it, so it is held to it, as `--keep 4.77-100` always was:
        // `--cut 2.13-4.77`, the same bytes, was "(0.428s ahead of the
        // pictures)" OFF.
        let asked = b;
        let b = if copied_to_the_end(src.duration, fd, p.plans, b) {
            b + 100.0
        } else {
            run_on(src.duration, fd, p.plans, b)
        };
        // From the head as it was opened, which loses nothing ahead of the
        // first key picture; elsewhere from a second before the access
        // point before the range. A seek goes by decode time, and on a B
        // pyramid the key picture after a screen recording's still is
        // decoded before the still is shown: sought to a second before the
        // range, the read began on that key and never met the still the
        // range opens on.
        let entry = src.points.iter().rev().find(|q| q.time <= a - 0.5).map_or(0.0, |q| q.time);
        // Further back where an edit list's table goes back in time: a search
        // through it can land that much late (see [`crate::Source::edits`]).
        let from = entry.min(a) - if src.edits.is_empty() { 1.0 } else { src.seek_margin.max(1.0) };
        let mut fresh;
        let ictx = if from <= 0.0 {
            fresh = crate::input::demux(&src.input.url).ok()?;
            &mut fresh
        } else {
            if sought.is_none() {
                sought = Some(crate::input::demux(&src.input.url).ok()?);
            }
            let ictx = sought.as_mut()?;
            crate::input::keep_everything(ictx);
            let target = ((from + start) * ff::ffi::AV_TIME_BASE as f64) as i64;
            ictx.seek(target, ..target).ok()?;
            ictx
        };
        let mut keep = tracks.clone();
        keep.push(video);
        crate::input::keep_only(ictx, &keep);
        // The pictures the cut writes, as [`crate::preview::pictures_in`]
        // counts them, where the plan says where the range begins and ends.
        // Without one (and at an end carried past what was asked), half a
        // frame, within which the planner moves an end onto a picture.
        //
        // **Half a frame everywhere was one picture out** where the pictures
        // lie off the grid the range was asked on (a Matroska whose sound
        // starts 21 ms before them): counted from the picture 19 ms before
        // the range and to the one before its last, which cancels out but
        // beside a hole in the sound. A range opening on the last packet
        // before one, or ending on the first after it, was "0.437s behind the
        // pictures" OFF with every frame in its place.
        let (lo, hi) = own_ends(p.plans, (a, asked), fd);
        let (lo, hi) = (lo.unwrap_or(a - fd / 2.0), hi.filter(|_| b == asked).unwrap_or(b - fd / 2.0));
        // Every picture read, by when it is shown, with the end its packet
        // states; and whether the read ran to the end of the file.
        let mut shown: Vec<(f64, f64)> = Vec::new();
        let mut to_the_end = true;
        let mut sound: Vec<Vec<(f64, f64)>> = vec![Vec::new(); tracks.len()];
        // A sound packet with no length of its own, until the next one says.
        let mut open: Vec<Option<f64>> = vec![None; tracks.len()];
        // And how far on the one after the packet before it came. See
        // [`unstated_length`].
        let mut step: Vec<Option<f64>> = vec![None; tracks.len()];
        let mut ends: Vec<Option<f64>> = vec![None; tracks.len()];
        // How far each track's packets have come, for where the read stops.
        let mut heard_to: Vec<f64> = vec![f64::NEG_INFINITY; tracks.len()];
        // And the time of each track's packet before, which says whether a
        // packet's own is damage: see where `heard_to` is raised.
        let mut heard_last: Vec<Option<f64>> = vec![None; tracks.len()];
        let mut synced: Vec<Option<f64>> = vec![None; tracks.len()];
        // And the byte each track was last heard at, and how far the
        // pictures had come then: see where the read stops.
        let mut heard_at: Vec<(Option<isize>, f64)> = vec![(None, f64::NEG_INFINITY); tracks.len()];
        let mut reached = f64::NEG_INFINITY;
        let frame: Vec<f64> = src
            .audios
            .iter()
            .map(|a| {
                ictx.stream(a.stream_index)
                    .map(|s| unsafe {
                        let par = s.parameters();
                        let q = par.as_ptr();
                        if (*q).frame_size > 0 && (*q).sample_rate > 0 {
                            f64::from((*q).frame_size) / f64::from((*q).sample_rate)
                        } else {
                            0.0
                        }
                    })
                    .unwrap_or(0.0)
            })
            .collect();
        // **An MP4 states the packet before a hole in the sound as long as
        // the hole**: a sample's length there is only how far the next one
        // is. Taken at its word, the hole was sound the recording has, and a
        // correct cut of an `.mp4` whose AAC paused for 2 s was called
        // "14.002s against 16.000s OFF". A sample of a track whose frame is
        // stated holds that one frame -- TrueHD's hold several, and stay as
        // they say -- so one stated past one and a half is held to one, by
        // the cut's own rule ([`crate::cut::Stated`]): past four alone, two or
        // three frames of 128 ms lost where a range opens were sound the
        // recording has, and a right cut was "0.234s behind the pictures" OFF.
        let mp4 = {
            let format = ictx.format();
            let name = format.name();
            name.contains("mp4") || name.contains("mov")
        };
        let one_frame: Vec<bool> = src
            .audios
            .iter()
            .zip(&frame)
            .map(|(a, &f)| {
                mp4 && f > 0.0
                    && ictx.stream(a.stream_index).is_some_and(|s| {
                        !matches!(s.parameters().id(), ff::codec::Id::TRUEHD | ff::codec::Id::MLP | ff::codec::Id::VORBIS)
                    })
            })
            .collect();
        let mut stated = vec![crate::cut::Stated::default(); tracks.len()];
        // **Nor where the frame is not stated, of a codec whose packets
        // state their own**: Opus, FLAC and ALAC in an `.mp4` state none, and
        // a correct cut of one whose sound paused for 2 s was called "13.993s
        // against 16.000s OFF". There a packet stated past the frame it holds
        // ([`crate::sound::Lengths::own`]: Opus's table of contents, FLAC's
        // block size, ALAC's magic cookie) is held to that: the one before a
        // hole. By the packet itself, not by the lengths of the others -- the
        // shortest one read so far (a concatenation's remainder packet), the
        // most common so far (the first read in a range that opens in the
        // hole, held to itself: `--keep 11.5-18` of an Opus `.mp4` paused
        // from 9 s to 12 s was "(0.508s behind the pictures)" OFF), nor
        // four of them (a dropout of two packets: the end of an ALAC `.mp4`
        // cut was "0.112s behind the pictures" OFF) -- and a VBR Opus's 60 ms
        // packets among 20 ms ones are as long as they say.
        //
        // Vorbis whatever frame its track states, since it has none: left at
        // the hole's length, every right cut across a 2 s pause of an `.mp4`
        // was "7.291s against 9.309s OFF".
        let mut unstated: Vec<Option<(crate::sound::Lengths, bool)>> = src
            .audios
            .iter()
            .zip(&frame)
            .map(|(a, &f)| own_lengths(ictx.stream(a.stream_index)?.parameters(), f, mp4))
            .collect();
        // A picture whose packet carries no time is where its order puts it,
        // as the cut and the source's pictures have it: see
        // [`crate::preview::Untimed`]. Knowing the record's sets, as the read
        // opens at a seek: an x264 `.mp4` remuxed to `.mpg` states them at its
        // head alone, and a correct cut of one was failed ("110 written, 84
        // expected").
        let mut untimed = match ictx.stream(video) {
            Some(stream) => crate::preview::Untimed::knowing(&src.video, &stream.parameters()),
            None => crate::preview::Untimed::new(&src.video),
        };
        let mut packets = untimed.paired(ictx.read_packets(), video);
        // See [`crate::cut::Mpeg4Untimed`].
        let mut vol_untimed = crate::cut::Mpeg4Untimed::default();
        // **A picture whose time alone is damage is where the cut copies
        // it** ([`crate::preview::Strays`]), and the read does not stop on
        // it ([`crate::index::PastStop`]): one B picture of a broadcast whose
        // PES time was hit, 4444 s on, ended the read in the middle of
        // `--keep 50-70`, and a correct cut was called "10.143s to 19.983s
        // in the source" with "10.373s with none of this track" OFF.
        let mut strays = crate::preview::Strays::new(src);
        let mut past_stop = crate::index::PastStop::default();
        // How far past the range the read goes at the most for a track the
        // file stores behind its pictures. A slide show's are a few bytes a
        // second, and ffmpeg wrote an hour of one at a picture every five
        // seconds with its sound up to 147 s behind them.
        let most = if fd >= 0.1 { 600.0 } else { 120.0 };
        while let Some((stream, mut packet, doubted)) = strays.read(&mut packets) {
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            let tb = f64::from(stream.time_base());
            // Not a picture an edit list hides, which the cut does not write
            // ([`crate::Source::edits`]), and whose time, on past the end of
            // the edit it stands in, says nothing of how far the read has
            // come: a clip trimmed at its end by its list was held to the
            // length of what the list hides.
            if stream.index() == video && !src.edits.is_empty() && crate::hidden_by_edit(&packet) {
                continue;
            }
            if stream.index() == video {
                // By where the file stands, as in [`listen`].
                //
                // **And not before every track has come to the range's end.**
                // A muxer may lay the sound well behind the pictures --
                // ffmpeg's MPEG-PS writer puts it some 3 s back -- and a read
                // stopped by the pictures alone had not met the sound of the
                // range's last seconds, which was then allowed for as sound
                // the recording lacks: 3.2 s of an .mpg's two ranges, enough
                // to let a cut that lost that much pass. Read on for it, as
                // far as 10 s past the range: a track that has stopped in
                // the recording has nothing more to come.
                //
                // **Further where a track is still coming**, heard within the
                // last [`LAGGING`] bytes read or the last 10 s the pictures
                // came: a muxer can lay the sound far behind them. A slide
                // show ffmpeg wrote into `.mkv` (and `.ts`) at one
                // picture a second with sixteen B pictures has its pictures
                // 40 s ahead of the sound beside them, and read to 10 s past
                // `--keep 3-50`, the recording was said to have no sound for
                // 37.755 s of it -- which let a cut that had lost those
                // seconds pass. A track that has stopped is not heard, and
                // the read stops at 10 s past the range as before; and never
                // further than `most`.
                if let Some(t) = crate::audio::read_reached(&stream, &packet, start) {
                    reached = reached.max(t);
                    let here = packet.position();
                    let lagging = |k: usize| {
                        let (at, then) = heard_at[k];
                        heard_to[k] < b
                            && (t - then <= 10.0 || (here >= 0 && at.is_some_and(|at| here - at <= LAGGING)))
                    };
                    let past = t > b + most
                        || (t > b + 10.0 && !(0..tracks.len()).any(lagging))
                        || (t > b + 1.5 && heard_to.iter().all(|&h| h >= b));
                    if past_stop.ends(t, b + 1.5, past) {
                        to_the_end = false;
                        break;
                    }
                }
                strays.mend(src, &mut packet, tb, &mut packets);
                let own = untimed.pts_of(&packet, doubted);
                let by_vol = vol_untimed.pts_of(src, &packet, tb, || mpeg4_record(src));
                let pts = own.or(by_vol);
                let Some(t) = pts.map(|q| q as f64 * tb - start) else { continue };
                let d = packet.duration();
                shown.push((t, t + if d > 0 { d as f64 * tb } else { fd }));
            } else if let Some(k) = tracks.iter().position(|&i| i == stream.index()) {
                let Some(t) = packet.pts().map(|q| q as f64 * tb - start).or(ends[k]) else { continue };
                // **Not by a packet whose time alone is damage**, stamped more
                // than [`crate::index::STRAY`] past the packet before it: one
                // AAC frame of a broadcast whose PES time was hit, 23 s on,
                // made the track look as if it had come to the range's end,
                // and where the sound is laid 1.7 s behind the pictures the
                // read stopped before that end's sound -- allowed for as
                // sound the recording lacks (0.65 s more), which would let a
                // cut that lost that much pass. Only the one packet: the next
                // is held to it, so a track back from a real pause counts from
                // its second packet on.
                if heard_last[k].is_none_or(|was| t <= was + crate::index::STRAY) {
                    heard_to[k] = heard_to[k].max(t);
                }
                heard_last[k] = Some(t);
                // In a transport stream only the first frame of a PES packet
                // says where it stood; the others stood there too.
                let at = Some(packet.position()).filter(|&p| p >= 0);
                heard_at[k] = (at.or(heard_at[k].0), reached);
                if let Some(o) = open[k].take() {
                    if t > o {
                        sound[k].push((o, o + unstated_length(t - o, step[k])));
                        // How far apart they came, not the length taken for
                        // it: kept at that, a track whose packets go from
                        // 0.085 s to 0.36 s and stay there was all holes.
                        step[k] = Some((t - o).min(0.5));
                    }
                }
                // Never less than the codec's frame: Matroska states a
                // 21.333 ms AAC frame as 21 ms, and the third of a
                // millisecond between each packet's end and the next was
                // counted as sound the recording lacks -- 1.6 % of every
                // range, which let a loss that size pass.
                let length = length_held(&packet, tb, frame[k], one_frame[k], &mut stated[k], unstated[k].as_mut());
                if matches!(src.audios[k].codec.as_str(), "truehd" | "mlp")
                    && packet.data().is_some_and(|d| matches!(d.get(4..8), Some([0xF8, 0x72, 0x6F, 0xBA | 0xBB])))
                {
                    if let Some(was) = synced[k].replace(t) {
                        // At most what the format allows, 128 frames: more is
                        // a hole in the recording.
                        held.syncs[k] = held.syncs[k].max((t - was).clamp(0.0, 0.12));
                    }
                }
                if src.audios[k].codec.starts_with("pcm_") {
                    held.grain[k] = held.grain[k].max(length);
                }
                if length > 0.0 {
                    // And a gap under a tick of the clock is the clock's
                    // rounding, not a hole.
                    let t = match sound[k].last_mut() {
                        Some(last) if t > last.1 && t - last.1 <= 1.5 * tb => {
                            last.1 = t;
                            t
                        }
                        _ => t,
                    };
                    sound[k].push((t, t + length));
                    ends[k] = Some(t + length);
                } else {
                    open[k] = Some(t);
                    ends[k] = None;
                }
            }
        }
        // A read that stopped on an error says nothing it can be held to.
        packets.inner().finished().ok()?;
        drop(packets);
        // The last of the file has no next one to say how long it is: as far
        // as the ones before it came apart, a tenth of a second at most (the
        // last step may be a hole's) -- of WavPack, whose packets are half a
        // second, all of it: a right join over one was "0.400s behind the
        // pictures" OFF.
        if to_the_end {
            for (k, spans) in sound.iter_mut().enumerate() {
                if let (Some(o), Some(step)) = (open[k], step[k]) {
                    let most = if src.audios[k].codec == "wavpack" { 0.5 } else { 0.1 };
                    spans.push((o, o + step.min(most)));
                }
            }
        }
        // **Sound stored far ahead of its pictures**, which a read sought by
        // the pictures begins past: x264 holds the pictures of a minute's
        // slide show back until 49.8 s of its sound have been written, and
        // `--keep 18.844-60` of the `.mkv` was read from 49.877 s on. The
        // rest was allowed for as sound the recording lacks, and a cut
        // without it could pass. Sought by the track itself, as the file of
        // sound alone is ([`crate::sound`]). Only of pictures that come slowly:
        // libavformat puts sound no further ahead than ten seconds of
        // pictures still to come, and the seek can read a long way through a
        // recording whose sound pauses there.
        if from > 0.0 && src.joins.is_empty() && fd >= 0.1 {
            for (k, spans) in sound.iter_mut().enumerate() {
                let met = spans.first().map_or(b.min(src.duration), |s| s.0);
                if met > a + 1.0 {
                    let mut ahead = stored_ahead(src, k, a, met, frame[k], one_frame[k], mp4).unwrap_or_default();
                    ahead.append(spans);
                    *spans = ahead;
                }
            }
        }
        // Each picture is up until the next begins: a packet's own length is
        // its decode slot, which on a B pyramid is not how long it is shown.
        // The last one read is up as long as its packet says where the file
        // ended there, and to past the range where the read stopped short
        // of the next.
        shown.sort_by(|x, y| x.0.total_cmp(&y.0));
        shown.dedup_by(|x, y| (x.0 - y.0).abs() < fd * 1e-3);
        //
        // **Past a variable recording's last picture** the cut holds that
        // picture over what the range keeps of the rest of the file, where
        // that is more than a frame (`past_the_pictures` in
        // [`crate::cut`]): a screen capture whose screen stood still to the
        // end, its last sample a frame long.
        //
        // **And past the last picture of Theora stamped in its own frames**
        // (an `.ogv`), which the cut holds to the range's end as well
        // (`last_held_to_the_end` in [`crate::cut`]): its last packet is a
        // frame long whatever it is held for. Held to a frame, `--keep 2-20`
        // of an `.ogv` whose 12 s of pictures have 27.7 s of sound beside
        // them, written with its last picture up to 20 s, read "18.000s of
        // pictures, 10.000s in the source" MISMATCH.
        let held_past = src.video.variable_rate
            || (src.video.codec == "theora"
                && src.video.frame_rate > 0.0
                && (src.video.time_base * src.video.frame_rate - 1.0).abs() < 1e-6);
        let reach = if src.duration > 0.0 { b.min(src.duration) } else { b };
        let until = |i: usize| match shown.get(i + 1) {
            Some(n) => n.0,
            None if to_the_end => {
                let stated = shown[i].1;
                if held_past && reach > stated + fd + fd * 1e-3 {
                    reach
                } else {
                    stated
                }
            }
            None => f64::INFINITY,
        };
        // **What a file of sound alone keeps in front of the first entry
        // point** (see [`Held::lead`]): read by the track's own clock
        // (`by_track` in [`crate::sound`]), a recording whose pictures begin
        // 12 s after its sound, cut `--sound-only --keep 3-10 --keep 15-30`,
        // has the 7 s of the first range, which were called "21.973s against
        // 15.014s OFF". All of it but in the first range where that reaches
        // the entry point, which `primed_from` starts there.
        //
        // **Asked of the entry point, not of the first picture**: a recording
        // that begins in the middle of a long GOP has seconds of pictures
        // nothing decodes, left out of what the file is held to
        // ([`Held::ahead`]), and `--sound-only --keep 0-3 --keep 10-20` of one
        // whose first entry point came at 4.1 s was called "13.013s against
        // 10.000s OFF".
        if let Some((from, to)) = front_of(a, b, r == 0, entered) {
            held.lead_room += to - from;
            for (k, spans) in sound.iter_mut().enumerate() {
                let lead = covered(spans, from, to);
                held.lead[k] += lead;
                held.late[k].1 |= lead > 0.0;
            }
        }
        let inside: Vec<usize> = (0..shown.len()).filter(|&i| shown[i].0 >= lo && shown[i].0 < hi).collect();
        let mut times: Vec<f64> = inside.iter().map(|&i| shown[i].0).collect();
        // **The picture already up where the range opens** is written there
        // where nothing of the range's own begins within the closest two
        // pictures come (see [`crate::preview::pictures_in`]): a screen
        // recording's still, cut into, opens the range on the still. And it
        // is all the range holds where nothing begins in it at all.
        let before = (0..shown.len()).rev().find(|&i| shown[i].0 < lo);
        let first = times.first().copied();
        // And always on a recording of stills, as the cut keeps it there
        // ([`crate::cut::still_up_from`]).
        let up = before.filter(|&i| {
            until(i) > a && first.is_none_or(|f| f - a >= least || crate::cut::still_up_from(src, a, f).is_some())
        });
        let (first, last_at, last_end) = match (first, inside.last(), up) {
            (Some(f), Some(&l), None) => (f, shown[l].0, until(l)),
            (Some(_), Some(&l), Some(_)) => {
                times.insert(0, a);
                (a, shown[l].0, until(l))
            }
            (None, _, Some(i)) => {
                times.push(a);
                (a, a, until(i))
            }
            _ => {
                // A last range wholly past the last picture keeps the sound
                // there all the same (see below).
                if last && Some(r) == final_range && to_the_end {
                    for (k, spans) in sound.iter_mut().enumerate() {
                        held.over[k] = covered(spans, a, reach);
                    }
                }
                continue;
            }
        };
        // A last picture held past the range is kept to the range's end.
        let mut end = last_end.min(b.max(last_at + least));
        held.rest = (0..shown.len())
            .rev()
            .find(|&i| shown[i].0 < b - fd * 1e-3)
            .map_or(0.0, |i| rest_of_the_last(shown[i].0, until(i), b, end, least));
        // **On a recording of stills, where the cut puts the range**: from
        // where the picture on screen goes in, on whole fields of a constant
        // rate before the next, to where its last picture stops, a whole
        // number of fields on (a variable one: where the range opens and
        // ends) -- where its sound is laid ([`crate::cut::sound_span`]).
        // Counted from the first picture of the range to the end of the one
        // after its last, eight ranges of a 1 fps recording, each opening
        // and closing inside a picture, were "40.354s of pictures, 48.000s in
        // the source MISMATCH" on a cut whose every picture was in step with
        // its sound. Only within a frame of what was counted. A range that
        // runs to the end of the file ends where that does, and only its
        // start is taken: counted from the picture on screen at its start, up
        // since before it, `--sound-only --cut 4-7` of a slide show of a
        // picture every 5 s was "37.500s against 40.000s OFF".
        let mut spanned = false;
        let first = match cut_span(src, a, b) {
            Some((f, None)) if (f - first).abs() <= fd && end > f => {
                spanned = true;
                f
            }
            Some((f, Some(t))) if (f - first).abs() <= fd && (t - end).abs() <= fd && t > f => {
                end = t;
                spanned = true;
                f
            }
            _ => first,
        };
        // **Where the recording's sound outlasts its pictures**, a range kept
        // past its last picture keeps the sound there as well. At the end of
        // the output it runs on past the last picture, as long as the
        // recording's does, and that is what was asked for: a recording with
        // 12 s of sound under 10 s of pictures, `--cut 3-4`, was called
        // "11.006s against 9.000s (laid 2.000s past the last picture) OFF".
        // Anywhere else -- a clip a join goes on from -- the cut holds the
        // last picture over it, to the range's end or the file's
        // (`held_to_the_end` in [`crate::cut`]), so that what follows is not
        // out of step with its sound.
        let tail = to_the_end && inside.last().copied().or(up).is_some_and(|l| l + 1 == shown.len()) && reach > end + fd;
        if tail {
            if last && Some(r) == final_range {
                for (k, spans) in sound.iter_mut().enumerate() {
                    held.over[k] = covered(spans, end, reach);
                }
                held.outlasted = reach - end;
            } else {
                end = on_whole_fields(&src.video, first, reach);
                // Held as one picture up until the next clip's first, which
                // the output's pictures show as time with none in it.
                times.push(reach);
            }
        } else if (!(last && Some(r) == final_range)
            // **Or where the range's last picture comes after the pause**,
            // one beginning in the half frame in front of its end, which
            // `inside` leaves out and the cut writes (and the pictures were
            // counted with): `--keep 30.5-40.0` of a 25p recording paused
            // from 30.02 to 39.98 wrote the still and that picture, and was
            // called "gaps: 9.440s with no picture, 0.000s in the source
            // MISMATCH".
            || shown.iter().any(|s| s.0 >= hi && s.0 < b - fd * 1e-3 && (s.0 - end).abs() < fd * 1e-3))
            && end - last_at > 2.5 * fd
        {
            // **A range that ends in a hole in the pictures** -- a recording
            // whose clock ran on through a pause with nothing in it -- keeps
            // that time, and the output shows it as time with none in it up
            // to whatever follows. Counted where something follows: two
            // ranges of a 30 fps `.mkv` each kept from inside a 23 s pause,
            // the first one ending 11.5 s into one, were called "gaps:
            // 22.933s with no picture, 11.468s in the source MISMATCH" on a
            // cut that kept exactly what was asked.
            times.push(end);
        } else if to_the_end && !(last && Some(r) == final_range) && reach > end && reach <= end + fd {
            // **Or one whose sound outlasts them by less than a frame**,
            // which has no picture more but whose last is up to there: 23
            // whole 25p clips of 4.00 s of pictures and 4.03 s of sound,
            // joined and written `--sound-only`, were "92.690s against
            // 92.000s OFF", as the cut with pictures is long (92.880 s).
            end = on_whole_fields(&src.video, first, reach).max(end);
        }
        held.pictures += end - first;
        let ahead = (entered.min(end) - first).max(0.0);
        held.ahead += ahead;
        held.last_held = (end - last_at - least).max(0.0);
        held.holes += holes(&times, fd);
        for (k, spans) in sound.iter_mut().enumerate() {
            held.sound[k] += covered(spans, first, end);
            if ahead > 0.0 {
                held.ahead_lacks[k] += (ahead - covered(spans, first, first + ahead)).max(0.0);
            }
            if !held.late[k].1 {
                let (secs, began) = empty_first(spans, first + ahead, end);
                held.late[k] = (held.late[k].0 + secs, began);
            }
        }
        // Where the sound begins and ends against the pictures, for
        // [`Sound::step`]: the first range's head, the last range's tail.
        //
        // **Not ahead of the picture on screen on a recording of stills**,
        // where the range opens on it: the cut lays the sound from there
        // ([`crate::cut::sound_span`]), and a frame of one is a second or
        // more. Allowed a frame ahead, a 1 fps slide show's correct `.mp4`
        // remuxed with its sound 0.3 s early passed. **Nor where the range
        // opens on the next picture's whole fields** ([`cut_span`]'s start,
        // which is where the cut lays the sound): `--keep 3.3-20.5` of the
        // same show, its picture laid from 3.5, passed with the sound 0.3 s
        // early.
        let on_screen = first <= a + crate::cut::on_a_picture_slack(&src.video);
        let early = if crate::cut::comes_as_stills(&src.video) && (on_screen || spanned) { first } else { a - fd };
        if held.ranges == 0 {
            for (k, spans) in sound.iter().enumerate() {
                let from = |t: f64| {
                    spans.iter().filter(|s| s.1 > t && s.0 < end).map(|s| s.0.max(t)).reduce(f64::min)
                };
                // Not across a recorder's seam, whose empty clock the cut
                // closes up: the sound is that much earlier there.
                let seam = from(first).is_some_and(|hi| src.joins.iter().any(|j| j.time > first && j.ends <= hi + 1.0));
                // Nor where the range opens ahead of the first entry point,
                // which the cut starts at: the sound 0.09 s after a
                // broadcast's first picture was running by then, and its
                // correct `--keep 0-6` was "0.087s ahead of the pictures" OFF.
                held.opens_late[k] =
                    !seam && ahead <= 0.0 && !spans.iter().any(|s| s.1 > first - 0.25 && s.0 <= first);
                held.head[k] = from(first).and_then(|hi| {
                    let latest = after_a_sliver(spans, first, end).unwrap_or(Some(hi))?;
                    Some((from(early).unwrap_or(hi).min(first) - first, latest - first))
                });
            }
        }
        if Some(r) == final_range {
            for (k, spans) in sound.iter().enumerate() {
                let to = reach.max(end);
                held.tail[k] = spans.iter().filter(|s| s.0 < to && s.1 > first).map(|s| s.1.min(to)).reduce(f64::max).map(|e| e - end);
            }
        }
        held.ranges += 1;
    }
    Some(held)
}

/// Where the pictures of the range asked for as `a`..`b` begin and end by the
/// plans of its recording, as the cut takes them: a hair before each end.
/// `None` for an end no plan has within a frame. Each end by itself: a range
/// across a recorder's seam is several plans.
fn own_ends(plans: &[crate::RangePlan], (a, b): (f64, f64), fd: f64) -> (Option<f64>, Option<f64>) {
    let near = |t: f64, ends: fn(&crate::RangePlan) -> f64| {
        plans
            .iter()
            .filter(|p| !p.segments.is_empty())
            .map(ends)
            .min_by(|x, y| (x - t).abs().total_cmp(&(y - t).abs()))
            .filter(|x| (x - t).abs() <= fd * 1.001)
    };
    let (from, to) = (near(a, |p| p.t_in), near(b, |p| p.t_out));
    (from.map(|t| t - fd * 1e-3), to.map(|t| t - fd * 1e-3))
}

/// Whether two pictures the source shows `apart` seconds from each other are
/// `ticks` apart, none, in the output, and by more than its clock (`tb`) and
/// a millisecond clock on the way round off: a recording that has two
/// pictures on one instant itself, or a hair apart, is copied as it is.
fn on_one_instant(apart: f64, ticks: i64, tb: f64) -> bool {
    ticks == 0 && apart > (1.5 * tb).max(0.002)
}

/// How much further a file's last picture runs than the last one that decodes,
/// where its last packet is `past` that one's time and a frame is `one`: a
/// second field, half a frame on, is the same picture, and half a second on
/// (a damaged time) is no picture's place.
fn broken_off(past: f64, one: f64) -> f64 {
    if past > 0.75 * one && past < SOUND_SLACK { past } else { 0.0 }
}

/// Where the sound goes on after a hole, where a range opens at `first` in the
/// last packet before it. **The cut leaves that packet out**: the output's
/// first copied frame of sound is one that begins in the range (`min_start`
/// in [`crate::cut`]), here the one after the hole. AAC lost from 0.81 s to
/// 1.26 s, `--keep 0.80-3` was "0.458s behind the pictures" OFF with every
/// frame in its place. A cut that re-encodes has the rest of the packet, so
/// this is only the latest its sound may begin. `None` where no hole follows.
///
/// `Some(None)` where nothing begins in the rest of the range, which ends at
/// `end`: the cut may have none of the track there, and its first sound is the
/// next range's, wherever that has it. AAC lost from 0.52 s to 2.52 s, `--keep
/// 0.51-1.12 --keep 6.884-9` was "0.606s behind the pictures" OFF.
fn after_a_sliver(spans: &[(f64, f64)], first: f64, end: f64) -> Option<Option<f64>> {
    let (from, to) = spans.iter().copied().filter(|s| s.0 < first && s.1 > first).max_by(|x, y| x.1.total_cmp(&y.1))?;
    let next = spans.iter().map(|s| s.0).filter(|&t| t >= first && t < end).reduce(f64::min);
    next.is_none_or(|next| next > to + (to - from) / 2.0).then_some(next)
}

/// How much sound a source's packet holds, for [`held_in`]: what it states,
/// never less than the codec's `frame`, and less a hole an MP4 states with it
/// (`one`: the track's packets hold one frame each; `own` is there where
/// the packet itself says its length).
fn length_held(
    packet: &ff::Packet,
    tb: f64,
    frame: f64,
    one: bool,
    stated: &mut crate::cut::Stated,
    own: Option<&mut (crate::sound::Lengths, bool)>,
) -> f64 {
    let length = (packet.duration().max(0) as f64 * tb).max(frame);
    let before = *stated;
    stated.saw(length);
    let length = match before.frame_before_a_hole(length, frame) {
        Some(alone) if one => alone,
        _ => length,
    };
    match own.and_then(|(l, blocks)| Some((l.own(packet)?, *blocks))) {
        Some((own, blocks)) if before_a_hole(length, own, tb, blocks) => own,
        _ => length,
    }
}

/// The parser that says how long a packet of a track of an MP4 (`mp4`) is by
/// the packet itself, for the codecs that need one, and whether it is of
/// Vorbis. See `unstated` in [`held_in`].
fn own_lengths(par: ff::codec::Parameters, frame: f64, mp4: bool) -> Option<(crate::sound::Lengths, bool)> {
    let blocks = par.id() == ff::codec::Id::VORBIS;
    let asks = matches!(par.id(), ff::codec::Id::OPUS | ff::codec::Id::FLAC | ff::codec::Id::ALAC);
    (mp4 && (blocks || asks && frame <= 0.0)).then(|| (crate::sound::Lengths::new(Some(par)), blocks))
}

/// The sound of track `k` from `a` up to `met`, where the recording has any
/// there: read from where a seek by that track lands. `None` where it lands
/// nowhere near, on the last sound before a long pause, or cannot be read.
fn stored_ahead(
    src: &Source,
    k: usize,
    a: f64,
    met: f64,
    frame: f64,
    one: bool,
    mp4: bool,
) -> Option<Vec<(f64, f64)>> {
    let index = src.audios.get(k)?.stream_index;
    let mut ictx = crate::input::demux(&src.input.url).ok()?;
    let stream = ictx.stream(index)?;
    let tb = f64::from(stream.time_base());
    let mut own = own_lengths(stream.parameters(), frame, mp4);
    let at = (((a - 0.5).max(0.0) + src.start_time) / tb) as i64;
    // SAFETY: a seek of a demuxer this function owns, by a stream it has.
    if unsafe { ff::ffi::av_seek_frame(ictx.as_mut_ptr(), index as i32, at, ff::ffi::AVSEEK_FLAG_BACKWARD) } < 0 {
        return None;
    }
    crate::input::keep_only(&mut ictx, &[index]);
    let mut stated = crate::cut::Stated::default();
    let mut spans: Vec<(f64, f64)> = Vec::new();
    let mut landed = false;
    let mut packets = ictx.read_packets();
    for (stream, packet) in packets.by_ref() {
        if stream.index() != index {
            continue;
        }
        let Some(t) = packet.pts().map(|q| q as f64 * tb - src.start_time) else { continue };
        if !std::mem::replace(&mut landed, true) && t < a - 10.0 {
            return None;
        }
        if t >= met - 1.5 * tb {
            break;
        }
        let length = length_held(&packet, tb, frame, one, &mut stated, own.as_mut());
        // A gap under a tick of the clock is the clock's rounding.
        if let Some(last) = spans.last_mut().filter(|l| t > l.1 && t - l.1 <= 1.5 * tb) {
            last.1 = t;
        }
        spans.push((t, t + length));
    }
    packets.finished().ok()?;
    // Up to where the first read's sound begins, but for a tick.
    if let Some(last) = spans.last_mut().filter(|l| met > l.1 && met - l.1 <= 1.5 * tb) {
        last.1 = met;
    }
    Some(spans)
}

/// Where the cut's pictures end that are up from `first` to `reach`, past a
/// recording's last one: a whole number of fields on, as the cut counts them
/// off at a constant rate; `reach` itself on a variable one.
fn on_whole_fields(video: &crate::VideoInfo, first: f64, reach: f64) -> f64 {
    let field = video.frame_duration() / 2.0;
    if video.variable_rate || !(field.is_finite() && field > 0.0) {
        return reach;
    }
    let end = first + ((reach - first) / field).round() * field;
    if end > first { end } else { reach }
}

/// Where the cut lays a range `a`..`b` of a recording of stills, as its
/// sound ([`crate::cut::sound_span`]), or of a variable one
/// ([`crate::cut::coded_length_unbounded`]); `None` for any other recording. No end
/// for a range to the end of the file. See [`held_in`].
///
/// **Of a variable one as well**, whose range the cut keeps from where it
/// opens to where it ends: a slide show `ffmpeg` wrote into `.mp4` at a
/// picture every 10 s (its average 0.109 a second, so read as variable),
/// cut `--sound-only --keep 5-55 --keep 65-115`, wrote its 100 s of sound
/// and was called "100.011s against 99.203s OFF" -- the first range counted
/// on to where a picture of the average's length from 50 s would stop, the
/// second only to the stated end of the file's last picture.
fn cut_span(src: &Source, a: f64, b: f64) -> Option<(f64, Option<f64>)> {
    let before_the_end = b.partial_cmp(&src.duration) == Some(std::cmp::Ordering::Less);
    // On a variable one whose pictures do come closer, the picture on screen
    // where the range opens goes in there, and the last is held to the
    // range's end. Counted from the picture begun in the half average frame
    // in front of the range, thirteen ranges of a recording of four pictures
    // a second on average were 0.16 s off, and some "10.737s against 11.531s
    // OFF".
    let held_to_the_end = crate::cut::coded_length_unbounded(&src.video);
    if !crate::cut::comes_as_stills(&src.video) && !held_to_the_end {
        return None;
    }
    // One plan per stretch where the range runs across a seam (recordings
    // of stills joined end to end): its start is the first stretch's and
    // its end the last's, as [`crate::sound`] reads them. The last alone put
    // the start at the seam, and the range was counted from the first
    // picture as if it were not a recording of stills at all.
    let mut plans = crate::plan::plan_on(src, &[(a, b)], &crate::plan::PlanOptions::default());
    plans.retain(|p| !p.segments.is_empty());
    let (head, tail) = (plans.first()?, plans.last()?);
    let to = before_the_end.then(|| {
        if crate::cut::comes_as_stills(&src.video) { crate::cut::sound_span(src, tail, false).1 } else { b }
    });
    Some((crate::cut::sound_span(src, head, false).0, to))
}

/// How far a track may have been last heard behind where [`held_in`]'s read
/// stands, in bytes, and still be taken for one that is coming: a few
/// seconds of a broadcast, minutes of a slide show.
const LAGGING: isize = 4 << 20;

/// What the output's pictures should come to, from [`Held`]: how long they
/// run, between `from` and `to` seconds -- the lower end leaves room for a
/// last picture a container gives no length to -- give or take `slack`, and
/// where the recordings come at a rate, how much time in them has no picture
/// in the output and in the sources.
#[derive(Debug, Clone, Copy, Default)]
pub struct Kept {
    pub from: f64,
    pub to: f64,
    pub slack: f64,
    pub holes: Option<(f64, f64)>,
}

impl Kept {
    /// Whether pictures that run `seconds` fit.
    fn fits(&self, seconds: f64) -> bool {
        seconds >= self.from - self.slack && seconds <= self.to + self.slack
    }

    /// Whether the output leaves no more time without pictures than its
    /// sources do.
    fn whole(&self) -> bool {
        self.holes.is_none_or(|(out, src)| out <= src + self.slack)
    }
}

/// The MPEG-4 Part 2 stream record's headers of `src` where they state a
/// VOL ([`crate::cut::mpeg4_config`]), read once per recording for the
/// process: by its name, length and time of writing, as the cut keeps what
/// its key pictures state. Opened once a range before, `--verify` of an
/// hour's Xvid `.avi` in 10 ranges took 4 % longer.
///
/// Only the record: whether the recording's keys state a VOL each was asked
/// here as well, by reading its second and its last key picture, for a range
/// opener the check no longer has (the source side now decodes an MPEG-4
/// range from its own entry picture, given the VOL in force there), and the
/// answer was read and thrown away for every recording asked.
fn mpeg4_record(src: &Source) -> Option<Vec<u8>> {
    type Key = (String, u64, Option<std::time::SystemTime>);
    type Record = Option<Vec<u8>>;
    static RECORDS: std::sync::Mutex<Vec<(Key, Record)>> = std::sync::Mutex::new(Vec::new());
    let meta = std::fs::metadata(&src.input.url).ok();
    let key: Key = (
        src.input.url.clone(),
        meta.as_ref().map_or(0, |m| m.len()),
        meta.and_then(|m| m.modified().ok()),
    );
    if let Some((_, record)) = RECORDS.lock().ok()?.iter().find(|(k, _)| *k == key) {
        return record.clone();
    }
    let record = crate::input::demux(&src.input.url)
        .ok()
        .and_then(|ictx| crate::cut::mpeg4_config(&ictx.stream(src.video.stream_index)?.parameters()));
    if let Ok(mut all) = RECORDS.lock() {
        all.retain(|(k, _)| k.0 != key.0);
        if all.len() >= 8 {
            all.remove(0);
        }
        all.push((key, record.clone()));
    }
    record
}

/// `src` as the source side is to decode the range opening at `from`, where
/// that is not `src` itself: the same recording with its entry points between
/// the last restatement of the H.264 parameter sets and `from` left out, so
/// the read opens where the sets in force there are stated.
///
/// **The cut decodes a set-less key picture by the sets in force, and the
/// check has to as well.** Two encodes put one after the other into a
/// transport stream restate the second one's sets, under the same numbers,
/// only in front of its IDR (see [`crate::cut::sets_in_force`]). The cut puts
/// those in front of a copy that opens on a later key picture carrying none,
/// and its pictures are right; read from that key picture by the stream
/// record's sets -- the first encode's -- the source side decoded something
/// else, and a correct `--keep 16-20` of such a splice was called a mismatch.
///
/// Only an H.264 recording in start codes that can be read by bytes, whose
/// entry picture before `from` carries no sets and where the sets in force
/// are not the record's: a broadcast, whose key pictures carry their own,
/// reads its entry picture's packet and nothing more, and is read as before.
/// `None` also wherever the restatement cannot be placed on an entry point in
/// front of `from` within the cut's own look-back, or a recorder's seam lies
/// between: read as before.
///
/// `known` is the sets an earlier range of the same recording found in force
/// and the byte it found them at, as the cut's own `sets_at_key` keeps them:
/// a later range reads back no further than there. Without it every range
/// of a remux whose sets are stated only at its head read the whole 32 MiB
/// look-back once more -- 600 MB more than 0.8.45 read for an hour's
/// recording cut in 20 ranges.
///
/// H.264 in lengths (MP4, Matroska) and MPEG-4 Part 2 are not opened here:
/// their entry picture is given what is in force instead (see the source side
/// in [`check_placed`]).
fn opened_by_sets_in_force(
    src: &Source,
    from: f64,
    known: &mut Option<(u64, Vec<Vec<u8>>)>,
) -> Option<Source> {
    use crate::bitstream::NalFraming;
    // Kept only where this range's own look-back follows from it: a range
    // that leaves early (a key picture with its own sets) forgets it, and the
    // next reads back as far as ever.
    let was = known.take();
    if src.video.codec != "h264" || src.video.framing != NalFraming::AnnexB || !src.byte_seekable {
        return None;
    }
    let restates = |data: &[u8]| {
        crate::bitstream::nal_payloads(data, NalFraming::AnnexB)
            .iter()
            .any(|n| n.first().is_some_and(|b| matches!(b & 0x1F, 7 | 8)))
    };
    // The entry point the read would open on, as `pictures_in` picks it.
    let entry = src.points.iter().rev().find(|p| p.time <= from + 1e-6)?;
    let at = u64::try_from(entry.pos).ok().filter(|&at| at > 0)?;
    let video = src.video.stream_index;
    let mut ictx = crate::input::demux(&src.input.url).ok()?;
    crate::input::keep_only(&mut ictx, &[video]);
    let record = crate::cut::record_sets_of(&ictx.stream(video)?.parameters());
    let seek = |ictx: &mut crate::input::Demux, to: u64| crate::index::seek_byte(ictx, to as i64);
    if !seek(&mut ictx, at) {
        return None;
    }
    let key = ictx.read_packets().find(|(s, _)| s.index() == video).map(|(_, p)| p)?;
    if u64::try_from(key.position()).ok() != Some(at) || restates(key.data().unwrap_or(&[])) {
        return None;
    }
    let in_force = match was {
        Some((was, sets)) if was <= at => crate::cut::sets_in_force(src, at, was, &sets),
        _ => crate::cut::sets_in_force(src, at, 0, &record),
    };
    *known = Some((at, in_force.clone()));
    if in_force == record {
        return None;
    }
    // **No further back than where the walk met what is in force**, where
    // it kept that: the earliest of the last restatements, in front of `at`,
    // of the sets that are not the record's. That is a byte that restates
    // them, however far back: read back no further than 32 MiB, a splice
    // whose second encode's IDR lies further than that was checked by the
    // first encode's sets, as the cut then copied it, and passed.
    let floor = src.sets_restated.as_ref().and_then(|met| {
        // The last of each kind and number, by where it is in `met`.
        let mut last: Vec<usize> = Vec::new();
        for (i, (_, nal)) in met.iter().enumerate().filter(|(_, (p, _))| *p < at) {
            let key = crate::preview::set_key(nal);
            last.retain(|&j| crate::preview::set_key(&met[j].1) != key);
            last.push(i);
        }
        last.iter()
            .map(|&i| &met[i])
            .filter(|(_, nal)| !record.iter().any(|r| r == nal))
            .map(|(pos, _)| *pos)
            .min()
    });
    // Where they were last restated in front of it, read back as far as the
    // cut reads.
    let mut end = at;
    let mut stated: Option<u64> = None;
    for back in [2u64 << 20, 8 << 20, 32 << 20] {
        let start = at.saturating_sub(back).max(floor.unwrap_or(0));
        if start >= end {
            continue;
        }
        if !seek(&mut ictx, start) {
            return None;
        }
        for (stream, packet) in ictx.read_packets() {
            if stream.index() != video {
                continue;
            }
            let Ok(pos) = u64::try_from(packet.position()) else { continue };
            if pos >= end {
                break;
            }
            if pos >= start && restates(packet.data().unwrap_or(&[])) {
                stated = Some(pos);
            }
        }
        if stated.is_some() || start == floor.unwrap_or(0) {
            break;
        }
        end = start;
    }
    let stated = stated.or(floor)?;
    // The entry point the restatement arrives with, or the last before it.
    let opens = src.points.iter().rev().find(|p| p.pos >= 0 && (p.pos as u64) <= stated && p.time < entry.time)?;
    if src.joins.iter().any(|j| j.at > opens.pos as u64 && j.at <= at) {
        return None;
    }
    let (t0, t1) = (opens.time, entry.time);
    let mut lent = src.clone();
    lent.points.retain(|p| p.time <= t0 || p.time > t1);
    Some(lent)
}

/// Whether the cut's range that ends at `b`, the end of the recording as its
/// container states it, was copied to the end of the file, and so took every
/// picture past `b` with it.
fn copied_to_the_end(duration: f64, fd: f64, plans: &[crate::RangePlan], b: f64) -> bool {
    duration > 0.0
        && b >= duration - fd
        && plans.iter().any(|q| {
            q.t_out >= duration - fd
                && q.segments
                    .last()
                    .is_some_and(|s| s.kind == crate::plan::SegmentKind::Copy && s.copy_until.is_none())
        })
}

/// Where the range that ends at `b` is written to, where the planner ran its
/// re-encoded tail on past the length the container states, to the end of the
/// last picture (`past_the_stated_end` in [`crate::plan`]); `b` for any other.
/// That far and no further, so that sound past the last picture is still
/// told: held to the length, the right cut of an `ffmpeg -t -c copy` file read
/// "ahead of the pictures" OFF.
fn run_on(duration: f64, fd: f64, plans: &[crate::RangePlan], b: f64) -> f64 {
    if duration <= 0.0 || b < duration - fd {
        return b;
    }
    plans.iter().map(|q| q.t_out).filter(|&t| t > duration + 1e-6).fold(b, f64::max)
}

/// A piece's ranges as the cut writes them: less [`Source::unwritten`], the
/// clock at a recorder's seam from where the pictures before it stop to the
/// first entry point after it. The piece after one is kept only where it is
/// more than half a picture long, as the planner keeps it only where an entry
/// point lies inside it. The ranges as they are for every recording without
/// seams.
///
/// Asked of [`crate::sound`] itself rather than worked out again here: the
/// file of sound alone is measured against the very ranges it was written
/// from, so the two cannot come to differ.
fn written_ranges(p: &Piece) -> Vec<(f64, f64)> {
    crate::sound::written(p.src, p.ranges)
}

/// How long the crossings that overlap two pieces' sound take out of it.
///
/// The arithmetic of `overlapped` in [`crate::sound`], which writes the file:
/// each side gives at most half its range, and nothing follows the last.
fn crossed(pieces: &[Piece], after: &[crate::transition::Transition]) -> f64 {
    let room = |r: Option<&(f64, f64)>| r.map_or(0.0, |&(a, b)| ((b - a) / 2.0).max(0.0));
    (0..pieces.len().saturating_sub(1))
        .filter_map(|n| Some((n, after.get(n)?)))
        .filter(|(_, t)| t.kind.overlaps())
        .map(|(n, t)| {
            t.takes()
                .1
                .min(room(pieces[n].ranges.last()))
                .min(room(pieces[n + 1].ranges.first()))
                .max(0.0)
        })
        .sum()
}

/// How much of a piece's ranges its recording has no sound for.
///
/// All of them for a recording with no sound track. Otherwise what lies
/// before the latest of its tracks' first sound and after the earliest of
/// their last: read off the file's first and last few seconds, and only for
/// a piece with a range near either end -- in between, the sound runs, bar
/// a recorder's seams, which [`seam_missing`] measures.
///
/// Comes back with the span it measured, `(0, inf)` where it measured none,
/// so that what lies outside it is not counted a second time at a seam.
fn sound_missing(
    p: &Piece,
    within: &dyn Fn(&Piece, &(f64, f64)) -> f64,
) -> (f64, (f64, f64)) {
    const NEAR: f64 = 10.0;
    let unmeasured = (0.0, f64::INFINITY);
    let whole: f64 = p.ranges.iter().map(|r| within(p, r)).sum();
    if p.src.audios.is_empty() {
        return (whole, unmeasured);
    }
    let duration = p.src.duration;
    let head = p.ranges.iter().any(|&(a, _)| a < NEAR);
    let tail = duration > 0.0 && p.ranges.iter().any(|&(_, b)| b > duration - NEAR);
    if !head && !tail {
        return (0.0, unmeasured);
    }
    let Some((from, to)) = sound_span(p.src, head, tail, NEAR) else { return (0.0, unmeasured) };
    // What of each range lies inside the span.
    let inside: f64 = p
        .ranges
        .iter()
        .map(|r| {
            let end = if duration > 0.0 { r.1.min(duration) } else { r.1 };
            (end.min(to) - r.0.max(0.0).max(from)).max(0.0)
        })
        .sum();
    ((whole - inside).max(0.0), (from, to))
}

/// How much of a piece's ranges each of its sound tracks has no sound for at
/// the seams of a recorder's clip, by the track's place in
/// [`Source::audios`].
///
/// **A recorder's clip can lose seconds of one track where it was paused.**
/// On one BD-RE recorder's clip the second track stops 3.2 s before a seam
/// that the pictures and the first track run straight through, and a cut
/// across it, which carries the recording faithfully, was reported as that
/// track running short. [`sound_missing`] only reads the two ends of the
/// file, so each seam a range reaches is read as well: the last sound before
/// it and the first after, track by track. Only what the recording lacks is
/// allowed for: a track the cut loses where the recording has it is still
/// reported. Where a read cannot say -- no sound of a track on one side
/// within the stretch read -- the hole is taken as only as long as what was
/// read, so that what is allowed for is never more than was measured.
///
/// `span` is where [`sound_missing`] found the sound running; what lies
/// outside it is counted there already.
fn seam_missing(p: &Piece, span: (f64, f64)) -> Vec<f64> {
    const BACK: f64 = SEAM_BACK;
    const ON: f64 = SEAM_ON;
    let src = p.src;
    let mut out = vec![0.0; src.audios.len()];
    if out.is_empty() || src.joins.is_empty() {
        return out;
    }
    let duration = src.duration;
    let ranges: Vec<(f64, f64)> = p
        .ranges
        .iter()
        .map(|&(a, b)| {
            let end = if duration > 0.0 { b.min(duration) } else { b };
            (a.max(0.0).max(span.0), end.min(span.1))
        })
        .filter(|(a, b)| b > a)
        .collect();
    for (n, j) in src.joins.iter().enumerate() {
        let next = src.joins.get(n + 1);
        let until = next.map_or(j.time + ON, |x| x.ends.min(j.time + ON));
        if !ranges.iter().any(|&(a, b)| a < until && b > j.ends - BACK) {
            continue;
        }
        let Some((holes, pictures_stop)) = seam_holes(src, j, next, BACK, until) else { continue };
        // Where the pictures in front of the seam stop, as read here: the
        // clock between there and the seam holds no picture, and what the
        // sound lacks there is not the recording's to excuse. Taken from
        // the stream rather than from `ends` alone, which is the index's
        // estimate of the same thing -- the estimate the cut was planned on.
        // Where it stood seconds past the last picture, the cut held that
        // picture and wrote silence for as long, and the silence was allowed
        // for here as the recording's own: an 8.8 s frozen picture passed.
        let stops = pictures_stop.map_or(j.ends, |p| p.min(j.ends));
        for (k, hole) in holes.into_iter().enumerate() {
            out[k] += hole_in(&ranges, hole, (stops, j.time));
        }
    }
    out
}

/// How far before a recorder's seam [`seam_missing`] begins its read, and how
/// far after it the first sound of each track is looked for. The ends of the
/// file are read as far ([`sound_missing`]'s `NEAR`), and the hole that was
/// measured is 3.2 s.
const SEAM_BACK: f64 = 10.0;
const SEAM_ON: f64 = 10.0;

/// How far past a seam [`seam_holes`] reads on for the pictures in front of
/// it, once the sound has been read, where no picture of the next stretch
/// turns up to say they are all out: the most a recorder's tail is read for
/// in [`crate::index`].
const PICTURES_PAST: u64 = 8 << 20;

/// How much of a piece's ranges each of its sound tracks has no sound for
/// where the track itself begins or ends inside them, by the track's place in
/// [`Source::audios`].
///
/// **A broadcast's second track can stop in the middle of a recording**: it
/// belongs to the programme before, and the cut keeps it where the ranges
/// hold it ([`crate::cut`]'s `heard_in`). [`sound_missing`] reads only the
/// two ends of the file and [`seam_missing`] only a recorder's seams, so a
/// faithful cut keeping some of the track and some of what follows it was
/// reported as that track running short. Each range is looked into here, a
/// second and a half at each end: a track sounding at both is taken to run
/// between, as the file's middle is above; where it is not, the range is
/// halved until the stretch where it starts or stops is short enough to read
/// whole. Only what the recording lacks is allowed for -- a track the cut
/// loses where the recording has it is still reported -- and a read that
/// fails allows nothing.
///
/// `span` is where [`sound_missing`] found the sound running, and the
/// stretches around a recorder's seam are [`seam_missing`]'s: what lies
/// there is counted there, not a second time here.
fn track_ends(p: &Piece, span: (f64, f64), stop: &AtomicBool) -> Vec<f64> {
    let src = p.src;
    let none = vec![0.0; src.audios.len()];
    if none.is_empty() {
        return none;
    }
    let duration = src.duration;
    let mut ranges: Vec<(f64, f64)> = p
        .ranges
        .iter()
        .map(|&(a, b)| {
            let end = if duration > 0.0 { b.min(duration) } else { b };
            (a.max(0.0).max(span.0), end.min(span.1))
        })
        // A range to an end nobody knows is not one that can be halved.
        .filter(|(a, b)| b > a && b.is_finite())
        .collect();
    for (n, j) in src.joins.iter().enumerate() {
        let until = src.joins.get(n + 1).map_or(j.time + SEAM_ON, |x| x.ends.min(j.time + SEAM_ON));
        let (w0, w1) = (j.ends - SEAM_BACK, until);
        ranges = ranges
            .into_iter()
            .flat_map(|(a, b)| [(a, b.min(w0)), (a.max(w1), b)])
            .filter(|(a, b)| b > a)
            .collect();
    }
    if ranges.is_empty() {
        return none;
    }
    let Ok(ictx) = crate::input::demux(&src.input.url) else { return none };
    let mut ears = Ears {
        src,
        ictx,
        tracks: src.audios.iter().map(|a| a.stream_index).collect(),
        heard: Vec::new(),
        // Two looks a range, and room for the halvings of the few where a
        // track starts or stops: a track that comes and goes all through a
        // long range is given up on rather than read for minutes.
        reads: 64 + 4 * ranges.len(),
        stop,
    };
    let mut out = none.clone();
    for &(a, b) in &ranges {
        for (k, o) in out.iter_mut().enumerate() {
            match ears.lacks(k, a, b) {
                Some(l) => *o += l,
                None => return none,
            }
        }
    }
    out
}

/// Each track's first packet in a stretch and the end of its last, where it
/// has any there.
type Heard = Vec<Option<(f64, f64)>>;

/// The reads [`track_ends`] makes of one recording, each kept for the other
/// tracks to be answered from.
struct Ears<'a> {
    src: &'a Source,
    ictx: crate::input::Demux,
    tracks: Vec<usize>,
    /// `(from, to)` and each track's first packet and the end of its last
    /// inside it, where it has any.
    heard: Vec<((f64, f64), Heard)>,
    /// Reads left before the answer is given up on.
    reads: usize,
    stop: &'a AtomicBool,
}

impl Ears<'_> {
    /// Each look at a range's end or middle.
    const LOOK: f64 = 1.5;
    /// A stretch this short is read whole rather than halved.
    const WHOLE: f64 = 6.0;
    /// Less than this at an edge is a frame, or the spacing of a track's
    /// packets, and not a track that stops.
    const EDGE: f64 = 0.25;

    /// How much of `[x, y)` track `k` has no sound for.
    fn lacks(&mut self, k: usize, x: f64, y: f64) -> Option<f64> {
        if y - x <= Self::WHOLE {
            return Some(match self.heard(x, y)?[k] {
                None => y - x,
                Some((first, last)) => self.edges(x, y, first, last),
            });
        }
        let head = self.heard(x, x + Self::LOOK)?[k];
        let tail = self.heard(y - Self::LOOK, y)?[k];
        let mid = (x + y) / 2.0;
        match (head, tail) {
            (Some((first, _)), Some((_, last))) => Some(self.edges(x, y, first, last)),
            (None, None) => {
                let m = mid - Self::LOOK / 2.0;
                if self.heard(m, m + Self::LOOK)?[k].is_none() {
                    Some(y - x)
                } else {
                    Some(self.lacks(k, x, mid)? + self.lacks(k, mid, y)?)
                }
            }
            _ => Some(self.lacks(k, x, mid)? + self.lacks(k, mid, y)?),
        }
    }

    /// What lies between `[x, y)`'s ends and a track's first and last sound
    /// inside it, where that is more than a frame.
    fn edges(&self, x: f64, y: f64, first: f64, last: f64) -> f64 {
        let gap = |g: f64| if g > Self::EDGE { g } else { 0.0 };
        gap(first - x) + gap(y - last)
    }

    /// Each track's first packet in `[x, y)` and the end of its last.
    fn heard(&mut self, x: f64, y: f64) -> Option<Heard> {
        if let Some((_, h)) = self.heard.iter().find(|(r, _)| *r == (x, y)) {
            return Some(h.clone());
        }
        if self.reads == 0 || self.stop.load(Ordering::Relaxed) {
            return None;
        }
        self.reads -= 1;
        let start = self.src.start_time;
        let mut got: Heard = vec![None; self.tracks.len()];
        let from = (x - 1.0).max(0.0);
        if from <= 0.0 {
            // **The head, as the file of sound alone reads it**: each track
            // from where [`head_of`] puts it. Sought instead, a Matroska file
            // is read from its first key picture's cluster, and a broadcast
            // copied into one (`ffmpeg -c copy`) sends 0.9 s of sound ahead
            // of that picture in a cluster of its own: the read began after
            // it, and the track was taken to start 0.9 s in -- allowed for as
            // the recording's own, which let a file of sound alone that had
            // lost those 0.9 s pass.
            for (k, &track) in self.tracks.iter().enumerate() {
                let mut ictx = head_of(self.src, track)?;
                let mut one = vec![None; self.tracks.len()];
                listen(&mut ictx, &self.tracks, start, (x, y), &mut one)?;
                got[k] = one[k];
            }
        } else {
            crate::input::keep_everything(&mut self.ictx);
            let target = ((from + start) * ff::ffi::AV_TIME_BASE as f64) as i64;
            self.ictx.seek(target, ..target).ok()?;
            crate::input::keep_with_pictures(&mut self.ictx, &self.tracks);
            listen(&mut self.ictx, &self.tracks, start, (x, y), &mut got)?;
        }
        self.heard.push(((x, y), got.clone()));
        Some(got)
    }
}

/// Read on from where `ictx` stands, putting each of `tracks`' first packet
/// in `[x, y)` and the end of its last into `got`. `None` where the read
/// stopped on an error.
fn listen(
    ictx: &mut crate::input::Demux,
    tracks: &[usize],
    start: f64,
    (x, y): (f64, f64),
    got: &mut Heard,
) -> Option<()> {
    let mut packets = ictx.read_packets();
    let mut past_stop = crate::index::PastStop::default();
    for (stream, packet) in packets.by_ref() {
        let Some(k) = tracks.iter().position(|&i| i == stream.index()) else {
            // The pictures say when the stretch is over: sound is laid
            // into a stream up to a second either side of them. By where
            // the file stands (decode time), not when a picture is shown:
            // a recording with B pictures stores the one shown after a long
            // still right after the still, among the still's own sound
            // ([`crate::audio::read_reached`]), and asked of its
            // presentation time the read stopped there and a cut's own
            // recording was said to have seconds less sound than it has.
            // Past one picture whose time alone is damage: see
            // [`crate::index::PastStop`].
            if let Some(t) = crate::audio::read_reached(&stream, &packet, start) {
                if past_stop.ends(t, y + 1.5, t > y + 1.5) {
                    break;
                }
            }
            continue;
        };
        let Some(t) = crate::input::packet_time(&stream, &packet, start) else { continue };
        if t >= x && t < y {
            let end = t + packet.duration().max(0) as f64 * f64::from(stream.time_base());
            got[k] = Some(got[k].map_or((t, end), |(f, l)| (f.min(t), l.max(end))));
        }
    }
    // A read that stopped on an error says nothing it can be held to.
    packets.finished().ok()
}

/// A recording opened to read sound track `track` from its head, the way
/// the file of sound alone reads it ([`crate::sound`]'s `take_range` at a
/// range that opens at the head): positioned by
/// [`crate::sound::sound_from_head`], then everything but the track and the
/// pictures switched off. The one head rule for every read here that starts
/// at the head: two rules once measured the same recording two ways (see
/// [`sound_span`] and [`Ears::heard`]). `None` where it cannot be read so.
fn head_of(src: &Source, track: usize) -> Option<crate::input::Demux> {
    let mut ictx = crate::input::demux(&src.input.url).ok()?;
    crate::sound::sound_from_head(&mut ictx, &src.input.url, track).ok()?;
    crate::input::keep_with_pictures(&mut ictx, &[track]);
    Some(ictx)
}

/// How much of `ranges` a track's `hole` covers, leaving out `between`: the
/// stretch from where the pictures before a seam end to where the ones after
/// it begin, which the pictures lack as much as the sound does.
fn hole_in(ranges: &[(f64, f64)], (h0, h1): (f64, f64), (ends, time): (f64, f64)) -> f64 {
    let over = |x0: f64, x1: f64| -> f64 {
        ranges.iter().map(|&(a, b)| (b.min(x1) - a.max(x0)).max(0.0)).sum()
    };
    if h1 <= h0 {
        return 0.0;
    }
    over(h0, h1.min(ends)) + over(h0.max(time.max(ends)), h1)
}

/// What [`seam_holes`] finds at one seam: each sound track's hole, and where
/// the pictures in front of the seam stop.
type SeamHoles = (Vec<(f64, f64)>, Option<f64>);

/// Each sound track's hole at one seam: from the end of its last packet
/// before the seam to the start of its first after it. Read by byte, as the
/// cut reads a stretch (see [`crate::restamp::Seam`]): over a seam the times
/// need not climb with the bytes, so which side a packet is on is its
/// position. `None` where the recording cannot be read.
///
/// With it, where the pictures in front of the seam stop being shown, where
/// the read met any: the latest end of a picture packet placed before the
/// seam. Packets the recorder cut short are counted too, so this is never
/// earlier than the last whole picture -- it is held against `ends` only to
/// pull it back.
fn seam_holes(
    src: &Source,
    j: &crate::restamp::Seam,
    next: Option<&crate::restamp::Seam>,
    back: f64,
    until: f64,
) -> Option<SeamHoles> {
    let tracks: Vec<(usize, f64)> =
        src.audios.iter().map(|a| (a.stream_index, a.time_base)).collect();
    let mut ictx = crate::input::demux(&src.input.url).ok()?;
    let want = j.ends - back;
    // The last entry point of the stretch before that is far enough ahead.
    let landing = src
        .points
        .iter()
        .rfind(|p| p.pos >= 0 && (p.pos as u64) < j.at && p.time <= want);
    let placed = match landing {
        Some(p) if src.byte_seekable => crate::index::seek_byte(&mut ictx, p.pos),
        _ => false,
    };
    if !placed {
        let target = ((want.max(0.0) + src.start_time) * ff::ffi::AV_TIME_BASE as f64) as i64;
        ictx.seek(target, ..target).ok()?;
    }
    let wall = next.map(|x| x.at);
    let mut read_at: Option<u64> = None;
    // Where the last picture packet with a position of its own stood. A
    // picture packet without one -- the second field of a field-coded frame
    // -- goes with the picture packet before it, not with the sound after
    // the seam that may have been read in between (as `StretchRead` in
    // [`crate::index`] places it).
    let mut video_at: Option<u64> = None;
    // The earliest time read before the seam: where a track has nothing
    // before it, its hole is known to reach back at least that far.
    let mut opened: Option<f64> = None;
    let mut last: Vec<Option<f64>> = vec![None; tracks.len()];
    let mut first: Vec<Option<f64>> = vec![None; tracks.len()];
    // Where the pictures before the seam stop, and whether a picture of the
    // stretch after it has come out yet: a demuxer hands a picture over only
    // when the next one on its track begins, so the last ones in front of
    // the seam arrive after the sound behind it, and the read is not over
    // until a picture past the seam has been read.
    let fd = src.video.frame_duration();
    let mut pictures_stop: Option<f64> = None;
    let mut pictures_past = false;
    // Whether the sound has been read as far as it ever was: from then on
    // the read goes on for the pictures alone, a tail's length past the
    // seam at most.
    let mut heard = false;
    let mut reading = ictx.read_packets();
    for (stream, packet) in reading.by_ref() {
        let picture = stream.index() == src.video.stream_index;
        if packet.position() >= 0 {
            read_at = Some(packet.position() as u64);
            if picture {
                video_at = read_at;
            }
        }
        let placed = if picture { video_at.or(read_at) } else { read_at };
        let Some(at) = placed else { continue };
        if wall.is_some_and(|w| at >= w) {
            break;
        }
        if heard && (pictures_past || at >= j.at.saturating_add(PICTURES_PAST)) {
            break;
        }
        let k = tracks.iter().position(|t| t.0 == stream.index());
        let tb = k.map_or_else(|| f64::from(stream.time_base()), |k| tracks[k].1);
        let Some(t) = packet.pts().map(|p| p as f64 * tb - src.start_time) else { continue };
        if at < j.at {
            if picture {
                let held = packet.duration() as f64 * tb;
                let end = t + if held > 0.0 { held.min(3.0 * fd) } else { fd };
                pictures_stop = Some(pictures_stop.map_or(end, |s: f64| s.max(end)));
            }
            if heard {
                continue;
            }
            opened = Some(opened.map_or(t, |o: f64| o.min(t)));
            if let Some(k) = k {
                let end = t + packet.duration().max(0) as f64 * tb;
                last[k] = Some(last[k].map_or(end, |l: f64| l.max(end)));
            }
        } else {
            pictures_past |= picture;
            if heard {
                continue;
            }
            if let Some(k) = k {
                first[k] = Some(first[k].map_or(t, |f: f64| f.min(t)));
            }
            if t > until || first.iter().all(Option::is_some) {
                heard = true;
            }
        }
    }
    // A read that stopped on an error says nothing it can be held to.
    reading.finished().ok()?;
    let opened = opened.unwrap_or(j.ends).max(j.ends - back);
    Some((
        last.iter()
            .zip(&first)
            .map(|(l, f)| (l.unwrap_or(opened), f.unwrap_or(until)))
            .collect(),
        pictures_stop,
    ))
}

/// Where a recording's sound begins and ends, as the latest first packet and
/// the earliest last one among its tracks. `None` where it cannot be read.
fn sound_span(src: &Source, head: bool, tail: bool, near: f64) -> Option<(f64, f64)> {
    let tracks: Vec<(usize, f64)> =
        src.audios.iter().map(|a| (a.stream_index, a.time_base)).collect();
    let time = |packet: &ff::Packet, tb: f64| {
        packet.pts().map(|p| p as f64 * tb - src.start_time)
    };
    // What each read hands over: the tracks, and the pictures that say when
    // the stretch is over -- not the subtitles. A Matroska file's WebVTT
    // block libavformat cannot parse costs every stream the cluster it sits
    // in while it is read, and with it left on, a video site's recording
    // came back with its sound starting 1.5 s late: allowed for as the
    // recording's own, which let a cut that lost that much of it pass.
    let indices: Vec<usize> = tracks.iter().map(|t| t.0).collect();
    let mut from = 0.0_f64;
    if head {
        // Each track from its head as the file of sound alone reads it: see
        // [`head_of`].
        let mut first: Vec<Option<f64>> = vec![None; tracks.len()];
        for (k, &(index, tb)) in tracks.iter().enumerate() {
            let mut ictx = head_of(src, index)?;
            for (stream, packet) in ictx.read_packets() {
                if stream.index() != index {
                    // Where the file stands, as in [`listen`].
                    if crate::audio::read_reached(&stream, &packet, src.start_time)
                        .is_some_and(|t| t > near)
                    {
                        break;
                    }
                    continue;
                }
                let Some(t) = time(&packet, tb) else { continue };
                first[k] = Some(t);
                break;
            }
        }
        from = first.iter().flatten().fold(0.0, |m, &t| m.max(t));
    }
    let mut to = f64::INFINITY;
    if tail && src.duration > 0.0 {
        let mut ictx = crate::input::demux(&src.input.url).ok()?;
        let target = ((src.duration - near).max(0.0) + src.start_time) * ff::ffi::AV_TIME_BASE as f64;
        let target = target as i64;
        ictx.seek(target, ..target).ok()?;
        crate::input::keep_with_pictures(&mut ictx, &indices);
        let mut last: Vec<Option<f64>> = vec![None; tracks.len()];
        // Where the read was sent. A transport stream hands a track's last
        // packet over only when the file ends, wherever the track stopped:
        // a broadcast's second track that ended with the programme before
        // came back here at that time, as if it were this stretch's, and
        // everything after it was allowed for in every track -- a track the
        // cut really lost there passed. A packet from well before the
        // stretch read is that, and not where the track stops near the end.
        let sent = (src.duration - near).max(0.0) - 1.0;
        for (stream, packet) in ictx.read_packets() {
            let Some(k) = tracks.iter().position(|t| t.0 == stream.index()) else { continue };
            let Some(t) = time(&packet, tracks[k].1) else { continue };
            if t < sent {
                continue;
            }
            let end = t + packet.duration().max(0) as f64 * tracks[k].1;
            last[k] = Some(last[k].map_or(end, |l: f64| l.max(end)));
        }
        // A track with nothing near the end has stopped before it, and the
        // reading says nothing about where: left out rather than guessed.
        to = last.iter().flatten().fold(f64::INFINITY, |m, &t| m.min(t));
    }
    Some((from, to))
}

/// Where the output's picture track ends, on its own clock, where the
/// container states it: an MP4's track length (the last sample's duration
/// is the last picture's), and the `DURATION` libavformat's Matroska muxer
/// writes for each track. Not a transport stream's, which is libavformat's
/// own estimate.
fn track_end(ictx: &crate::input::Demux, video: Option<usize>) -> Option<f64> {
    let format = ictx.format();
    let name = format.name();
    let s = ictx.stream(video?)?;
    let tb = f64::from(s.time_base());
    if name.contains("mp4") || name.contains("mov") {
        let (start, d) = (s.start_time(), s.duration());
        if d <= 0 || d == ff::ffi::AV_NOPTS_VALUE {
            return None;
        }
        let start = if start == ff::ffi::AV_NOPTS_VALUE { 0 } else { start };
        return Some((start + d) as f64 * tb);
    }
    if name.contains("matroska") {
        // Through `crate::tag`, which checks the bytes: `get` hands them
        // back as a `str` unchecked (see there).
        let tag = crate::tag(&s.metadata(), "DURATION")?;
        let mut secs = 0.0;
        for part in tag.split(':') {
            secs = secs * 60.0 + part.trim().parse::<f64>().ok()?;
        }
        return secs.is_finite().then_some(secs);
    }
    None
}

/// The output's frame rate, for the length of its last picture.
fn frame_rate(ictx: &crate::input::Demux, video: Option<usize>, fallback: f64) -> f64 {
    let r = video
        .and_then(|i| ictx.stream(i))
        .map(|s| f64::from(s.avg_frame_rate()))
        .filter(|r| r.is_finite() && *r > 0.0);
    r.unwrap_or(if fallback > 0.0 { fallback } else { 30.0 })
}

#[cfg(test)]
mod tests {
    use super::{
        after_a_sliver, before_a_hole, before_the_end, broken_off, closest, copied_to_the_end, covered, empty_first, front_of, gap_step, held_on, hole_in, holes, in_front, late_start, on_one_instant, own_ends, rest_of_the_last, run_on, silence_holds,
        unstated_length, Held, Kept, Report, Sound, Stops,
    };

    /// What [`Stops`] hands on of pictures read at `times`, and the place it
    /// stopped at (`times.len()` where the read ran out).
    fn stopped(end: f64, times: &[f64]) -> (Vec<(f64, usize)>, usize) {
        let mut stops = Stops::new(f64::NEG_INFINITY, end, 1.0 / 30.0, 1.0 / 30.0);
        let mut out = Vec::new();
        for (i, &t) in times.iter().enumerate() {
            let (handed, going) = stops.push(t, || i);
            out.extend(handed.into_iter().map(|(t, k)| (t, k.unwrap_or(i))));
            if !going {
                return (out, i);
            }
        }
        out.extend(stops.finish().into_iter().map(|(t, k)| (t, k.unwrap_or(usize::MAX))));
        (out, times.len())
    }

    /// A picture whose time alone is damaged far ahead is handed on in its
    /// slot and the read goes on to the range's end; an ordinary range stops
    /// at its end as the read itself stops.
    #[test]
    fn a_damaged_time_does_not_end_the_range() {
        let fd = 1.0 / 30.0;
        let mut times: Vec<f64> = (0..900).map(|k| k as f64 * fd).collect();
        let (out, at) = stopped(20.0 - 1e-6, &times);
        assert_eq!((out.len(), at), (600, 600));
        times[300] += 4444.0;
        let (out, at) = stopped(20.0 - 1e-6, &times);
        assert_eq!((out.len(), at), (600, 600));
        assert!((out[300].0 - 10.0).abs() < fd / 4.0 && out[300].1 == 300, "{:?}", out[300]);
        assert!(out.windows(2).all(|w| w[1].0 > w[0].0 && w[1].1 == w[0].1 + 1));
        // A second one among the pictures after it, damaged further; and one
        // in the last pictures of the recording.
        let mut two = times.clone();
        two[309] += 5000.0;
        let (out, at) = stopped(20.0 - 1e-6, &two);
        assert_eq!((out.len(), at), (600, 600));
        assert!(out.windows(2).all(|w| w[1].0 > w[0].0 && w[1].1 == w[0].1 + 1));
        let mut last = times[..340].to_vec();
        last[300] = 10.0 + 4444.0;
        let (out, _) = stopped(20.0, &last);
        assert_eq!(out.len(), 340);
        assert!(out.windows(2).all(|w| w[1].0 > w[0].0));
        // Near the end, 19 after it: the slot it leaves among them says it
        // (see `tail_gap` in [`crate::index`]); one after it is too few.
        assert_eq!(stopped(20.0, &last[..320]).0.len(), 320);
        assert_eq!(stopped(20.0, &last[..302]).0.len(), 300);
        // The range ends right at the damaged picture: it is put back, and
        // that is past the range's end.
        let (out, _) = stopped(10.0 - 1e-6, &times);
        assert_eq!(out.len(), 300);
    }

    /// Near the end of the recording the packets decoded after a damaged
    /// picture are what is weighed where the caller can read them; the 30
    /// pictures decoded after it say it too, by the slot it leaves among
    /// them.
    #[test]
    fn the_end_of_a_recording_counts_the_packets() {
        let fd = 1.0 / 30.0;
        let run = |told: Option<Vec<f64>>| {
            let mut stops = Stops::new(f64::NEG_INFINITY, 20.0 - 1e-6, fd, fd);
            let mut out = 0;
            for k in 0..=330usize {
                let t = k as f64 * fd + if k == 300 { 4444.0 } else { 0.0 };
                let (handed, going) = stops.push(t, || k);
                out += handed.len();
                assert!(going);
            }
            let asked = std::cell::Cell::new(None);
            let rest = stops.finish_with(|t, before| {
                asked.set(Some((t, before)));
                told.clone()
            });
            assert_eq!(asked.get(), Some((300.0 * fd + 4444.0, 299.0 * fd)));
            out + rest.len()
        };
        assert_eq!(run(None), 331);
        let packets: Vec<f64> = (298..=333).filter(|&k| k != 300).map(|k| k as f64 * fd).collect();
        assert_eq!(run(Some(packets)), 331);
        // Told no more than came: the same.
        assert_eq!(run(Some((301..=330).map(|k| k as f64 * fd).collect())), 331);
    }

    /// A range opening on the damaged picture: the picture up before it,
    /// which the read hands on judged by the damaged time, is not the cut's
    /// once it is put back; ahead of an ordinary first picture it is handed
    /// on as the read handed it.
    #[test]
    fn the_picture_up_before_a_damaged_opening_is_not_kept() {
        let fd = 1.0 / 30.0;
        let from = 300.0 * fd - 1e-5;
        let run = |times: &[f64]| {
            let mut stops = Stops::new(from, 20.0, fd, fd);
            let mut out = Vec::new();
            for (i, &t) in times.iter().enumerate() {
                let (handed, going) = stops.push(t, || i);
                out.extend(handed.into_iter().map(|(t, k)| (t, k.unwrap_or(i))));
                assert!(going);
            }
            out.extend(stops.finish().into_iter().map(|(t, k)| (t, k.unwrap_or(usize::MAX))));
            out
        };
        let mut times: Vec<f64> = vec![299.0 * fd, 300.0 * fd + 4444.0];
        times.extend((301..400).map(|k| k as f64 * fd));
        let out = run(&times);
        assert_eq!(out.len(), 100);
        assert_eq!(out[0].1, 1);
        assert!((out[0].0 - 300.0 * fd).abs() < fd / 4.0);
        // Held over a gap in the range's own pictures: handed on first.
        let mut times: Vec<f64> = vec![299.0 * fd];
        times.extend((310..400).map(|k| k as f64 * fd));
        let out = run(&times);
        assert_eq!((out.len(), out[0].1, out[1].1), (91, 0, 1));
        // And where nothing came after it.
        assert_eq!(run(&[299.0 * fd]), vec![(299.0 * fd, 0)]);
    }

    /// A still held past the rule's reach, a clock that jumps, and the last
    /// picture of a recording stop the read where it stopped before; a copy
    /// to the end reads on past the recording's stated length.
    #[test]
    fn a_hold_a_jump_and_the_last_picture_still_end_it() {
        let fd = 1.0 / 30.0;
        // A 70 s still, then the pictures after it.
        let mut times: Vec<f64> = (0..100).map(|k| k as f64 * fd).collect();
        times.extend((0..200).map(|k| 100.0 * fd + 70.0 + k as f64 * fd));
        assert_eq!(stopped(10.0, &times), ((0..100).map(|k| (k as f64 * fd, k)).collect(), 101));
        // The last picture after a long still: the read ran out holding it.
        let mut times: Vec<f64> = (0..100).map(|k| k as f64 * fd).collect();
        times.push(100.0);
        let (out, at) = stopped(10.0, &times);
        assert_eq!((out.len(), at), (100, 101));
        // To the end: a picture at the stated length is handed on.
        let times: Vec<f64> = (1..=200).map(|k| k as f64 * 0.04).collect();
        assert_eq!(stopped(f64::INFINITY, &times).0.len(), 200);
        assert_eq!(stopped(8.0 - 4e-5, &times).0.len(), 199);
    }

    /// An `.avi` whose tick is 1/600 s counts its gaps in the frame its stream
    /// states, so that pictures a frame apart are not gaps; nothing else does.
    #[test]
    fn an_avi_tick_is_not_its_frame() {
        let tick = 1.0 / 600.0;
        let frame = 1001.0 / 30000.0;
        assert_eq!(gap_step(tick, Some(30000.0 / 1001.0), true), frame);
        assert_eq!(holes(&[0.0, frame, 2.0 * frame, 3.0 * frame], gap_step(tick, Some(30000.0 / 1001.0), true)), 0.0);
        assert!(holes(&[0.0, frame, 2.0 * frame], tick) > 0.0);
        assert_eq!(gap_step(tick, Some(30000.0 / 1001.0), false), tick);
        assert_eq!(gap_step(frame, Some(60000.0 / 1001.0), true), frame);
        assert_eq!(gap_step(frame, Some(0.0), true), frame);
        assert_eq!(gap_step(frame, None, true), frame);
    }

    /// A low re-encode of the right picture -- far closer to it than to the
    /// pictures either side -- is that picture; one as close to a neighbour,
    /// one with no neighbour to tell by, and one under the floor are not.
    #[test]
    fn a_low_re_encode_of_the_right_picture_is_alike() {
        use super::alike;
        assert!(alike(30.0, None, None));
        assert!(alike(23.0, Some(8.1), Some(10.7)));
        assert!(alike(23.0, Some(8.1), None));
        assert!(!alike(23.0, Some(21.0), Some(10.7)));
        assert!(!alike(23.0, None, None));
        assert!(!alike(18.0, Some(5.0), Some(5.0)));
    }

    /// A track that holds as much sound as the pictures and is laid well
    /// past them -- frames stamped too far apart -- is off; one that ends
    /// within a frame or two of the last picture is not.
    #[test]
    fn sound_laid_past_the_pictures_is_off() {
        let sound = |past: f64| Sound { index: 1, seconds: 59.902, measured: true, short: 0.0, past, over: 0.0, step: None };
        let report = |past: f64| Report {
            pictures: true,
            produced: 1798,
            seconds: 59.993,
            sounds: vec![sound(past)],
            ..Default::default()
        };
        assert_eq!(report(21.032).sound_off(), vec![(1, 21.032)]);
        assert!(report(0.051).sound_off().is_empty());
        assert!(report(0.0).passed());
    }

    /// A recording with 12 s of sound under 10 s of pictures, `--cut 3-4`:
    /// the sound runs 2 s past the last picture, as the recording's does.
    #[test]
    fn sound_the_recording_runs_on_with_is_not_off() {
        let report = |over: f64| Report {
            pictures: true,
            produced: 225,
            seconds: 9.0,
            sounds: vec![Sound { index: 1, seconds: 11.006, measured: true, short: 0.0, past: 2.0, over, step: None }],
            ..Default::default()
        };
        assert!(report(2.0).passed());
        assert_eq!(report(0.0).sound_off().len(), 1);
        // Allowed what the recording runs on for, and no more.
        assert!(!report(1.0).passed());
    }

    /// 60 s of slides, 5 s each, and 8 s of a clip joined on: the pictures
    /// count as 70 s, and it is the sources' 68 the sound is held to.
    #[test]
    fn sound_under_slides_is_held_to_the_sources() {
        let report = |seconds: f64, produced: usize| Report {
            pictures: true,
            produced,
            seconds: 70.0,
            sounds: vec![Sound { index: 1, seconds, measured: true, short: 0.0, past: 0.0, over: 0.0, step: None }],
            kept: Some(Kept { from: 68.008, to: 68.008, slack: 10.5, holes: None }),
            ..Default::default()
        };
        assert!(report(68.011, 14).passed());
        assert_eq!(report(67.3, 14).sound_off().len(), 1);
        assert_eq!(report(70.6, 14).sound_off().len(), 1);
        // Not where the pictures are close enough to say it.
        assert_eq!(report(68.011, 2100).sound_off().len(), 1);
        // Nor with the sound under the last picture's hold gone.
        let mut lost = report(58.0, 14);
        lost.kept = Some(Kept { from: 56.0, to: 68.008, slack: 10.5, holes: None });
        assert_eq!(lost.sound_off().len(), 1);
        // Nor with some of what runs on past the last picture gone.
        let past = |seconds: f64| Report {
            sounds: vec![Sound { index: 1, seconds, measured: true, short: -17.946, past: 17.95, over: 17.946, step: None }],
            kept: Some(Kept { from: 38.054, to: 38.054, slack: 6.0, holes: None }),
            seconds: 38.05,
            ..report(0.0, 5)
        };
        assert!(past(56.0).sound_off().is_empty());
        let off = past(52.992).sound_off();
        assert!(off.len() == 1 && (off[0].1 + 3.004).abs() < 0.001);
        assert!(past(52.992).lines().iter().any(|l| l.contains("(3.004s missing)") && l.ends_with("OFF")));
    }

    /// A track laid 100 ms late holds all its samples and ends inside half a
    /// second of the pictures: only its step says so.
    #[test]
    fn sound_out_of_step_is_off() {
        let report = |step: Option<f64>| Report {
            pictures: true,
            produced: 235,
            seconds: 9.4,
            sounds: vec![Sound { index: 1, seconds: 9.408, measured: true, short: 0.0, past: 0.1, over: 0.0, step }],
            ..Default::default()
        };
        assert!(report(None).passed());
        assert_eq!(report(Some(0.1)).sound_off(), vec![(1, 0.1)]);
        assert!(report(Some(-0.1)).lines().iter().any(|l| l.contains("0.100s ahead of the pictures") && l.ends_with("OFF")));
    }

    /// A track that stops 3.2 s before a seam the pictures run straight
    /// through: the hole is allowed for where a range covers it, and only
    /// there.
    #[test]
    fn a_hole_before_a_seam_counts_where_kept() {
        let seam = (2730.0, 2730.0);
        let hole = (2726.8, 2730.02);
        let across = [(2700.0, 2760.0)];
        assert!((hole_in(&across, hole, seam) - 3.22).abs() < 1e-9);
        // A range ending inside the hole has only its part of it.
        let into = [(2700.0, 2728.0)];
        assert!((hole_in(&into, hole, seam) - 1.2).abs() < 1e-9);
        // Two ranges, one either side, and none of the hole between them.
        let around = [(2700.0, 2726.0), (2731.0, 2760.0)];
        assert_eq!(hole_in(&around, hole, seam), 0.0);
        // No hole: the sound runs on to the seam.
        assert_eq!(hole_in(&across, (2730.0, 2730.0), seam), 0.0);
    }

    /// Where the stretch before a seam ends earlier than the next begins, the
    /// pictures lack that stretch as well, and it is not the sound's to make
    /// up.
    #[test]
    fn a_gap_the_pictures_share_is_not_counted() {
        let seam = (100.0, 101.0);
        let across = [(90.0, 110.0)];
        assert!((hole_in(&across, (99.0, 101.5), seam) - 1.5).abs() < 1e-9);
        assert_eq!(hole_in(&across, (100.2, 100.8), seam), 0.0);
    }

    /// A join that lost a second of its pictures: closed up, it runs a
    /// second short of what its sources hold; left with the hole, it holds
    /// a second the sources do not. Either is called out; a faithful one,
    /// a frame out at each of its two ranges, is not.
    #[test]
    fn pictures_lost_from_a_join_are_counted() {
        let kept = Kept { from: 15.0, to: 15.0, slack: 0.5 + 2.0 / 30.0, holes: Some((0.0, 0.0)) };
        let report = |seconds: f64, gone: f64| Report {
            pictures: true,
            produced: 450,
            seconds,
            kept: Some(Kept { holes: Some((gone, 0.0)), ..kept }),
            ..Default::default()
        };
        assert!(report(15.033, 0.0).pictures_ok());
        assert!(!report(13.967, 0.0).pictures_ok());
        assert!(!report(15.002, 1.031).pictures_ok());
        // A last picture a transport stream gives no length to.
        let ts = Report { kept: Some(Kept { from: 8.333, to: 10.55, ..kept }), ..report(8.333, 0.0) };
        assert!(ts.pictures_ok());
    }

    fn held_of(lead: f64, lead_room: f64, late: (f64, bool)) -> Held {
        Held {
            pictures: 0.0,
            last_held: 0.0,
            holes: 0.0,
            sound: vec![0.0],
            ranges: 0,
            over: vec![0.0],
            outlasted: 0.0,
            rest: 0.0,
            head: vec![None],
            opens_late: vec![false],
            tail: vec![None],
            grain: vec![0.0],
            syncs: vec![0.0],
            ahead: 0.0,
            lead: vec![lead],
            lead_room,
            ahead_lacks: vec![0.0],
            late: vec![late],
        }
    }

    /// `--sound-only --keep 0-3 --keep 10-20` of a recording whose first
    /// entry point comes at 4.125 s keeps the first range's sound; a first
    /// range that reaches the entry point keeps nothing ahead of it, and a
    /// later one what it has.
    #[test]
    fn what_sound_alone_keeps_ahead_of_the_entry_point() {
        assert_eq!(front_of(0.0, 3.0, true, 4.125), Some((0.0, 3.0)));
        assert_eq!(front_of(0.0, 20.0, true, 4.125), None);
        assert_eq!(front_of(3.0, 20.0, false, 4.125), Some((3.0, 4.125)));
        assert_eq!(front_of(5.0, 20.0, false, 4.125), None);
    }

    /// The lead is part of the length expected, not slack a lost second
    /// passes in; the silence a re-encoded file may lay there is slack.
    #[test]
    fn the_lead_is_expected_and_its_silence_allowed() {
        let held = [held_of(7.0, 7.0, (0.0, true)), held_of(0.5, 2.0, (0.0, true))];
        assert_eq!(in_front(&held, &[true, true], 0), (7.5, 1.5));
        // A piece with no track in that place keeps none.
        assert_eq!(in_front(&held, &[true, true], 1), (0.0, 0.0));
        // Which track it is not told: the least of them.
        let mut two = held_of(7.0, 7.0, (0.0, true));
        two.lead.push(3.0);
        assert_eq!(in_front(&[two], &[false], 0), (3.0, 4.0));
    }

    /// What a track lacks ahead of the entry point does not count, and what
    /// it lacks after it is silence the file opens with.
    #[test]
    fn a_late_start_is_expected() {
        assert_eq!(empty_first(&[(3.5, 20.0)], 4.125, 20.0), (0.0, true));
        assert_eq!(empty_first(&[(6.0, 7.0), (4.5, 5.0)], 4.125, 20.0), (0.375, true));
        assert_eq!(empty_first(&[(30.0, 40.0)], 0.0, 2.0), (2.0, false));
        let none = held_of(0.0, 0.0, (2.0, false));
        assert_eq!(late_start(&[none], 0), 0.0);
        let held = [held_of(0.0, 0.0, (2.0, false)), held_of(0.0, 0.0, (0.5, true)), held_of(0.0, 0.0, (9.0, true))];
        assert_eq!(late_start(&held, 0), 2.5);
        assert_eq!(late_start(&held, 1), 0.0);
    }

    /// A range ending just inside a picture of three fields, further into
    /// it, just inside one of two, and inside a still.
    #[test]
    fn a_last_picture_of_three_fields_is_shown_whole() {
        let fd = 1001.0 / 30000.0;
        let (at, three) = (6.09, 6.09 + 1.5 * fd);
        assert!((rest_of_the_last(at, three, at + 0.01, at, fd) - 1.5 * fd).abs() < 1e-9);
        assert_eq!(rest_of_the_last(at, three, at + 0.03, at + fd, fd), 0.0);
        assert_eq!(rest_of_the_last(at, at + fd, at + 0.01, at, fd), 0.0);
        assert_eq!(rest_of_the_last(at, 9.0, 6.5, 6.5, fd), 0.0);
        assert_eq!(rest_of_the_last(at, f64::INFINITY, 6.5, 6.5, fd), 0.0);
    }

    /// Sound laid a second early with nothing in front of it, and a
    /// re-encoded track with its silence.
    #[test]
    fn a_late_track_laid_early_needs_its_silence() {
        assert!(!silence_holds(0.01, 1.0));
        assert!(!silence_holds(0.02, 0.3));
        assert!(silence_holds(0.02, 0.1));
        assert!(silence_holds(2.25, 2.28));
    }

    /// The second of two tracks, 3.6 s late, with its silence and without;
    /// the first; and a cut with pictures, which lays none.
    #[test]
    fn a_late_track_is_told_with_its_silence() {
        let mut held = held_of(0.0, 0.0, (0.0, true));
        held.sound = vec![54.9, 48.5];
        held.late = vec![(0.0, true), (3.6, true)];
        assert_eq!(closest(&held, 0, 1, 52.29, true), Some(1));
        assert_eq!(closest(&held, 0, 1, 48.7, true), Some(1));
        assert_eq!(closest(&held, 0, 1, 54.9, true), Some(0));
        assert_eq!(closest(&held, 0, 1, 52.29, false), Some(0));
        assert_eq!(closest(&held, 0, 0, 48.7, true), Some(0));
        assert_eq!(closest(&held, 2, 1, 48.7, true), None);
    }

    /// Frames of 21 ms, a hole of a second after them, a PES of six frames,
    /// and the first packet read.
    #[test]
    fn a_packet_before_a_hole_is_as_long_as_the_one_before() {
        assert_eq!(unstated_length(0.021, Some(0.021)), 0.021);
        assert_eq!(unstated_length(1.0, Some(0.021)), 0.021);
        assert_eq!(unstated_length(0.128, Some(0.107)), 0.128);
        assert_eq!(unstated_length(1.0, None), 0.5);
        // A track whose sound goes quiet: four frames a packet, then
        // seventeen. Only the first long one can be taken for a hole.
        let (mut before, mut sum) = (None, 0.0);
        for apart in [0.085, 0.085, 0.36, 0.36, 0.36, 0.36] {
            sum += unstated_length(apart, before);
            before = Some(apart);
        }
        assert!((sum - 3.0 * 0.085 - 3.0 * 0.36).abs() < 1e-9);
    }

    /// A joined recording written afresh is held on its last picture to the
    /// end of its sound; one copied is not, and neither is a short output.
    #[test]
    fn a_last_picture_held_over_the_sound_is_expected() {
        assert!(held_on(18.418, 14.371, 4.0));
        assert!(!held_on(14.4, 14.371, 4.0));
        assert!(!held_on(12.0, 14.371, 4.0));
        assert!(!held_on(14.5, 14.371, 0.0));
        let mut held = held_of(0.0, 0.0, (0.0, true));
        (held.pictures, held.sound, held.over) = (10.0, vec![10.0], vec![3.5]);
        (held.outlasted, held.tail) = (4.0, vec![Some(4.0)]);
        held.hold_on();
        assert_eq!((held.pictures, held.sound[0], held.over[0], held.tail[0]), (14.0, 13.5, 0.0, Some(0.0)));
    }

    /// Only a range at the end of the recording, and only where its last
    /// stretch is copied with no picture to stop at.
    #[test]
    fn a_copy_to_the_end_of_the_file_takes_what_lies_past_its_length() {
        use crate::plan::{RangePlan, Segment, SegmentKind::*};
        let ending = |t_out: f64, kind, copy_until| RangePlan {
            t_in: 4.77,
            t_out,
            segments: vec![Segment { kind, start: 4.77, end: t_out, frames: 125, copy_until, seek_from: 0.0, retouch: None }],
        };
        let to_the_end = |plan: RangePlan, b: f64| copied_to_the_end(9.821, 0.04, &[plan], b);
        assert!(to_the_end(ending(9.821, Copy, None), 9.821));
        assert!(!to_the_end(ending(9.821, Copy, None), 9.0));
        assert!(!to_the_end(ending(9.821, Copy, Some(9.6)), 9.821));
        assert!(!to_the_end(ending(9.821, Reencode, None), 9.821));
        assert!(!copied_to_the_end(9.821, 0.04, &[], 9.821));
        // The range's own ends, as the plan moved them.
        let plans = [ending(9.821, Copy, None)];
        let ends = |a, b| own_ends(&plans, (a, b), 0.04);
        assert!(matches!(ends(4.78, 9.821), (Some(f), Some(t)) if (f - 4.76996).abs() < 1e-9 && (t - 9.82096).abs() < 1e-9));
        assert_eq!(ends(4.82, 9.9), (None, None));
        // A re-encoded tail run on to the last picture: to there.
        let ran = |t_out: f64, b: f64| run_on(9.821, 0.04, &[ending(t_out, Reencode, None)], b);
        assert_eq!(ran(9.941, 9.821), 9.941);
        assert_eq!(ran(9.941, 9.0), 9.0);
        assert_eq!(ran(9.821, 9.821), 9.821);
    }

    #[test]
    fn two_pictures_on_one_instant_are_told() {
        let (mp4, mkv) = (1.0 / 90000.0, 0.001);
        assert!(on_one_instant(0.0033, 0, mp4));
        assert!(on_one_instant(0.0333, 0, mkv));
        assert!(!on_one_instant(0.0333, 1, mkv));
        // The source's own pair, one a millisecond clock rounds together, and
        // Ogg's clock of whole frames.
        assert!(!on_one_instant(0.0, 0, mp4));
        assert!(!on_one_instant(0.0009, 0, mkv));
        assert!(!on_one_instant(0.0333, 0, 1.0 / 30.0));
    }

    #[test]
    fn a_file_may_break_off_in_a_picture() {
        let f = 1001.0 / 30000.0;
        assert_eq!(broken_off(3.0 * f, f), 3.0 * f);
        // All of it decoded, a second field, and a damaged time.
        assert_eq!(broken_off(0.0, f), 0.0);
        assert_eq!(broken_off(f / 2.0, f), 0.0);
        assert_eq!(broken_off(23.0, f), 0.0);
    }

    #[test]
    fn a_range_may_open_on_the_last_of_the_sound_before_a_hole() {
        let f = 0.02;
        let run = |a: usize, b: usize| (a..b).map(|i| (i as f64 * f, (i + 1) as f64 * f)).collect::<Vec<_>>();
        let mut spans = run(0, 40);
        assert_eq!(after_a_sliver(&spans, 0.395, 3.0), None);
        spans.extend(run(60, 100));
        // 5 ms of the last packet left, and 15; and in the one before it.
        assert_eq!(after_a_sliver(&spans, 0.795, 3.0), Some(Some(1.2)));
        assert_eq!(after_a_sliver(&spans, 0.785, 3.0), Some(Some(1.2)));
        assert_eq!(after_a_sliver(&spans, 0.775, 3.0), None);
        // In the run and in the hole.
        assert_eq!(after_a_sliver(&spans, 0.395, 3.0), None);
        assert_eq!(after_a_sliver(&spans, 0.9, 3.0), None);
        // With nothing after it in the range.
        assert_eq!(after_a_sliver(&spans, 0.795, 1.1), Some(None));
    }

    #[test]
    fn a_vorbis_block_stamped_long_is_no_hole() {
        let (tb, short, long) = (1.0 / 44100.0, 576.0 / 44100.0, 1024.0 / 44100.0);
        assert!(!before_a_hole(long, short, tb, true));
        assert!(before_a_hole(2.0 + long, long, tb, true));
        assert!(before_a_hole(0.06, 0.02, 1.0 / 48000.0, false));
        assert!(!before_a_hole(0.02, 0.02, 1.0 / 48000.0, false));
    }

    /// Sound that stops before the last picture does is allowed for once.
    #[test]
    fn what_a_track_lacks_at_its_end_is_not_lacking_elsewhere() {
        assert_eq!(before_the_end(0.172, -0.172), 0.0);
        assert_eq!(before_the_end(0.5, -0.125), 0.375);
        assert_eq!(before_the_end(0.5, 0.25), 0.5);
        assert_eq!(before_the_end(0.0, -0.125), 0.0);
    }

    /// Time with no picture is what a gap runs past a frame, and only past
    /// two and a half: a picture of three fields is no gap.
    #[test]
    fn holes_are_gaps_past_a_frame() {
        let fd = 1.0 / 30.0;
        let even: Vec<f64> = (0..30).map(|n| n as f64 * fd).collect();
        assert_eq!(holes(&even, fd), 0.0);
        let pulled: Vec<f64> = (0..30).map(|n| n as f64 * 1.5 * fd).collect();
        assert_eq!(holes(&pulled, fd), 0.0);
        let gap = [0.0, fd, 1.0 + fd, 1.0 + 2.0 * fd];
        assert!((holes(&gap, fd) - (1.0 - fd)).abs() < 1e-9);
    }

    /// Sound packets that overlap or leave a hole, inside a stretch.
    #[test]
    fn sound_is_counted_where_it_is() {
        let mut spans = vec![(0.5, 1.0), (0.0, 0.6), (3.0, 4.5)];
        assert!((covered(&mut spans, 0.2, 4.0) - (0.8 + 1.0)).abs() < 1e-9);
        assert_eq!(covered(&mut [], 0.0, 1.0), 0.0);
    }
}
