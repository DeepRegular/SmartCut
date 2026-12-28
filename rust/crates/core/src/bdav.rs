//! Writing a disc of recordings.
//!
//! The other side of [`crate::disc`]. That module reads the small index
//! files a Blu-ray carries so that a list of recordings says what the
//! programmes were called; this one writes them, so that a night's cuts
//! leave here as a disc a recorder or a player can be handed rather than as
//! three files called `cut_*.m2ts`.
//!
//! ```text
//! BDAV/
//!   info.bdav              which playlists there are, and what the disc is called
//!   PLAYLIST/00001.rpls    one recording: which clip, from when to when, and its name
//!   CLIPINF/00001.clpi     that clip's own index: what it carries, and every entry point in it
//!   STREAM/00001.m2ts      the transport stream itself
//! ```
//!
//! **The stream is written by the cut and not by this.** Asked for a
//! `.m2ts`, libavformat writes Blu-ray's own framing -- the same packets
//! with four bytes of arrival time in front of each -- and the recording's
//! own tables go back into it exactly as they go into a `.ts`
//! ([`crate::si`]). What is left is the index around it, which is what a
//! directory of `00001.m2ts` says nothing about: which programme is which,
//! when it was recorded, where its chapter points are, and where in the file
//! each picture a player can start at begins.
//!
//! ## What is written from what
//!
//! Every number in the index is read back off the stream that was written,
//! rather than carried forward from the recording it was cut from. A cut is
//! not its source: it is shorter, its timestamps start elsewhere, and where
//! its pictures sit in the file is the muxer's business. So the pass here
//! opens the finished `.m2ts` and asks it.
//!
//! The one thing that cannot be read off the stream is what the programme
//! was called, and that is the whole reason for the disc's index existing.
//! It comes from wherever the recording knew it: the event information a
//! broadcast carries, the table a cut this program made carries instead, or
//! the playlist of the disc the recording was read off in the first place.
//! See [`crate::si::programme`].
//!
//! ## The arrival times
//!
//! A Blu-ray's packets each carry the moment they arrived, in the 27 MHz the
//! clock counts in, and a player uses them to feed its decoder at the rate
//! the recording was made at. libavformat writes that field and, asked for a
//! stream whose rate it was not told, writes nonsense in it -- a counter
//! that steps *backwards* by a fixed amount every packet. So [`stamp`]
//! writes them again from the stream's own clock, which is where the answer
//! actually is.
//!
//! ## What is copied rather than understood
//!
//! Two of these files carry fields this program does not know the meaning
//! of. Where that is so, what is written is what a disc written by a real
//! authoring tool has in that field, and it is marked below. Copying a
//! constant that a player has demonstrably accepted is worth more than
//! writing a zero into a field whose name is unknown.

use anyhow::{bail, Context, Result};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::si::Began;

/// The clock every time in a playlist and a clip index is counted in.
const TICK: f64 = 45_000.0;

/// A source packet: a transport stream packet behind four bytes saying when
/// it arrived.
const SOURCE_PACKET: usize = 192;
const PACKET: usize = 188;

/// The 27 MHz the arrival times count in.
const ATS_CLOCK: f64 = 27_000_000.0;

/// The arrival time is thirty bits, so it wraps every forty seconds or so.
/// The two bits above it are a copy permission, and zero is what a recording
/// carries.
const ATS_MASK: u32 = 0x3FFF_FFFF;

/// How far apart two packets arrive, in ticks of the 27 MHz clock, on a disc
/// written at the rate the reference disc was.
///
/// This is the same number the other way round: 27 MHz over 1571 ticks, times
/// a packet, is 3,231,064 bytes a second, which is that disc's
/// `TS_recording_rate` and what this used to write as a constant. The step is
/// the truer form of it, because it is what the arrival times are actually
/// built out of -- see [`Schedule`] -- and a rate written into the index that
/// the stream does not keep to is the one mistake that matters.
///
/// A disc is never written slower than this, and no faster than 48 Mbit/s,
/// which is [`FASTEST_STEP`].
const NOMINAL_STEP: i64 = 1571;
const FASTEST_STEP: i64 = 846;

/// How far a clock reference may be moved to make a stream fit a rate.
///
/// Holding a rate means a burst that will not fit between two clock
/// references has to begin earlier, which moves the reference at the end of
/// it earlier too. Moving one by less than the lead a broadcast gives a
/// decoder asks the buffer for room it was already carrying. Where even the
/// fastest a disc is written cannot stay inside the budget, the fastest is
/// what is used: a rate the stream keeps to matters more than the budget
/// does.
///
/// **A fifth of a second, because a tenth does not reach the rate a disc is
/// written at.** At a tenth, six recordings off one broadcast came out at
/// steps of 1156 to 1255 -- 32 to 35 Mbit/s, which is no reference disc's
/// rate, and a different one on each recording, since each searches on its
/// own. Solving two of those streams again at [`NOMINAL_STEP`] costs 0.079
/// and 0.070 seconds of further movement, which puts the whole of it inside
/// a fifth of a second; at a fifth every one of them settles on
/// `NOMINAL_STEP` itself, which is one rate for the disc and the same number
/// the reference disc carries. It is paid for in decoder lead, which the
/// same measurement puts at 0.66 seconds against the 1.12 the reference disc
/// asks of the same buffer.
const MOVE_BUDGET: i64 = 27_000_000 / 5;

/// About how long a stream is delivered for before it stops for a moment.
///
/// A recording is delivered at a constant rate with nothing in the moments
/// it had nothing to send, and where those moments fall is the difference
/// between a disc that was recorded and a disc that was written. A schedule
/// solved from the clock references alone can put every packet as late as it
/// will go, which leaves all of the room a run does not need in one lump at
/// the front of it: measured on a recording written that way, the stream ran
/// for 22 milliseconds at a time and then stopped for 18. The reference
/// discs stop far more often and for far less -- 38 packets and then 72
/// steps of nothing on one, 76 and 71 on the other, which is a stop every
/// 6.5 and 8.6 milliseconds.
///
/// So the room is spread through the run instead, in stretches about this
/// long. It is not a rate the stream is written at -- every gap is still a
/// whole number of steps, and no packet arrives sooner than the step, which
/// are the two things the reference discs' times are made of.
///
/// **Half a millisecond, because four was still four times the lumpiest
/// disc.** At four, measured over twenty seconds of a written stream: a stop
/// every 4.4 milliseconds, of 42 steps, with the longest run 3,234 packets.
/// The authoring tool's disc over the same span stops every 1.3 of 1 step
/// and never runs past 19 packets; the recorder's every 0.52 of 2 and never
/// past 85. Four milliseconds was measured against the *stops* on those
/// discs and matched them; what it did not match is how long the stream
/// runs between them, which is the same fact from the other side and the one
/// a player's buffer meets. At half a millisecond both land between the two
/// discs.
const PAUSE: i64 = 27_000_000 / 2000;

/// The rate, in bytes of transport stream a second, that a step comes to.
///
/// Rounded **up**, so that the rate written into the index is never one the
/// stream beats: a step of 1571 ticks is 3,231,063.02 bytes a second, and a
/// disc that declared 3,231,063 would be a disc whose every packet arrives a
/// fraction faster than it says. Rounding up is also what the reference disc
/// did -- 3,231,064 is the number on it, and this is where that number comes
/// from.
fn rate_of(step: i64) -> u32 {
    (PACKET as f64 * ATS_CLOCK / step as f64).ceil() as u32
}

/// An aligned unit: the 32 source packets a Blu-ray reads and writes a stream
/// in.
const ALIGNED_UNIT: u64 = 32;

/// How many source packets a stream file is rounded up to.
///
/// Thirty-two of them is an aligned unit, which is what a player reads in;
/// **a thousand and twenty-four is where a recorder stops**. All eight clips
/// of a recorder's own disc are a whole number of 196,608 bytes -- 32 aligned
/// units, or two of the 64 kB error-correction blocks a Blu-ray is written
/// in -- and not one of them is merely a multiple of 6,144.
///
/// It is the other half of writing the image: an extent that is a whole
/// number of those blocks can start on one, and a file whose length is not
/// leaves every extent after the first straddling a block boundary however
/// carefully the image is laid out. See `crate::udfw::EXTENT_MAX`.
///
/// The cost is the null packets at the end, which at worst is 1023 of them:
/// 196 kB on a recording of four gigabytes.
const FILE_UNIT: u64 = 1024;

/// Where each thing a playlist says about its recording sits, and how much
/// room it has. The same offsets [`crate::disc`] reads, and the same on both
/// of the discs this was written against.
///
/// ```text
///  50  when it was recorded    7 bytes, binary coded decimal, century first
///  57  how long it ran         3 bytes, binary coded decimal, hours first
///  64  the channel's number    2 bytes  -- the three digits a viewer knows
///  67  the channel's name      1 + 20   -- ARIB text
///  88  the programme's name    1 + 255  -- ARIB text
/// 344  what it was about       2 + …    -- ARIB text, lines and all
/// ```
const MADE_AT: usize = 50;
const RAN_AT: usize = 57;
const CHANNEL_AT: usize = 64;
const CHANNEL_NAME_AT: usize = 67;
const CHANNEL_NAME_MAX: usize = 20;
const NAME_LEN_AT: usize = 88;
const NAME_MAX: usize = 255;
const DESCRIPTION_AT: usize = 344;

/// How long the description a playlist opens with is, header and all.
///
/// A fixed 1502 bytes on both of the discs this was written against,
/// whatever they had to put in it -- so the play items always begin at 1546.
/// Which is also what leaves room for a description of nine hundred bytes
/// without the file having to be laid out twice.
const APP_INFO: usize = 1502;
const LIST_AT: usize = 44 + APP_INFO;
/// Where the list of playlists starts in `info.bdav`, and where the disc's
/// own name sits before it: a length byte and then that many bytes of ARIB,
/// with room to the table that follows.
const TABLE_AT: usize = 320;
const DISC_NAME_AT: usize = 64;
const DISC_NAME_MAX: usize = TABLE_AT - DISC_NAME_AT - 1;

/// One recording, as it is to appear on the disc.
#[derive(Debug, Clone)]
pub struct Recording {
    /// The five digits the three files share: `00001`.
    pub clip: String,
    /// What the programme was called. Written into the playlist as ARIB
    /// text, which is where a recorder looks for it.
    pub name: String,
    /// When it was made. A recorder writes the moment the recording started;
    /// what goes here is the moment the programme went out, where the
    /// recording still said so, and nothing where it did not.
    pub made: Option<Began>,
    /// How long the programme ran on air, in seconds, and nothing where the
    /// recording never said.
    ///
    /// **The slot and not the cut.** This is the length the listing gave it,
    /// which is what both reference discs carry: half an hour against a
    /// twenty-four minute recording, a quarter of an hour against twelve and
    /// a half. It comes from the same descriptor the moment above does -- a
    /// broadcast's event says when it began and how long it lasted in the
    /// same breath -- so a disc that says one and not the other would be
    /// throwing half of a field away.
    pub ran: Option<u32>,
    /// What the broadcaster said the programme was: the sentence a listing
    /// carries, and the cast and staff under it. What a recorder's own
    /// remote shows when the programme is selected in its list.
    pub description: Option<String>,
    /// The channel it came off: what it calls itself, and the three digits a
    /// viewer knows it by (0 where the recording does not say).
    pub channel: Option<String>,
    pub channel_number: u16,
    /// Chapter points, in seconds from the start of the stream that was
    /// written -- the cut's own timeline, not the recording's.
    pub marks: Vec<f64>,
}

/// Where a disc's files live under the folder it is written into.
pub fn root(at: &Path) -> PathBuf {
    at.join("BDAV")
}

/// The name a disc already in `at` goes on being called by a run that adds to
/// it with nobody naming it: what its `info.bdav` says, and an empty name
/// where the table says none -- a recorder's disc nobody named has a length
/// of zero there, and the series of what is added named such a disc after
/// the first recording put on it. `None` only where there is no table yet,
/// a disc of this run's own to name.
pub fn kept_title(at: &Path) -> Option<String> {
    if let Some(name) = crate::disc::bdav_title(at) {
        return Some(name);
    }
    let raw = crate::disc::read_index(&root(at).join("info.bdav")).ok()?;
    (raw.len() >= 12 && &raw[..4] == b"BDAV").then(String::new)
}

/// Where one recording's stream goes.
pub fn stream_of(at: &Path, clip: &str) -> PathBuf {
    root(at).join("STREAM").join(format!("{clip}.m2ts"))
}

/// Make the disc's directories, and say what to call the next `n`
/// recordings.
///
/// Numbering continues from what is already there. A recorder's disc is
/// added to rather than replaced -- an evening's second batch belongs beside
/// the first -- and nothing this writes ever removes a recording somebody
/// else put on the disc.
pub fn prepare(at: &Path, n: usize) -> Result<Vec<String>> {
    let root = root(at);
    for dir in ["STREAM", "PLAYLIST", "CLIPINF"] {
        std::fs::create_dir_all(root.join(dir))
            .with_context(|| format!("making {}", root.join(dir).display()))?;
    }
    // Past every number the disc uses anywhere, and not only its streams': a
    // playlist of a recorder's own -- a virtual one, an edit -- can carry a
    // number no stream has, and a playlist written under it replaced it.
    let mut next = 1u32;
    for (dir, ext) in [
        ("STREAM", "m2ts"),
        ("CLIPINF", "clpi"),
        ("PLAYLIST", "rpls"),
        ("PLAYLIST", "vpls"),
    ] {
        for name in numbered(&root.join(dir), ext)? {
            if let Some(taken) = name.parse::<u32>().ok().filter(|t| *t >= next) {
                next = taken + 1;
            }
        }
    }
    // Each number is taken by making its stream, empty, before it is handed
    // out. Read and not reserved, two runs into the same folder -- two
    // command lines at once, or one beside the window's export -- were given
    // the same number and wrote over each other's recording.
    // Capped at what a disc can number: `n` comes from the window, and a
    // capacity taken on its word is an allocation of any size at all.
    let mut out: Vec<String> = Vec::with_capacity(n.min(99_999));
    while out.len() < n {
        if next > 99_999 {
            // Given back, as a failure below gives them back: kept, they were
            // empty streams nothing names, and numbers the next run counts past.
            for clip in &out {
                let _ = std::fs::remove_file(stream_of(at, clip));
            }
            bail!("{} has no recording numbers left", root.display());
        }
        let clip = format!("{next:05}");
        next += 1;
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(stream_of(at, &clip))
        {
            Ok(_) => out.push(clip),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                for clip in &out {
                    let _ = std::fs::remove_file(stream_of(at, clip));
                }
                return Err(e).with_context(|| format!("reserving recording {clip}"));
            }
        }
    }
    Ok(out)
}

/// The image a run that is to take its folder away afterwards would write
/// over, if there is one: `<folder>.iso` beside `at` (as both callers name
/// it) where `at` holds no disc to add to.
///
/// **Asked before anything is cut.** A disc whose folder `--iso-only` (the
/// window's イメージのみ) took away lives on only in its image, and the next
/// run under the same name -- a series written week by week, which is what
/// the window names the folder after -- starts a disc afresh at 00001 and
/// names its image as the last one was. [`crate::udfw::write`] refuses an
/// image of another disc, but only once the cut and the index were written,
/// and it replaced one of the same list without a word. Neither is renamed
/// around: the image is somebody's disc, and whether it is still wanted is
/// theirs to say, by moving it or deleting it.
///
/// A folder that already holds a disc is added to, and its image made again
/// of the grown disc, which `udfw::write` checks holds the old one. A folder
/// at the image's name, or a link to nothing, is no image anything would be
/// lost from (the same as `udfw::write`).
pub fn image_in_the_way(at: &Path) -> Option<PathBuf> {
    let name = at.file_name()?;
    let mut file = name.to_os_string();
    file.push(".iso");
    let image = at.with_file_name(file);
    if !std::fs::metadata(&image).is_ok_and(|m| !m.is_dir()) {
        return None;
    }
    // What `prepare` numbers past: nothing here means its next recording is
    // 00001 on a disc of its own.
    let root = root(at);
    let holds = [
        ("STREAM", "m2ts"),
        ("CLIPINF", "clpi"),
        ("PLAYLIST", "rpls"),
        ("PLAYLIST", "vpls"),
    ]
    .iter()
    .any(|(dir, ext)| numbered(&root.join(dir), ext).is_ok_and(|n| !n.is_empty()));
    (!holds).then_some(image)
}

/// Take the written disc away, for a run that wanted the image of it.
///
/// The image is made *of* the folder, so the folder is always written first
/// and this is always afterwards: an image that failed leaves the disc
/// exactly where it is. It is never done on this module's own account --
/// writing a disc does not decide the disc goes -- and the caller says so
/// per run.
///
/// What goes is `BDAV`, and the folder above it only where that leaves it
/// empty. A disc written straight into a folder that holds other things is
/// somebody else's folder, and what else is in it is not ours to take.
pub fn remove_disc(at: &Path) -> Result<()> {
    let root = root(at);
    if !root.is_dir() {
        bail!("{} holds no disc to remove", at.display());
    }
    // Not while it holds a stream with no clip index: a number another run
    // reserved and is still cutting into (see `prepare`), which the image
    // has as the empty or half-written file it was when the image was made.
    // Two command lines into one disc, one of them `--iso-only`, deleted the
    // other's recording out from under it.
    let indexed = numbered(&root.join("CLIPINF"), "clpi")?;
    if let Some(open) = numbered(&root.join("STREAM"), "m2ts")?
        .into_iter()
        .find(|s| indexed.binary_search(s).is_err())
    {
        bail!(
            "{} is kept: recording {open} in it has no index yet -- another run may still be \
             writing it",
            root.display()
        );
    }
    // Nor while it holds a file the image could not: that file would be in
    // neither. See `udfw::left_out`. Asked second, as the image leaves out
    // a stream with no index too, and the answer above is the one that says
    // why.
    let stranded = crate::udfw::left_out(&root)?;
    if let Some(first) = stranded.first() {
        bail!(
            "{} is kept: {} file(s) in it are not in the image, {first} among them",
            root.display(),
            stranded.len()
        );
    }
    // Nor while the image beside it does not hold the disc as it is now.
    // The two checks above see a run that is still writing; they do not see
    // one that finished while the image was being copied. That run's stream
    // went into the image at the length it had when the copy began, its
    // playlist not at all, and by the time the image was done everything on
    // the disc had its index -- so the folder went, and with it the only
    // whole copy of the other run's recording. Every file is looked for in
    // the image at the length it has now, which is what "the image holds all
    // of it" means. Both callers write the image beside the folder under the
    // folder's name.
    let image = at
        .file_name()
        .map(|name| {
            let mut file = name.to_os_string();
            file.push(".iso");
            at.with_file_name(file)
        })
        .with_context(|| format!("{} has no image beside it", at.display()))?;
    let held = crate::udf::Image::open(&image)
        .with_context(|| format!("{} is kept: its image could not be read", root.display()))?;
    if let Some(changed) = not_in_image(&root, "BDAV", &held)? {
        bail!(
            "{} is kept: {changed} in it is not in {} as it is now -- another run may have \
             written to the disc while the image was being made",
            root.display(),
            image.display()
        );
    }
    std::fs::remove_dir_all(&root).with_context(|| format!("removing {}", root.display()))?;
    // `remove_dir` and not `remove_dir_all`: it removes an empty folder and
    // refuses anything else, which is the rule here rather than a check
    // somebody could race. A folder that is not ours to take stays, and
    // that is not a failure -- the disc it held is gone either way.
    let _ = std::fs::remove_dir(at);
    Ok(())
}

/// The first file under `dir` that `image` does not hold at `under`, at the
/// length it has on the disk. A folder reached through a link, or anything
/// that is not a file, is what [`crate::udfw::left_out`] already answers for.
fn not_in_image(dir: &Path, under: &str, image: &crate::udf::Image) -> Result<Option<String>> {
    for e in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let e = e?;
        let path = format!("{under}/{}", e.file_name().to_string_lossy());
        let meta = std::fs::metadata(e.path())
            .with_context(|| format!("reading {}", e.path().display()))?;
        if meta.is_dir() {
            if let Some(found) = not_in_image(&e.path(), &path, image)? {
                return Ok(Some(found));
            }
        } else if image.find(&path).is_none_or(|held| held.size != meta.len()) {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// The five-digit stems of the files of one kind a disc directory holds.
fn numbered(dir: &Path, ext: &str) -> Result<Vec<String>> {
    Ok(numbered_files(dir, ext)?
        .into_iter()
        .map(|mut name| {
            name.truncate(5);
            name
        })
        .collect())
}

/// The same files by their whole names, the extension as the folder spells
/// it: a disc copied off a filesystem that spells it `00001.RPLS` is listed
/// in its table as that, which is the file a player then finds.
fn numbered_files(dir: &Path, ext: &str) -> Result<Vec<String>> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some((stem, found)) = name.rsplit_once('.') else {
            continue;
        };
        if !found.eq_ignore_ascii_case(ext)
            || stem.len() != 5
            || !stem.bytes().all(|b| b.is_ascii_digit())
        {
            continue;
        }
        out.push(name);
    }
    out.sort();
    Ok(out)
}

/// Write the index around streams already written into `BDAV/STREAM`.
///
/// Each recording is read back once: the arrival times are written from its
/// own clock, and then the pass that indexes it finds every entry point in
/// it. `on` is told which recording is being read and how far through it is,
/// because on a disc's worth of material this is minutes rather than
/// seconds.
pub fn write(
    at: &Path,
    title: &str,
    recordings: &[Recording],
    on: OnRecording<'_>,
) -> Result<()> {
    let root = root(at);
    let mut failed = None;
    for (k, rec) in recordings.iter().enumerate() {
        if let Err(e) = index_one(at, &root, rec, on) {
            failed = Some((k, e));
            break;
        }
    }
    // A recording that could not be indexed, and those after it, are
    // streams nothing names: no player lists them, the next run numbers past
    // them and an image made of the folder carries their gigabytes. They go,
    // and the ones before them are put in the table all the same -- left
    // out, they were on the disc and in nobody's list.
    if let Some((k, _)) = &failed {
        for rec in &recordings[*k..] {
            let _ = std::fs::remove_file(stream_of(at, &rec.clip));
            // What a stamp before 0.8.45 wrote beside the stream.
            let _ = std::fs::remove_file(stream_of(at, &rec.clip).with_extension("m2ts.ats"));
            let _ = std::fs::remove_file(root.join("CLIPINF").join(format!("{}.clpi", rec.clip)));
            let _ = std::fs::remove_file(root.join("PLAYLIST").join(format!("{}.rpls", rec.clip)));
        }
    }
    // Not where none of them was: the disc then holds what it held, and its
    // table was rewritten all the same -- on a recorder's disc, in this
    // program's own form, so a run that added nothing still changed the disc.
    let table = match &failed {
        Some((0, _)) => Ok(()),
        _ => write_table(&root, title),
    };
    if let Some((k, e)) = failed {
        return Err(e.context(format!(
            "recording {} could not be indexed; it and any after it were taken off the disc",
            recordings[k].clip
        )));
    }
    table
}

/// What [`write`] tells how far it has got: which recording, and how far
/// through it.
type OnRecording<'a> = Option<&'a (dyn Fn(&str, f64) + Sync)>;

/// Index one recording whose stream is written: its arrival times, its clip
/// index and its playlist.
fn index_one(
    at: &Path,
    root: &Path,
    rec: &Recording,
    on: OnRecording<'_>,
) -> Result<()> {
    {
        let stream = stream_of(at, &rec.clip);
        if !stream.exists() {
            bail!(
                "{}: the stream this playlist is about is not there",
                stream.display()
            );
        }
        // Where the clip's own bar stands when the arrival times are done.
        // The two passes are not the same size: stamping reads the stream
        // twice and writes it once, the entry point pass reads it once.
        // Measured on a 617 MB stream, 1233 MB read and 617 written against
        // 623 read. So three parts to one, and the bar moves at one speed
        // through a recording instead of standing still for the first three
        // quarters of it -- which is what it did, because stamping said
        // nothing at all.
        const STAMPED: f64 = 0.75;
        let name = rec.clip.as_str();
        let stamping = on.map(|f| move |done: f64| f(name, done * STAMPED));
        let scanning = on.map(|f| move |done: f64| f(name, STAMPED + done * (1.0 - STAMPED)));
        let timing = stamp(&stream, stamping.as_ref().map(|f| f as &(dyn Fn(f64) + Sync)))?;
        let clip = read_clip(
            &stream,
            &timing,
            scanning.as_ref().map(|f| f as &(dyn Fn(f64) + Sync)),
        )?;
        // Made again if they are gone: another run into the same new folder
        // that failed takes away the empty folders it made (the CLI's `Slot`),
        // and between its STREAM and the other two a `prepare` of this run's
        // can have put the stream back -- the folders this run then writes
        // into were taken away under it and its recording off the disc.
        for dir in ["CLIPINF", "PLAYLIST"] {
            std::fs::create_dir_all(root.join(dir))
                .with_context(|| format!("making {}", root.join(dir).display()))?;
        }
        std::fs::write(
            root.join("CLIPINF").join(format!("{}.clpi", rec.clip)),
            clpi(&clip),
        )
        .with_context(|| format!("writing the index of {}", rec.clip))?;
        std::fs::write(
            root.join("PLAYLIST").join(format!("{}.rpls", rec.clip)),
            rpls(&rec.clip, &clip, rec),
        )
        .with_context(|| format!("writing the playlist of {}", rec.clip))?;
    }
    Ok(())
}

/// Write `info.bdav`, the table a recorder reads the disc through.
fn write_table(root: &Path, title: &str) -> Result<()> {
    // Every playlist on the disc and not only the ones just written: the
    // table is what a recorder reads the disc through, and one that named
    // three of five recordings would have lost two of them.
    // A recorder's virtual playlists -- its edits of a recording -- are in
    // the table as well, in the one order of their numbers.
    let listed = || -> Result<Vec<String>> {
        let mut playlists: Vec<String> = numbered_files(&root.join("PLAYLIST"), "rpls")?
            .into_iter()
            .chain(numbered_files(&root.join("PLAYLIST"), "vpls")?)
            .collect();
        playlists.sort_by_key(|name| name.to_ascii_lowercase());
        Ok(playlists)
    };
    // Written aside and moved over: on a disc that already holds a
    // recorder's own recordings, a table cut short by a crash would lose
    // every one of them, not only the ones written here.
    //
    // Aside under a name of this run's own. Two runs into one disc is what
    // `prepare` reserves numbers for, and with one shared name the second
    // run's write truncated the first's under it and its rename then found
    // nothing to move: a failed run on a disc that was fine.
    static RUN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let table = root.join("info.bdav");
    let temp = root.join(format!(
        "info.bdav.{}.{}.part",
        std::process::id(),
        RUN.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    // And read again once it is in place. A run that listed the playlists
    // before the other run's was written, and moved its table over after the
    // other's, left that recording on the disc and out of the table; the
    // last run to move a table over sees every playlist written before it,
    // and writes again until what it moved over is what is there.
    let mut playlists = listed()?;
    for _ in 0..8 {
        // Made afresh, as the stamp pass makes its stream (see [`stamp`]): a
        // disc folder that arrived holding a link under this name would have
        // had the file it names truncated and filled with the table.
        let _ = std::fs::remove_file(&temp);
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .and_then(|mut f| f.write_all(&info(&playlists, title)))
            .and_then(|()| std::fs::rename(&temp, &table));
        if written.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        written.with_context(|| format!("writing {}", table.display()))?;
        let now = listed()?;
        if now == playlists {
            break;
        }
        playlists = now;
    }
    Ok(())
}

// --- the arrival times ---------------------------------------------------

/// What one pass over a written stream leaves behind for the index around it.
pub struct Timing {
    /// How many source packets the stream holds once it has been padded out
    /// to a whole number of aligned units.
    pub packets: u32,
    /// The rate it is written at, in bytes of transport stream a second. Read
    /// off the schedule that was used rather than assumed, so that the index
    /// and the stream cannot disagree.
    pub rate: u32,
    /// The packet the clock sequence starts at: the first one carrying a
    /// clock reference.
    pub first_clock: u32,
    /// Where every picture begins, so that an entry point can say how far
    /// past it the picture it names ends. See [`ep_map`].
    pub pictures: Vec<u32>,
    /// The presentation time each of those carries, where it carries one:
    /// what tells the second field of a picture coded as two from the next
    /// picture. See [`read_clip`].
    pub shown: Vec<Option<u64>>,
}

/// Where every packet arrives, on a clock that runs one packet every `step`
/// ticks.
///
/// A recording is delivered at a **constant rate**, and where there was
/// nothing to deliver the recorder wrote nothing and the times jump. That is
/// the shape a real disc's arrival times have: measured on two discs a
/// Japanese authoring tool wrote, every step is either exactly the rate's own
/// step -- 1571 ticks on one, 1593 on the other -- or a jump, and never
/// anything between. Both discs declare a `TS_recording_rate` that is exactly
/// that step read as a rate.
///
/// The clock references say when the packets carrying them arrive, and they
/// are what the schedule is pinned to. Working backwards from the end, a
/// packet arrives one step before the packet after it, and a packet carrying
/// a clock reference arrives at the moment its clock says -- unless the burst
/// that follows it will not fit at the rate, in which case it has to begin
/// earlier, and the reference moves earlier with it. The gaps fall where the
/// stream had nothing to send, which is what a jump in a recorder's times is.
///
/// **Where in a run the gaps fall is a choice, and the run is not told.** The
/// arrival times a recording comes in with are libavformat's, which are
/// nonsense; all that is known is the clock references, and between two of
/// them there is room the packets do not need. Packing every packet as late
/// as it will go puts all of that room at the front of the run in one lump,
/// which is a stream that runs for 22 milliseconds and then stops for 18.
/// A recorder's stops are shorter and far more frequent, so the room is
/// dealt out through the run instead, in stretches of about [`PAUSE`].
///
/// **A moved reference is rewritten.** A clock reference *is* the arrival
/// time of the byte that carries it; a packet delivered at a different moment
/// from the one its reference claims would have a player's clock stepping
/// about by the difference. So the value goes back into the stream as the
/// schedule's own, and the two agree by construction. The cost is that the
/// data sits in the decoder's buffer for that much longer, which is why
/// [`MOVE_BUDGET`] is what picks the rate.
struct Schedule {
    step: i64,
    /// One entry per clock reference: which packet carries it, and when that
    /// packet arrives once the schedule has been solved.
    at: Vec<(u32, i64)>,
    /// Packets between two references far apart that are placed by when what
    /// they carry is due. See [`crate::m2ts::pace`].
    paced: Vec<(u32, i64)>,
}

impl Schedule {
    /// Solve the schedule for `anchors`, which is `(packet, what the clock
    /// said)` for every clock reference in the stream, in order and with the
    /// 33 bit wrap already unwound.
    fn new(anchors: &[(u32, i64)], step: i64) -> Schedule {
        let mut at = anchors.to_vec();
        for k in (0..at.len().saturating_sub(1)).rev() {
            let room = at[k + 1].1 - i64::from(at[k + 1].0 - at[k].0) * step;
            at[k].1 = at[k].1.min(room);
        }
        Schedule { step, at, paced: Vec::new() }
    }

    /// Place what lies between references far apart by when it is due:
    /// `gaps` is what [`survey`] found in each, by the reference it ends on.
    fn pace(&mut self, gaps: &[(usize, Vec<(u32, i64)>)]) {
        let wide = |(p, t): (u32, i64)| (i64::from(p), t);
        for (k, units) in gaps {
            let (from, to) = (wide(self.at[k - 1]), wide(self.at[*k]));
            let units: Vec<_> = units.iter().map(|&u| wide(u)).collect();
            let placed = crate::m2ts::pace(from, Some(to), 0, &units, self.step);
            self.paced.extend(placed.iter().map(|&(p, t)| (p as u32, t)));
        }
    }

    /// The furthest any one clock reference had to be moved.
    fn moved(&self, anchors: &[(u32, i64)]) -> i64 {
        anchors
            .iter()
            .zip(&self.at)
            .map(|(was, now)| was.1 - now.1)
            .max()
            .unwrap_or(0)
    }

    /// When packet `i` arrives. `next` is the first reference at or past `i`,
    /// which the caller walks forward with the stream rather than searching
    /// for: packets are asked about in order.
    fn when(&self, i: u32, next: usize) -> i64 {
        match self.at.get(next) {
            // Inside the run that ends at a reference: a step per packet back
            // from it, and the room the run does not need spread through it
            // rather than left in a lump at the front. See [`PAUSE`].
            Some(&(packet, when)) if next > 0 => {
                let (mut first, mut began) = self.at[next - 1];
                let (mut packet, mut when) = (packet, when);
                // Where the run is paced, between the two places `i` is in.
                if !self.paced.is_empty() {
                    let k = self.paced.partition_point(|&(p, _)| p < i);
                    if let Some(&(p, t)) = self.paced.get(k).filter(|&&(p, _)| p < packet) {
                        (packet, when) = (p, t);
                    }
                    if let Some(&(p, t)) = k.checked_sub(1).map(|k| &self.paced[k]).filter(|&&(p, _)| p > first) {
                        (first, began) = (p, t);
                    }
                }
                let back = i64::from(packet - i);
                let count = i64::from(packet - first);
                let slots = (when - began) / self.step;
                let spare = (slots - count).max(0);
                if spare == 0 {
                    return when - back * self.step;
                }
                // Pauses only at the ends of stretches this long, so that
                // the stream stops for a moment about every PAUSE ticks
                // rather than at every packet.
                let stretch = (count * PAUSE / (slots * self.step)).max(1);
                let whole = (back / stretch) * stretch;
                when - (back + whole * spare / count) * self.step
            }
            // In front of the first reference, where there is no run to
            // spread through: a step per packet back from it.
            Some(&(packet, when)) => when - i64::from(packet - i) * self.step,
            // Past the last reference, where there is nothing left to pin to.
            None => match self.at.last() {
                Some(&(packet, when)) => when + i64::from(i - packet) * self.step,
                None => i64::from(i) * self.step,
            },
        }
    }
}

/// The rate to write a stream at: the slowest that moves no clock reference
/// further than [`MOVE_BUDGET`], and the fastest a disc is written where no
/// rate does.
///
/// Slower is better -- it is the rate a disc is actually written at, and it
/// is what a player sizes the buffer it feeds from -- but a slower rate is a
/// longer burst, and a longer burst moves more references. So the two are
/// traded off by searching, which costs a pass over the references and
/// nothing over the stream.
fn choose_step(anchors: &[(u32, i64)]) -> i64 {
    if anchors.len() < 2 {
        return NOMINAL_STEP;
    }
    let (mut slow, mut fast, mut best) = (FASTEST_STEP, NOMINAL_STEP, FASTEST_STEP);
    while slow <= fast {
        let middle = (slow + fast) / 2;
        if Schedule::new(anchors, middle).moved(anchors) <= MOVE_BUDGET {
            best = middle;
            slow = middle + 1;
        } else {
            fast = middle - 1;
        }
    }
    best
}

/// Write each packet's arrival time again, at the rate a disc is written at.
///
/// A source packet is a transport stream packet with the moment it arrived in
/// front of it, and what a player does with that is meter the stream into its
/// decoder. libavformat writes that field and, asked for a stream whose rate
/// it was not told, writes nonsense in it -- a counter that steps *backwards*
/// by a fixed amount every packet. So the times are written again here, from
/// the schedule in [`Schedule`], and the clock references are moved onto it.
///
/// The stream is also **padded out to a whole number of aligned units**: a
/// Blu-ray reads a stream in 32 source packets at a time, and every stream
/// file on both reference discs is a whole number of them, each one ending in
/// the null packets that made it so. What libavformat leaves is whatever the
/// last flush happened to come to.
///
/// Two passes: one to find the clock references and the pictures, one to
/// write. The schedule cannot be started until its last reference is known,
/// and holding a recording in memory to avoid reading it twice is not a
/// trade worth making.
///
/// The file is rewritten in place. A failure leaves a stream half stamped,
/// which is a stream with no clip index: [`write`] takes it off the disc.
///
/// The map is put right on the way: a stream it calls private data that is
/// pictures or sound is named as what it is (see [`sniffed`]), as the clip
/// index names it.
///
/// `on` is told how far through, counting both passes as one: this is three
/// quarters of what making a disc out of a written stream costs, and it used
/// to say nothing while it did it.
#[allow(clippy::chunks_exact_to_as_chunks)] // `as_chunks_mut` needs Rust 1.88.
pub fn stamp(path: &Path, on: Option<&(dyn Fn(f64) + Sync)>) -> Result<Timing> {
    // What the two passes are measured against. The file is a whole number
    // of source packets, so its length is how many there are to get through;
    // zero would only mean an empty stream, which the passes below find out
    // about in their own way.
    let packets = std::fs::metadata(path)
        .map(|m| (m.len() / SOURCE_PACKET as u64).max(1))
        .unwrap_or(1);
    // The reading pass is one read and the rewriting pass is a read and a
    // write, so the first is a third of the work and the second the rest.
    const SURVEYED: f64 = 1.0 / 3.0;
    let mut told = crate::Told::new();
    let Surveyed { packets: read, anchors, pictures, shown, map_pid, retype, gaps } =
        survey(path, &mut |i: u64| told.at(on, i as f64 / packets as f64 * SURVEYED))?;
    let step = choose_step(&anchors);
    let mut plan = Schedule::new(&anchors, step);
    plan.pace(&gaps);
    let plan = plan;
    // Faster than a disc is written. Held to 48 Mbit/s anyway, the backlog
    // piles up and drags the clock references ever earlier: at 70 Mbit/s for
    // two hours the first went nearly an hour ahead of its picture, and past
    // zero it wrapped to the far end of the clock. A second is already a
    // stream no player can be fed in time.
    let moved = plan.moved(&anchors);
    if moved > 27_000_000 {
        bail!(
            "the stream is faster than a Blu-ray recording is written (48 Mbit/s): \
             its clock would have to be moved {:.1} s to fit",
            moved as f64 / 27e6
        );
    }
    if moved > MOVE_BUDGET {
        crate::say!(
            "note: the stream is faster than a Blu-ray recording is written in places; \
             its clock was moved up to {:.2} s to fit 48 Mbit/s",
            moved as f64 / 27e6
        );
    }

    // Rewritten in place, block by block. It was written beside itself and
    // renamed over, which left a `00007.m2ts.ats` of gigabytes behind every
    // run that was stopped part way -- one an image leaves out and a folder
    // that holds it is never taken away for -- and which needed the room of
    // the recording twice over on the disk it was written to. A stamp that
    // fails part way leaves a stream nothing indexes, which [`write`] takes
    // off the disc as it takes any recording it could not index; and the
    // stream is no recording until its clip index is written after this, so
    // nothing reads it in between (an image leaves it out: see
    // [`crate::udfw`]).
    let done = (|| -> Result<u32> {
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .with_context(|| format!("opening {}", path.display()))?;
        // A torn last packet is not a packet: what the pass below reads is
        // whole source packets, as [`survey`] counted them.
        let whole = u64::from(read) * SOURCE_PACKET as u64;
        let mut block = vec![0u8; SOURCE_PACKET * 4096];
        let mut offset = 0u64;
        let mut i = 0u32;
        let mut next = 0usize;
        let mut last = 0i64;
        while offset < whole {
            let take = (whole - offset).min(block.len() as u64) as usize;
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(&mut block[..take]).context("reading the stream back")?;
            for frame in block[..take].chunks_exact_mut(SOURCE_PACKET) {
                while plan.at.get(next).is_some_and(|(packet, _)| *packet < i) {
                    next += 1;
                }
                let at = plan.when(i, next);
                frame[..4].copy_from_slice(&((at as u32) & ATS_MASK).to_be_bytes());
                // A reference that was moved says so, or a player's clock steps
                // by the difference every time one arrives.
                if plan.at.get(next).is_some_and(|(packet, _)| *packet == i) {
                    write_pcr(&mut frame[4..], at);
                }
                if !retype.is_empty() && map_pid == Some(packet_pid(&frame[4..])) {
                    retyped(&mut frame[4..], &retype);
                }
                last = at;
                i += 1;
                told.at(on, SURVEYED + f64::from(i) / packets as f64 * (1.0 - SURVEYED));
            }
            file.seek(SeekFrom::Start(offset))?;
            file.write_all(&block[..take])
                .with_context(|| format!("writing the arrival times of {}", path.display()))?;
            offset += take as u64;
        }
        file.set_len(whole)?;
        file.seek(SeekFrom::Start(whole))?;
        let mut dst = BufWriter::with_capacity(1 << 20, &mut file);
        // And the null packets that make the file a whole number of the unit
        // a recorder writes in, arriving at the rate everything else did.
        let short = (FILE_UNIT - u64::from(i) % FILE_UNIT) % FILE_UNIT;
        for k in 0..short {
            let mut null = [0xFFu8; SOURCE_PACKET];
            null[4..8].copy_from_slice(&[0x47, 0x1F, 0xFF, 0x10]);
            let at = last + (k as i64 + 1) * step;
            null[..4].copy_from_slice(&((at as u32) & ATS_MASK).to_be_bytes());
            dst.write_all(&null)?;
            i += 1;
        }
        dst.flush()?;
        Ok(i)
    })();
    let packets = done.with_context(|| format!("stamping {}", path.display()))?;
    debug_assert_eq!(u64::from(packets) % FILE_UNIT, 0);
    debug_assert_eq!(FILE_UNIT % ALIGNED_UNIT, 0);
    Ok(Timing {
        packets,
        rate: rate_of(step),
        first_clock: anchors.first().map_or(0, |(packet, _)| *packet),
        pictures,
        shown,
    })
}

/// The PID a transport stream packet is on.
fn packet_pid(p: &[u8]) -> u16 {
    (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2])
}

/// The coding a stream the map calls private data (0x06) really is, off the
/// first PES packet it begins: the one [`audio_coding`] / [`video_coding`]
/// gives the clip index for it, or `None` where it is something the map is
/// right to call private (captions, data).
///
/// libavformat writing a `.m2ts` has a Blu-ray stream type for MPEG-2, H.264,
/// HEVC, VC-1 and the disc's own sound codings and none for MPEG-1 pictures
/// or AAC, which it declares private data -- while the clip index beside the
/// stream names them (see [`read_clip`]). A disc whose map and index say two
/// things is a disc a player reading the map plays without that stream.
fn sniffed(p: &[u8]) -> Option<u8> {
    let payload = match (p[3] >> 4) & 0x03 {
        1 => p.get(4..)?,
        3 => p.get(5 + *p.get(4)? as usize..)?,
        _ => return None,
    };
    if payload.get(..3)? != [0, 0, 1] {
        return None;
    }
    let es = payload.get(9 + usize::from(*payload.get(8)?)..)?;
    let (a, b) = (*es.first()?, *es.get(1)?);
    match payload[3] {
        // The other four picture codings have types of their own (VC-1 is
        // not on these ids), so pictures declared private are MPEG-1.
        0xE0..=0xEF => Some(0x01),
        // ADTS: twelve bits of sync and the layer nought.
        0xC0..=0xDF if a == 0xFF && b & 0xF6 == 0xF0 => Some(0x0F),
        // MPEG audio: eleven bits of sync and a layer that is not nought.
        0xC0..=0xDF if a == 0xFF && b & 0xE0 == 0xE0 && b & 0x06 != 0 => Some(0x04),
        // LATM's own sync, eleven bits of 0x2B7.
        0xC0..=0xDF if a == 0x56 && b & 0xE0 == 0xE0 => Some(0x11),
        _ => None,
    }
}

/// The streams a programme map section declares private data (0x06).
fn private_of(sec: &[u8]) -> Vec<u16> {
    let mut out = Vec::new();
    let (Some(&0x02), Some(&b1), Some(&b2), Some(&b10), Some(&b11)) =
        (sec.first(), sec.get(1), sec.get(2), sec.get(10), sec.get(11))
    else {
        return out;
    };
    let len = (usize::from(b1 & 0x0F) << 8) | usize::from(b2);
    let Some(end) = (3 + len).checked_sub(4) else { return out };
    let mut at = 12 + ((usize::from(b10 & 0x0F) << 8) | usize::from(b11));
    while at + 5 <= end && at + 5 <= sec.len() {
        if sec[at] == 0x06 {
            out.push(u16::from_be_bytes([sec[at + 1], sec[at + 2]]) & 0x1FFF);
        }
        at += 5 + ((usize::from(sec[at + 3] & 0x0F) << 8) | usize::from(sec[at + 4]));
    }
    out
}

/// Name the codings `retype` gives in the programme map section a packet
/// carries whole, where the map calls them private data, and seal it again.
/// A packet that carries no whole map, or one whose seal does not hold, is
/// left as it is. The section keeps its length: one byte changes in each
/// entry, and the four of the seal.
fn retyped(p: &mut [u8], retype: &[(u16, u8)]) {
    if p[1] & 0x40 == 0 {
        return;
    }
    let start = match (p[3] >> 4) & 0x03 {
        1 => 4,
        3 => 5 + usize::from(p[4]),
        _ => return,
    };
    let Some(&pointer) = p.get(start) else { return };
    let at = start + 1 + usize::from(pointer);
    let Some(head) = p.get(at..at + 3) else { return };
    let whole = 3 + ((usize::from(head[1] & 0x0F) << 8) | usize::from(head[2]));
    if head[0] != 0x02 || whole < 16 || at + whole > PACKET || crc32(&p[at..at + whole]) != 0 {
        return;
    }
    let mut sec = p[at..at + whole].to_vec();
    let end = whole - 4;
    let mut n = 12 + ((usize::from(sec[10] & 0x0F) << 8) | usize::from(sec[11]));
    let mut changed = false;
    while n + 5 <= end {
        let pid = u16::from_be_bytes([sec[n + 1], sec[n + 2]]) & 0x1FFF;
        if sec[n] == 0x06 {
            if let Some((_, coding)) = retype.iter().find(|(on, _)| *on == pid) {
                sec[n] = *coding;
                changed = true;
            }
        }
        n += 5 + ((usize::from(sec[n + 3] & 0x0F) << 8) | usize::from(sec[n + 4]));
    }
    // An entry that runs past the seal is not a map this can read.
    if changed && n == end {
        let crc = crc32(&sec[..end]);
        sec[end..].copy_from_slice(&crc.to_be_bytes());
        p[at..at + whole].copy_from_slice(&sec);
    }
}

/// The MPEG-2 CRC a section ends in; over a whole section with it, nought.
fn crc32(data: &[u8]) -> u32 {
    data.iter().fold(0xFFFF_FFFFu32, |mut crc, &b| {
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 { (crc << 1) ^ 0x04C1_1DB7 } else { crc << 1 };
        }
        crc
    })
}

/// The read-only pass: every clock reference in the stream, and where every
/// picture in it begins.
///
/// The pictures are for the entry point map, which says how far past each
/// entry the picture it names ends -- so what is wanted is the packet the
/// *next* picture starts in, and a picture starts wherever a packet on the
/// video's own PID says a new payload does. Which PID that is comes out of
/// the stream's own tables, read here rather than asked of libavformat: this
/// pass is already reading every packet.
fn survey(path: &Path, told: &mut dyn FnMut(u64)) -> Result<Surveyed> {
    let mut src = BufReader::with_capacity(1 << 20, std::fs::File::open(path)?);
    let mut frame = [0u8; SOURCE_PACKET];
    let mut anchors: Vec<(u32, i64)> = Vec::new();
    let mut pictures: Vec<u32> = Vec::new();
    let mut shown: Vec<Option<u64>> = Vec::new();
    let mut map_pid: Option<u16> = None;
    let mut video: Option<u16> = None;
    // Whether a map has been read that names no picture coding. libavformat
    // writing a `.m2ts` has no Blu-ray stream type for MPEG-1 pictures and
    // declares them private data (0x06), and a map read for a coding alone
    // then found no pictures at all: every entry point of an MPEG-1 disc
    // said its picture ran to the end of the stream.
    let mut unnamed = false;
    // The streams the first map calls private data, and what each of them
    // turned out to be (see [`sniffed`]).
    let mut private: Option<Vec<u16>> = None;
    let mut retype: Vec<(u16, u8)> = Vec::new();
    let (mut i, mut wrap, mut was) = (0u32, 0i64, -1i64);
    // The units begun since the last reference and when each is due, kept
    // where the next one is far off.
    let mut units: Vec<(u32, u64)> = Vec::new();
    let mut gaps: Vec<(usize, Vec<(u32, i64)>)> = Vec::new();
    loop {
        match src.read_exact(&mut frame) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e).context("reading the stream"),
        }
        let p = &frame[4..];
        if p[0] != 0x47 {
            bail!("{} is not a Blu-ray transport stream", path.display());
        }
        let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
        if video.is_none() {
            match map_pid {
                None if pid == 0 => map_pid = section(p).and_then(map_of),
                Some(on) if pid == on => {
                    let sec = section(p);
                    video = sec.and_then(video_of);
                    unnamed |= video.is_none() && sec.and_then(|s| s.first()) == Some(&0x02);
                }
                // Then the pictures are the PID whose payload says it is
                // video: a PES of stream id 0xE0 to 0xEF.
                _ if unnamed && pes_stream_id(p).is_some_and(|id| id & 0xF0 == 0xE0) => {
                    video = Some(pid)
                }
                _ => {}
            }
        }
        if private.is_none() && map_pid == Some(pid) {
            private = section(p).filter(|s| s.first() == Some(&0x02)).map(private_of);
        }
        if p[1] & 0x40 != 0
            && private.as_ref().is_some_and(|on| on.contains(&pid))
            && !retype.iter().any(|(on, _)| *on == pid)
        {
            if let Some(coding) = sniffed(p) {
                retype.push((pid, coding));
            }
        }
        if video == Some(pid) && p[1] & 0x40 != 0 {
            pictures.push(i);
            shown.push(pes_pts(p));
        }
        if let Some(pcr) = pcr_of(p) {
            let mut now = pcr as i64 + wrap;
            // The clock is 33 bits and wraps every twenty-six hours, and a cut
            // is not that long, so a step backwards by most of the clock is
            // the wrap and nothing else. A step back by a moment is not: read
            // as a wrap, the run in front of it was dealt twenty-six hours of
            // room and its packets' arrival times scattered over the whole
            // 30-bit field. Left as it is, [`Schedule`] moves the references
            // before it earlier, as it moves any that crowd the rate.
            if now < was - (1i64 << 32) * 300 {
                wrap += (1i64 << 33) * 300;
                now += (1i64 << 33) * 300;
            }
            if was >= 0 && now - was > crate::m2ts::FAR_APART {
                let due = units.iter().map(|&(p, d)| (p, crate::m2ts::due(d, was)));
                gaps.push((anchors.len(), due.collect()));
            }
            units.clear();
            was = now;
            anchors.push((i, now));
        } else if was >= 0 {
            units.extend(crate::m2ts::pes_due(p).map(|due| (i, due)));
        }
        i += 1;
        told(u64::from(i));
    }
    Ok(Surveyed { packets: i, anchors, pictures, shown, map_pid, retype, gaps })
}

/// What [`survey`] found: how many whole source packets the stream holds,
/// every clock reference as `(packet, time)`, where every picture begins and
/// the time it carries, the map's PID, and the streams the map calls private
/// data that are pictures or sound, with the coding each one is. And, by the
/// reference it ends on, what lies in each gap between references further
/// apart than [`crate::m2ts::FAR_APART`]: the packet each PES begins in and
/// when it is due.
struct Surveyed {
    packets: u32,
    anchors: Vec<(u32, i64)>,
    pictures: Vec<u32>,
    shown: Vec<Option<u64>>,
    map_pid: Option<u16>,
    retype: Vec<(u16, u8)>,
    gaps: Vec<(usize, Vec<(u32, i64)>)>,
}

/// The presentation time stamp of the PES packet a transport stream packet
/// begins, where its header carries one.
fn pes_pts(p: &[u8]) -> Option<u64> {
    let payload = match (p[3] >> 4) & 0x03 {
        1 => p.get(4..)?,
        3 => p.get(5 + *p.get(4)? as usize..)?,
        _ => return None,
    };
    if payload.get(..3)? != [0, 0, 1] || payload.get(7)? & 0x80 == 0 {
        return None;
    }
    let b = payload.get(9..14)?;
    Some(
        (u64::from(b[0] >> 1) & 0x07) << 30
            | u64::from(b[1]) << 22
            | u64::from(b[2] >> 1) << 15
            | u64::from(b[3]) << 7
            | u64::from(b[4] >> 1),
    )
}

/// The stream id of the PES packet a transport stream packet begins.
fn pes_stream_id(p: &[u8]) -> Option<u8> {
    if p[1] & 0x40 == 0 {
        return None;
    }
    let payload = match (p[3] >> 4) & 0x03 {
        1 => p.get(4..)?,
        3 => p.get(5 + *p.get(4)? as usize..)?,
        _ => return None,
    };
    (payload.get(..3)? == [0, 0, 1]).then(|| payload.get(3).copied()).flatten()
}

/// The section a packet begins, past the pointer that says where it starts.
/// `None` where the packet carries the middle of one, which for the two
/// tables read here is never: both fit in a packet.
fn section(p: &[u8]) -> Option<&[u8]> {
    if p[1] & 0x40 == 0 {
        return None;
    }
    let payload = match (p[3] >> 4) & 0x03 {
        1 => p.get(4..)?,
        3 => p.get(5 + p[4] as usize..)?,
        _ => return None,
    };
    payload.get(1 + *payload.first()? as usize..)
}

/// Which PID the programme map is on, out of the table that lists it.
fn map_of(sec: &[u8]) -> Option<u16> {
    let len = ((usize::from(*sec.get(1)? & 0x0F)) << 8) | usize::from(*sec.get(2)?);
    if *sec.first()? != 0x00 {
        return None;
    }
    sec.get(8..3 + len.checked_sub(4)?)?
        .chunks_exact(4)
        .find(|e| u16::from_be_bytes([e[0], e[1]]) != 0)
        .map(|e| u16::from_be_bytes([e[2], e[3]]) & 0x1FFF)
}

/// And which PID the pictures are on, out of the map.
fn video_of(sec: &[u8]) -> Option<u16> {
    if *sec.first()? != 0x02 {
        return None;
    }
    let len = ((usize::from(sec.get(1)? & 0x0F)) << 8) | usize::from(*sec.get(2)?);
    let end = 3 + len.checked_sub(4)?;
    let mut at = 12 + (((usize::from(sec.get(10)? & 0x0F)) << 8) | usize::from(*sec.get(11)?));
    while at + 5 <= end && at + 5 <= sec.len() {
        if matches!(sec[at], 0x01 | 0x02 | 0x1B | 0x24 | 0xEA) {
            return Some(u16::from_be_bytes([sec[at + 1], sec[at + 2]]) & 0x1FFF);
        }
        at += 5 + (((usize::from(sec[at + 3] & 0x0F)) << 8) | usize::from(sec[at + 4]));
    }
    None
}

/// Put a clock reference back into the packet carrying one, at the moment the
/// schedule has that packet arriving.
fn write_pcr(p: &mut [u8], at: i64) {
    let at = at.rem_euclid((1i64 << 33) * 300) as u64;
    let (base, ext) = (at / 300, at % 300);
    p[6] = (base >> 25) as u8;
    p[7] = (base >> 17) as u8;
    p[8] = (base >> 9) as u8;
    p[9] = (base >> 1) as u8;
    p[10] = ((base as u8) << 7) | 0x7E | ((ext >> 8) as u8 & 0x01);
    p[11] = ext as u8;
}

/// The programme clock reference a packet carries, in the 27 MHz the arrival
/// times are counted in.
///
/// [`crate::si`] reads the same field in 90 kHz, which is the clock
/// everything about presentation is on. Here the extension matters: it is
/// the difference between placing a packet to the millisecond and to the
/// microsecond.
fn pcr_of(p: &[u8]) -> Option<u64> {
    let afc = (p[3] >> 4) & 0x03;
    if afc < 2 || p[4] < 7 || p[5] & 0x10 == 0 {
        return None;
    }
    let base = ((p[6] as u64) << 25)
        | ((p[7] as u64) << 17)
        | ((p[8] as u64) << 9)
        | ((p[9] as u64) << 1)
        | ((p[10] as u64) >> 7);
    let ext = (((p[10] as u64) & 0x01) << 8) | p[11] as u64;
    Some(base * 300 + ext)
}

// --- what the written stream says about itself ---------------------------

/// One elementary stream, as a clip index describes it.
struct Carried {
    pid: u16,
    /// The coding type, which for everything a cut writes is the stream type
    /// its own map declares. Taking it from there rather than from the codec
    /// is what keeps the index and the map from ever disagreeing.
    coding: u8,
    /// What the specification puts after the coding type: a shape and a rate
    /// for video, a channel arrangement and a rate and a language for sound,
    /// nothing at all for a private stream, whose contents the index has no
    /// way to describe.
    attributes: Vec<u8>,
}

/// One point a player may start at: when it is shown, which source packet it
/// begins in, and how far past that the picture it names ends.
///
/// The time here is **not** the playlist's tick. An entry point map carries
/// `PTS_EP_start`, which is the picture's own presentation time stamp --
/// thirty-three bits at 90 kHz, the number the stream itself carries -- and
/// it is the one place in a disc's index that counts in that clock rather
/// than in the playlist's half of it.
struct Entry {
    pts: u64,
    packet: u32,
    /// How far past the entry its picture ends, in the 128 kB the field
    /// counts in and counting from one. See [`ends_within`].
    ends: u8,
}

/// Everything the index files have to say about one written stream.
struct Clip {
    packets: u32,
    /// The rate the stream was written at, off the schedule that wrote it.
    rate: u32,
    pmt_pid: u16,
    pcr_pid: u16,
    /// The packet the clock sequence starts at: the first one carrying a
    /// clock reference, which is where a recorder's disc points too.
    first_clock: u32,
    /// The first and last moment a picture is shown, in the 45 kHz a
    /// playlist counts in.
    start: u32,
    end: u32,
    video_pid: u16,
    /// Which network this came off, which transport stream it was on, and
    /// which service on that, as the recording's own tables name them. They
    /// go into the block that says what kind of stream the clip is; see
    /// [`clpi`]. Zero where the recording had no tables to name them in,
    /// which is what a cut out of an MP4 is.
    network_id: u16,
    tsid: u16,
    service_id: u16,
    streams: Vec<Carried>,
    entries: Vec<Entry>,
}

/// How far past an entry point the picture it names ends, in the units the
/// three bits of `I_end_position_offset` count in.
///
/// **The steps are not even.** The first three are 682 source packets apart,
/// which is near enough 128 kB of stream that an even 128 kB reads right all
/// the way to the third -- and then they stretch, to four and a half of that
/// step, to seven, to ten. Carrying the even one upwards, as this did
/// before, is wrong from the fourth bucket on.
///
/// Measured against the whole of one disc an authoring tool wrote. Each of
/// its 1019 entry points was read back out of the stream itself -- from the
/// entry to the first packet of the picture after it, which is where the
/// picture it names ends -- and every one of the 1019 falls in the bucket
/// the disc's own field names. The even step puts 75 of them a bucket too
/// high, all of them pictures over 393 kB, which on an interlaced broadcast
/// is an ordinary size for one.
///
/// The last two steps are the only ones no disc here exercises. They are
/// `sorshi/bdav`'s, which arrived at the same table from the other
/// direction, against a different tool's output.
///
/// It is what a player reads to fetch one picture and no more, which is how a
/// fast forward is done. Written as zero, as this once did, it says the
/// picture is shorter than the field can express.
fn ends_within(packets: u32) -> u8 {
    const STEPS: [u32; 6] = [682, 1364, 2046, 3069, 4774, 6820];
    STEPS
        .iter()
        .position(|end| packets <= *end)
        .map_or(7, |i| i as u8 + 1)
}

/// Read a written stream for everything the index around it has to say.
fn read_clip(
    stream: &Path,
    timing: &Timing,
    on: Option<&(dyn Fn(f64) + Sync)>,
) -> Result<Clip> {
    let path = stream.to_string_lossy().into_owned();
    // Every entry point in the stream, which is a pass over the whole of it.
    // The same pass the editor makes when a recording is opened, for the
    // same answer: where a player may begin.
    let src = crate::scan_reporting(&path, &crate::index::PacketScan, on)?;
    // What a clip index can describe. A disc names each stream by a coding
    // type and has five for pictures; a stream in none of them would be
    // written as MPEG-2 by the fallback below, which is an index describing
    // a recording the disc does not hold. The cut that wrote this stream
    // refuses the same codecs a step earlier -- a disc's recordings are
    // transport streams and a transport stream cannot declare them either --
    // so this is the net under that, for a stream put on the disc by
    // something else.
    if !crate::carry::disc_holds_video(&src.video.codec) {
        bail!(
            "{}: a disc of recordings has no coding type for {} pictures, and an index \
             claiming one it does not have is a disc that stops part way through",
            stream.display(),
            src.video.codec
        );
    }
    for a in &src.audios {
        if !crate::carry::disc_holds_audio(&a.codec) {
            bail!(
                "{}: a disc of recordings has no coding type for {} sound",
                stream.display(),
                a.codec
            );
        }
    }
    let (video_pid, interlaced_sequence) = video_pid(&path, src.video.stream_index)?;
    // The map has to describe the sound and the captions as well as the
    // pictures: what it says about each is what this writes into the disc's
    // own index. A recording's map is not fixed, so it is asked for by name.
    let carried: Vec<u16> = std::iter::once(video_pid)
        .chain(src.audios.iter().map(|a| a.pid as u16))
        .chain(src.captions.iter().map(|c| c.pid as u16))
        .chain(src.graphics.iter().map(|g| g.pid as u16))
        .filter(|pid| *pid != 0)
        .collect();
    let service = crate::si::read_service(&src.input, video_pid, &carried).ok();

    let mut streams = Vec::new();
    let declared = |pid: u16, fallback: u8| -> u8 {
        service
            .as_ref()
            .and_then(|s| s.stream(pid))
            .map(|s| s.stream_type)
            .unwrap_or(fallback)
    };
    // **Interlaced is what the sequence says, not its first picture.** The
    // field order libavformat reports for MPEG-2 is the first picture's, and
    // a broadcast sending film with repeated fields codes that picture as a
    // whole frame: a 1080i programme -- or a cut of one that happens to open
    // on film, a commercial among them -- went into the index as 1080p at
    // 29.97, which is not a format any recorder writes. One station of
    // twelve opens that way from its first picture.
    let mut shown = src.video.clone();
    if shown.codec == "mpeg2video" && !shown.interlaced() && interlaced_sequence == Some(true) {
        shown.field_order = 2; // AV_FIELD_TT
    }
    // As for the sound below, "private data" names no coding: it is what
    // libavformat declares MPEG-1 pictures as in a `.m2ts`, and written into
    // the index it said the disc's pictures were not pictures.
    streams.push(Carried {
        pid: video_pid,
        coding: match declared(video_pid, 0) {
            0 | 0x06 => video_coding(&src.video.codec),
            named => named,
        },
        attributes: video_attributes(&shown),
    });
    // What the sound is, rather than what it is where the clip opens.
    //
    // A cut that begins a moment before its programme did carries the end of
    // the programme before it into its first frames -- mono ahead of a
    // stereo programme, which is an ordinary evening -- and a probe reads the
    // shape off those. [`crate::scan`] corrects that for a recording off the
    // air and deliberately leaves a disc's clips alone, a recorder's clip
    // being one programme from its first frame; a clip this program has just
    // written is read back through that same path and is not. So the same
    // question is asked again here, of the stream this index is about.
    //
    // It is the attribute a player configures its decoder from, and the one
    // every tool that reads the disc reports: mono written over a stereo
    // track is a stereo programme that says it is mono everywhere but in its
    // own frames. See [`crate::audio::settled_shape`].
    let audios: Vec<crate::AudioInfo> = src
        .audios
        .iter()
        .cloned()
        .map(|mut a| {
            if let Some((channels, sample_rate)) =
                crate::audio::settled_shape(&src.input.url, &a, src.start_time, src.duration)
            {
                a.channels = channels;
                a.sample_rate = sample_rate;
            }
            a
        })
        .collect();
    for a in &audios {
        let pid = a.pid as u16;
        // The map is the authority where it names a sound coding at all.
        // Where it says "private data" it is not naming one: a recording that
        // came out of an MP4 has no map of its own to carry across, and the
        // muxer that wrote this stream had no Blu-ray coding to give AAC --
        // Blu-ray has none, whatever a Japanese recorder writes -- so it fell
        // back on 0x06, which in a clip index means the reader cannot say
        // what the track is. The codec is known here, so it answers instead.
        let coding = match declared(pid, 0) {
            0 | 0x06 => audio_coding(&a.codec),
            named => named,
        };
        streams.push(Carried {
            pid,
            coding,
            attributes: audio_attributes(a),
        });
    }
    for c in &src.captions {
        let pid = c.pid as u16;
        // A private stream is listed and not described: what a broadcast
        // sends on one is not something a clip index has a field for, which
        // is why a recorder's own disc says no more about its captions than
        // that they are there.
        streams.push(Carried {
            pid,
            coding: declared(pid, 0x06),
            attributes: Vec::new(),
        });
    }
    // And the subtitles a disc draws, which a clip index does have a field
    // for: the coding and the language, which is all one says about a
    // graphics stream. See [`crate::pgs`].
    for g in &src.graphics {
        let pid = g.pid as u16;
        streams.push(Carried {
            pid,
            coding: declared(pid, 0x90),
            attributes: language_attribute(g.language.as_deref()),
        });
    }

    let ticks = |t: f64| ((t + src.start_time) * TICK).round().max(0.0) as u32;
    // The playlist's clock is half the stream's, and an entry point map
    // counts in the stream's -- see [`Clip::entries`]. Written in the
    // playlist's, every entry sat at half the time it belonged to: a player
    // seeking into one of these discs landed twice as far in as it was
    // asked, and this program reading its own disc back planned a cut
    // against times half the truth, which on a short recording put a
    // boundary between two pictures and left the segment with none.
    let stamp = |t: f64| ((t + src.start_time) * (TICK * 2.0)).round().max(0.0) as u64;
    // Where the picture an entry names ends is where the next one begins, and
    // that is the pass [`survey`] already made: the pictures are in order, so
    // the one after an entry is found by searching rather than by walking the
    // stream a third time. A last entry has no next picture, and ends where
    // the stream does.
    //
    // **A picture coded as two fields can be two packets of the stream.** A
    // recorder's 1080i H.264 puts both fields of a picture in one; copied
    // through libavformat, each field went out on its own with its own time,
    // half a picture apart, and every entry on a recorder's disc cut again
    // said its picture ended where its first field did -- the picture a
    // fast forward fetches, cut off half way. A PES that follows the entry
    // by less than a picture is the rest of it: the next picture in decoding
    // order is never shown sooner than a whole picture after a key one.
    //
    // No longer than a film's picture, which is the longest coded as fields:
    // a slide show states seconds a picture, and the still after a seam, cut
    // short by it, was taken for the entry's second field.
    let half = (src.video.frame_duration().min(1.0 / 23.0) * 90_000.0 * 0.75) as u64;
    let after = |packet: u32| -> u32 {
        let mut at = timing.pictures.partition_point(|begins| *begins <= packet);
        let own = at
            .checked_sub(1)
            .filter(|k| timing.pictures[*k] == packet)
            .and_then(|k| timing.shown.get(k).copied().flatten());
        if let (Some(own), Some(Some(next))) = (own, timing.shown.get(at)) {
            let ahead = next.wrapping_sub(own) & ((1u64 << 33) - 1);
            if ahead > 0 && ahead < half {
                at += 1;
            }
        }
        timing.pictures.get(at).copied().unwrap_or(timing.packets)
    };
    let entries = src
        .points
        .iter()
        .filter(|p| p.pos >= 0)
        .map(|p| {
            let packet = (p.pos as u64 / SOURCE_PACKET as u64) as u32;
            Entry {
                pts: stamp(p.time),
                packet,
                ends: ends_within(after(packet).saturating_sub(packet)),
            }
        })
        .collect();

    Ok(Clip {
        packets: timing.packets,
        rate: timing.rate,
        pmt_pid: service.as_ref().map_or(0x0100, |s| s.pmt_pid),
        pcr_pid: service.as_ref().map_or(video_pid, |s| s.pcr_pid),
        first_clock: timing.first_clock,
        // Down, not to the nearest: a first PTS that is odd at 90 kHz sits
        // half a playlist tick in, and rounded up the clip began one tick
        // after its own first picture. The stream's tick halved, as a
        // recorder counts it.
        start: ((src.start_time * TICK) + 1e-6).floor().max(0.0) as u32,
        end: ticks(src.duration),
        video_pid,
        network_id: service.as_ref().map_or(0, |s| s.original_network_id),
        tsid: service.as_ref().map_or(0, |s| s.transport_stream_id),
        service_id: service.as_ref().map_or(0, |s| s.service_id),
        streams,
        entries,
    })
}

/// Which PID the pictures are on, and whether the MPEG-2 sequence header
/// the stream states itself with calls the sequence interlaced (`None` where
/// it carries none).
///
/// Every other stream a [`crate::Source`] describes carries its own PID,
/// because a broadcast names its sound and its captions that way and a cut
/// puts them back where they were. The video does not: there is only ever
/// one of it. So it is asked of the file.
fn video_pid(path: &str, index: usize) -> Result<(u16, Option<bool>)> {
    let ictx = crate::input::open_local(path)?;
    let Some(stream) = ictx.stream(index) else {
        return Ok((0, None));
    };
    let params = stream.parameters();
    let sequence = unsafe {
        let p = params.as_ptr();
        if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
            None
        } else {
            crate::bitstream::mpeg2_interlaced_sequence(std::slice::from_raw_parts(
                (*p).extradata,
                (*p).extradata_size as usize,
            ))
        }
    };
    Ok((stream.id() as u16, sequence))
}

/// The coding type of a picture stream, when its own map did not say.
///
/// MPEG-2 answers for anything else because it is what a disc of recordings
/// was built around -- and what reaches here is one of the five
/// [`crate::carry::disc_holds_video`] allows, which is checked before a
/// recording is written rather than here. Written for a stream in none of
/// them, the index would say MPEG-2 over pictures that are not, and a disc
/// whose index and stream disagree is one a player believes until it stops.
pub(crate) fn video_coding(codec: &str) -> u8 {
    match codec {
        "mpeg1video" => 0x01,
        "h264" => 0x1B,
        "hevc" => 0x24,
        "vc1" => 0xEA,
        _ => 0x02,
    }
}

/// And of a sound track.
fn audio_coding(codec: &str) -> u8 {
    match codec {
        "ac3" => 0x81,
        "eac3" => 0x84,
        "dts" => 0x82,
        "truehd" | "mlp" => 0x83,
        "pcm_bluray" => 0x80,
        // Layer I is what `carry::disc_holds_audio` also lets onto a disc,
        // and without an arm of its own it was declared AAC.
        "mp1" | "mp2" | "mp3" => 0x04,
        // LATM is not ADTS: a player told 0x0F looks for a sync word the
        // frames do not have. 0x11 is what a 4K recorder's disc says.
        "aac_latm" => 0x11,
        _ => 0x0F,
    }
}

/// The two bytes a clip index describes a picture stream with: the shape of
/// the frame and the rate it is shown at, then the shape of the picture
/// inside it.
pub(crate) fn video_attributes(v: &crate::VideoInfo) -> Vec<u8> {
    let format = match (v.height, v.interlaced()) {
        (0..=480, true) => 1,
        (0..=480, false) => 3,
        (481..=576, true) => 2,
        (481..=576, false) => 7,
        (577..=720, _) => 5,
        // And 1088, which is 1080 coded in whole macroblocks by an encoder
        // that wrote no cropping -- an older phone's camera. Past 1080 it was
        // named 2160p.
        (721..=1088, true) => 4,
        (721..=1088, false) => 6,
        _ => 8,
    };
    // The rates a Blu-ray names. A broadcast is 29.97 or 59.94; film on a
    // disc is 23.976.
    let rate = match v.frame_rate {
        r if r < 23.0 => 1,
        r if r < 24.5 => {
            if (r - 24.0).abs() < 0.01 {
                2
            } else {
                1
            }
        }
        r if r < 26.0 => 3,
        r if r < 31.0 => 4,
        r if r < 51.0 => 6,
        _ => 7,
    };
    // 16:9 unless the picture says otherwise, which on a broadcast means a
    // 4:3 recording of something old.
    let wide = v.sample_aspect_ratio * v.width as f64 / v.height.max(1) as f64 > 1.5;
    vec![(format << 4) | rate, if wide { 0x30 } else { 0x20 }]
}

/// And a sound track: how many channels, at what rate, in what language.
/// The three letters a clip index names a language with, and three zeroes
/// where the recording never said.
///
/// A language filled in from nowhere would have a bilingual disc claiming
/// both its tracks were Japanese. A DVD's two letters are written as the
/// three they stand for -- `en` and a zero was no language a player knows --
/// and two that stand for nothing as none; see [`crate::dvd::three_letters`].
fn language_attribute(language: Option<&str>) -> Vec<u8> {
    let language = language.and_then(crate::dvd::three_letters);
    let mut three = [0u8; 3];
    for (slot, b) in three.iter_mut().zip(language.as_deref().unwrap_or("").bytes()) {
        *slot = b;
    }
    three.to_vec()
}

/// The bytes a clip index describes a sound track with: how many channels
/// and at what rate, and then the language it is in.
///
/// **The language is only written where there is one.** A broadcast does not
/// say, and a track whose language is unknown was going out as three zero
/// bytes -- a language field filled in with nothing, in an entry a byte
/// longer than either reference disc writes. Both of them stop after the
/// channels and the rate, and pad to an even length; so does this, where
/// there is nothing to say. A cut off a disc does know the language -- it is
/// in the index it came from -- and there the field goes in.
fn audio_attributes(a: &crate::AudioInfo) -> Vec<u8> {
    let channels = match a.channels {
        0 | 1 => 1,
        2 => 3,
        _ => 6,
    };
    let rate = match a.sample_rate {
        r if r >= 192_000 => 5,
        r if r >= 96_000 => 4,
        _ => 1,
    };
    let mut out = vec![(channels << 4) | rate];
    let language = a.language.as_deref().and_then(crate::dvd::three_letters);
    match language.as_deref().filter(|l| !l.trim().is_empty()) {
        Some(language) => out.extend_from_slice(&language_attribute(Some(language))),
        // The byte both reference discs pad theirs out with.
        None => out.push(0x00),
    }
    out
}

// --- the clip's own index ------------------------------------------------

/// `CLIPINF/000NN.clpi`: what the clip carries, and every point in it a
/// player may start at.
///
/// Five sections behind a header that says where each begins. The last two
/// are empty and still have to be there: a chapter list belongs to the
/// playlist on a recorder's disc, and a maker's private data is by
/// definition nobody else's.
fn clpi(clip: &Clip) -> Vec<u8> {
    let mut info = Vec::new();
    // Reserved, then the kind of stream this is -- 1, a transport stream --
    // and what it is for.
    //
    // **0, which is the authoring tool's answer and not the recorder's.**
    // A recorder's own discs say 2, on all sixteen clips of the four read
    // here, and for a while this said 2 with them. Then a disc written that
    // way came back from a real recorder listed but unplayable, and the one
    // disc known to play on that machine -- the authoring tool's -- says 0.
    // What 2 means is not written down anywhere this program can reach; what
    // is known is which value a machine has been seen to accept from a disc
    // it did not write itself. See the note on versions below.
    info.extend_from_slice(&[0x00, 0x00, 0x01, 0x00]);
    // Reserved, and the flag that would say the clip's arrival clock is
    // offset from its neighbour's -- which is a thing only a disc written in
    // several sittings has.
    info.extend_from_slice(&0u32.to_be_bytes());
    info.extend_from_slice(&clip.rate.to_be_bytes());
    info.extend_from_slice(&clip.packets.to_be_bytes());
    info.extend_from_slice(&[0u8; 128]);
    // The block that says which stream this was and who wrote it.
    //
    // ```text
    //   0  which of the fields below are filled in
    //   1  the format this came in                4 bytes
    //   5  the network it came off                2
    //   7  the transport stream it was on         2
    //   9  the service on it                      2
    //  11  the country                            3
    //  14  who wrote the disc                    16, padded with 0xFF
    // ```
    //
    // The three discs here that fill it in -- two an authoring tool's, one a
    // recorder's, sixteen years apart -- agree on the shape and differ on
    // how much they vouch for: 0x7C on the tool's, which fills in the stream
    // and the service, and 0x64 on the recorder's, which leaves both at 0xFF
    // and says so. The flags are copied rather than reasoned about, because
    // what each bit stands for is not written down anywhere this program can
    // reach. The country on all three is Japan, and here it is Japan too --
    // the rest of these files is ARIB from end to end, down to the text in
    // the playlist.
    //
    // **The network is the recording's own.** It was 0x0004 here until the
    // recorder's discs were read: the authoring tool's two are both of a
    // satellite broadcast, where 4 is the answer, and copying it wrote
    // "satellite" onto every terrestrial recording this ever put on a disc.
    // The recorder's discs carry the network they came off, and so does this.
    //
    // A cut with no tables behind it -- one out of an MP4 -- has no ids to
    // put here, and then the block says so: flags clear, and the fields it
    // would vouch for left at zero, which is what this wrote before 0.5.13.
    //
    // **Nor are libavformat's own.** A cut with no tables behind it is not a
    // stream with no ids: the muxer that wrote it names one network, one
    // stream and one service of its own -- 0xFF01, 1 and 1, the first of the
    // numbers kept for private use -- and read back, those were vouched for
    // here as the recording's, on every disc cut out of an MP4 or a Matroska
    // file.
    //
    // **And not once a cut has carried them over.** A transport stream the
    // muxer wrote -- `ffmpeg -c copy` into a `.ts`, or a cut of an MP4 into
    // one -- has those three in its own tables, and a cut of it keeps them
    // as the recording's. Its partial stream has no way to say 0xFF01 (see
    // `si::network_descriptor`, which names Japan's networks only), so read
    // back the network is nought and the stream and the service are still
    // the muxer's 1 and 1.
    //
    // The name of the tool is not a claim about the recording, so it goes in
    // either way. Sixteen bytes, padded out with the same 0xFF the discs
    // that carry a name pad theirs with.
    const MUXER_IDS: (u16, u16) = (0x0001, 0x0001);
    let muxers =
        (clip.tsid, clip.service_id) == MUXER_IDS && matches!(clip.network_id, 0 | 0xFF01);
    let mut about = vec![0u8; 30];
    if (clip.tsid, clip.service_id) != (0, 0) && !muxers {
        about[0] = 0x7C;
        about[5..7].copy_from_slice(&clip.network_id.to_be_bytes());
        about[7..9].copy_from_slice(&clip.tsid.to_be_bytes());
        about[9..11].copy_from_slice(&clip.service_id.to_be_bytes());
        about[11..14].copy_from_slice(b"JPN");
    }
    about[14..22].copy_from_slice(b"SmartCut");
    about[22..30].copy_from_slice(&[0xFF; 8]);
    info.extend_from_slice(&30u16.to_be_bytes());
    info.extend_from_slice(&about);

    let mut sequence = Vec::new();
    // One arrival-time sequence and one clock sequence: a cut is written in
    // one pass, so its clock runs from one end to the other without a break.
    sequence.push(0x00);
    sequence.push(0x01);
    sequence.extend_from_slice(&0u32.to_be_bytes()); // the sequence starts at the first packet
    sequence.push(0x01);
    sequence.push(0x00);
    sequence.extend_from_slice(&clip.pcr_pid.to_be_bytes());
    // Where that clock sequence begins, which is the packet its first
    // reference is in and not the file's first packet: both reference discs
    // point at the reference.
    sequence.extend_from_slice(&clip.first_clock.to_be_bytes());
    sequence.extend_from_slice(&clip.start.to_be_bytes());
    sequence.extend_from_slice(&clip.end.to_be_bytes());

    let mut program = Vec::new();
    program.push(0x00);
    program.push(0x01); // one program sequence: the map does not change
    program.extend_from_slice(&0u32.to_be_bytes());
    program.extend_from_slice(&clip.pmt_pid.to_be_bytes());
    program.push(clip.streams.len() as u8);
    // Reserved, and 1 on every disc read here -- the recorder's and the
    // authoring tool's alike. This wrote 0 until they were compared.
    program.push(0x01);
    for s in &clip.streams {
        program.extend_from_slice(&s.pid.to_be_bytes());
        program.push(1 + s.attributes.len() as u8);
        program.push(s.coding);
        program.extend_from_slice(&s.attributes);
    }

    let cpi = ep_map(clip);

    let mut out = Vec::new();
    // The version the authoring tool writes, and the one this writes.
    //
    // **A recorder's own discs say 0110 and this followed them for a day.**
    // What came back was a disc that machine listed and would not play, in
    // an index that differed from a playable one in this and three other
    // places and in nothing else. A recorder reading its own disc has an
    // AGGREGATE of things this cannot write -- its own maker's private data
    // in every file, its own copy protection -- so what it accepts there is
    // not evidence about what it accepts from a stranger. The authoring
    // tool's disc is the one that has been seen to play, and 0100 is what it
    // says. See `clpi`'s application type and `rpls`'s version and marks,
    // which came back the same way.
    out.extend_from_slice(b"M2TS0100");
    let head = 40;
    let sequence_at = head + 4 + info.len();
    let program_at = sequence_at + 4 + sequence.len();
    let cpi_at = program_at + 4 + program.len();
    let marks_at = cpi_at + 4 + cpi.len();
    for at in [sequence_at, program_at, cpi_at, marks_at] {
        out.extend_from_slice(&(at as u32).to_be_bytes());
    }
    // Nowhere for a maker's private data to be.
    out.extend_from_slice(&0u32.to_be_bytes());
    out.resize(head, 0);
    // Each section says how long it is and then is that long, which is why
    // the addresses above are the lengths below added up.
    for section in [&info, &sequence, &program, &cpi] {
        out.extend_from_slice(&(section.len() as u32).to_be_bytes());
        out.extend_from_slice(section);
    }
    debug_assert_eq!(out.len(), marks_at);
    // The clip's own chapter list, which is empty: on a disc of recordings
    // the chapter points belong to the playlist.
    out.extend_from_slice(&0u32.to_be_bytes());
    out
}

/// The entry point map: for every picture a player may start at, when it is
/// shown and where in the file it begins.
///
/// This is what makes a disc seekable. Without it a player has to read
/// forward looking for a picture it can decode, which on a two hour
/// recording is the difference between a chapter skip landing at once and
/// landing eventually.
///
/// Each point is written twice over, coarsely and finely, because thirty-two
/// bits per entry is not enough for both a time and a position. The fine
/// entry carries the low bits of each -- eleven of the time, seventeen of
/// the packet number -- and a coarse entry carries the high bits and is
/// written afresh whenever they change, which is every twelve seconds or
/// every 131072 packets, whichever comes first.
///
/// **Twelve seconds and not six.** A coarse entry's time is fourteen bits
/// above bit 19, and a player puts the two halves back together with the
/// lowest of those fourteen *dropped*: the fine entry's eleven bits cover
/// bit 19 as well. So a coarse entry is only worth writing when bit 20
/// changes, and writing one when bit 19 did wrote twice as many as a disc
/// needs -- 369 of them where the reference disc has 186 over the same
/// length. Nothing read them wrongly; the map was simply a kilobyte fatter
/// than it had to be.
fn ep_map(clip: &Clip) -> Vec<u8> {
    let mut coarse: Vec<(u32, u32, u32)> = Vec::new(); // fine id, time, packet
    let mut fine: Vec<&Entry> = Vec::new();
    // Eighteen bits count the fine entries. A stream of nothing but key
    // pictures passes that in a couple of hours, and the count spilled into
    // the coarse one beside it and broke the whole map; such a stream is
    // indexed at every second or third entry point instead, which a player
    // seeks through as well.
    const MOST_FINE: usize = (1 << 18) - 1;
    let every = clip.entries.len().div_ceil(MOST_FINE).max(1);
    for entry in clip.entries.iter().step_by(every) {
        let (pts, spn) = (entry.pts, entry.packet);
        let new = match coarse.last() {
            None => true,
            Some(&(_, time, packet)) => {
                (pts >> 20) as u32 != time >> 1 || (spn >> 17) != (packet >> 17)
            }
        };
        if new {
            coarse.push((fine.len() as u32, (pts >> 19) as u32, spn));
        }
        fine.push(entry);
    }

    let mut body = Vec::new();
    body.push(0x00);
    body.push(0x01); // one stream has entry points in it: the pictures
    body.extend_from_slice(&clip.video_pid.to_be_bytes());
    // Ten bits reserved, then the kind of entry point map this is (1, the
    // ordinary one), then how many of each kind of entry there are.
    let head = ((1u64) << 34) | ((coarse.len() as u64) << 18) | fine.len() as u64;
    body.extend_from_slice(&head.to_be_bytes()[2..]);
    // Where this stream's own map begins, counted from the start of the map
    // as a whole -- which is here, since there is only one of them.
    body.extend_from_slice(&14u32.to_be_bytes());

    let mut one = Vec::new();
    // Where the fine entries begin, counted from the start of this stream's
    // map. The coarse ones come first and are eight bytes each, after the
    // four this address itself takes.
    one.extend_from_slice(&((4 + coarse.len() * 8) as u32).to_be_bytes());
    for &(id, time, packet) in &coarse {
        one.extend_from_slice(&(((id as u32) << 14) | (time & 0x3FFF)).to_be_bytes());
        one.extend_from_slice(&packet.to_be_bytes());
    }
    for entry in &fine {
        // The three bits between the angle-change flag and the time say how
        // far past the entry point its picture ends, for a player fetching
        // exactly one picture and no more -- which is how a fast forward is
        // done. See [`ends_within`].
        let word = (u32::from(entry.ends) << 28)
            | ((((entry.pts >> 9) & 0x7FF) as u32) << 17)
            | (entry.packet & 0x1_FFFF);
        one.extend_from_slice(&word.to_be_bytes());
    }
    body.extend_from_slice(&one);

    let mut out = Vec::new();
    // Twelve bits reserved, and then which kind of index this is: 1, a map
    // of entry points. There is no other kind a recording has.
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&body);
    out
}

// --- the playlist --------------------------------------------------------

/// `PLAYLIST/000NN.rpls`: one recording -- which clip, from when to when,
/// what it is called, and where its chapter points are.
fn rpls(clip_name: &str, clip: &Clip, rec: &Recording) -> Vec<u8> {
    let mut item = Vec::new();
    item.extend_from_slice(clip_name.as_bytes());
    item.extend_from_slice(b"M2TS");
    // Eleven bits reserved and one saying this is not multi-angle, then how
    // this item follows the one before: 1, which is that it does not.
    item.extend_from_slice(&1u16.to_be_bytes());
    item.push(0x00); // the clock sequence the times below are on
    item.extend_from_slice(&clip.start.to_be_bytes());
    item.extend_from_slice(&clip.end.to_be_bytes());

    let mut list = Vec::new();
    list.extend_from_slice(&0u16.to_be_bytes());
    list.extend_from_slice(&1u16.to_be_bytes()); // one item: one recording, one clip
    list.extend_from_slice(&0u16.to_be_bytes()); // and no sub-path
    list.extend_from_slice(&(item.len() as u16).to_be_bytes());
    list.extend_from_slice(&item);

    // Only the marks inside the play item, in order and once each. The marks
    // are placed on the timeline the cut was planned on, and the stream that
    // was written can come out a little shorter than that plan -- a disc's
    // own chapter a moment before the end of what was kept then lands past
    // the play item's out time, which is a mark into nothing. And a mark
    // ahead of zero is ahead of the in time, not on it.
    //
    // Nor one within half a second of the out time: a chapter of nothing is
    // a skip that lands on the last picture. The rule a file's chapter list
    // is held to (`cut::chapter_points`), here so that every caller's marks
    // are held to it -- a recorder's playlist that ends on an item of a
    // picture or two put a range start, and with it a chapter, 0.07 s before
    // the end of the disc's recording, where the same cut written to a file
    // had none.
    let last = clip.end as f64 - 0.5 * TICK;
    let mut when: Vec<u32> = rec
        .marks
        .iter()
        .filter(|at| at.is_finite())
        .map(|at| (clip.start as f64 + at * TICK).max(clip.start as f64) as u32)
        .filter(|t| *t == clip.start || (*t < clip.end && f64::from(*t) < last))
        .collect();
    when.sort_unstable();
    when.dedup();
    // No more than the sixteen bits that count them can say. A file's own
    // chapter list is read into these now as well as a disc's, and a list
    // longer than that went out counted modulo 65536 with every mark written
    // behind the count.
    when.truncate(usize::from(u16::MAX));
    let mut marks = Vec::new();
    marks.extend_from_slice(&(when.len() as u16).to_be_bytes());
    for when in when {
        let mut entry = [0u8; MARK];
        // What kind of mark this is, and then the maker who wrote it -- the
        // two bytes a playlist of several clips is read past to reach the
        // play item, which is why this program's own reader knows where they
        // are ([`crate::disc`]).
        //
        // Copied whole out of the authoring tool's disc, which is the disc
        // that has been seen to play on a real recorder. A recorder's own
        // marks say `04 00 01 08` -- kind 4, and its own maker number -- and
        // writing that, with nought for a maker this program does not have,
        // was one of four places a disc a recorder refused to play differed
        // from one it accepted. Neither the kind nor the maker means
        // anything this program can read, so what goes in is what the
        // playable disc has. See [`clpi`].
        entry[..4].copy_from_slice(&[0x05, 0x00, 0x02, 0x12]);
        entry[6..10].copy_from_slice(&when.to_be_bytes());
        entry[10..14].copy_from_slice(&[0xFF; 4]);
        marks.extend_from_slice(&entry);
    }

    // The description the playlist opens with, written at its own offsets
    // into a field of the size both real discs give it.
    let mut out = vec![0u8; LIST_AT];
    // 0100, for the reason the clip index carries 0100; see [`clpi`].
    out[..8].copy_from_slice(b"PLST0100");
    // The six bytes in front of the date are the same on both of those
    // discs, eighteen years and two unrelated tools apart, and what they
    // mean is not written down anywhere this program can reach. Copying a
    // constant a player has demonstrably accepted is worth more than writing
    // a zero into a field whose name is unknown.
    out[44..48].copy_from_slice(&[0x00, 0x00, 0x01, 0x00]);
    out[48..50].copy_from_slice(&[0x12, 0x00]);
    if let Some(made) = rec.made {
        out[MADE_AT..MADE_AT + 7].copy_from_slice(&bcd(made));
    }
    if let Some(ran) = rec.ran.filter(|s| *s < 100 * 3600) {
        let pair = |n: u32| ((n / 10) << 4) as u8 | (n % 10) as u8;
        out[RAN_AT..RAN_AT + 3].copy_from_slice(&[
            pair(ran / 3600),
            pair(ran / 60 % 60),
            pair(ran % 60),
        ]);
    }
    out[CHANNEL_AT..CHANNEL_AT + 2].copy_from_slice(&rec.channel_number.to_be_bytes());
    // Each of the three texts is a length and then that many bytes of ARIB.
    // What does not fit is cut at a character; see
    // [`crate::arib::encode_within`].
    let mut text = |at: usize, wide: bool, room: usize, what: &str| {
        let raw = crate::arib::encode_within(what, room);
        let len = raw.len();
        if wide {
            out[at..at + 2].copy_from_slice(&(len as u16).to_be_bytes());
            out[at + 2..at + 2 + len].copy_from_slice(&raw);
        } else {
            out[at] = len as u8;
            out[at + 1..at + 1 + len].copy_from_slice(&raw);
        }
    };
    if let Some(channel) = &rec.channel {
        text(
            CHANNEL_NAME_AT,
            false,
            CHANNEL_NAME_MAX,
            &crate::arib::one_line(channel),
        );
    }
    text(
        NAME_LEN_AT,
        false,
        NAME_MAX,
        &crate::arib::one_line(&rec.name),
    );
    if let Some(about) = &rec.description {
        // Whatever is left of the description between where it starts and
        // where the play items do, which is nine hundred bytes and more than
        // a broadcaster has ever been seen to write.
        text(DESCRIPTION_AT, true, LIST_AT - DESCRIPTION_AT - 2, about);
    }

    out.extend_from_slice(&(list.len() as u32).to_be_bytes());
    out.extend_from_slice(&list);
    let marks_at = LIST_AT + 4 + list.len();
    out.extend_from_slice(&(marks.len() as u32).to_be_bytes());
    out.extend_from_slice(&marks);

    out[8..12].copy_from_slice(&(LIST_AT as u32).to_be_bytes());
    out[12..16].copy_from_slice(&(marks_at as u32).to_be_bytes());
    out[16..20].copy_from_slice(&0u32.to_be_bytes()); // no maker's private data
    out[40..44].copy_from_slice(&(APP_INFO as u32).to_be_bytes());
    out
}

/// How long one chapter mark is. A pressed disc's is fourteen bytes; a
/// recorder's is this, with room after the time for a name and a thumbnail
/// that neither this nor the disc it was written against fills in.
const MARK: usize = 46;

/// Seven bytes of binary coded decimal, century first.
fn bcd(t: Began) -> [u8; 7] {
    let pair = |n: u32| ((n / 10) << 4) as u8 | (n % 10) as u8;
    [
        pair(t.year as u32 / 100),
        pair(t.year as u32 % 100),
        pair(t.month as u32),
        pair(t.day as u32),
        pair(t.hour as u32),
        pair(t.minute as u32),
        pair(t.second as u32),
    ]
}

// --- the disc's own index ------------------------------------------------

/// `info.bdav`: which playlists there are, in the order a recorder lists
/// them, and what the disc is called.
fn info(playlists: &[String], title: &str) -> Vec<u8> {
    let mut out = vec![0u8; TABLE_AT];
    out[..8].copy_from_slice(b"BDAV0100");
    out[8..12].copy_from_slice(&(TABLE_AT as u32).to_be_bytes());
    out[12..16].copy_from_slice(&0u32.to_be_bytes()); // no maker's private data
    out[40..44].copy_from_slice(&((TABLE_AT - 44) as u32).to_be_bytes());
    // As in a playlist: what a real tool has in the fields this program
    // cannot name, and its own answer everywhere else.
    out[44..48].copy_from_slice(&[0x00, 0x00, 0x01, 0x00]);
    out[48..52].copy_from_slice(b"0000");
    out[62..64].copy_from_slice(&[0xFF, 0xFF]);
    // The disc's name is counted, not run on to a zero: a length byte and
    // then that many bytes of ARIB, exactly as the programme's name is in a
    // playlist. Written without the byte, as this did before, a recorder read
    // the first byte of the text as the length -- and the first byte of a
    // name that begins in kanji is a shift, so a disc called
    // `星降る夜の郵便局` went out as eighteen bytes behind a shift of 0x0F,
    // was read as fifteen bytes of name, and came up in a list as
    // `星降る夜の郵便`.
    let text = crate::arib::encode_within(&crate::arib::one_line(title), DISC_NAME_MAX);
    out[DISC_NAME_AT] = text.len() as u8;
    out[DISC_NAME_AT + 1..DISC_NAME_AT + 1 + text.len()].copy_from_slice(&text);

    let mut table = Vec::new();
    table.extend_from_slice(&(playlists.len() as u16).to_be_bytes());
    for name in playlists {
        table.extend_from_slice(name.as_bytes());
    }
    out.extend_from_slice(&(table.len() as u32).to_be_bytes());
    out.extend_from_slice(&table);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(pts: u64, packet: u32) -> Entry {
        Entry {
            pts,
            packet,
            ends: 1,
        }
    }

    fn clip() -> Clip {
        Clip {
            packets: 1000,
            rate: rate_of(NOMINAL_STEP),
            pmt_pid: 0x0100,
            pcr_pid: 0x1001,
            first_clock: 3,
            start: 20842,
            end: 20842 + 45000 * 30,
            video_pid: 0x1001,
            network_id: 0x0004,
            tsid: 0x40D1,
            service_id: 0x00D3,
            streams: vec![
                Carried {
                    pid: 0x1001,
                    coding: 0x02,
                    attributes: vec![0x44, 0x30],
                },
                Carried {
                    pid: 0x1041,
                    coding: 0x0F,
                    attributes: vec![0x31, b'j', b'p', b'n'],
                },
                Carried {
                    pid: 0x1201,
                    coding: 0x06,
                    attributes: Vec::new(),
                },
            ],
            // On the stream's own clock, which is twice the playlist's: the
            // first entry is the picture the playlist opens at.
            entries: vec![
                entry(20842 * 2, 8),
                entry(65842 * 2, 900),
                entry(1 << 21, 200_000),
            ],
        }
    }

    /// The time a PES header carries, read back as the 33 bits it was
    /// written as -- behind an adaptation field and without one. It is what
    /// tells the second field of a picture from the next picture.
    #[test]
    fn a_pes_time_reads_back() {
        let pts: u64 = (1 << 32) | 0x1234_5679;
        let header = [
            0x00,
            0x00,
            0x01,
            0xE0,
            0x00,
            0x00,
            0x80,
            0x80,
            0x05,
            0x21 | (((pts >> 30) as u8 & 0x07) << 1),
            (pts >> 22) as u8,
            ((pts >> 15) as u8) << 1 | 1,
            (pts >> 7) as u8,
            ((pts as u8) << 1) | 1,
        ];
        let mut plain = vec![0x47, 0x41, 0x00, 0x10];
        plain.extend_from_slice(&header);
        plain.resize(PACKET, 0xFF);
        assert_eq!(pes_pts(&plain), Some(pts));
        let mut padded = vec![0x47, 0x41, 0x00, 0x30, 0x07, 0x10, 0, 0, 0, 0, 0, 0];
        padded.extend_from_slice(&header);
        padded.resize(PACKET, 0xFF);
        assert_eq!(pes_pts(&padded), Some(pts));
        // A PES with no time says so rather than inventing one.
        plain[4 + 7] = 0x00;
        assert_eq!(pes_pts(&plain), None);
    }

    /// The reader in `disc.rs` is the one thing here that can be pointed at
    /// what this writes, and a disc it cannot read is a disc nothing can.
    #[test]
    fn the_playlist_reads_back() {
        let rec = Recording {
            clip: "00001".into(),
            name: "アニメ 第07話「はじめての遠出」".into(),
            made: Some(Began {
                year: 2026,
                month: 8,
                day: 17,
                hour: 1,
                minute: 0,
                second: 0,
            }),
            description: Some("いつもの部屋で、いつもの話。".into()),
            channel: Some("衛星第一".into()),
            channel_number: 161,
            marks: vec![0.0, 12.5],
            ran: Some(30 * 60),
        };
        let raw = rpls("00001", &clip(), &rec);
        assert_eq!(&raw[..8], b"PLST0100");
        // The addresses in the header point at sections that are there.
        let list_at = u32::from_be_bytes(raw[8..12].try_into().unwrap()) as usize;
        let marks_at = u32::from_be_bytes(raw[12..16].try_into().unwrap()) as usize;
        assert!(list_at < marks_at && marks_at < raw.len());
        // And everything a recorder writes about the recording comes back
        // out of it, at the offsets a recorder's own disc has them at.
        let counted = |at: usize| {
            let len = raw[at] as usize;
            crate::arib::decode(&raw[at + 1..at + 1 + len])
        };
        assert_eq!(counted(NAME_LEN_AT), rec.name);
        assert_eq!(counted(CHANNEL_NAME_AT), "衛星第一");
        assert_eq!(
            u16::from_be_bytes(raw[CHANNEL_AT..CHANNEL_AT + 2].try_into().unwrap()),
            161
        );
        // Half an hour of air time, as the three bytes of binary coded
        // decimal a recorder writes it in.
        assert_eq!(&raw[RAN_AT..RAN_AT + 3], &[0x00, 0x30, 0x00]);
        let about = u16::from_be_bytes(raw[DESCRIPTION_AT..DESCRIPTION_AT + 2].try_into().unwrap())
            as usize;
        assert_eq!(
            crate::arib::decode(&raw[DESCRIPTION_AT + 2..DESCRIPTION_AT + 2 + about]),
            rec.description.unwrap()
        );
        // The play items begin where both real discs put them, whatever went
        // into the description above.
        assert_eq!(list_at, LIST_AT);
        // Two marks, at the clip's own start and twelve and a half seconds
        // into it -- where the edit put them, and not at the nearest place a
        // player could start.
        assert_eq!(
            u16::from_be_bytes(raw[marks_at + 4..marks_at + 6].try_into().unwrap()),
            2
        );
        let mark_at = |i: usize| {
            let one = marks_at + 6 + i * MARK;
            u32::from_be_bytes(raw[one + 6..one + 10].try_into().unwrap())
        };
        assert_eq!(mark_at(0), 20842);
        assert_eq!(mark_at(1), 20842 + (12.5 * TICK) as u32);
    }

    /// Only marks inside the play item go in, in order and once each: the
    /// clip here is thirty seconds long, and a mark past that or ahead of
    /// its start is a mark into nothing, and so is one in its last half
    /// second.
    #[test]
    fn a_mark_outside_the_recording_is_left_out() {
        let rec = Recording {
            clip: "00001".into(),
            name: String::new(),
            made: None,
            ran: None,
            description: None,
            channel: None,
            channel_number: 0,
            // 29.6 is inside, but half a second or less from the end: a
            // chapter of nothing, as a file's chapter list has it.
            marks: vec![12.5, 0.0, 30.0, 31.2, -0.2, f64::NAN, 12.5, 29.6],
        };
        let raw = rpls("00001", &clip(), &rec);
        let marks_at = u32::from_be_bytes(raw[12..16].try_into().unwrap()) as usize;
        assert_eq!(
            u16::from_be_bytes(raw[marks_at + 4..marks_at + 6].try_into().unwrap()),
            2
        );
        let mark_at = |i: usize| {
            let one = marks_at + 6 + i * MARK;
            u32::from_be_bytes(raw[one + 6..one + 10].try_into().unwrap())
        };
        assert_eq!(mark_at(0), 20842);
        assert_eq!(mark_at(1), 20842 + (12.5 * TICK) as u32);
        assert_eq!(raw.len(), marks_at + 6 + 2 * MARK);
    }

    /// More marks than the count can say are cut down to what it can, so the
    /// count and the list behind it agree.
    #[test]
    fn the_mark_count_does_not_wrap() {
        let rec = Recording {
            clip: "00001".into(),
            name: String::new(),
            made: None,
            ran: None,
            description: None,
            channel: None,
            channel_number: 0,
            marks: (0..70_000).map(|k| f64::from(k) * 0.0004).collect(),
        };
        let raw = rpls("00001", &clip(), &rec);
        let marks_at = u32::from_be_bytes(raw[12..16].try_into().unwrap()) as usize;
        let n = u16::from_be_bytes(raw[marks_at + 4..marks_at + 6].try_into().unwrap());
        assert_eq!(n, u16::MAX);
        assert_eq!(raw.len(), marks_at + 6 + usize::from(n) * MARK);
    }

    /// The room a run does not need is dealt out through it, and the two
    /// things a reference disc's arrival times are made of survive the
    /// dealing: no packet arrives sooner than a step after the one in front
    /// of it, and every gap is a whole number of steps.
    ///
    /// The run here is 900 packets given twice the room they need, which at
    /// a step of 1571 is 2.6 milliseconds of stream in 5.2 of clock -- long
    /// enough to be dealt into more than one stretch.
    #[test]
    fn the_room_a_run_does_not_need_is_spread_through_it() {
        let step = NOMINAL_STEP;
        let anchors = [(0u32, 0i64), (900, 1800 * step)];
        let plan = Schedule::new(&anchors, step);
        // Solving cannot have moved either reference: there is room to spare.
        assert_eq!(plan.at.as_slice(), anchors.as_slice());

        // The caller walks `next` forward with the stream, so the first
        // packet is asked about as the reference it is.
        let at: Vec<i64> = (0..=900)
            .map(|i| plan.when(i, usize::from(i > 0)))
            .collect();
        assert_eq!(at[0], 0, "the run begins at the reference in front of it");
        assert_eq!(at[900], 1800 * step, "and ends on the one it is pinned to");
        let mut pauses = 0;
        for pair in at.windows(2) {
            let d = pair[1] - pair[0];
            assert!(d >= step, "{d} ticks is sooner than the rate allows");
            assert_eq!(d % step, 0, "{d} ticks is not a whole number of steps");
            if d > step {
                pauses += 1;
            }
        }
        // Half the run is room, so a stretch comes to about four packets and
        // the stream stops about every fourth one -- which on 900 packets is
        // in the low hundreds: well short of a stop per packet, and far more
        // than one for the run. See [`PAUSE`].
        assert!((100..400).contains(&pauses), "{pauses} stops in the run");
    }

    /// Where the pictures stop and the sound goes on, the last picture and
    /// the sound behind it arrive by when they are due and not spread evenly
    /// over the gap, still a whole number of steps apart.
    #[test]
    fn a_gap_in_the_pictures_is_paced() {
        let step = NOMINAL_STEP;
        let sec = 27_000_000i64;
        let anchors = [(0u32, 0i64), (1000, 2 * sec), (1010, 2 * sec + sec / 30)];
        let units: Vec<(u32, i64)> =
            (0..20).map(|k| (800 + k * 10, sec * 3 / 10 + i64::from(k) * sec / 12)).collect();
        let mut plan = Schedule::new(&anchors, step);
        plan.pace(&[(1, units.clone())]);
        let at: Vec<i64> = (0..=1010)
            .map(|i| plan.when(i, plan.at.partition_point(|a| a.0 < i)))
            .collect();
        assert_eq!((at[1000], at[1010]), (anchors[1].1, anchors[2].1));
        for pair in at[1..].windows(2) {
            let d = pair[1] - pair[0];
            assert!(d >= step && (d % step == 0 || pair[0] >= at[1000]), "{d}");
        }
        assert!(at[1] >= step);
        for (k, &(_, due)) in units.iter().enumerate() {
            assert!(at[800 + k * 10 + 9] < due, "unit {k} is late");
        }
        assert!(at[799] < sec / 5, "the picture took {} ms", at[799] / 27_000);
    }

    /// The buckets a picture's length falls in, at the boundaries a disc was
    /// measured to use. The first three are an even step apart and the rest
    /// are not, which is the whole reason this is a table and not a shift.
    #[test]
    fn a_picture_lands_in_the_bucket_a_disc_would_give_it() {
        for (packets, want) in [
            (1, 1),
            (682, 1),
            (683, 2),
            (1364, 2),
            (1365, 3),
            (2046, 3),
            // The first boundary an even 128 kB step gets wrong: it reads
            // 2047 packets as the fourth bucket and 2731 as the fifth, where
            // a disc has both in the fourth.
            (2047, 4),
            (2731, 4),
            (3069, 4),
            (3070, 5),
            (4774, 5),
            (4775, 6),
            (6820, 6),
            (6821, 7),
            (u32::MAX, 7),
        ] {
            assert_eq!(ends_within(packets), want, "{packets} packets");
        }
    }

    /// The block that says which stream the clip was cut out of. A recording
    /// with tables behind it names them; the flags byte that vouches for
    /// them is the one both reference discs write.
    #[test]
    fn the_clip_says_which_service_it_came_off() {
        let raw = clpi(&clip());
        let about = &raw[0xBE..0xBE + 30];
        assert_eq!(about[0], 0x7C);
        assert_eq!(&about[7..9], &[0x40, 0xD1]);
        assert_eq!(&about[9..11], &[0x00, 0xD3]);
        assert_eq!(&about[11..14], b"JPN");
        assert_eq!(&about[14..22], b"SmartCut");

        // A cut with nothing to name vouches for nothing.
        let mut anonymous = clip();
        anonymous.tsid = 0;
        anonymous.service_id = 0;
        let raw = clpi(&anonymous);
        let about = &raw[0xBE..0xBE + 30];
        assert_eq!(about[0], 0x00);
        assert_eq!(&about[..14], &[0u8; 14]);
        assert_eq!(&about[14..22], b"SmartCut");

        // Nor for the ids the muxer gives a stream it was told none for.
        let mut muxed = clip();
        (muxed.network_id, muxed.tsid, muxed.service_id) = (0xFF01, 1, 1);
        let raw = clpi(&muxed);
        assert_eq!(&raw[0xBE..0xBE + 14], &[0u8; 14]);

        // Nor once a cut of such a stream has carried them over, with the
        // network it cannot name read back as nought.
        muxed.network_id = 0;
        let raw = clpi(&muxed);
        assert_eq!(&raw[0xBE..0xBE + 14], &[0u8; 14]);

        // A real service on the muxer's stream number is still named.
        muxed.service_id = 0x00D3;
        let raw = clpi(&muxed);
        assert_eq!(raw[0xBE], 0x7C);
    }

    #[test]
    fn the_clip_index_reads_back() {
        let raw = clpi(&clip());
        assert_eq!(&raw[..8], b"M2TS0100");
        let program_at = u32::from_be_bytes(raw[12..16].try_into().unwrap()) as usize;
        // One program sequence, whose map is on the PID a Blu-ray puts it
        // on, and the three streams it names.
        let body = program_at + 4;
        assert_eq!(raw[body + 1], 1);
        assert_eq!(&raw[body + 6..body + 8], &[0x01, 0x00]);
        assert_eq!(raw[body + 8], 3);
        assert_eq!(&raw[body + 10..body + 12], &[0x10, 0x01]);
    }

    /// The map is what makes a disc seekable, and the one part of it worth
    /// checking by arithmetic: an entry read back the way a player reads it
    /// has to give the time and the packet that went in.
    #[test]
    fn every_entry_point_comes_back() {
        let clip = clip();
        let raw = ep_map(&clip);
        let word = |at: usize| u32::from_be_bytes(raw[at..at + 4].try_into().unwrap());
        // How many of each kind of entry there is: sixteen bits and then
        // eighteen, in the six bytes after the PID.
        let counts = raw[6..12].iter().fold(0u64, |n, b| (n << 8) | *b as u64);
        let coarse_n = ((counts >> 18) & 0xFFFF) as usize;
        let fine_n = (counts & 0x3FFFF) as usize;
        assert_eq!(fine_n, clip.entries.len());
        // Where each half of the map begins: past the directory, and then
        // where the map's own first word says its fine half starts.
        let map_at = 2 + 14;
        let fine_at = map_at + word(map_at) as usize;
        let mut coarse = 0usize;
        for (i, want) in clip.entries.iter().enumerate() {
            let (pts, spn) = (want.pts, want.packet);
            // A player reads the coarse entry a fine one belongs to, which
            // is the last one whose fine id is not past it.
            while coarse + 1 < coarse_n && (word(map_at + 4 + (coarse + 1) * 8) >> 14) as usize <= i
            {
                coarse += 1;
            }
            let c = word(map_at + 4 + coarse * 8);
            let c_spn = word(map_at + 4 + coarse * 8 + 4);
            let f = word(fine_at + i * 4);
            let time = (((c & 0x3FFF) & !1) as u64) << 19 | (((f >> 17) & 0x7FF) as u64) << 9;
            let packet = (c_spn & !0x1_FFFF) | (f & 0x1_FFFF);
            assert_eq!(packet, spn, "entry {i}");
            // The time comes back to within the nine bits the map does not
            // carry, which is a fifth of a millisecond.
            assert!(pts - time < 512, "entry {i}: {pts} came back as {time}");
        }
    }

    #[test]
    fn the_disc_index_lists_its_playlists() {
        let raw = info(
            &["00001.rpls".into(), "00002.rpls".into()],
            "テストディスク",
        );
        assert_eq!(&raw[..8], b"BDAV0100");
        let at = u32::from_be_bytes(raw[8..12].try_into().unwrap()) as usize;
        assert_eq!(
            u16::from_be_bytes(raw[at + 4..at + 6].try_into().unwrap()),
            2
        );
        assert_eq!(&raw[at + 6..at + 16], b"00001.rpls");
        // A length byte and then that many bytes of ARIB, which is how a
        // playlist counts the programme's name and how a recorder reads the
        // disc's. Read as a field running to the first zero instead, every
        // byte of it came out one place late.
        let len = usize::from(raw[DISC_NAME_AT]);
        assert!(len > 0 && DISC_NAME_AT + 1 + len <= TABLE_AT);
        let name = &raw[DISC_NAME_AT + 1..DISC_NAME_AT + 1 + len];
        assert_eq!(crate::arib::decode(name), "テストディスク");
        assert!(raw[DISC_NAME_AT + 1 + len..TABLE_AT]
            .iter()
            .all(|b| *b == 0));
    }

    /// A disc holding a dot-file is kept: no image carries one, and taking
    /// the folder away took it too.
    #[test]
    fn a_disc_with_a_hidden_file_is_kept() {
        let at = std::env::temp_dir().join(format!("bdav-hidden-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&at);
        std::fs::create_dir_all(root(&at).join("PLAYLIST")).unwrap();
        std::fs::write(root(&at).join("info.bdav"), b"x").unwrap();
        std::fs::write(root(&at).join("PLAYLIST").join(".notes"), b"x").unwrap();
        let image = imaged(&at);
        assert!(remove_disc(&at).is_err());
        assert!(root(&at).join("PLAYLIST").join(".notes").exists());
        std::fs::remove_file(root(&at).join("PLAYLIST").join(".notes")).unwrap();
        assert!(remove_disc(&at).is_ok());
        assert!(!at.exists());
        let _ = std::fs::remove_file(image);
    }

    /// Write the image a disc is taken away for, where both callers put it.
    fn imaged(at: &Path) -> PathBuf {
        let image = PathBuf::from(format!("{}.iso", at.display()));
        crate::udfw::write(
            at,
            &image,
            crate::udfw::Revision::V250,
            crate::udfw::Access::ReadOnly,
            "x",
            None,
        )
        .unwrap();
        image
    }

    /// A disc is kept when something on it changed after its image was made:
    /// a run that finished while the image was being copied is in the image
    /// only as far as it had got, and taking the folder took the rest.
    #[test]
    fn a_disc_that_changed_after_its_image_is_kept() {
        let at = std::env::temp_dir().join(format!("bdav-changed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&at);
        std::fs::create_dir_all(root(&at).join("PLAYLIST")).unwrap();
        std::fs::write(root(&at).join("info.bdav"), b"x").unwrap();
        // No image at all.
        assert!(remove_disc(&at).is_err());
        let image = imaged(&at);
        // A file that grew, and a file that was not there.
        std::fs::write(root(&at).join("info.bdav"), b"xy").unwrap();
        assert!(remove_disc(&at).is_err());
        std::fs::write(root(&at).join("info.bdav"), b"x").unwrap();
        std::fs::write(root(&at).join("PLAYLIST").join("00002.rpls"), b"x").unwrap();
        assert!(remove_disc(&at).is_err());
        assert!(root(&at).join("PLAYLIST").join("00002.rpls").exists());
        std::fs::remove_file(root(&at).join("PLAYLIST").join("00002.rpls")).unwrap();
        assert!(remove_disc(&at).is_ok());
        assert!(!at.exists());
        let _ = std::fs::remove_file(image);
    }

    /// A disc another run has a number reserved on is kept: that stream is
    /// not finished, and the image does not hold it whole.
    #[test]
    fn a_disc_with_a_reserved_stream_is_kept() {
        let at = std::env::temp_dir().join(format!("bdav-reserved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&at);
        let clip = prepare(&at, 1).unwrap().remove(0);
        assert!(remove_disc(&at).is_err());
        assert!(stream_of(&at, &clip).exists());
        std::fs::write(root(&at).join("CLIPINF").join(format!("{clip}.clpi")), b"x").unwrap();
        let image = imaged(&at);
        assert!(remove_disc(&at).is_ok());
        assert!(!at.exists());
        let _ = std::fs::remove_file(image);
    }

    /// A disc's name is kept by a run adding to it, and so is the lack of
    /// one; only a folder with no table yet has no name to keep.
    #[test]
    fn a_disc_keeps_its_name_even_an_empty_one() {
        let at = std::env::temp_dir().join(format!("bdav-kept-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&at);
        std::fs::create_dir_all(root(&at).join("PLAYLIST")).unwrap();
        assert_eq!(kept_title(&at), None, "no table yet");
        std::fs::write(root(&at).join("info.bdav"), b"x").unwrap();
        assert_eq!(kept_title(&at), None, "not a table");
        write_table(&root(&at), "").unwrap();
        assert_eq!(kept_title(&at).as_deref(), Some(""));
        write_table(&root(&at), "夜").unwrap();
        assert_eq!(kept_title(&at).as_deref(), Some("夜"));
        let _ = std::fs::remove_dir_all(&at);
    }

    /// Two runs writing the table of one disc at once each finish, and the
    /// table names every playlist either of them wrote, with nothing left
    /// aside.
    #[test]
    fn two_runs_write_one_table() {
        let root = std::env::temp_dir().join(format!("bdav-table-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("PLAYLIST")).unwrap();
        std::thread::scope(|s| {
            for k in 1..=2 {
                let root = &root;
                s.spawn(move || {
                    for n in 0..20 {
                        let name = format!("{:05}.rpls", k * 100 + n);
                        std::fs::write(root.join("PLAYLIST").join(name), b"").unwrap();
                        write_table(root, "x").unwrap();
                    }
                });
            }
        });
        let raw = std::fs::read(root.join("info.bdav")).unwrap();
        let at = u32::from_be_bytes(raw[8..12].try_into().unwrap()) as usize;
        assert_eq!(u16::from_be_bytes(raw[at + 4..at + 6].try_into().unwrap()), 40);
        let left: Vec<_> = std::fs::read_dir(&root).unwrap().flatten().collect();
        assert_eq!(left.len(), 2, "PLAYLIST and info.bdav, and nothing aside");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An image beside a folder that holds no disc is in the way of the next
    /// image-only run; beside one that holds a disc, or where nothing is at
    /// the image's name, it is not.
    #[test]
    fn an_image_with_no_disc_beside_it_is_in_the_way() {
        let base = std::env::temp_dir().join(format!("bdav-inway-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let at = base.join("night");
        assert_eq!(image_in_the_way(&at), None, "no image");
        std::fs::write(base.join("night.iso"), b"x").unwrap();
        assert_eq!(image_in_the_way(&at), Some(base.join("night.iso")), "no folder");
        std::fs::create_dir_all(root(&at).join("STREAM")).unwrap();
        assert_eq!(image_in_the_way(&at), Some(base.join("night.iso")), "an empty disc");
        let clip = prepare(&at, 1).unwrap().remove(0);
        assert_eq!(image_in_the_way(&at), None, "a disc to add to ({clip})");
        std::fs::remove_file(base.join("night.iso")).unwrap();
        std::fs::create_dir_all(base.join("night.iso")).unwrap();
        std::fs::remove_dir_all(&at).unwrap();
        assert_eq!(image_in_the_way(&at), None, "a folder at the image's name");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Pictures a map declares as private data -- libavformat's MPEG-1 in a
    /// `.m2ts` -- are found by their PES, so every entry point still says
    /// where its picture ends; and a map that names them is read as before.
    #[test]
    fn pictures_declared_as_private_data_are_found() {
        let source = |payload: &[u8], pid: u16, start: bool| {
            let mut f = vec![0u8; 4];
            let first = (pid >> 8) as u8 | if start { 0x40 } else { 0 };
            f.extend_from_slice(&[0x47, first, pid as u8, 0x10]);
            f.extend_from_slice(payload);
            f.resize(SOURCE_PACKET, 0xFF);
            f
        };
        let pat = [0x00, 0x00, 0xB0, 0x0D, 0, 1, 0xC1, 0, 0, 0, 1, 0xF0, 0x00, 0, 0, 0, 0];
        let pmt = |video: u8| {
            vec![
                0x00, 0x02, 0xB0, 0x17, 0, 1, 0xC1, 0, 0, 0xF0, 0x11, 0xF0, 0x00, video, 0xF0,
                0x11, 0xF0, 0x00, 0x06, 0xF1, 0x00, 0xF0, 0x00, 0, 0, 0, 0,
            ]
        };
        let video_pes = [0, 0, 1, 0xE0, 0, 0, 0x80, 0x00, 0x00];
        let audio_pes = [0, 0, 1, 0xC0, 0, 0, 0x80, 0x00, 0x00];
        let dir = std::env::temp_dir().join(format!("bdav-mpeg1-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (video, name) in [(0x06u8, "a.m2ts"), (0x02, "b.m2ts")] {
            let frames = [
                source(&pat, 0, true),
                source(&pmt(video), 0x1000, true),
                source(&audio_pes, 0x1100, true),
                source(&video_pes, 0x1011, true),
                source(&[0xFF; 4], 0x1011, false),
                source(&video_pes, 0x1011, true),
                source(&audio_pes, 0x1100, true),
            ];
            let path = dir.join(name);
            std::fs::write(&path, frames.concat()).unwrap();
            let pictures = survey(&path, &mut |_| {}).unwrap().pictures;
            assert_eq!(pictures, vec![3, 5], "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A stream the muxer's map calls private data that is pictures or sound
    /// is named in the map as the clip index names it, in place: the map
    /// keeps its length and its seal holds; captions stay private. And the
    /// stamp leaves nothing beside the stream.
    #[test]
    fn the_map_names_what_the_muxer_called_private() {
        let source = |payload: &[u8], pid: u16, start: bool| {
            let mut f = vec![0u8; 4];
            let first = (pid >> 8) as u8 | if start { 0x40 } else { 0 };
            f.extend_from_slice(&[0x47, first, pid as u8, 0x10]);
            f.extend_from_slice(payload);
            f.resize(SOURCE_PACKET, 0xFF);
            f
        };
        let sealed = |mut sec: Vec<u8>| {
            let crc = crc32(&sec);
            sec.extend_from_slice(&crc.to_be_bytes());
            let mut out = vec![0u8];
            out.extend_from_slice(&sec);
            out
        };
        let pat = sealed(vec![0x00, 0xB0, 0x0D, 0, 1, 0xC1, 0, 0, 0, 1, 0xF0, 0x00]);
        let pmt = sealed(vec![
            0x02, 0xB0, 0x1C, 0, 1, 0xC1, 0, 0, 0xF0, 0x11, 0xF0, 0x00, // head
            0x06, 0xF0, 0x11, 0xF0, 0x00, // MPEG-1 pictures, as libavformat declares them
            0x06, 0xF1, 0x00, 0xF0, 0x00, // AAC
            0x06, 0xF1, 0x30, 0xF0, 0x00, // captions
        ]);
        let video_pes = [0, 0, 1, 0xE0, 0, 0, 0x80, 0x00, 0x00, 0, 0, 1, 0xB3];
        let audio_pes = [0, 0, 1, 0xC0, 0, 0, 0x80, 0x00, 0x00, 0xFF, 0xF1, 0x50];
        let caption_pes = [0, 0, 1, 0xBD, 0, 0, 0x80, 0x00, 0x00, 0x80, 0xFF];
        let dir = std::env::temp_dir().join(format!("bdav-retype-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("00001.m2ts");
        let frames = [
            source(&pat, 0, true),
            source(&pmt, 0x1000, true),
            source(&audio_pes, 0x1100, true),
            source(&caption_pes, 0x1130, true),
            source(&video_pes, 0x1011, true),
            source(&pmt, 0x1000, true),
        ];
        std::fs::write(&path, frames.concat()).unwrap();
        let timing = stamp(&path, None).unwrap();
        assert_eq!(u64::from(timing.packets) % FILE_UNIT, 0);
        assert!(!path.with_extension("m2ts.ats").exists());
        let written = std::fs::read(&path).unwrap();
        assert_eq!(written.len(), timing.packets as usize * SOURCE_PACKET);
        for k in [1usize, 5] {
            let p = &written[k * SOURCE_PACKET + 4..(k + 1) * SOURCE_PACKET];
            let sec = section(p).unwrap();
            let whole = 3 + ((usize::from(sec[1] & 0x0F) << 8) | usize::from(sec[2]));
            assert_eq!(whole, pmt.len() - 1);
            assert_eq!(crc32(&sec[..whole]), 0, "the seal holds");
            assert_eq!([sec[12], sec[17], sec[22]], [0x01, 0x0F, 0x06]);
        }
        // Every other packet's own 188 bytes are as they were.
        for (k, was) in frames.iter().enumerate().filter(|(k, _)| ![1, 5].contains(k)) {
            assert_eq!(written[k * SOURCE_PACKET + 4..(k + 1) * SOURCE_PACKET], was[4..]);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The disc's table lists a playlist by the name the folder has it under.
    #[test]
    fn the_table_lists_a_playlist_as_it_is_spelled() {
        let at = std::env::temp_dir().join(format!("bdav-case-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&at);
        std::fs::create_dir_all(root(&at).join("PLAYLIST")).unwrap();
        std::fs::write(root(&at).join("PLAYLIST").join("00002.rpls"), b"x").unwrap();
        std::fs::write(root(&at).join("PLAYLIST").join("00001.RPLS"), b"x").unwrap();
        write_table(&root(&at), "").unwrap();
        let table = std::fs::read(root(&at).join("info.bdav")).unwrap();
        assert_eq!(&table[TABLE_AT + 4..TABLE_AT + 6], &[0, 2]);
        assert_eq!(&table[TABLE_AT + 6..TABLE_AT + 26], b"00001.RPLS00002.rpls");
        let _ = std::fs::remove_dir_all(&at);
    }
}
