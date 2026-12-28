//! What is written down about a recording so that opening it again is cheap.
//!
//! Two passes stand between opening a file and being able to work on it, and
//! neither depends on anything but the file itself:
//!
//!   * the **access-point index** -- every packet read once, in decode order,
//!     to find the entry points and the leading pictures that hang off them.
//!     About a second per gigabyte from cache, far worse from a disc.
//!   * the **thumbnail track** -- every key picture decoded once, for the
//!     pictures the scrubber and the film strip show and for the scene index
//!     that falls out of comparing them. Around ten seconds for half an hour
//!     of 1440x1080 MPEG-2.
//!
//! Both answers are the same every time the same file is opened, so they are
//! kept: this is the seek index. What it buys is the second open and every
//! one after it, which for a recording being cut over several sittings is
//! most of them.
//!
//! It is deliberately not a proxy. Nothing here is re-encoded and nothing
//! stands in for the recording -- the pictures still come from the recording
//! itself. The index only says *where in the file* they are, which is the
//! part that was being worked out again from scratch every time.
//!
//! The file is keyed on the recording's path, size and modification time, so
//! a re-recording under the same name gets its own and never the old one.

use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};

use crate::{index, thumbs, AccessPoint};

/// Tells one half-written index from another within this process; see
/// [`SeekIndex::save`].
static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Bumped when a change here would make an existing file wrong. It goes into
/// the cache key, so older ones are simply never looked at again.
///
/// 3: the held pictures are capped by what they weigh rather than by how many
/// there are ([`thumbs::ThumbOptions::max_bytes`]). The format did not change
/// and an old file still reads, but the track inside one made under the old
/// cap is thinner than the film strip needs on anything over half an hour --
/// which is the whole of what that change was for, so an index carrying one
/// has to be made again rather than picked up.
///
/// 4: an index made for a program stream held the probe's own handful of
/// entry points rather than the recording's, because the test that was meant
/// to turn that table away let it through ([`index::ContainerIndex`]).
/// Nothing in an
/// index says which source made it, and a saved one is simply believed, so a
/// DVD opened before this stayed broken however often it was opened again.
///
/// 5: an HEVC recording's leading pictures are droppable by the standard's
/// own rule rather than by what each picture says about itself
/// ([`crate::bitstream::leading_always_droppable`]), and an index written
/// before that says they are not. Nothing in the file says which codec it was
/// made for, and a saved index is believed, so a 4K recording opened before
/// this would go on re-encoding thirteen seconds at a cut's head however
/// often it was opened again.
///
/// 6: an index made off a disc's entry-point map carries what the pictures
/// weigh, sampled at a few dozen places ([`index::sample_bit_rate`]), where
/// one made before this carries nothing and `--fit` sizes the disc from the
/// whole file's rate less a tenth instead. On six broadcast recordings that
/// guess was 2% low, which is a quarter of a gigabyte over a single layer --
/// and a saved index is believed, so the disc that would not fit went on not
/// fitting however often it was opened again.
/// 8: an index made off a container's seek table holds the instants its
/// pictures are *shown* at, where one made before this holds the instants
/// they are decoded at ([`index::table_shift`]). On an MP4 carrying B
/// pictures those are the reorder delay apart -- two frames on the 23.976 fps
/// H.264 recording measured here -- so every entry point in a saved index is
/// two frames early, and nothing in the file says so: the film strip went on
/// decoding a GOP per cell however often the recording was opened again.
///
/// 9: every time is rebased by [`crate::container_start`], a stream's own
/// start, where before it was libav's figure rounded to the microsecond. An
/// index written before holds its entry points up to half a microsecond off
/// the pictures the recording now decodes to, and the tests against a point
/// with no tolerance (`p.time <= from + 1e-9`) then took the one before it:
/// a GOP out.
///
/// 10: a short program stream -- a DVD title of a few seconds, a `.mpg` off a
/// camera -- was indexed off libavformat's pseudo-table, which [`index::ContainerIndex`]
/// now declines for every MPEG stream: entries that were not entry points,
/// and none for the first half second. As with 4, nothing in the file says
/// which source made it, and a disc image never changes size or time.
///
/// 11: two things a walk saved before got wrong and kept. An `.mp4` cut out
/// with `ffmpeg -ss X -c copy` hides a key picture before 0 behind its edit
/// list; it was saved as an entry point at 0, and every range from the head
/// then failed ("passed without being met") however often it was opened.
/// And a field-coded (PAFF) H.264 recording was saved as variable-rate, its
/// two fields counted as two pictures.
///
/// 12: whether each entry point has been read is kept point by point. It was
/// written once for the lot, as whether the index had read its leading
/// pictures, and an index off a container's table says it had not -- so the
/// pre-roll entry point of an `.mp4` cut with `ffmpeg -ss`, which the open
/// that found it marks as read, came back unread on the next open, was read
/// for a key picture at 0, and took the next one's place where that one is
/// decoded at 0: the copy then began a picture late, and the cut lost its
/// first picture on every open but the first.
///
/// 13: an H.264 entry point whose leading pictures predict only from one
/// another is droppable ([`crate::leadrefs`]), where before any leading
/// picture that was a reference made it one no copy could open on. A
/// recorder's field-coded recording is built that way at every entry point,
/// and an index saved before this says so of each point it read, which a
/// saved index is believed on: each range's head went on being re-encoded
/// up to the first point nobody had read.
///
/// 14: a leading reference picture that marks the buffer itself
/// (`memory_management_control_operation`) makes its entry point one a copy
/// cannot open on, even where all it unmarks is from before the point. An
/// index of 13 -- written only by development builds, never a release --
/// may call such a point droppable, and a copy opened there decoded a B
/// picture against the wrong list.
///
/// 15: a clip on a disc whose container states a length ends where its last
/// picture does, read off the clip's tail ([`index::DiscIndex`]); the length
/// libavformat guesses can be a picture short. An index of 14 -- again only
/// from development builds -- keeps the guess as the clip's end.
///
/// 16: a Matroska file whose WebVTT libavformat cannot parse, with a cue
/// ahead of every picture and sound block of its first cluster, starts where
/// the open that lost that cluster did not see -- at the cue, as its twin
/// with readable cues does, where it started at the next cluster before
/// ([`crate::input::demux`]'s `true_start`). An index written before holds
/// every time on the old zero, two seconds off, and no entry point for the
/// first GOP: read against the new zero, every range would cut another
/// stretch.
///
/// 17: the same, where that first cluster holds no key picture -- a cue and
/// the sound a remux leads its pictures with by half a second or more. A
/// seek to the head skipped that cluster as well, so the open was not seen
/// to have lost it, and the file kept the zero of the cluster after
/// ([`crate::sound::open_lost`]). An index written before holds every time
/// on that zero, more than a second off.
///
/// 18: the shortest gap between two pictures the walk read
/// ([`crate::VideoInfo::closest`]) is kept, after the bit rate. A screen
/// recording remuxed into Matroska states its average as its rate, and only
/// the walk sees that its pictures come three times as close: an index
/// written before has no such figure, and a cut opened from it would be
/// planned on the average where a fresh open plans on the pictures.
/// 19: repeated holds are measured against the typical gap as well as the
/// average. Older caches may have classified 40/40/80 ms as constant.
///
/// 20: the short side of that test is asked against the average again, as
/// it was at 18. An index of 19 -- written only by development builds,
/// never a release -- can call constant a recording whose pictures come at
/// three times its average between long holds (a screen recording remuxed
/// into Matroska), and a cut planned on it lost a quarter of its pictures.
///
/// 21: pictures without a pts in H.264 carried in MPEG-PS are paced before
/// the step between them is measured (`poc_seam::Order`). An index written
/// before places a run of them -- a fade in, a black stretch -- on the old
/// guess: on a 59.94 recording every range began one picture early.
///
/// 22: of two streams of moving pictures the larger is the recording's
/// ([`crate::input::main_pictures`]), where libav's best stream was taken
/// before. A broadcast in two layers was walked on its 352x240 copy. Only
/// such a recording's index is written as 22, and one of 21 is refused for
/// it ([`Unfit::Pictures`]), as is one of 22 for a recording whose larger
/// stream is not chosen when it is read. Every other recording was walked on the
/// pictures it is read on now: its index is still written as 21, the bytes
/// 0.9.9 writes, so that it is neither read again here nor by 0.9.9 when a
/// user goes back to it.
pub const VERSION: u32 = 22;

/// The oldest [`VERSION`] still read. See 22.
const OLDEST_READ: u32 = 21;

/// Whether the four bytes after the magic name a version this reads.
fn readable(version: [u8; 4]) -> bool {
    (OLDEST_READ..=VERSION).contains(&u32::from_le_bytes(version))
}

const MAGIC: &[u8; 4] = b"SCIX";

const FLAG_LEADING_KNOWN: u32 = 1 << 0;
const FLAG_PULLDOWN_KNOWN: u32 = 1 << 1;
const FLAG_PULLDOWN: u32 = 1 << 2;
const FLAG_HAS_TRACK: u32 = 1 << 3;
const FLAG_END_KNOWN: u32 = 1 << 4;
const FLAG_VARIABLE_KNOWN: u32 = 1 << 5;
const FLAG_VARIABLE: u32 = 1 << 6;
/// Beside [`FLAG_VARIABLE`], see [`SeekIndex::fields_judged`]. No version
/// before it looks at the bit.
const FLAG_FIELDS_JUDGED: u32 = 1 << 7;

/// Beside `droppable` in an entry point's flag byte: the point has been read
/// and is not to be read again. See [`VERSION`] 12.
const MEASURED: u8 = 1 << 1;

/// The fewest bytes one access point can take: its time, the time its lead
/// pictures begin at, its position, whether it is droppable, and the count of
/// the lead pictures -- which is zero often enough that the count is where one
/// stops. Used to disbelieve a count before a vector is raised for it.
const ACCESS_POINT: usize = 8 + 8 + 8 + 1 + 4;

/// And one thumbnail: its time and the length of its JPEG.
const THUMB: usize = 8 + 4;

/// Everything a previous open worked out about a recording.
pub struct SeekIndex {
    pub points: Vec<AccessPoint>,
    /// Whether the leading-picture fields were measured or merely assumed.
    pub leading_known: bool,
    /// Where the last picture is, when the pass that made this read far
    /// enough to know. See [`index::Index::end`].
    pub end: Option<f64>,
    /// Whether the stream uses 2:3 pulldown, when the pass that made this
    /// could tell.
    pub pulldown: Option<bool>,
    /// Whether its pictures come at a rate the frame arithmetic can predict,
    /// when the pass that made this could tell. See
    /// [`crate::VideoInfo::variable_rate`].
    pub variable: Option<bool>,
    /// What the pictures weigh, when the pass that made this counted them.
    /// See [`crate::VideoInfo::bit_rate`].
    ///
    /// Written after everything else, so that an index from before there was
    /// such a figure still loads -- it simply has nothing there, and the
    /// recording is re-encoded against its frame size as it was before. That
    /// is worth more than the alternative, which is every held index on the
    /// machine being thrown away and read again for one number.
    pub bit_rate: Option<f64>,
    /// The shortest gap between two pictures, when the pass that made this
    /// measured one. See [`crate::VideoInfo::closest`].
    pub closest: Option<f64>,
    /// The thumbnail track and scene index, when one was built.
    ///
    /// Optional because the index is worth keeping on its own: a file whose
    /// track failed to build, or was never asked for, still saves the pass
    /// over its packets next time.
    pub track: Option<thumbs::Track>,
    /// Which recording this was made from: its length in bytes and a hash
    /// of its first bytes ([`identity`]), when they could be read. See
    /// [`index::IndexSource::build`] below.
    identity: Option<(u64, u64)>,
    /// Whether the pass behind this read the recording to its end. Not
    /// written to the file: one that did not is never written at all.
    whole: bool,
    /// The H.264 sets the walk met in band, where it kept them. See
    /// [`crate::Source::sets_restated`]. Written after the identity, so that
    /// an index from before there was such a list still loads, with none:
    /// a recording opened from it reads back for its sets as it always did.
    pub sets: Option<Vec<(u64, Vec<u8>)>>,
    /// Whether the file this was read from went on to the list above -- a
    /// one or a zero after the identity, which every index made since 0.8.52
    /// has -- and true for one made now. Not written: it is the writing. See
    /// [`Unfit::Older`].
    sets_written: bool,
    /// Whether `variable` was said by a version that leaves out the pictures
    /// a lost field put half a frame early ([`index::walk`]). Written only of
    /// H.264 whose sequence allows fields and whose pictures vary, so that
    /// every other index is the bytes it always was. See [`Unfit::Older`].
    fields_judged: bool,
    /// The table a transport stream of recordings joined end to end was
    /// read through when this was made ([`crate::input::Input::cache_salt`]):
    /// its points are on that one clock, and on no other. Written after
    /// everything else, and only for such a recording, so that every other
    /// index is the bytes it always was. See [`SeekIndex::build`].
    joined: Option<String>,
    /// Whether `joined` was found by a version that reads the overlap of two
    /// recordings of one channel joined end to end ([`crate::restamp`]'s
    /// `overlap_at`): a one-byte mark after the table. 0.9.2's table of such
    /// a recording keeps the overlap twice, and where only an index names
    /// the table it would be taken as it is (see the build below).
    overlaps_read: bool,
    /// What the index says of the look [`crate::restamp::cat_of`] takes at
    /// the open: that it found one recording when the file was of this many
    /// bytes, written at this time ([`LOOKED`]). Kept as read, and written
    /// again with what is read.
    looked: Option<(u8, u64, i64, u32)>,
    /// The [`VERSION`] the file was written by, and is written again by: for
    /// one made now, 22 where the pictures were chosen by size and 21
    /// otherwise (see 22).
    version: u32,
}

/// What stands in front of [`SeekIndex::joined`] where it is written.
const JOINED: u8 = 0xCA;

/// What follows it where the table was found by a version that reads
/// overlaps. See [`SeekIndex::overlaps_read`].
const OVERLAPS_READ: u8 = 0xCB;

/// How many of a recording's first bytes go into its [`identity`]: the
/// tables a transport stream opens with, a program stream's first packs, an
/// MP4's or a Matroska file's header -- what tells one recording from another
/// of the same length, for the price of one small read.
const HEAD: usize = 64 << 10;

/// What tells the recording `spec` names from another under the same name:
/// its length in bytes and an FNV-1a hash of its first [`HEAD`] bytes, read
/// the way the passes over its own tables read it (a clip inside an image is
/// the clip's bytes, a DVD title its own sectors). `None` where it cannot be
/// read that way -- a URL libavformat opens and this does not.
fn identity(spec: &str) -> Option<(u64, u64)> {
    use std::io::Read as _;
    let input = crate::input::Input::parse(spec).ok()?;
    let len = input.bytes().ok()?;
    let mut head = Vec::with_capacity(HEAD);
    input.open().ok()?.take(HEAD as u64).read_to_end(&mut head).ok()?;
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in &head {
        h ^= *b as u64;
        h = h.wrapping_mul(0x1_0000_01b3);
    }
    Some((len, h))
}

/// The [`identity`] each recording had when a scan last opened it, by the
/// name it was scanned under. See [`opened`].
static OPENED: std::sync::Mutex<Vec<(String, Option<Identity>)>> =
    std::sync::Mutex::new(Vec::new());

/// A recording's length and head hash; see [`identity`].
type Identity = (u64, u64);

/// Note what `spec` is as a scan opens it, for [`SeekIndex::of`] to hold the
/// index to.
///
/// **A recording still being written is not what its walk read.** The
/// identity used to be taken as the index was saved: where the recorder wrote
/// its last bytes after the walk had reached the end of the file and before
/// the save, the index of the shorter file went down under the finished
/// file's length, with a time newer than the recording's, and the next
/// `--seek-index` run believed it -- the recording ending where the walk had
/// stopped. Taken here, at the open, an index whose recording has changed
/// since is written as the recording it was made from, and is refused by
/// the next run as another recording's (see [`index::IndexSource::build`]
/// below) rather than believed.
pub(crate) fn opened(spec: &str) {
    let now = identity(spec);
    if let Ok(mut seen) = OPENED.lock() {
        seen.retain(|(s, _)| s != spec);
        if seen.len() >= 256 {
            seen.remove(0);
        }
        seen.push((spec.to_string(), now));
    }
}

/// What [`opened`] noted of `spec`, if a scan of it opened it.
fn as_opened(spec: &str) -> Option<Option<Identity>> {
    let seen = OPENED.lock().ok()?;
    seen.iter().find(|(s, _)| s == spec).map(|(_, id)| *id)
}

/// Why a held index that read was not taken for the recording it was handed
/// to: the index's own fault, not the recording's, so whoever holds the file
/// can make it again -- the command line's `--seek-index` does, and tells
/// these from a recording that will not open by this type rather than by
/// the words.
#[derive(Debug)]
pub enum Unfit {
    /// It holds no access point.
    Empty,
    /// It says the recording is no time long, which no recording is: made by
    /// 0.9.17 or before of a Matroska or WebM written live, which states no
    /// length, from the few key pictures the open had passed
    /// ([`index::ContainerIndex`] takes no such table now).
    Length,
    /// It was made from another recording than `recording` -- or from that
    /// one as it was then, still being written -- of `len` bytes.
    Another { recording: String, len: u64 },
    /// It was written by 0.8.51 or before for H.264 in start codes outside a
    /// transport stream (a program stream), whose pictures with no time of
    /// their own are placed by another rule since 0.8.52; see
    /// [`index::IndexSource::build`] below. Or by 0.9.23 or before for H.264
    /// in fields, and says its pictures vary: a handful of lost fields had it
    /// say so.
    Older,
    /// It was walked on another clock than the recording is read on now: a
    /// transport stream of recordings joined end to end, read on one clock
    /// since 0.9.2 ([`crate::restamp::cat_of`]), walked by an older version
    /// on the clock the file states. Or one that opens on an arrival stamp
    /// hiding its first packet, walked by 0.9.22 or before from a picture
    /// further in ([`crate::input::Input::cache_salt`]).
    Clock,
    /// It was walked on another of the recording's video streams than the
    /// one read now: written by 0.9.9 or before for a recording of two
    /// streams of moving pictures, on the smaller one ([`VERSION`] 22), or
    /// written as 22 for a recording whose larger stream is not chosen now.
    Pictures,
}

impl std::fmt::Display for Unfit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unfit::Empty => write!(f, "the seek index holds no access points"),
            Unfit::Length => write!(
                f,
                "the seek index holds no length (it was made by SmartCut 0.9.17 or earlier from \
                 a recording that does not say how long it is)"
            ),
            Unfit::Another { recording, len } => write!(
                f,
                "the seek index was made from another recording than {recording} (it was made \
                 from one of {len} bytes): name another file for it, or delete it"
            ),
            Unfit::Clock => write!(
                f,
                "the seek index was made on another clock than this recording is read on now \
                 (it was made by a version that read this recording's times another way)"
            ),
            Unfit::Pictures => write!(
                f,
                "the seek index was made from another of the recording's video streams than the \
                 one read now (versions before this one chose between two video streams \
                 another way)"
            ),
            Unfit::Older => write!(
                f,
                "the seek index was made by an earlier version of SmartCut, which worked out \
                 the times of this recording's pictures by another rule"
            ),
        }
    }
}

impl std::error::Error for Unfit {}

/// A held index drops straight into [`crate::scan_with`] in place of the
/// walk it came from.
///
/// The seam is [`index::IndexSource`] itself: what the walk produced is
/// exactly what this hands back, so nothing downstream can tell which one
/// answered.
impl index::IndexSource for SeekIndex {
    fn name(&self) -> &'static str {
        "seek index"
    }

    fn build(&self, input: index::IndexInput) -> Result<index::Index> {
        if self.points.is_empty() {
            return Err(Unfit::Empty.into());
        }
        // **One of no length.** Believed, the recording went on opening as
        // 0 s long, with nothing in it to cut. A walk's length is its last
        // picture's end, so an index made again always has one.
        if self.end.is_some_and(|end| end <= 0.0) {
            return Err(Unfit::Length.into());
        }
        opened(input.path);
        // **An index made from another recording is refused.** `--seek-index`
        // is a path somebody typed, and the same one given for the next
        // recording handed that recording the first one's byte positions and
        // length: a cut of the wrong pictures, or none. The window's own are
        // keyed on the path, size and time and never meet another recording,
        // but nothing in the file said which one it was made from. An index
        // written before there was such a word has none, and is believed as
        // it always was.
        if let Some((len, head)) = self.identity {
            if as_opened(input.path).flatten().is_some_and(|now| now != (len, head)) {
                return Err(Unfit::Another {
                    recording: input.path.to_string(),
                    len,
                }
                .into());
            }
        }
        // **One written before the sets went with it, of H.264 in a program
        // stream, is another rule's answer.** Since 0.8.52 the walk places the
        // pictures such a stream leaves with no time by the step two timed
        // ones measured, counting fields ([`crate::cut::poc_seam::Order`]),
        // and the copy places them by that rule as it reads; believed, the
        // older walk's times sent the copy past an entry point it never met
        // ("the entry point at ... was passed") on ranges 0.8.51 and a fresh
        // walk both cut, and on a stream whose clock jumps it wrote the end
        // twice. Such an index is made again, once: what is written now has
        // the list (a zero where it is empty) and is believed from then on.
        // Every other kind of recording placed its pictures as before and
        // keeps its index. The shape is the one [`crate::preview::Untimed`]
        // reads back from a margin, and the one the proxy key marks.
        if !self.sets_written && untimed_ps(&input) {
            return Err(Unfit::Older.into());
        }
        // **One that says a recording in fields varies, by the rule that took
        // lost fields for it.** Believed, a recorder's 1080i with a dropout
        // went on being cut and joined as one of no steady rate. Made again,
        // once: one that varies by the rule of now says which rule it was.
        if self.misjudged(input.video.field_shape.is_some()) {
            return Err(Unfit::Older.into());
        }
        // **One walked on the smaller of two pictures** ([`VERSION`] 22):
        // its entry points, length and thumbnails are of the copy, and the
        // cut is of the other. And the other way round: a 22 is written only
        // where the larger was chosen, so one read where libav's own choice
        // stands now -- a rule of [`crate::input::main_pictures`] narrowed
        // since it was written -- was walked on pictures that are not cut.
        if (self.version >= 22) != crate::input::pictures_chosen_by_size(&input.ictx) {
            return Err(Unfit::Pictures.into());
        }
        // **Recordings joined end to end in a transport stream** are read on
        // one clock since 0.9.2 ([`crate::restamp::cat_of`]), and an index's
        // points are on the clock it was walked on. One walked on the clock
        // the file states (0.9.1 and before) is made again; one walked on the
        // joined clock where this open had not found the join -- the walk
        // found it, the last time ([`crate::scan_stoppable`]) -- says so, and
        // the open is made again through the table it names, with this index.
        let here = crate::input::Input::parse(input.path).ok();
        // The mark of a recording that opens on a stamp hiding its first
        // packet stands behind the table, and off both sides where both have
        // it: with it on, an index naming a table only the walk finds was
        // made again at every run.
        let now = here.as_ref().and_then(|i| i.cache_salt());
        let (was, now) = without_the_stamp(self.joined.as_deref(), now.as_deref());
        match (was, now) {
            (None, None) => {}
            (Some(was), Some(now)) if was == now => {}
            // **Not a table 0.9.2 found**: it kept both copies of what two
            // overlapping recordings of one channel hold, and adopted, that
            // is what every open after it would cut. Made again instead, once
            // -- the walk finds the join again and reads it whole.
            (Some(was), None) if self.overlaps_read && here.is_some_and(|i| i.adopt(was)) => {
                return Err(anyhow::Error::new(crate::Rejoined { walk: false }));
            }
            _ => return Err(Unfit::Clock.into()),
        }
        Ok(index::Index {
            points: self.points.clone(),
            leading_known: self.leading_known,
            pulldown: self.pulldown,
            variable: self.variable,
            closest: self.closest,
            bit_rate: self.bit_rate,
            end: self.end,
            whole: true,
            sets: self.sets.clone(),
        })
    }
}

/// What an index says of the clock it was walked on and what the open says of
/// it now, less [`crate::input::PAST_THE_STAMP`] where both end with it.
fn without_the_stamp<'a>(was: Option<&'a str>, now: Option<&'a str>) -> (Option<&'a str>, Option<&'a str>) {
    let less = |s: Option<&'a str>| s.and_then(|s| s.strip_suffix(crate::input::PAST_THE_STAMP));
    match (less(was), less(now)) {
        (Some(was), Some(now)) => (Some(was).filter(|s| !s.is_empty()), Some(now).filter(|s| !s.is_empty())),
        _ => (was, now),
    }
}

/// Whether `input` is H.264 in start codes outside a transport stream: the
/// recordings whose walk 0.8.52 changed (see [`Unfit::Older`]). As
/// [`crate::preview::Untimed::reads_back`] asks it of a [`crate::Source`].
fn untimed_ps(input: &index::IndexInput) -> bool {
    input.video.codec == "h264"
        && input.video.framing == crate::bitstream::NalFraming::AnnexB
        && !input.ictx.format().name().split(',').any(|n| n.trim() == "mpegts")
}

impl SeekIndex {
    /// Whether this was made of recordings joined end to end, read on one
    /// clock. See `joined`.
    pub fn joined(&self) -> Option<&str> {
        self.joined.as_deref()
    }

    /// Whether this is of one recording, as far as it says: `joined` empty, or
    /// the mark alone of one that opens on a stamp hiding its first packet
    /// ([`crate::input::PAST_THE_STAMP`]). Such a one is told what the look
    /// found ([`LOOKED`]) as any other: left out, a large one was looked at
    /// again in every process.
    fn names_no_table(&self) -> bool {
        self.joined.as_deref().is_none_or(|t| t == crate::input::PAST_THE_STAMP)
    }

    /// Whether this says the pictures vary by the rule before
    /// `fields_judged`, of a recording that may be coded in `fields`.
    fn misjudged(&self, fields: bool) -> bool {
        fields && self.variable == Some(true) && !self.fields_judged
    }

    /// The index a finished scan and thumbnail pass amount to.
    pub fn of(src: &crate::Source, track: Option<&thumbs::Track>) -> SeekIndex {
        SeekIndex {
            points: src.points.clone(),
            leading_known: src.leading_known,
            pulldown: Some(src.video.pulldown),
            variable: Some(src.video.variable_rate),
            bit_rate: src.video.bit_rate,
            closest: (src.video.closest > 0.0).then_some(src.video.closest),
            // The duration a `Source` carries is the pass's own answer where
            // the container had none worth having, so it is the answer to
            // keep.
            end: Some(src.duration),
            track: track.map(clone_track),
            // As the scan found the recording where it noted it (see
            // [`opened`]); as it is now otherwise, which it is unless it
            // changed while it was read.
            identity: as_opened(&src.path).unwrap_or_else(|| identity(&src.path)),
            whole: src.read_whole,
            sets: src.sets_restated.clone(),
            sets_written: true,
            fields_judged: src.video.variable_rate && src.video.field_shape.is_some(),
            joined: src.input.cache_salt(),
            overlaps_read: true,
            looked: src
                .input
                .own_file()
                .and_then(crate::restamp::looked_one)
                .and_then(|(len, mtime)| as_written(mtime).map(|(s, n)| (crate::restamp::CAT_RULES, len, s, n))),
            version: if src.video.chosen_by_size { VERSION } else { OLDEST_READ },
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        // A walk that stopped at errors the recording kept giving -- a share
        // that went away half way -- holds the entry points of the half it
        // read. Kept under the recording's size and time, that half was what
        // every later open was handed, until the file itself changed: the
        // rest of the recording had no entry point, and no length past it.
        if !self.whole {
            bail!("the recording was not read to its end, so what was read is not kept");
        }
        let mut w = Writer(Vec::with_capacity(16 + self.points.len() * 40));
        w.0.extend_from_slice(MAGIC);
        w.u32(self.version);

        let mut flags = 0;
        if self.leading_known {
            flags |= FLAG_LEADING_KNOWN;
        }
        if let Some(p) = self.pulldown {
            flags |= FLAG_PULLDOWN_KNOWN;
            if p {
                flags |= FLAG_PULLDOWN;
            }
        }
        if self.track.is_some() {
            flags |= FLAG_HAS_TRACK;
        }
        if self.end.is_some() {
            flags |= FLAG_END_KNOWN;
        }
        if let Some(v) = self.variable {
            flags |= FLAG_VARIABLE_KNOWN;
            if v {
                flags |= FLAG_VARIABLE;
            }
        }
        if self.fields_judged {
            flags |= FLAG_FIELDS_JUDGED;
        }
        w.u32(flags);
        w.f64(self.end.unwrap_or(0.0));

        w.u64(self.points.len() as u64);
        for p in &self.points {
            w.f64(p.time);
            w.f64(p.lead_start);
            w.i64(p.pos);
            w.u8(u8::from(p.droppable) | if p.measured { MEASURED } else { 0 });
            w.u32(p.lead_indices.len() as u32);
            for i in &p.lead_indices {
                w.u32(*i as u32);
            }
        }

        if let Some(t) = &self.track {
            w.u32(t.width);
            w.f64(t.interval);
            w.f64(t.covered);
            w.f64(t.threshold);
            w.f64(t.typical);
            w.u64(t.scenes.len() as u64);
            for s in &t.scenes {
                w.f64(*s);
            }
            w.u64(t.thumbs.len() as u64);
            for th in &t.thumbs {
                w.f64(th.time);
                w.bytes(&th.jpeg);
            }
        }

        // Last, and outside the flags, so that a reader which stops before it
        // reads a whole file and a reader which knows about it reads a whole
        // file too. Zero says the pass never counted.
        w.f64(self.bit_rate.unwrap_or(0.0));
        // And after it the closest two pictures came; zero, not measured.
        w.f64(self.closest.unwrap_or(0.0));
        // And after that which recording this was made from, when that could
        // be read: a length and a hash, both zero where not.
        let (len, head) = self.identity.unwrap_or((0, 0));
        w.u64(len);
        w.u64(head);
        // And after that the sets the walk met in band: a one, their count
        // and each one's byte and bytes; a zero where none were kept.
        match &self.sets {
            Some(sets) => {
                w.u8(1);
                w.u64(sets.len() as u64);
                for (at, nal) in sets {
                    w.u64(*at);
                    w.bytes(nal);
                }
            }
            None => w.u8(0),
        }
        // And last, only for recordings joined end to end, the table they
        // were read through; or the mark of one that opens on a stamp hiding
        // its first packet.
        if let Some(table) = &self.joined {
            w.u8(JOINED);
            w.bytes(table.as_bytes());
            if self.overlaps_read {
                w.u8(OVERLAPS_READ);
            }
        }
        if let Some((rules, len, secs, nanos)) = self.looked.filter(|_| self.names_no_table()) {
            // And last of all, only for one recording, what the look found
            // ([`LOOKED`]).
            w.u8(LOOKED);
            w.u8(rules);
            w.u64(len);
            w.i64(secs);
            w.u32(nanos);
            w.0.extend_from_slice(LOOKED_END);
        }

        // Through a temporary and renamed into place. This runs to tens of
        // megabytes and the process can be closed while it is writing; a
        // half-written index that still had the right name would be found
        // and trusted on the next open.
        //
        // The temporary is named apart from every other one, because two
        // passes over the same recording can be running at once -- the clip
        // list indexing a row while the editor opens that same file -- and a
        // shared temporary would have them writing over each other and
        // renaming the result into place as if it were whole.
        let part = path.with_extension(format!(
            "{}-{}.part.scix",
            std::process::id(),
            SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        //
        // Taken away again where it does not make it into place: `prune`
        // passes over a temporary, so one left by a full disk would stay.
        //
        // Made afresh and never opened through what is there, as
        // [`crate::bdav`] makes its own: the folder can be one other people
        // write in, and a link left under this name would have had the file
        // it names truncated and filled, then renamed into place as the index.
        let _ = std::fs::remove_file(&part);
        let placed = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part)
            .and_then(|mut f| std::io::Write::write_all(&mut f, &w.0))
            .with_context(|| format!("cannot write {}", part.display()))
            .and_then(|()| {
                std::fs::rename(&part, path)
                    .with_context(|| format!("cannot put {} in place", path.display()))
            });
        if placed.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        placed
    }

    pub fn load(path: &Path) -> Result<SeekIndex> {
        let raw = std::fs::read(path)?;
        let mut r = Reader { raw: &raw, at: 0 };
        if r.take(4)? != MAGIC {
            bail!("{} is not a seek index", path.display());
        }
        let version = r.u32()?;
        if !readable(version.to_le_bytes()) {
            bail!("{} was written by another version", path.display());
        }
        let flags = r.u32()?;
        let end = r.f64()?;
        let end = (flags & FLAG_END_KNOWN != 0).then_some(end);
        // A time that is not a number, or not a finite one, is an index
        // damaged on disc -- this never writes one. Taken as read, an end at
        // infinity made every whole-file range endless. Read again instead.
        if end.is_some_and(|e| !e.is_finite()) {
            bail!("{} holds a length that is not a time", path.display());
        }

        let n = r.u64()? as usize;
        let n = r.fits(n, ACCESS_POINT)?;
        let mut points = Vec::with_capacity(n);
        for _ in 0..n {
            let time = r.f64()?;
            let lead_start = r.f64()?;
            if !time.is_finite() || !lead_start.is_finite() {
                bail!("{} holds an entry point that is not at a time", path.display());
            }
            let pos = r.i64()?;
            let held = r.u8()?;
            let droppable = held & 1 != 0;
            let leads = r.u32()? as usize;
            let leads = r.fits(leads, 4)?;
            let mut lead_indices = Vec::with_capacity(leads);
            for _ in 0..leads {
                lead_indices.push(r.u32()? as usize);
            }
            points.push(AccessPoint {
                time,
                lead_start,
                lead_indices,
                droppable,
                pos,
                // Point by point, beside the index's own answer: an index
                // off a table leaves its points to be read when a cut needs
                // them, but one it already knows all it ever will about --
                // the pre-roll point [`crate::scan_with`] stands at 0 -- is
                // not to be read again. See [`VERSION`] 12.
                measured: flags & FLAG_LEADING_KNOWN != 0 || held & MEASURED != 0,
            });
        }

        let track = if flags & FLAG_HAS_TRACK != 0 {
            let width = r.u32()?;
            // Read, but only as the fallback below. The spacing is a
            // property of the pictures themselves, so it is taken from them
            // rather than trusted -- an index written by a version that
            // meant the *floor* by this field then still loads with the
            // right answer, instead of every recording already cached
            // having to be read again to correct one number.
            let stored_interval = r.f64()?;
            let covered = r.f64()?;
            let threshold = r.f64()?;
            let typical = r.f64()?;
            let n = r.u64()? as usize;
            let n = r.fits(n, 8)?;
            let mut scenes = Vec::with_capacity(n);
            for _ in 0..n {
                scenes.push(r.f64()?);
            }
            // As with the entry points above: never written, so damage.
            if scenes.iter().any(|s| !s.is_finite()) {
                bail!("{} holds a scene change that is not at a time", path.display());
            }
            let n = r.u64()? as usize;
            let n = r.fits(n, THUMB)?;
            let mut list = Vec::with_capacity(n);
            for _ in 0..n {
                let time = r.f64()?;
                if !time.is_finite() {
                    bail!("{} holds a thumbnail that is not at a time", path.display());
                }
                let jpeg = r.bytes()?.to_vec();
                list.push(thumbs::Thumb { time, jpeg });
            }
            Some(thumbs::Track {
                width,
                interval: thumbs::spacing(&list).unwrap_or(stored_interval),
                covered,
                thumbs: list,
                scenes,
                threshold,
                typical,
            })
        } else {
            None
        };

        Ok(SeekIndex {
            points,
            leading_known: flags & FLAG_LEADING_KNOWN != 0,
            pulldown: (flags & FLAG_PULLDOWN_KNOWN != 0).then_some(flags & FLAG_PULLDOWN != 0),
            variable: (flags & FLAG_VARIABLE_KNOWN != 0).then_some(flags & FLAG_VARIABLE != 0),
            end,
            track,
            // Whatever is left after the track, if a version that wrote one
            // put it there. Zero is how "not measured" is written, a rate of
            // nothing being no rate at all.
            bit_rate: r.f64().ok().filter(|r| r.is_finite() && *r > 0.0),
            closest: r.f64().ok().filter(|g| g.is_finite() && *g > 0.0),
            identity: r.u64().ok().zip(r.u64().ok()).filter(|&(len, head)| (len, head) != (0, 0)),
            whole: true,
            sets_written: r.at < r.raw.len(),
            fields_judged: flags & FLAG_FIELDS_JUDGED != 0,
            sets: sets_met(&mut r),
            joined: (r.u8().ok() == Some(JOINED))
                .then(|| r.bytes().ok().and_then(|b| String::from_utf8(b.to_vec()).ok()))
                .flatten(),
            overlaps_read: r.u8().ok() == Some(OVERLAPS_READ),
            looked: looked_in(&raw),
            version,
        })
    }
}

/// The sets [`SeekIndex::save`] writes after the identity, where it wrote
/// any: `None` for an index from before, and for one cut short.
fn sets_met(r: &mut Reader) -> Option<Vec<(u64, Vec<u8>)>> {
    if r.u8().ok()? != 1 {
        return None;
    }
    let n = r.u64().ok()? as usize;
    let n = r.fits(n, 8 + 4).ok()?;
    let mut sets = Vec::with_capacity(n);
    for _ in 0..n {
        let at = r.u64().ok()?;
        sets.push((at, r.bytes().ok()?.to_vec()));
    }
    Some(sets)
}

/// Whether the index at `path` is one of this version that holds a thumbnail
/// track, read off its first twelve bytes.
///
/// For a writer about to put a trackless index where one with a track
/// already stands: the clip list's walk of a row that the editor has opened
/// meanwhile is the same recording's index without its pictures, and written
/// over the editor's it cost the next open a pass for every one of them.
pub fn has_track(path: &Path) -> bool {
    use std::io::Read as _;
    let mut head = [0u8; 12];
    let read = std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut head));
    read.is_ok()
        && &head[..4] == MAGIC
        && readable([head[4], head[5], head[6], head[7]])
        && u32::from_le_bytes([head[8], head[9], head[10], head[11]]) & FLAG_HAS_TRACK != 0
}

/// `Track` is not `Clone`: it is tens of megabytes of JPEG and copying one by
/// accident is not a mistake worth making easy. Saying it here is the one
/// place it is meant.
fn clone_track(t: &thumbs::Track) -> thumbs::Track {
    thumbs::Track {
        width: t.width,
        interval: t.interval,
        covered: t.covered,
        thumbs: t
            .thumbs
            .iter()
            .map(|th| thumbs::Thumb {
                time: th.time,
                jpeg: th.jpeg.clone(),
            })
            .collect(),
        scenes: t.scenes.clone(),
        threshold: t.threshold,
        typical: t.typical,
    }
}

/// Where the seek index for `src_path` belongs inside `dir`.
///
/// Keyed by the recording's path, size and modification time, so a file
/// re-recorded under the same name gets a new index rather than the old one.
pub fn cache_path(dir: &Path, src_path: &str) -> Result<PathBuf> {
    // Where this process keeps indexes: where [`vouches`] looks, from the
    // very next parse on (the one just below among them).
    held_in(dir);
    // What is asked about is the file the bytes are in, which for a clip
    // inside a disc image is the image: a path into an image is not a path
    // the operating system knows. What is *keyed* on is still the name the
    // clip goes by, so two clips on one disc do not share an entry.
    let meta = std::fs::metadata(&crate::input::Input::parse(src_path)?.file)
        .with_context(|| format!("cannot stat {src_path}"))?;
    Ok(cache_name(dir, src_path, &meta))
}

/// [`cache_path`] of a recording whose bytes are the file `src_path` names,
/// stated as `meta`: without parsing the name, which is what asks
/// [`crate::restamp::cat_of`] -- the one that asks this.
fn cache_name(dir: &Path, src_path: &str, meta: &std::fs::Metadata) -> PathBuf {
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);

    // FNV-1a, as in `proxy::cache_path`: plenty for telling one opened file
    // from another, and it costs no dependency.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |bytes: &[u8]| {
        for b in bytes {
            h ^= *b as u64;
            h = h.wrapping_mul(0x1_0000_01b3);
        }
    };
    eat(src_path.as_bytes());
    eat(&meta.len().to_le_bytes());
    eat(&mtime.to_le_bytes());
    // The oldest version still read, not this one: an index of 21 is found
    // under the name it was written under, and is made again only where it
    // does not fit ([`VERSION`] 22). Raised with it, a version that no
    // longer reads the files before it leaves them for [`prune`] as before.
    eat(&OLDEST_READ.to_le_bytes());

    let stem: String = Path::new(src_path)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
        .take(40)
        .collect();
    dir.join(format!("{stem}-{h:016x}.scix"))
}

/// **What a held index says of the look [`crate::restamp::cat_of`] takes**
/// at every open of a large transport stream: that it was taken, by the
/// rules of [`crate::restamp::CAT_RULES`], and found one recording, when the
/// file was of `len` bytes and last written at the time given -- so that a
/// process opening it again from the index need not take it again (a
/// second or so of a cold open over a share, and 8 MiB in 128 reads).
///
/// The last bytes of the file, after everything any version reads: a mark
/// ([`LOOKED`]), the rules, the length, the time as seconds and nanoseconds
/// since 1970, and [`LOOKED_END`]. 0.9.7 and before read the mark where an
/// index of recordings joined end to end has its table ([`JOINED`]) and the
/// byte after it where the overlap mark goes ([`OVERLAPS_READ`]): neither,
/// so they read the index as they always did. Only on an index of one
/// recording, which has nothing there, or no more than the mark of
/// [`SeekIndex::names_no_table`], ahead of this one.
const LOOKED: u8 = 0xCC;
const LOOKED_END: &[u8; 4] = b"SCLK";
const LOOKED_LEN: usize = 1 + 1 + 8 + 8 + 4 + 4;

/// The time `mtime` as [`LOOKED`] writes it.
fn as_written(mtime: std::time::SystemTime) -> Option<(i64, u32)> {
    let d = mtime.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some((i64::try_from(d.as_secs()).ok()?, d.subsec_nanos()))
}

fn looked_bytes(len: u64, mtime: std::time::SystemTime) -> Option<Vec<u8>> {
    let (secs, nanos) = as_written(mtime)?;
    let mut w = Writer(Vec::with_capacity(LOOKED_LEN));
    w.u8(LOOKED);
    w.u8(crate::restamp::CAT_RULES);
    w.u64(len);
    w.i64(secs);
    w.u32(nanos);
    w.0.extend_from_slice(LOOKED_END);
    Some(w.0)
}

/// What the last bytes `tail` of an index say, where they are [`LOOKED`]'s:
/// the rules, the length and the time.
fn looked_in(tail: &[u8]) -> Option<(u8, u64, i64, u32)> {
    let tail = tail.get(tail.len().checked_sub(LOOKED_LEN)?..)?;
    if tail[0] != LOOKED || &tail[LOOKED_LEN - 4..] != LOOKED_END {
        return None;
    }
    let mut r = Reader { raw: &tail[1..LOOKED_LEN - 4], at: 0 };
    Some((r.u8().ok()?, r.u64().ok()?, r.i64().ok()?, r.u32().ok()?))
}

/// The folders this process keeps indexes in ([`cache_path`]), and the
/// index named outright for a recording (`--seek-index`; [`held_at`]).
static HELD_DIRS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
static HELD_AT: std::sync::Mutex<Vec<(PathBuf, PathBuf)>> = std::sync::Mutex::new(Vec::new());

/// Learnt from [`cache_path`]; said outright by a caller that knows its
/// folder before it asks for any index's name (the window, at its start:
/// the list's first outline parses a row before its first walk does).
pub fn held_in(dir: &Path) {
    let mut dirs = HELD_DIRS.lock().unwrap_or_else(|e| e.into_inner());
    if !dirs.iter().any(|d| d == dir) && dirs.len() < 16 {
        dirs.push(dir.to_path_buf());
    }
}

/// Name the index kept for the recording `file` outside every folder
/// [`cache_path`] knows: the command line's `--seek-index`. Before the
/// recording is first parsed, for [`vouches`] to find it.
pub fn held_at(file: &Path, index: &Path) {
    let mut at = HELD_AT.lock().unwrap_or_else(|e| e.into_inner());
    at.retain(|(f, _)| f != file);
    if at.len() >= 16 {
        at.remove(0);
    }
    at.push((file.to_path_buf(), index.to_path_buf()));
}

/// The indexes that may be kept for the recording `file`, stated as `meta`.
fn held_for(file: &Path, meta: &std::fs::Metadata) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = HELD_AT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|(f, _)| f == file)
        .map(|(_, i)| i.clone())
        .collect();
    if let Some(name) = file.to_str() {
        let dirs = HELD_DIRS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        out.extend(dirs.iter().map(|d| cache_name(d, name, meta)));
    }
    out
}

/// The last [`LOOKED_LEN`] bytes of the index at `at`, and whether it is an
/// index of this version at all.
fn tail_of(at: &Path) -> Option<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(at).ok()?;
    let mut head = [0u8; 8];
    f.read_exact(&mut head).ok()?;
    if &head[..4] != MAGIC || !readable([head[4], head[5], head[6], head[7]]) {
        return None;
    }
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.checked_sub(LOOKED_LEN as u64)?)).ok()?;
    let mut tail = vec![0u8; LOOKED_LEN];
    f.read_exact(&mut tail).ok()?;
    Some(tail)
}

/// Whether an index kept for the recording `file` says that
/// [`crate::restamp::cat_of`]'s look, by the rules it looks by now, found it
/// one recording when it was of `len` bytes, written at `mtime`.
pub(crate) fn vouches(file: &Path, len: u64, mtime: std::time::SystemTime) -> bool {
    let Ok(meta) = std::fs::metadata(file) else { return false };
    let Some((secs, nanos)) = as_written(mtime) else { return false };
    held_for(file, &meta).iter().any(|at| {
        tail_of(at)
            .and_then(|t| looked_in(&t))
            .is_some_and(|said| said == (crate::restamp::CAT_RULES, len, secs, nanos))
    })
}

/// An index of one recording of `len` bytes as 0.9.7 writes it -- nothing
/// said of the look -- saved at `at`.
#[cfg(test)]
pub(crate) fn saved_as_before(at: &Path, len: u64) {
    let ix = SeekIndex {
        points: vec![AccessPoint {
            time: 0.0,
            lead_start: 0.0,
            lead_indices: Vec::new(),
            droppable: false,
            pos: 0,
            measured: true,
        }],
        leading_known: true,
        end: Some(1.0),
        pulldown: Some(false),
        variable: Some(false),
        bit_rate: None,
        closest: None,
        track: None,
        identity: Some((len, 1)),
        whole: true,
        sets: Some(Vec::new()),
        sets_written: true,
        fields_judged: false,
        joined: None,
        overlaps_read: true,
        looked: None,
        version: OLDEST_READ,
    };
    ix.save(at).unwrap();
}

/// The look a held index says was taken ([`LOOKED`]), as an index reads.
#[cfg(test)]
pub(crate) fn read_back(at: &Path) -> (bool, bool, bool) {
    let ix = SeekIndex::load(at).unwrap();
    (ix.looked.is_some(), ix.joined.is_some(), ix.overlaps_read)
}

/// Tell the indexes kept for the recording `file` that do not say so yet
/// that its look found one recording ([`vouches`]): one written by 0.9.7 or
/// before, so that it is not looked at again in every process. Only an index
/// of this version that reads, of one recording, made from a recording of
/// this length; added at its end, where no version reads.
///
/// **And one that says something else there**: a look by other rules (a
/// later version raising [`crate::restamp::CAT_RULES`] met every index this
/// one told, and passed over them all, looking at every file in every process
/// for good), or of the file at another time (an index carried to another
/// machine with its recording, whose times are kept to another precision).
/// Told again after what it said: only the last is read.
///
/// **Its time is left as it was.** The command line takes a `--seek-index`
/// older than the recording for one of a recording made again under the
/// same name, and makes it again; and this runs at the open's first parse,
/// before that test. Stamped now, an index of the recording as it was
/// passed it. So the time is the one of the file opened, not of the name
/// (another process can rename an index of its own over it meanwhile: one
/// that is not the file read is left alone), and an index whose time cannot
/// be set -- a share that refuses it to whoever does not own the file -- is
/// not told at all: looked at in every process, as 0.9.7 did. Asked before
/// the index is read: one that cannot be written to (a read-only file, a
/// share refusing the time) was read whole in every process for nothing.
pub(crate) fn mark_looked(file: &Path, meta: &std::fs::Metadata) {
    let Ok(mtime) = meta.modified() else { return };
    let Some(mark) = looked_bytes(meta.len(), mtime) else { return };
    let says = looked_in(&mark);
    for at in held_for(file, meta) {
        if !at.is_file() || tail_of(&at).is_some_and(|t| looked_in(&t) == says) {
            continue;
        }
        // Read as well: on Windows a handle opened to append alone holds no
        // right to read the file's attributes, which its length and time are.
        let _ = std::fs::OpenOptions::new().read(true).append(true).open(&at).and_then(|mut f| {
            let opened = f.metadata()?;
            let was = opened.modified()?;
            f.set_modified(was)?;
            // The file read is the one open, as far as its length and time
            // tell: renamed over meanwhile, it is left alone.
            let Ok(ix) = SeekIndex::load(&at) else { return Ok(()) };
            let read = std::fs::metadata(&at)?;
            if opened.len() != read.len() || read.modified().ok() != Some(was) {
                return Ok(());
            }
            // Not on one written before the sets went with it (0.8.51 and
            // before): the bytes after its identity are where those read the
            // sets.
            if !ix.sets_written || !ix.names_no_table() || ix.identity.is_some_and(|(len, _)| len != meta.len()) {
                return Ok(());
            }
            let wrote = std::io::Write::write_all(&mut f, &mark);
            let kept = f.set_modified(was);
            wrote.and(kept)
        });
    }
}

/// Delete the least recently used indexes in `dir` until at most `keep`
/// remain and they take no more than `budget` bytes between them.
///
/// Same shape as [`crate::proxy::prune`] and for the same reason: what one
/// costs depends on how long the recording is, so a count alone is the wrong
/// limit. These are an order of magnitude smaller than a proxy -- the
/// pictures are 192 pixels wide and there is no video -- so the budget can be
/// smaller and the count much larger, which is the point: the index for a
/// recording finished last week is worth keeping.
///
/// The most recent is never deleted, however far over budget it is on its
/// own: it is almost certainly the recording being cut right now.
///
/// Nor is anything in `spare`: the indexes of the recordings in the list.
/// Age alone took those away -- the list is indexed from the top down, so
/// the top rows are the oldest -- and a list of thirty-odd hour-long
/// recordings came to more than the budget, so the top third were walked
/// again, half a minute apiece, the moment they were opened. They still
/// count towards `keep` and `budget`, so what goes first is everything else.
pub fn prune(
    dir: &Path,
    keep: usize,
    budget: u64,
    spare: &std::collections::HashSet<PathBuf>,
) -> Result<usize> {
    /// How long a temporary may sit untouched before it is taken for one
    /// whose writer is gone. Writing one takes seconds.
    const ABANDONED: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
    let mut found: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
    let mut gone = 0;
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        // Only ours: the folder can be one the user chose, with other files in it.
        if path.extension().and_then(|e| e.to_str()) != Some("scix") || !ours(&path) {
            continue;
        }
        // One still being written is not one of the finished ones. One that
        // nothing has written to for a day is the temporary of a process
        // that was closed or killed part way through writing it: `save` only
        // takes back its own on an error it lives to see, and nothing else
        // ever would -- tens of megabytes apiece, outside the budget.
        if path.to_string_lossy().ends_with(".part.scix") {
            let abandoned = path
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > ABANDONED);
            if abandoned && std::fs::remove_file(&path).is_ok() {
                gone += 1;
            }
            continue;
        }
        let meta = path.metadata();
        let when = meta
            .as_ref()
            .ok()
            .and_then(|m| m.modified().ok())
            .unwrap_or(std::time::UNIX_EPOCH);
        let bytes = meta.map(|m| m.len()).unwrap_or(0);
        found.push((when, bytes, path));
    }
    found.sort_by_key(|(when, _, _)| std::cmp::Reverse(*when));

    // The list's are counted before anything else, wherever their age puts
    // them. Counted where they fell, one older than the rest counted against
    // nothing: a project of thirty rows put back up, not yet opened and so
    // the oldest in the folder, left every newer index standing beside them
    // up to the whole budget again -- twice what the limit says.
    let (mut held, mut running) = (0usize, 0u64);
    for (_, bytes, path) in &found {
        if spare.contains(path) {
            held += 1;
            running = running.saturating_add(*bytes);
        }
    }
    // The newest of the rest, not the newest in the folder: a list row's
    // index is touched as the row is read, so one of the list's was often
    // the newest -- and with the list's alone over the count, an index just
    // written for a recording outside the list was taken at once.
    let mut newest = true;
    for (_, bytes, path) in found {
        if spare.contains(&path) {
            continue;
        }
        held += 1;
        running = running.saturating_add(bytes);
        if std::mem::take(&mut newest) || (held <= keep && running <= budget) {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            gone += 1;
        }
    }
    Ok(gone)
}

/// Whether a file in a cache directory is one of this program's: every cache
/// names its files `<stem>-<sixteen hex digits>.<ext>`, and a sidecar or a
/// file being written adds to the end of that.
///
/// Asked before deleting anything, because the cache can be put anywhere in
/// 環境設定 -- and a folder of somebody's own work with a `proxy` or an
/// `index` folder in it would otherwise be emptied as though it were ours.
pub fn ours(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.char_indices().any(|(i, c)| {
        c == '-'
            && name
                .get(i + 1..i + 18)
                .is_some_and(|t| t.ends_with('.') && t[..16].bytes().all(|b| b.is_ascii_hexdigit()))
    })
}

/// Mark a file as used just now, so that the least-recently-used pruning is
/// about use and not about when the file happened to be written.
pub fn touch(path: &Path) {
    let _ = std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|f| {
            f.set_times(std::fs::FileTimes::new().set_modified(std::time::SystemTime::now()))
        });
}

// --- the little-endian plumbing -----------------------------------------

struct Writer(Vec<u8>);

impl Writer {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f64(&mut self, v: f64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
    }
}

struct Reader<'a> {
    raw: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .at
            .checked_add(n)
            .ok_or_else(|| anyhow!("seek index is corrupt"))?;
        if end > self.raw.len() {
            bail!("the seek index is truncated");
        }
        let out = &self.raw[self.at..end];
        self.at = end;
        Ok(out)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into()?))
    }
    fn i64(&mut self) -> Result<i64> {
        Ok(i64::from_le_bytes(self.take(8)?.try_into()?))
    }
    fn f64(&mut self) -> Result<f64> {
        Ok(f64::from_le_bytes(self.take(8)?.try_into()?))
    }
    fn bytes(&mut self) -> Result<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    /// A count of things, checked against the bytes there are left to hold
    /// them -- `each` being the fewest one of them can take.
    ///
    /// A file is free to say it holds four billion access points. Raising the
    /// vector before reading them is how forty bytes asked for an allocation
    /// of sixty terabytes, and a failed allocation aborts the process rather
    /// than failing the read: there is no error to return by then. So the
    /// count is disbelieved here, where there is still a `Result` to put the
    /// answer in.
    fn fits(&self, n: usize, each: usize) -> Result<usize> {
        let left = self.raw.len() - self.at;
        if n.checked_mul(each).is_none_or(|want| want > left) {
            bail!("the seek index says it holds more than it has room for");
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {

    /// A table only the walk finds is what an index names, whether or not the
    /// recording opens on a stamp hiding its first packet.
    #[test]
    fn the_mark_of_a_hidden_packet_goes_off_both_sides() {
        let mark = crate::input::PAST_THE_STAMP;
        let both = format!("cat192;0:0:0{mark}");
        assert_eq!(without_the_stamp(Some(&both), Some(mark)), (Some("cat192;0:0:0"), None));
        assert_eq!(without_the_stamp(Some(&both), Some(&both)), (Some("cat192;0:0:0"), Some("cat192;0:0:0")));
        assert_eq!(without_the_stamp(Some(mark), Some(mark)), (None, None));
        // One without it was made by a version that read past the packet.
        assert_eq!(without_the_stamp(None, Some(mark)), (None, Some(mark)));
        assert_eq!(without_the_stamp(Some("t"), Some(mark)), (Some("t"), Some(mark)));
        assert_eq!(without_the_stamp(None, None), (None, None));
    }

    #[test]
    fn only_our_names_are_ours() {
        assert!(ours(Path::new("/c/proxy/rec-0123456789abcdef.mp4")));
        assert!(ours(Path::new("/c/proxy/a-b-0123456789abcdef.part.mp4")));
        assert!(ours(Path::new("/c/proxy/rec-0123456789abcdef.marks")));
        assert!(!ours(Path::new("/work/proxy/holiday.mp4")));
        assert!(!ours(Path::new("/work/proxy/take-2.mp4")));
        assert!(!ours(Path::new("/work/proxy/rec-0123456789abcdeg.mp4")));
    }
    use super::*;

    /// Forty bytes that say they hold a trillion access points.
    ///
    /// The count used to size the vector before a single point was read, and
    /// an allocation that large does not fail -- it aborts the process, with
    /// no error left to return. So the count is disbelieved first.
    #[test]
    fn a_count_larger_than_the_file() {
        let mut raw = Vec::new();
        raw.extend_from_slice(MAGIC);
        raw.extend_from_slice(&VERSION.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes()); // no track, no known end
        raw.extend_from_slice(&0f64.to_le_bytes());
        raw.extend_from_slice(&(1u64 << 40).to_le_bytes());

        let at = std::env::temp_dir().join("smartcut-scix-too-many.scix");
        std::fs::write(&at, &raw).unwrap();
        assert!(SeekIndex::load(&at).is_err());
        let _ = std::fs::remove_file(&at);
    }

    /// A temporary whose writer is gone is taken away; one being written now
    /// is left to its writer, and neither counts as a finished index.
    #[test]
    fn an_abandoned_temporary_is_taken_away() {
        let dir = std::env::temp_dir().join(format!("smartcut-scix-prune-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let old = dir.join("rec-0123456789abcdef.1-0.part.scix");
        let new = dir.join("rec-0123456789abcdef.2-0.part.scix");
        let done = dir.join("rec-0123456789abcdef.scix");
        for p in [&old, &new, &done] {
            std::fs::write(p, b"x").unwrap();
        }
        let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 86_400);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&old)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(long_ago))
            .unwrap();
        assert_eq!(prune(&dir, 8, 1 << 20, &Default::default()).unwrap(), 1);
        assert!(!old.exists());
        assert!(new.exists() && done.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Over the count, the oldest goes -- unless it is one of the list's.
    #[test]
    fn the_list_is_spared() {
        let dir = std::env::temp_dir().join(format!("smartcut-scix-spare-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let names = ["a-0000000000000001.scix", "b-0000000000000002.scix", "c-0000000000000003.scix"];
        let paths: Vec<PathBuf> = names.iter().map(|n| dir.join(n)).collect();
        let now = std::time::SystemTime::now();
        for (i, p) in paths.iter().enumerate() {
            std::fs::write(p, b"x").unwrap();
            let when = now - std::time::Duration::from_secs(60 * (3 - i as u64));
            std::fs::OpenOptions::new()
                .write(true)
                .open(p)
                .unwrap()
                .set_times(std::fs::FileTimes::new().set_modified(when))
                .unwrap();
        }
        // Oldest first: a, then b. Keep one; a is in the list.
        let spare = std::collections::HashSet::from([paths[0].clone()]);
        assert_eq!(prune(&dir, 1, 1 << 20, &spare).unwrap(), 1);
        assert!(paths[0].exists() && !paths[1].exists() && paths[2].exists());

        // And counted first, however old: room for two, the list's oldest
        // takes one, the newest the other, and the one between goes.
        std::fs::write(&paths[1], b"x").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&paths[1])
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(now - std::time::Duration::from_secs(120)))
            .unwrap();
        assert_eq!(prune(&dir, 2, 1 << 20, &spare).unwrap(), 1);
        assert!(paths[0].exists() && !paths[1].exists() && paths[2].exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A point already read comes back read, in an index that otherwise
    /// leaves its points to be read: the pre-roll point of an `.mp4` cut with
    /// `ffmpeg -ss`. Read again on the next open, it took the place of the
    /// key picture after it and the cut lost its first picture.
    #[test]
    fn a_point_read_stays_read() {
        let point = |time: f64, measured: bool| AccessPoint {
            time,
            lead_start: time,
            lead_indices: vec![1],
            droppable: false,
            pos: 48,
            measured,
        };
        let ix = SeekIndex {
            points: vec![point(0.0, true), point(1.0, false)],
            leading_known: false,
            end: Some(2.0),
            pulldown: None,
            variable: None,
            bit_rate: None,
            closest: None,
            track: None,
            identity: None,
            whole: true,
            sets: None,
            sets_written: true,
            fields_judged: false,
            joined: None,
            overlaps_read: true,
            looked: None,
            version: VERSION,
        };
        let at = std::env::temp_dir().join(format!("smartcut-scix-read-{}.scix", std::process::id()));
        ix.save(&at).unwrap();
        let back = SeekIndex::load(&at).unwrap();
        let _ = std::fs::remove_file(&at);
        let got: Vec<(bool, bool)> = back.points.iter().map(|p| (p.measured, p.droppable)).collect();
        assert_eq!(got, [(true, false), (false, false)]);
    }

    /// Which recording an index was made from goes with it, and an index
    /// written before there was such a word still reads, with none.
    #[test]
    fn the_recording_it_was_made_from() {
        let dir = std::env::temp_dir().join(format!("smartcut-scix-who-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let (a, b, c) = (dir.join("a.ts"), dir.join("b.ts"), dir.join("c.ts"));
        std::fs::write(&a, vec![0x47u8; 200_000]).unwrap();
        let mut other = vec![0x47u8; 200_000];
        other[100] = 0x48;
        std::fs::write(&b, &other).unwrap();
        std::fs::write(&c, vec![0x47u8; 100]).unwrap();
        let of = |p: &PathBuf| identity(&p.to_string_lossy()).unwrap();
        assert_eq!(of(&a).0, 200_000);
        assert_ne!(of(&a), of(&b));
        assert_ne!(of(&a), of(&c));
        // Past the head, the same recording as far as this can tell.
        other[100] = 0x47;
        other[150_000] = 0;
        std::fs::write(&b, &other).unwrap();
        assert_eq!(of(&a), of(&b));

        let ix = |identity| SeekIndex {
            points: vec![AccessPoint {
                time: 0.0,
                lead_start: 0.0,
                lead_indices: Vec::new(),
                droppable: true,
                pos: 0,
                measured: true,
            }],
            leading_known: true,
            end: Some(1.0),
            pulldown: None,
            variable: None,
            bit_rate: Some(1e6),
            closest: Some(0.04),
            track: None,
            identity,
            whole: true,
            sets: None,
            sets_written: true,
            fields_judged: false,
            joined: None,
            overlaps_read: true,
            looked: None,
            version: VERSION,
        };
        let at = dir.join("x.scix");
        ix(Some(of(&a))).save(&at).unwrap();
        assert_eq!(SeekIndex::load(&at).unwrap().identity, Some(of(&a)));
        assert!(!has_track(&at) && !has_track(&dir.join("none.scix")));
        ix(None).save(&at).unwrap();
        let back = SeekIndex::load(&at).unwrap();
        assert_eq!((back.identity, back.closest), (None, Some(0.04)));
        // One of version 20 as it was written before: it ends at `closest`
        // (the identity's 16 bytes and the sets' one).
        let raw = std::fs::read(&at).unwrap();
        std::fs::write(&at, &raw[..raw.len() - 17]).unwrap();
        let back = SeekIndex::load(&at).unwrap();
        assert_eq!((back.identity, back.closest, back.bit_rate), (None, Some(0.04), Some(1e6)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The sets a walk met in band go with the index, and one written
    /// before there was such a list -- it ends at the identity -- reads with
    /// none, so that its recording is read back for them as before.
    #[test]
    fn the_sets_met_in_band() {
        let met = vec![(0u64, vec![0x67, 0x64, 0, 0x1f]), (0, vec![0x68, 0xee]), (7_520_000, vec![0x67, 0x4d, 0, 0x1f])];
        let ix = |sets| SeekIndex {
            points: Vec::new(),
            leading_known: true,
            end: Some(1.0),
            pulldown: None,
            variable: None,
            bit_rate: None,
            closest: None,
            track: None,
            identity: Some((5, 6)),
            whole: true,
            sets,
            sets_written: true,
            fields_judged: false,
            joined: None,
            overlaps_read: true,
            looked: None,
            version: VERSION,
        };
        let at = std::env::temp_dir().join(format!("smartcut-scix-sets-{}.scix", std::process::id()));
        ix(Some(met.clone())).save(&at).unwrap();
        let back = SeekIndex::load(&at).unwrap();
        assert_eq!((back.sets, back.identity), (Some(met), Some((5, 6))));
        assert!(back.sets_written);
        ix(Some(Vec::new())).save(&at).unwrap();
        assert_eq!(SeekIndex::load(&at).unwrap().sets, Some(Vec::new()));
        ix(None).save(&at).unwrap();
        let raw = std::fs::read(&at).unwrap();
        let back = SeekIndex::load(&at).unwrap();
        // A zero is a list written empty: believed for every recording.
        assert_eq!((back.sets, back.sets_written), (None, true));
        std::fs::write(&at, &raw[..raw.len() - 1]).unwrap();
        let back = SeekIndex::load(&at).unwrap();
        // Nothing at all is 0.8.51's: made again for H.264 in a program
        // stream only ([`Unfit::Older`]).
        assert_eq!((back.sets, back.identity, back.sets_written), (None, Some((5, 6)), false));
        let _ = std::fs::remove_file(&at);
    }

    /// An index that says H.264 in fields varies is made again once, and one
    /// that says by which rule is believed; no other index is touched.
    #[test]
    fn fields_said_to_vary_are_judged_again_once() {
        let at = std::env::temp_dir().join(format!("smartcut-scix-fields-{}.scix", std::process::id()));
        saved_as_before(&at, 5);
        let mut ix = SeekIndex::load(&at).unwrap();
        assert!(!ix.misjudged(true) && !ix.misjudged(false));
        ix.variable = Some(true);
        ix.save(&at).unwrap();
        let mut ix = SeekIndex::load(&at).unwrap();
        assert!(ix.misjudged(true) && !ix.misjudged(false));
        ix.fields_judged = true;
        ix.save(&at).unwrap();
        assert!(!SeekIndex::load(&at).unwrap().misjudged(true));
        let _ = std::fs::remove_file(&at);
    }

    /// And one that says it holds none, which is a file that reads.
    #[test]
    fn a_count_of_none() {
        let mut raw = Vec::new();
        raw.extend_from_slice(MAGIC);
        raw.extend_from_slice(&VERSION.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&0f64.to_le_bytes());
        raw.extend_from_slice(&0u64.to_le_bytes());

        let at = std::env::temp_dir().join("smartcut-scix-empty.scix");
        std::fs::write(&at, &raw).unwrap();
        assert!(SeekIndex::load(&at).unwrap().points.is_empty());
        let _ = std::fs::remove_file(&at);
    }

    /// An index goes down as the recording was when its scan opened it, not
    /// as it is by the time the index is written: one still being recorded
    /// grows in between.
    #[test]
    fn the_recording_as_the_scan_found_it() {
        let dir = std::env::temp_dir().join(format!("smartcut-scix-open-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let rec = dir.join("rec.ts");
        let name = rec.to_string_lossy().into_owned();
        std::fs::write(&rec, vec![0x47u8; 100_000]).unwrap();
        assert_eq!(as_opened(&name), None);
        opened(&name);
        let then = identity(&name);
        std::fs::write(&rec, vec![0x47u8; 150_000]).unwrap();
        assert_ne!(identity(&name), then);
        assert_eq!(as_opened(&name), Some(then));
        // Opened again, it is noted afresh.
        opened(&name);
        assert_eq!(as_opened(&name), Some(identity(&name)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// **An index that says another look than this version's is told
    /// again**, once, its time kept: one told by rules a later version left
    /// behind, or of the file at another time.
    #[test]
    fn another_look_said_is_told_again_once() {
        let dir = std::env::temp_dir().join(format!("smartcut-scix-told-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let rec = dir.join("rec.ts");
        std::fs::write(&rec, vec![0x47u8; 4096]).unwrap();
        let meta = std::fs::metadata(&rec).unwrap();
        let at = dir.join("rec.scix");
        saved_as_before(&at, meta.len());
        let mut other = looked_bytes(meta.len(), meta.modified().unwrap()).unwrap();
        other[1] = crate::restamp::CAT_RULES.wrapping_add(1);
        std::io::Write::write_all(&mut std::fs::OpenOptions::new().append(true).open(&at).unwrap(), &other).unwrap();
        let then = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options().write(true).open(&at).unwrap().set_modified(then).unwrap();
        held_at(&rec, &at);
        assert!(!vouches(&rec, meta.len(), meta.modified().unwrap()));
        mark_looked(&rec, &meta);
        assert!(vouches(&rec, meta.len(), meta.modified().unwrap()));
        let told = std::fs::metadata(&at).unwrap();
        assert_eq!(told.modified().unwrap(), then);
        // Read as every version reads it, and told no more.
        assert_eq!(read_back(&at), (true, false, false));
        mark_looked(&rec, &meta);
        assert_eq!(std::fs::metadata(&at).unwrap().len(), told.len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The index of one recording that opens on a stamp hiding its first
    /// packet says what the look found as any other does, behind its mark;
    /// one of recordings joined end to end never.
    #[test]
    fn one_behind_a_mark_is_told_too() {
        let dir = std::env::temp_dir().join(format!("smartcut-scix-mark-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let rec = dir.join("rec.m2ts");
        std::fs::write(&rec, vec![0x47u8; 4096]).unwrap();
        let meta = std::fs::metadata(&rec).unwrap();
        let (len, mtime) = (meta.len(), meta.modified().unwrap());
        let at = dir.join("rec.scix");
        held_at(&rec, &at);
        let mark = crate::input::PAST_THE_STAMP;
        for (joined, told) in [(mark.to_string(), true), (format!("cat192;0:0:0{mark}"), false)] {
            saved_as_before(&at, len);
            let mut ix = SeekIndex::load(&at).unwrap();
            (ix.joined, ix.overlaps_read) = (Some(joined.clone()), true);
            ix.save(&at).unwrap();
            assert!(!vouches(&rec, len, mtime));
            mark_looked(&rec, &meta);
            assert_eq!(vouches(&rec, len, mtime), told, "{joined}");
            // Saved again with what is read, and read as before.
            SeekIndex::load(&at).unwrap().save(&at).unwrap();
            assert_eq!(vouches(&rec, len, mtime), told, "{joined}");
            let back = SeekIndex::load(&at).unwrap();
            assert_eq!((back.joined, back.overlaps_read), (Some(joined), true));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
