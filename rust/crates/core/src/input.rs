//! What a recording is named, and how that name is opened.
//!
//! Everything in this program is keyed on one string: the list holds it, the
//! seek index and the proxy are cached against it, the output is named beside
//! it, and the demuxer is handed it. That was true when every recording was a
//! file, and it is worth keeping true now that one can be a clip inside a
//! disc image.
//!
//! So a recording inside an image is named as though the image were a
//! directory:
//!
//! ```text
//! /rec/Anime.iso/BDAV/STREAM/00001.m2ts
//! ```
//!
//! Nothing in that path is invented -- the image really does hold a `BDAV`
//! directory with that file in it -- and the one thing that is unusual about
//! it, that `/rec/Anime.iso` is a file rather than a directory, is exactly
//! what this module notices. Splitting there gives three answers at once:
//!
//!   * the **URL** to open, which for a clip inside an image is libavformat's
//!     `subfile` protocol pointed at the bytes the clip occupies -- the
//!     demuxer reads them as a stream and never learns there is a filesystem
//!     around them;
//!   * the **file** to ask the operating system about, which is the image, so
//!     that a cache keyed on size and modification time still has something
//!     to weigh;
//!   * the **range** those bytes occupy, for the passes that read the
//!     transport stream themselves rather than through libavformat.
//!
//! A DVD needs one thing more. Its video is a single program stream that the
//! format made it write in pieces of no more than a gigabyte, and a title is
//! a run of sectors somewhere across those pieces -- so a name has to say
//! which run, and opening it has to put the pieces back together:
//!
//! ```text
//! /rec/Denshi.iso/VIDEO_TS/VTS_01_1.VOB@0-2082359
//! ```
//!
//! The sectors are the ones the disc's own index counts in, from the start of
//! the title set's stream and not from the start of any one file. Inside an
//! image the pieces are laid down end to end, so that is still one byte range
//! and one `subfile`. On a folder they are nine separate files, and
//! libavformat's `concat` protocol joins them -- with `subfile` around it to
//! take the title out of the join.
//!
//! A clip on a disc a recorder wrote needs the same thing for a different
//! reason. Its arrival clock can restart part-way through the file -- the
//! recorder wrote several sequences into one clip, and the playlist plays
//! them as several items -- so what a row in the list offers is one of those
//! sequences and not the file around it:
//!
//! ```text
//! /rec/Recording.iso/BDAV/STREAM/00001.m2ts@8960-4605951
//! ```
//!
//! Counted in source packets, which is the unit the disc's own index counts
//! its clips in, and handed to the demuxer as those bytes alone -- so what it
//! reads is one clock from beginning to end. See [`crate::disc`].
//!
//! That name is still what a playlist names when it plays part of such a
//! clip. What it usually names is the whole of one, and a whole one is
//! offered under the plain name it always had:
//!
//! ```text
//! /rec/Recording.iso/BDAV/STREAM/00001.m2ts
//! ```
//!
//! -- with the clocks inside it put back together as it is read. The name
//! says nothing about that because the disc's own index already does: see
//! [`crate::restamp`], and [`crate::disc::clip_restamp`] for where the
//! correction is worked out. What the demuxer is handed then is not a path
//! at all but a `restamp:` URL carrying the table, because a demuxer in this
//! program is opened from a string and from nothing else.
//!
//! A path that is simply a file comes back unchanged, which is the case that
//! has to cost nothing.

use crate::restamp::Restamp;
use crate::udf;
use anyhow::{anyhow, bail, Context, Result};
use ffmpeg_next as ff;
use std::ffi::{c_int, c_void, CString};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::ptr;

/// Where a seek "to the head" aims (`ictx.seek(HEAD_SEEK, ..HEAD_SEEK)`), in
/// AV_TIME_BASE units: 2^50 µs, 35 years, before any recording's start. Not
/// further: libavformat rescales the target into the time base of the stream
/// it seeks by, and `i64::MIN / 2` overflowed there for any time base finer
/// than about 2 MHz -- a 10 MHz mp4 track (Media Foundation's timescale)
/// with an edit list landed at 29 s of 30. 2^50 µs stays inside i64 in every
/// time base a stream can have (a denominator up to `i32::MAX`: 2.4e18).
pub(crate) const HEAD_SEEK: i64 = -(1 << 50);

/// The demuxers whose seek searches the stream's index and fails ("Operation
/// not permitted") for a target before its first entry instead of landing
/// on it: AVI's own, and libavformat's generic seek, which FLV uses.
const SEEK_FROM_THE_INDEX: [&str; 2] = ["avi", "flv"];

/// Where a seek "to the head" of `ictx` aims: [`HEAD_SEEK`], or on the
/// demuxers of [`SEEK_FROM_THE_INDEX`] the first key entry of the index of the
/// stream libavformat seeks by -- a head seek of an `.avi` failed, and with
/// it every cut that kept the head (`--keep 0-2`, `--cut 1-2`).
pub(crate) fn head_seek(ictx: &ff::format::context::Input) -> i64 {
    if !SEEK_FROM_THE_INDEX.contains(&ictx.format().name()) {
        return HEAD_SEEK;
    }
    // SAFETY: the context is open and only read here.
    unsafe {
        let ps = ictx.as_ptr() as *mut ff::ffi::AVFormatContext;
        let Ok(i) = usize::try_from(ff::ffi::av_find_default_stream_index(ps)) else {
            return HEAD_SEEK;
        };
        if i >= (*ps).nb_streams as usize {
            return HEAD_SEEK;
        }
        let st = *(*ps).streams.add(i);
        if st.is_null() {
            return HEAD_SEEK;
        }
        // The first KEY entry: the seek searches the index backward for a
        // key at or before the target, so an .avi whose first picture is not
        // one (trimmed with -copyinkf) failed at its first entry as well.
        let first = (0..ff::ffi::avformat_index_get_entries_count(st))
            .map(|k| ff::ffi::avformat_index_get_entry(st, k))
            .take_while(|e| !e.is_null())
            .find(|&e| (*e).flags() & ff::ffi::AVINDEX_KEYFRAME != 0);
        let Some(first) = first else {
            return HEAD_SEEK;
        };
        // Rounded up, so that it comes back to the entry itself, not the tick
        // before it, when libavformat rescales it to the stream's time base.
        ff::ffi::av_rescale_q_rnd(
            (*first).timestamp,
            (*st).time_base,
            ff::ffi::AVRational { num: 1, den: ff::ffi::AV_TIME_BASE },
            ff::ffi::AVRounding::AV_ROUND_UP,
        )
    }
}

/// A DVD sector, and the unit its index addresses the stream in.
const SECTOR: u64 = 2048;

/// A source packet: a transport packet behind the four bytes that say when
/// it arrived, and the unit a Blu-ray's index counts a clip in.
const SOURCE_PACKET: u64 = 192;

/// The most pieces a title set's stream is written in. The format numbers
/// them from one and stops at nine.
const MAX_VOB: usize = 9;

/// What a URL that needs its clocks put back together begins with, and what
/// separates the table from the URL underneath it. Neither is a protocol
/// libavformat knows: this module writes them and this module reads them.
const RESTAMP: &str = "restamp:";
const UNDER: char = '|';

/// A stretch of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    pub at: u64,
    pub len: u64,
}

#[derive(Debug, Clone)]
pub struct Input {
    /// The name the user, the list and every cache know it by.
    pub spec: String,
    /// What libavformat is given.
    pub url: String,
    /// The file on disk that holds the bytes: the recording itself, or the
    /// image it is inside.
    pub file: PathBuf,
    /// Which bytes of that file, when it is not all of them -- or of the
    /// files in [`Input::parts`] laid end to end, when there are some.
    pub range: Option<Range>,
    /// The files the bytes are spread over, in order, when a recording is
    /// written in more than one -- which on this side means a DVD read out of
    /// a folder rather than an image. Empty for everything else, which is
    /// every case where [`Input::file`] is the whole answer.
    pub parts: Vec<PathBuf>,
    /// What [`cat`] said of the file when this was parsed, where it was
    /// asked: [`Input::tangled`] answers from it rather than looking again.
    /// `None` where it was not asked.
    looked: Option<Option<String>>,
}

impl Input {
    /// Refuse to write `output` over any file this input reads from.
    ///
    /// A muxer creates its file before a packet has been read, so an output
    /// named the same as the recording -- or reaching it through a link --
    /// truncated the recording to nothing and then failed to read it: the
    /// cut was lost and so was the recording it was being made from.
    pub fn refuse_as_output(&self, output: &str) -> Result<()> {
        let out = Path::new(output);
        let clash = std::iter::once(&self.file)
            .chain(self.parts.iter())
            .any(|file| same_file(file, out));
        if clash {
            anyhow::bail!(
                "{output} is the recording being read ({}); writing there would destroy it. \
                 Choose another name or folder",
                self.file.display()
            );
        }
        Ok(())
    }

    /// Work out how to open what this names.
    ///
    /// A name that is neither a file nor a path into an image is handed on as
    /// it stands: libavformat opens more than files, and a URL it understands
    /// and this does not is not this module's business to reject.
    pub fn parse(spec: &str) -> Result<Input> {
        let path = Path::new(spec);
        // Each name asked of the system once, whatever is asked about it: on
        // a share that has gone away every question waits for its own answer.
        let met = std::fs::metadata(path).ok();
        if met.as_ref().is_some_and(|m| m.is_file()) {
            return Ok(joined(Input::plain(spec)));
        }
        let bare = spec.strip_prefix("file:");
        let met_bare = bare.and_then(|rest| std::fs::metadata(rest).ok());
        // `file:` and a file is that file to libavformat, and has to be the
        // same file here: under the name as written, nothing on disk answered
        // to it, and an output naming the recording itself passed
        // [`Input::refuse_as_output`] and was created over it.
        if let Some(rest) = bare.filter(|_| met_bare.as_ref().is_some_and(|m| m.is_file())) {
            // Read for recordings joined end to end as the bare name is: the
            // refusal ([`Input::tangled`]) and a join the walk confirms
            // ([`Input::rejoin`]) are asked of it either way, and with the
            // join left unread here the second open after a confirmed one
            // read the file on the clock it states again and the open failed
            // with "the recording is to be read again".
            return Ok(cat_joined(Input {
                file: PathBuf::from(rest),
                ..Input::plain(spec)
            }));
        }
        // **A pipe is refused before anything opens it.** A recording is opened
        // several times over and read out of order, and a pipe gives its
        // bytes once: the second open of a named one (`mkfifo`, or a shell's
        // `<(...)`) waited for ever for a writer that had gone, and one on
        // the standard input answered that its data was invalid.
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileTypeExt as _;
            if [&met, &met_bare].into_iter().flatten().any(|m| m.file_type().is_fifo()) {
                bail!(
                    "{spec} is a pipe, which can be read only once, and a recording is read \
                     several times: write it to a file first, and open that"
                );
            }
        }
        // A name that says which sectors it plays is a DVD title, and nothing
        // else in this program produces one. Asked after the file test, so
        // that a real file whose name ends that way is still a file.
        if let Some((base, first, last)) = split_at_sectors(spec) {
            return dvd_title(spec, base, first, last);
        }
        // And a name that says which source packets it plays is one sequence
        // of a clip. Whatever the clip is named -- a file, or a file inside
        // an image -- is answered by parsing that name and taking the
        // stretch out of whatever comes back.
        if let Some((base, first, last)) = clip_window(spec) {
            return clip_sequence(spec, base, first, last);
        }
        let Some((image, inside)) = split_at_image(path) else {
            return Ok(Input::plain(spec));
        };

        let img = udf::Image::open(&image)?;
        let entry = img
            .find(&inside)
            .ok_or_else(|| anyhow!("{inside} is not on {}", image.display()))?
            .clone();
        let range = entry.contiguous().ok_or_else(|| {
            anyhow!(
                "{inside} is written in pieces on {}, which cannot be read in place",
                image.display()
            )
        })?;
        // A file inside an image is a range of the image, and this is the
        // protocol that says so. The inner name is given as `file:` because
        // the option list ends at the first colon: a Windows path would
        // otherwise be read as the protocol `c`.
        let url = format!(
            "subfile,,start,{},end,{},,:file:{}",
            range.at,
            range.at + range.len,
            image.to_string_lossy()
        );
        Ok(joined(Input {
            spec: spec.to_string(),
            url,
            file: image,
            range: Some(Range {
                at: range.at,
                len: range.len,
            }),
            parts: Vec::new(),
            looked: None,
        }))
    }

    /// A file, whole, under the name it is written down as. What every
    /// ordinary recording is, and what a file this program has just written
    /// is when it comes to be read back.
    pub fn plain(spec: &str) -> Input {
        Input {
            spec: spec.to_string(),
            url: spec.to_string(),
            file: PathBuf::from(spec),
            range: None,
            parts: Vec::new(),
            looked: None,
        }
    }

    /// Whether the bytes are inside something larger.
    pub fn nested(&self) -> bool {
        self.range.is_some()
    }

    /// Open the bytes for reading directly, as the passes over the transport
    /// stream's own tables do.
    ///
    /// What comes back is positioned and bounded: offset zero is the start of
    /// the recording whether or not there is an image around it, and reading
    /// past the end of it stops, rather than running on into the next clip.
    pub fn open(&self) -> Result<Reader> {
        let mut parts = Vec::new();
        let names: Vec<&PathBuf> = if self.parts.is_empty() {
            vec![&self.file]
        } else {
            self.parts.iter().collect()
        };
        let mut whole = 0u64;
        for name in names {
            let file =
                File::open(name).with_context(|| format!("cannot open {}", name.display()))?;
            let len = file.metadata()?.len();
            parts.push(Part {
                file,
                at: whole,
                len,
            });
            whole += len;
        }
        let range = self.range.unwrap_or(Range { at: 0, len: whole });
        Ok(Reader {
            parts,
            range,
            pos: 0,
        })
    }

    /// How long the recording is in bytes.
    pub fn bytes(&self) -> Result<u64> {
        Ok(match self.range {
            Some(r) => r.len,
            None => std::fs::metadata(&self.file)?.len(),
        })
    }
}

/// Put the clocks of a recorder's clip back together, where it is one of
/// those and the disc's index says how.
///
/// Everything else comes back exactly as it went in, which is every
/// recording that is not a clip on a disc a recorder wrote, and every clip
/// on one whose stream runs on a single clock. The question costs a look at
/// two directory names for a file, and one small index file for a clip that
/// really is on such a disc; see [`crate::disc::clip_restamp`].
fn joined(mut input: Input) -> Input {
    if let Some(table) = crate::disc::clip_restamp(&input.spec) {
        input.url = format!("{RESTAMP}{}{UNDER}{}", table.encode(), input.url);
        input
    } else {
        cat_joined(input)
    }
}

/// [`joined`]'s second half: a file of its own found to be transport streams
/// joined end to end ([`cat`]) is read through the table that puts them on
/// one clock. Everything else comes back as it went in.
fn cat_joined(mut input: Input) -> Input {
    let found = cat(&input);
    input.looked = Some(match &found {
        crate::restamp::Cat::Tangled(why) => Some(why.clone()),
        _ => None,
    });
    if let crate::restamp::Cat::Joined(table) = found {
        input.url = format!("{RESTAMP}{}{UNDER}{}", table.encode(), input.url);
    }
    input
}

/// Whether a file of its own -- not a clip on a disc, not a part of an image
/// -- is transport streams joined end to end; see [`crate::restamp::cat_of`].
/// A clip on a disc has the disc's index to say how its clocks run, and is
/// read by it or not at all.
fn cat(input: &Input) -> crate::restamp::Cat {
    if !on_its_own(input) {
        return crate::restamp::Cat::One;
    }
    crate::restamp::cat_of(&input.file)
}

/// Whether `input` is a file of its own, named as it stands: what [`cat`]
/// asks about.
fn on_its_own(input: &Input) -> bool {
    input.range.is_none()
        && input.parts.is_empty()
        && (input.url == input.spec || split_restamp(&input.url).is_some_and(|(t, _)| t.found()))
        && crate::disc::clip_on_a_disc(&input.spec).is_none()
        && clip_window(&input.spec).is_none()
}

impl Input {
    /// What tells this recording's kept work apart from what an older
    /// version kept for the same file, where the two read it on different
    /// clocks: the table of a transport stream found to be recordings joined
    /// end to end ([`crate::restamp::cat_of`]), which 0.9.1 and before read
    /// on the clock the file states, one recording on top of the other.
    /// `None` -- nothing added to any key -- for every other recording.
    ///
    /// **But one that opens on a stamp hiding its first packet**
    /// ([`opens_hidden`]), which 0.9.22 and before read from its second
    /// picture or so on: they timed it from there, a tenth of a second late,
    /// and an index they kept would now cut that much beside the place.
    pub fn cache_salt(&self) -> Option<String> {
        let joined = split_restamp(&self.url)
            .filter(|(table, _)| table.found())
            .map(|(table, _)| table.encode());
        let mut head = Vec::with_capacity(OPENING_BYTES);
        let read = self.open().map(|r| r.take(OPENING_BYTES as u64).read_to_end(&mut head));
        if !matches!(read, Ok(Ok(_))) || !opens_hidden(&head) {
            return joined;
        }
        Some(joined.unwrap_or_default() + PAST_THE_STAMP)
    }

    /// The file this is, where it is a file of its own read on the clock it
    /// states: what [`crate::restamp::cat_of`] looked at, and a held index
    /// may say it found one recording ([`crate::seek_index`]).
    pub(crate) fn own_file(&self) -> Option<&Path> {
        (on_its_own(self) && self.url == self.spec).then_some(self.file.as_path())
    }

    /// Why this recording cannot be cut as one, where it is transport streams
    /// joined end to end whose clocks cannot be told apart. See
    /// [`crate::restamp::Cat::Tangled`].
    ///
    /// **As the parse found it**, where it asked: a recording still being
    /// written is longer by the time this is asked, and asked again, its
    /// places were all looked at a second time for every open.
    pub fn tangled(&self) -> Option<String> {
        if let Some(found) = &self.looked {
            return found.clone();
        }
        match cat(self) {
            crate::restamp::Cat::Tangled(why) => Some(why),
            _ => None,
        }
    }

    /// Read the file whole for recordings joined end to end after all, where
    /// a walk met a picture's clock going back at byte `at` (see
    /// [`crate::restamp::confirm`]). `None` where this is not a file of its
    /// own, or nothing was found; what is found is what every later
    /// [`Input::parse`] of it in this process reads.
    pub fn rejoin(&self, at: u64) -> Option<crate::restamp::Cat> {
        if !on_its_own(self) || self.url != self.spec {
            return None;
        }
        crate::restamp::confirm(&self.file, at)
    }

    /// The same, where a walk found stretches with no entry point many times
    /// as long as the usual one, in the middle of which are `places` (see
    /// [`crate::restamp::confirm_between`]).
    pub fn rejoin_between(&self, places: &[u64]) -> Option<crate::restamp::Cat> {
        if !on_its_own(self) || self.url != self.spec {
            return None;
        }
        crate::restamp::confirm_between(&self.file, places)
    }

    /// Read this, from now on in this process, through `table`: the table an
    /// index made of it names ([`crate::restamp::adopt`]). Only for a file of
    /// its own that this process reads on the clock it states.
    pub fn adopt(&self, table: &str) -> bool {
        on_its_own(self) && self.url == self.spec && crate::restamp::adopt(&self.file, table)
    }

    /// How many recordings joined end to end this is read as, where it is a
    /// file of transport streams found to be that. See [`Input::cache_salt`].
    pub fn found_joined(&self) -> Option<usize> {
        split_restamp(&self.url)
            .filter(|(table, _)| table.found())
            .map(|(table, _)| table.pieces().len())
    }
}

/// One of the files a recording is written in, and where it falls in them.
struct Part {
    file: File,
    /// Byte offset of this file's first byte within all of them laid end to
    /// end.
    at: u64,
    len: u64,
}

/// A window onto a recording, counted from the start of the window.
///
/// The recording is usually one file, and is nine of them for a DVD title
/// read out of a folder. Both are one run of bytes here: the window is
/// measured across the files laid end to end, and a read that reaches the
/// end of one carries on into the next.
pub struct Reader {
    parts: Vec<Part>,
    range: Range,
    pos: u64,
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.range.len.saturating_sub(self.pos);
        if left == 0 {
            return Ok(0);
        }
        let want = (buf.len() as u64).min(left) as usize;
        let at = self.range.at + self.pos;
        let Some(part) = self
            .parts
            .iter_mut()
            .find(|p| at < p.at + p.len && at >= p.at)
        else {
            return Ok(0);
        };
        // A read stops at the end of the file it started in; the caller comes
        // back for the rest, and the next call finds the next file.
        let want = want.min((part.at + part.len - at) as usize);
        part.file.seek(SeekFrom::Start(at - part.at))?;
        let n = part.file.read(&mut buf[..want])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Reader {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let pos = match to {
            SeekFrom::Start(n) => n as i64,
            SeekFrom::End(n) => self.range.len as i64 + n,
            SeekFrom::Current(n) => self.pos as i64 + n,
        };
        if pos < 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "seek before the start of the recording",
            ));
        }
        self.pos = pos as u64;
        Ok(self.pos)
    }
}

/// Split a path at the file in the middle of it, if there is one.
///
/// Returns the image and the path inside it, forward-slashed the way the
/// image itself spells it.
fn split_at_image(path: &Path) -> Option<(PathBuf, String)> {
    let mut inside: Vec<String> = Vec::new();
    let mut here = path;
    while let Some(parent) = here.parent() {
        inside.push(here.file_name()?.to_string_lossy().into_owned());
        // An empty parent is the end of a relative path, and the root of an
        // absolute one is never a file.
        if parent.as_os_str().is_empty() {
            return None;
        }
        if parent.is_file() {
            inside.reverse();
            return Some((parent.to_path_buf(), inside.join("/")));
        }
        here = parent;
    }
    None
}

/// Open a demuxer on a URL this module produced.
///
/// One protocol wrapping another is refused by libavformat unless it is told
/// otherwise: whatever is allowed at the top level, the protocol *inside* one
/// is checked against a whitelist that holds `file` and nothing else. A DVD
/// title in a folder is `subfile` around `concat`, so it needs saying.
///
/// Said only for the URLs this module writes, and never for a plain path:
/// setting the list at all would narrow what libavformat opens, and a
/// recording named by a URL of somebody else's is none of this module's
/// business -- the same rule [`Input::parse`] follows.
///
/// The other three things said here are for program streams, for a container
/// that could not say how often pictures arrive, and for a recording whose
/// captions the head of the file does not mention; all three are below. And
/// where the open lost the head its clock is read from, the clock is put
/// right: see [`true_start`].
pub fn demux(url: &str) -> Result<Demux> {
    let mut ictx = demux_as_opened(url)?;
    true_start(url, &mut ictx);
    vc1_reorders(&mut ictx);
    Ok(ictx)
}

/// Say that a VC-1 stream's pictures are reordered where the open did not.
///
/// The decoder says so of every VC-1 stream whose sequence header it has
/// read, B pictures or none. One that begins in the middle of a GOP -- a
/// part of a disc's clip remuxed with `-c copy` -- came back with no reordering:
/// the cut then left no room before its B pictures, and dropped a third of
/// the recording as damage. WMV3 is not asked: its header is the container's,
/// and says whether there are any.
///
/// Said after [`demux_as_opened`] has asked [`reordered`], which means what
/// the open read.
fn vc1_reorders(ictx: &mut Demux) {
    // SAFETY: the context is open and nothing else holds it.
    unsafe {
        let ctx = ictx.as_mut_ptr();
        for i in 0..(*ctx).nb_streams as usize {
            let st = *(*ctx).streams.add(i);
            if st.is_null() || (*st).codecpar.is_null() {
                continue;
            }
            let par = (*st).codecpar;
            if (*par).codec_id == ff::ffi::AVCodecID::AV_CODEC_ID_VC1 && (*par).video_delay == 0 {
                (*par).video_delay = 1;
            }
        }
    }
}

/// [`demux`] without [`true_start`]: the open as libavformat leaves it. For
/// the checks that compare what the open handed over with what a sought read
/// does, which go by byte positions and not by the clock, and which
/// [`true_start`] itself asks.
pub(crate) fn demux_as_opened(url: &str) -> Result<Demux> {
    // The plain open is there only to answer the three questions below, and
    // on a broadcast recording the answer is always "open again": the plain
    // open's 7-10 MB were read and thrown away on each of the dozens of opens
    // a cut makes. The answers are kept per file (see [`first_answers`]), so
    // only the first open of a file pays for the plain one.
    //
    // The file's size and time are taken before anything is read, so that
    // what is noted below is held to the file as the opens found it: taken
    // after, a recording that grew while it was opened and then stopped
    // would be held to answers read off a shorter head.
    let identity = file_identity(url);
    let known = first_answers(url, identity, None).filter(|&(g, a, d)| g || a || d);
    let ictx = match known {
        Some(_) => None,
        None => Some(open(url, false)?),
    };
    // A program stream -- which on a DVD is every stream -- leaves the
    // presentation time off any picture whose place in the display order can
    // be worked out from the pictures around it, which on the disc this was
    // written against is one picture in four. libavformat will work them out,
    // and will only do it if it is asked before the file is opened, so a
    // program stream is opened again with the flag on.
    //
    // Asked of the format rather than of the name, and asked at all rather
    // than always set, because a transport stream times every picture it
    // carries and a flag that changes nothing is still a flag on the path
    // every recording goes down.
    //
    // The second reopening is for a recording whose frame rate the container
    // could not work out, and reads every program map to get it. Same
    // reasoning: it is asked for where it is needed rather than always. See
    // [`states_frame_rate`]. Only a transport stream has maps to read:
    // asked of everything, it opened every Matroska that states no picture
    // rate twice -- every one SmartCut wrote before 0.8.27, and every
    // variable-rate one since -- on each of the many opens a cut makes, for
    // an option only the transport stream demuxer reads.
    //
    // The third is for a recording that began before the broadcaster
    // finished announcing what it was sending; see [`announced_late`].
    let (genpts, all_maps, deeper) = match (&ictx, known) {
        (Some(ictx), _) => {
            let answers = (
                is_program_stream(ictx) || avi_untimed(ictx),
                is_transport_stream(ictx) && !states_frame_rate(ictx),
                announced_late(url, ictx),
            );
            first_answers(url, identity, Some(answers));
            answers
        }
        (None, Some(answers)) => answers,
        (None, None) => unreachable!("opened above"),
    };
    let ictx = match ictx {
        Some(ictx) if !(genpts || all_maps || deeper) => ictx,
        _ => open_with(url, genpts, all_maps, deeper.then_some(DEEP_PROBE), None)?,
    };
    // And the fourth is for sound the service's map named only after its
    // first copy -- asked of what the open above came back with, so that
    // every recording that already lost nothing opens as it did. See
    // [`sound_named_later`].
    if !all_maps && sound_named_later(url, &ictx) {
        let mut again =
            open_with(url, genpts, true, deeper.then_some(DEEP_PROBE), deeper.then_some(LONGER_ANALYSIS))?;
        keep_the_clock(&ictx, &mut again);
        return Ok(sound_begins_late(url, identity, genpts, true, again));
    }
    // And the fifth for pictures that begin after the analysis has ended;
    // see [`pictures_undescribed`].
    if pictures_undescribed(&ictx) && !reordered(&ictx) && !late_open_failed(url, identity, None) {
        let cut = READS_CUT.with(|c| c.get());
        if let Ok(again) = open_with(url, genpts, all_maps, Some(LATE_PROBE), Some(LATE_PICTURES)) {
            if !pictures_undescribed(&again) {
                return Ok(again);
            }
            // And later still, bounded by the bytes alone: see
            // [`LATEST_PICTURES`]. Only where the open above came back
            // without, so that every file it describes opens as it did.
            drop(again);
            if let Ok(later) = open_with(url, genpts, all_maps, Some(LATE_PROBE), Some(LATEST_PICTURES)) {
                if !pictures_undescribed(&later) {
                    return Ok(later);
                }
            }
            // Not asked again of the same file: see [`late_open_failed`].
            if READS_CUT.with(|c| c.get()) == cut {
                late_open_failed(url, identity, Some(()));
            }
        }
    }
    // And the sixth for sound that begins after the analysis has ended; see
    // [`sound_undescribed`].
    Ok(sound_begins_late(url, identity, genpts, all_maps, ictx))
}

/// `ictx`, or where none of its sound is described ([`sound_undescribed`]),
/// the longer open of [`pictures_undescribed`] where that describes it. Tried
/// once per file as that one is, and not again where that one was tried.
/// Reading every map does not help here -- the map named the track from the
/// start -- so it is asked after that open as well as after the plain one.
fn sound_begins_late(url: &str, identity: (u64, u128), genpts: bool, all_maps: bool, ictx: Demux) -> Demux {
    if !sound_undescribed(&ictx) || late_open_failed(url, identity, None) {
        return ictx;
    }
    let cut = READS_CUT.with(|c| c.get());
    if let Ok(mut again) = open_with(url, genpts, all_maps, Some(LATE_PROBE), Some(LATE_PICTURES)) {
        if !sound_undescribed(&again) && !(pictures_undescribed(&again) && !pictures_undescribed(&ictx)) {
            keep_the_clock(&ictx, &mut again);
            return again;
        }
    }
    if READS_CUT.with(|c| c.get()) == cut {
        late_open_failed(url, identity, Some(()));
    }
    ictx
}

/// Whether the open ended before it saw any of the sound: the recording has
/// sound streams with a decoder, and not one of them came back with its
/// channels and rate.
///
/// **A transport stream whose only sound track sends nothing for its first
/// twenty seconds** -- the map lists it from the start -- came back with the
/// track at 0 channels, and everything downstream took that for no sound:
/// the cut left the track out without a word and `--sound-only` said the
/// recording had none. Opened again for longer, only where no sound at all
/// is described: a broadcast whose map lists a second track that is not on
/// air (one station in twelve tried) has its main sound described, and
/// opens as it did.
fn sound_undescribed(ictx: &ff::format::context::Input) -> bool {
    let mut listed = false;
    for st in ictx.streams() {
        // SAFETY: the stream and its parameters belong to the open context.
        unsafe {
            let par = st.parameters();
            let par = par.as_ptr();
            if (*par).codec_type != ff::ffi::AVMediaType::AVMEDIA_TYPE_AUDIO
                || ff::ffi::avcodec_find_decoder((*par).codec_id).is_null()
            {
                continue;
            }
            if (*par).ch_layout.nb_channels > 0 && (*par).sample_rate > 0 {
                return false;
            }
            listed = true;
        }
    }
    listed
}

/// What the plain open of [`demux_as_opened`] said of this file as it is now
/// -- a program stream, a transport stream that states no frame rate, one
/// that may announce streams late -- or, with `Some`, note it. All three are
/// read off the head of the file and the name, so they cannot change while
/// the file keeps its size and time.
fn first_answers(
    url: &str,
    identity: (u64, u128),
    note: Option<(bool, bool, bool)>,
) -> Option<(bool, bool, bool)> {
    use std::sync::Mutex;
    /// Enough for any list, and no more held than that.
    const KEPT: usize = 256;
    type Answers = (bool, bool, bool);
    type Asked = Vec<(String, (u64, u128), Answers)>;
    static ASKED: Mutex<Asked> = Mutex::new(Vec::new());
    let mut asked = ASKED.lock().ok()?;
    if let Some(answers) = note {
        asked.retain(|(u, _, _)| u != url);
        // Only answers that skip the plain open are worth a place: held for
        // every ordinary file too, a long list of them pushed the broadcast
        // recordings' answers out, and those were opened plainly again.
        if !(answers.0 || answers.1 || answers.2) {
            return Some(answers);
        }
        if asked.len() >= KEPT {
            asked.remove(0);
        }
        asked.push((url.to_string(), identity, answers));
        return Some(answers);
    }
    asked.iter().find(|(u, id, _)| u == url && *id == identity).map(|&(_, _, a)| a)
}

/// Whether the longer open of [`pictures_undescribed`] has been tried on this
/// file as it is now and found nothing more; with `Some`, note that it has.
///
/// **Paid once, not on every open.** Where the longer open cannot help --
/// pictures more than two minutes after the sound, or a video stream nothing
/// decodes -- it reads its hundred megabytes and is thrown away, and a cut
/// opens its recording dozens of times: a 7.1 PCM Matroska whose pictures
/// begin 150 s in took 0.59 s for a sound-only file of two short ranges
/// where it had taken 0.17. Kept while the file keeps its size and time, so
/// that a recording still being written is tried again as it grows.
fn late_open_failed(url: &str, identity: (u64, u128), note: Option<()>) -> bool {
    use std::sync::Mutex;
    /// Enough for any list, and no more held than that.
    const KEPT: usize = 256;
    static FAILED: Mutex<Vec<(String, (u64, u128))>> = Mutex::new(Vec::new());
    let Ok(mut failed) = FAILED.lock() else {
        return false;
    };
    let known = failed.iter().any(|(u, id)| u == url && *id == identity);
    if note.is_some() && !known {
        if failed.len() >= KEPT {
            failed.remove(0);
        }
        failed.push((url.to_string(), identity));
    }
    known
}

/// How long the open goes on looking for what the pictures are where the
/// first open ended before the first of them, in microseconds, and how many
/// bytes it may read for it ([`LATE_PROBE`]). The read stops once the
/// pictures are described, so what it costs is the sound ahead of them --
/// a few megabytes of AAC or AC-3 for half a minute, 38 MB of 7.1 32-bit
/// PCM for 25 s -- and only on a file whose first open came back without.
const LATE_PICTURES: &str = "120000000";

/// The bytes [`LATE_PICTURES`] may read.
const LATE_PROBE: &str = "100000000";

/// The same look as [`LATE_PICTURES`] with no limit of time worth the name
/// (ten hours), so that what ends it is [`LATE_PROBE`]'s bytes: pictures
/// 150 s after an AAC track's start (under 2 MB of sound) were past the two
/// minutes, came back with no pixel format, and every cut that re-encodes
/// was refused. Now that is so only past 100 MB of what comes first --
/// about 2 hours of 96 kbps AAC, 20 minutes of 640 kbps AC-3, 9 minutes of
/// 16-bit stereo PCM. Tried only after the two-minute look has come back
/// without, so a file that look describes reads nothing more than before.
const LATEST_PICTURES: &str = "36000000000";

/// Whether the open learned how deep the main video's pictures are
/// reordered (`has_b_frames`), which it learns only from pictures it read:
/// pictures the analysis reached, so not the late ones of
/// [`pictures_undescribed`]. A VC-1 stream on a pressed Blu-ray can come back
/// with no pixel format at any length of analysis (`has_b_frames` 1), and
/// each process read its hundred megabytes for nothing on the first open.
///
/// Asked of a transport stream only. The MP4/QuickTime reader states the
/// depth itself, from the composition offsets of its sample table, before a
/// picture is read: an `.mp4` or `.mov` with B pictures whose pictures begin
/// six seconds or more after its sound came back with no pixel format and
/// `has_b_frames` 1, so it was not opened again and every cut of it that
/// re-encodes was refused.
fn reordered(ictx: &ff::format::context::Input) -> bool {
    if !is_transport_stream(ictx) {
        return false;
    }
    let Some(st) = main_pictures(ictx) else {
        return false;
    };
    // SAFETY: the stream and its parameters belong to the open context.
    unsafe { (*st.parameters().as_ptr()).video_delay > 0 }
}

/// Whether the open ended before it saw a picture: the main video stream has
/// a decoder but no pixel format.
///
/// **A Matroska file whose pictures begin well after its sound** -- a remux
/// of a recording whose sound starts first, a screen capture whose camera
/// came on late -- holds nothing but sound for the first seconds of its
/// clusters, and libavformat's five seconds of analysis end there. The video
/// stream then comes back with no pixel format and no reorder depth
/// (`has_b_frames` 0): every picture decoded past the first few failed, and
/// every re-encode failed to open its encoder. Measured: 5 s of sound ahead
/// opens fine, 8 s and more did not; an `.mp4` interleaves by time and opens
/// fine at any offset. Opened again for longer, only where this is so, so
/// that every recording the first open described opens as it did.
fn pictures_undescribed(ictx: &ff::format::context::Input) -> bool {
    let Some(st) = main_pictures(ictx) else {
        return false;
    };
    // SAFETY: the stream and its parameters belong to the open context.
    unsafe {
        let par = st.parameters();
        let par = par.as_ptr();
        let attached = (*st.as_ptr()).disposition & ff::ffi::AV_DISPOSITION_ATTACHED_PIC != 0;
        !attached
            && (*par).codec_type == ff::ffi::AVMediaType::AVMEDIA_TYPE_VIDEO
            && (*par).format < 0
            && !ff::ffi::avcodec_find_decoder((*par).codec_id).is_null()
    }
}

/// Where a recording's clock starts, put right where the open lost the
/// blocks libavformat reads it from.
///
/// **A Matroska file with a WebVTT block libavformat cannot parse** loses the
/// rest of that block's cluster while the open looks ahead with every stream
/// on (see [`crate::sound::sought_at_head`]). Where the block is a cue ahead
/// of every picture and sound block of the first cluster, the open sees none
/// of them, and libavformat's start is the next cluster's: 2.419 s on a file
/// whose twin with readable cues starts at 0. Everything before that lay
/// before the recording's zero -- a cut of the whole file lost its first GOP
/// (182 pictures of 240), and `--keep 0-2` cut another stretch than the
/// twin's.
///
/// So where the open has lost something ([`crate::sound::open_lost`]), the
/// starts are those of an open that had the WebVTT switched off before it
/// looked ahead, and so lost nothing; and each WebVTT track's start is its
/// first entry in the file's Cues, which name every cue without its block
/// being parsed. The recording's start is then worked out from the streams'
/// as libavformat works it out (`update_stream_timings`: a text track
/// starting less than a second ahead of the pictures and sound is the
/// start), so the file starts where its readable twin does. Written into
/// this open, streams and all, so that every reader of it -- the outline and
/// everything rebased by it, the preview, the media information, the sound's
/// priming rule -- counts from the same zero.
///
/// Every other recording is left as opened. One whose open lost blocks after
/// the first of each kind keeps its zero: the fixture of
/// `tests/run_demux_tests.sh`, and the broadcast copies and video-site
/// files with unreadable cues measured, cut byte for byte as before.
/// Answered once per file for as long as the program runs (its size and time
/// in the key), because the check costs two opens and the answer one more,
/// and a cut opens a recording many times; the list's outline of such a file
/// now pays the check once as well.
fn true_start(url: &str, ictx: &mut Demux) {
    if !crate::sound::matroska_with_webvtt(ictx) {
        return;
    }
    let Some(clock) = known(url).clock else {
        return;
    };
    // SAFETY: the context is open and nothing else holds it; the streams
    // are the same header's as those the clock was read from, which is
    // checked stream by stream.
    unsafe {
        let ctx = ictx.as_mut_ptr();
        let n = (*ctx).nb_streams as usize;
        if n != clock.streams.len() {
            return;
        }
        let same = clock.streams.iter().enumerate().all(|(i, (kind, _))| {
            let st = *(*ctx).streams.add(i);
            !st.is_null() && !(*st).codecpar.is_null() && (*(*st).codecpar).codec_type == *kind
        });
        if !same {
            return;
        }
        for (i, (_, start)) in clock.streams.iter().enumerate() {
            let st = *(*ctx).streams.add(i);
            if *start != ff::ffi::AV_NOPTS_VALUE {
                (*st).start_time = *start;
            }
        }
        (*ctx).start_time = clock.start;
    }
}

/// Whether the open of `url`, a Matroska file with WebVTT in it, lost some
/// of its head; `None` where that could not be told. See
/// [`crate::sound::open_lost`], whose answer this keeps with the clock
/// [`true_start`] reads after it.
pub(crate) fn lost_at_open(url: &str) -> Option<bool> {
    known(url).lost
}

/// Where the sound track `track` of `url` starts, read by the open that lost
/// nothing ([`starts_unlost`]): the cluster of its first block and that
/// block's instant, on `ictx`'s clock for the track. `None` unless the open
/// of `url` lost part of its head and the starts were read, or where
/// `ictx` is not the same header's.
///
/// For [`crate::sound`]'s seek to the sound's head: where the open lost the
/// first cluster, libavformat's own index of the track starts in the
/// cluster after it.
pub(crate) fn head_unlost(url: &str, ictx: &Demux, track: usize) -> Option<(i64, i64)> {
    let clock = known(url).clock?;
    // SAFETY: the context is open; its streams are only read.
    unsafe {
        let ctx = ictx.as_ptr();
        let n = (*ctx).nb_streams as usize;
        if n != clock.streams.len() || n != clock.heads.len() || track >= n {
            return None;
        }
        let same = clock.streams.iter().enumerate().all(|(i, (kind, _))| {
            let st = *(*ctx).streams.add(i);
            !st.is_null() && !(*st).codecpar.is_null() && (*(*st).codecpar).codec_type == *kind
        });
        if !same {
            return None;
        }
        let (pos, ts, tb) = clock.heads[track]?;
        let st = *(*ctx).streams.add(track);
        ((*st).time_base.num == tb.num && (*st).time_base.den == tb.den).then_some((pos, ts))
    }
}

/// What [`true_start`] finds out about one file, worked out once.
fn known(url: &str) -> Known {
    remembered(url, |url| {
        let lost = crate::sound::open_lost(url).ok();
        let clock = if lost == Some(true) { starts_unlost(url) } else { None };
        Known { lost, clock }
    })
}

/// What [`true_start`] found out about one file.
#[derive(Clone)]
struct Known {
    lost: Option<bool>,
    clock: Option<Clock>,
}

/// The starts of a recording, read where the open lost them: its own in
/// libavformat's microseconds, and each stream's kind and start on its own
/// clock; and where each sound track's first block was read from.
#[derive(Clone)]
struct Clock {
    start: i64,
    streams: Vec<(ff::ffi::AVMediaType, i64)>,
    /// Per stream, for a sound track: the cluster its first indexed block is
    /// in and that block's instant on the stream's clock, with the clock's
    /// time base. See [`head_unlost`].
    heads: Vec<Option<(i64, i64, ff::ffi::AVRational)>>,
}

/// A file's size and time of change, where the URL names one (or names one
/// with [`as_local`]'s `file:` in front); `(0, 0)` where it does not.
fn file_identity(url: &str) -> (u64, u128) {
    std::fs::metadata(url)
        .or_else(|e| url.strip_prefix("file:").map_or(Err(e), std::fs::metadata))
        .map(|m| {
            let mtime = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            (m.len(), mtime)
        })
        .unwrap_or((0, 0))
}

/// [`Known`] of a Matroska file with WebVTT in it, worked out by `find` the
/// first time it is asked and kept while the file keeps its size and time.
fn remembered(url: &str, find: impl FnOnce(&str) -> Known) -> Known {
    use std::sync::Mutex;
    type Seen = Vec<(String, (u64, u128), Known)>;
    /// Enough for any list, and no more held than that.
    const KEPT: usize = 256;
    static SEEN: Mutex<Seen> = Mutex::new(Vec::new());
    // Asked of the file where the URL is one (or is one with [`as_local`]'s
    // `file:` in front, as the demuxer's own copy of it can be); one inside
    // an image or a folder of a DVD's is never rewritten under the same name.
    let identity = file_identity(url);
    if let Ok(seen) = SEEN.lock() {
        if let Some((_, _, known)) = seen.iter().find(|(u, id, _)| u == url && *id == identity) {
            return known.clone();
        }
    }
    let cut = READS_CUT.with(|c| c.get());
    let known = find(url);
    // Only a definite answer is kept: a check that could not be made, or a
    // loss whose clock could not be read, is asked again next time rather
    // than leaving the file on libavformat's zero for as long as the program
    // runs, while the next run counts from the true one. Nor one whose reads
    // were ended short -- a pass stopped while it asked (the list's walk
    // stopped as the row was added), or a share that went away: with
    // nothing read, the check finds nothing lost, and the file was cut from
    // libavformat's zero, its head lost, until the program closed.
    let whole = READS_CUT.with(|c| c.get()) == cut;
    let definite = whole
        && match known.lost {
            Some(false) => true,
            Some(true) => known.clock.is_some(),
            None => false,
        };
    if !definite {
        return known;
    }
    if let Ok(mut seen) = SEEN.lock() {
        seen.retain(|(u, _, _)| u != url);
        if seen.len() >= KEPT {
            seen.remove(0);
        }
        seen.push((url.to_string(), identity, known.clone()));
    }
    known
}

/// `url` opened with its WebVTT switched off before the open looks ahead, so
/// that it cannot lose a cluster to a block it cannot parse: what the open
/// hands over is the file's head whole. As libavformat leaves it otherwise,
/// without [`true_start`]. `None` where that open fails.
///
/// For [`starts_unlost`], and for [`crate::sound::open_lost`]'s check of the
/// one loss a sought read cannot see.
pub(crate) fn demux_unlost(url: &str) -> Option<Demux> {
    no_nul(url).ok()?;
    let name = CString::new(as_local(url).as_bytes()).ok()?;
    let mut opts = ff::Dictionary::new();
    opts.set("protocol_whitelist", protocols_for(url));
    // SAFETY: the context is wrapped as soon as it is open, so it is closed
    // on every way out; its streams are read while it is.
    unsafe {
        let mut ps = ptr::null_mut();
        let mut raw = opts.disown();
        let opened = ff::ffi::avformat_open_input(&mut ps, name.as_ptr(), ptr::null(), &mut raw);
        drop(ff::Dictionary::own(raw));
        if opened < 0 || ps.is_null() {
            return None;
        }
        let ictx = Demux::plain(ff::format::context::Input::wrap(ps));
        // A block of a stream switched off is passed over before it is
        // parsed.
        for i in 0..(*ps).nb_streams as usize {
            let st = *(*ps).streams.add(i);
            if !st.is_null() && webvtt_stream(st) {
                (*st).discard = ff::ffi::AVDiscard::AVDISCARD_ALL;
            }
        }
        if ff::ffi::avformat_find_stream_info(ps, ptr::null_mut()) < 0 {
            return None;
        }
        Some(ictx)
    }
}

/// Whether `st` is a WebVTT stream.
///
/// # Safety
/// `st` points at a stream of a context still open.
unsafe fn webvtt_stream(st: *mut ff::ffi::AVStream) -> bool {
    let par = (*st).codecpar;
    !par.is_null()
        && (*par).codec_type == ff::ffi::AVMediaType::AVMEDIA_TYPE_SUBTITLE
        && (*par).codec_id == ff::ffi::AVCodecID::AV_CODEC_ID_WEBVTT
}

/// The starts of `url` read by an open whose WebVTT is switched off before it
/// looks ahead, and so cannot lose a cluster to a block it cannot parse
/// ([`demux_unlost`]). See [`true_start`]. `None` where that open fails.
fn starts_unlost(url: &str) -> Option<Clock> {
    use ff::ffi::{AVMediaType, AV_NOPTS_VALUE, AV_TIME_BASE};
    let mut ictx = demux_unlost(url)?;
    // SAFETY: the context is open and held here; its streams are read while
    // it is.
    unsafe {
        let ps = ictx.as_mut_ptr();
        let webvtt = |st: *mut ff::ffi::AVStream| webvtt_stream(st);
        let streams = |ps: *mut ff::ffi::AVFormatContext| {
            (0..(*ps).nb_streams as usize)
                .map(|i| *(*ps).streams.add(i))
                .filter(|st| !st.is_null())
                .collect::<Vec<_>>()
        };
        // The Cues are read on the first seek, and name the WebVTT's blocks
        // as well as the pictures'.
        let target = crate::input::head_seek(&ictx);
        let _ = ictx.seek(target, ..target);
        let all = streams(ps);
        if all.len() != (*ps).nb_streams as usize {
            return None;
        }
        let mut kept = Vec::with_capacity(all.len());
        let mut heads = Vec::with_capacity(all.len());
        let (mut start, mut text) = (i64::MAX, i64::MAX);
        let micro = ff::ffi::AVRational { num: 1, den: AV_TIME_BASE };
        for st in all {
            let mut at = (*st).start_time;
            if webvtt(st) && ff::ffi::avformat_index_get_entries_count(st) > 0 {
                let first = ff::ffi::avformat_index_get_entry(st, 0);
                if !first.is_null() && (*first).timestamp != AV_NOPTS_VALUE {
                    at = (*first).timestamp;
                }
            }
            let kind = (*(*st).codecpar).codec_type;
            kept.push((kind, at));
            // Where the sound starts: libavformat indexes the cluster of
            // every sound block it reads, and this open read the first
            // cluster whole.
            heads.push(
                (kind == AVMediaType::AVMEDIA_TYPE_AUDIO
                    && ff::ffi::avformat_index_get_entries_count(st) > 0)
                    .then(|| ff::ffi::avformat_index_get_entry(st, 0))
                    .filter(|e| !e.is_null())
                    .map(|e| ((*e).pos, (*e).timestamp, (*st).time_base))
                    .filter(|e| e.0 >= 0 && e.1 != AV_NOPTS_VALUE),
            );
            // As libavformat's update_stream_timings.
            if at != AV_NOPTS_VALUE && (*st).time_base.den != 0 {
                let at = ff::ffi::av_rescale_q(at, (*st).time_base, micro);
                if matches!(kind, AVMediaType::AVMEDIA_TYPE_SUBTITLE | AVMediaType::AVMEDIA_TYPE_DATA) {
                    text = text.min(at);
                } else {
                    start = start.min(at);
                }
            }
        }
        if start == i64::MAX
            || (start > text && (start as u64).wrapping_sub(text as u64) < AV_TIME_BASE as u64)
        {
            start = text;
        }
        (start != i64::MAX).then_some(Clock { start, streams: kept, heads })
    }
}

/// Put back where a recording starts and how long it runs, as the open
/// before the second reading of its maps had them.
///
/// **That reading is for one more sound track, and is to move nothing
/// else.** A commentary named late can open on a frame stamped from another
/// time altogether: on one programme measured here its first frame is 127
/// seconds ahead of its second and of everything else in the file. Described
/// now where it was not before, that frame became the recording's start, and
/// the whole timeline slid two minutes, with two minutes of nothing at its
/// head. The clock the first open read is the recording's, and a stream that
/// says it begins before it is held to it.
fn keep_the_clock(was: &ff::format::context::Input, now: &mut ff::format::context::Input) {
    unsafe {
        let (was, now) = (was.as_ptr(), now.as_mut_ptr());
        let start = (*was).start_time;
        if start == ff::ffi::AV_NOPTS_VALUE || (*now).start_time == start {
            return;
        }
        (*now).start_time = start;
        (*now).duration = (*was).duration;
        for i in 0..(*now).nb_streams as usize {
            let st = *(*now).streams.add(i);
            if st.is_null() || (*st).start_time == ff::ffi::AV_NOPTS_VALUE {
                continue;
            }
            let micro = ff::ffi::AVRational { num: 1, den: ff::ffi::AV_TIME_BASE };
            let floor = ff::ffi::av_rescale_q(start, micro, (*st).time_base);
            if (*st).start_time < floor {
                (*st).start_time = floor;
            }
        }
    }
}

/// Whether a transport stream of one service names a sound track in a later
/// copy of its map that the open did not describe.
///
/// **libavformat follows the first map it reads and no other**, unless it is
/// told to read every map (`scan_all_pmts`, which `ffmpeg` and `ffprobe` set
/// and this module does not). A recorder's disc of a programme sent with
/// commentary was written that way: its clips open on a map naming the
/// picture, the main sound and the captions, and half a second in the map is
/// replaced by one that adds the commentary on its own PID. Opened as it
/// was, the commentary was not there at all -- the disc's own listing named
/// it, the cut said "1 of 1 sound track(s)", and every cut of those
/// programmes left it out. A broadcast recording read past its first map
/// (see [`announced_late`]) gets such a track listed but never described,
/// and it was left out under a note that called it absent: a commentary
/// named six megabytes in and first sent past seven, five of 36 programmes
/// with commentary sampled. That one is read again for longer as well; see
/// [`LONGER_ANALYSIS`].
///
/// So the map is read every time for these, and only these: where the sound
/// the open came back with has a track with no rate or no channels, or, on a
/// disc -- whose clips are never read past the first map, see
/// [`announced_late`] -- where a copy of the map inside the window the probe
/// reads names sound the open does not have. Never where the stream's table
/// lists more than one service: reading every map there also turns up the
/// phone-sized copy a broadcast multiplex carries beside the programme, which
/// is a different recording. See [`states_frame_rate`].
fn sound_named_later(url: &str, ictx: &ff::format::context::Input) -> bool {
    if !is_transport_stream(ictx) || services(ictx) != 1 {
        return false;
    }
    let sound: Vec<(i32, bool)> = ictx
        .streams()
        .filter(|s| s.parameters().medium() == ff::media::Type::Audio)
        .map(|s| {
            let p = s.parameters();
            let described = unsafe {
                let raw = p.as_ptr();
                (*raw).sample_rate > 0 && (*raw).ch_layout.nb_channels > 0
            };
            (s.id(), described)
        })
        .collect();
    if sound.iter().any(|(_, described)| !described) {
        return true;
    }
    if !off_a_disc(url) {
        return false;
    }
    let url = split_restamp(url).map_or(url, |(_, under)| under);
    let Some(head) = head_of(url, MAP_WINDOW) else {
        return false;
    };
    // Asked of every stream the open has, not only its sound: a PID it
    // already holds is not one reading every map adds. A 4K recorder's clip
    // whose map names a second sound it never sends opens with that PID as a
    // stream of no kind at all, and asked of the sound alone it was opened a
    // second time on every open, for nothing.
    let have: Vec<i32> = ictx.streams().map(|s| s.id()).collect();
    sound_in_maps(&head)
        .iter()
        .any(|pid| !have.contains(&i32::from(*pid)))
}

/// How many services the stream's table names, as libavformat read it: the
/// programs it was given a map's PID for.
///
/// Not every program it lists: it makes one as well for each service the
/// multiplex's service description names -- eight on a terrestrial channel
/// whose table names one -- and those have no map and are not in the file.
fn services(ictx: &ff::format::context::Input) -> usize {
    unsafe {
        let ctx = ictx.as_ptr();
        (0..(*ctx).nb_programs as usize)
            .filter(|&i| {
                let program = *(*ctx).programs.add(i);
                !program.is_null() && (*program).pmt_pid > 0
            })
            .count()
    }
}

/// How far into a clip a copy of the map is looked for: as far as
/// libavformat's own probe reads, which is as far as reading every map can
/// find one.
const MAP_WINDOW: usize = 5_000_000;

/// The first `n` bytes behind a URL this module wrote, or fewer where it is
/// shorter.
fn head_of(url: &str, n: usize) -> Option<Vec<u8>> {
    no_nul(url).ok()?;
    let name = CString::new(&*as_local(url)).ok()?;
    unsafe {
        let mut io: *mut ff::ffi::AVIOContext = ptr::null_mut();
        let mut opts: *mut ff::ffi::AVDictionary = ptr::null_mut();
        set(&mut opts, "protocol_whitelist", protocols_for(url));
        let err = ff::ffi::avio_open2(
            &mut io,
            name.as_ptr(),
            ff::ffi::AVIO_FLAG_READ as c_int,
            ptr::null(),
            &mut opts,
        );
        ff::ffi::av_dict_free(&mut opts);
        if err < 0 {
            return None;
        }
        let mut buf = vec![0u8; n];
        let mut have = 0usize;
        while have < n {
            let want = (n - have).min(1 << 20) as c_int;
            let got = ff::ffi::avio_read(io, buf.as_mut_ptr().add(have), want);
            if got <= 0 {
                break;
            }
            have += got as usize;
        }
        ff::ffi::avio_closep(&mut io);
        buf.truncate(have);
        Some(buf)
    }
}

/// Every PID a copy of the single service's map names as sound, over all
/// the copies in `head`, which is the start of a transport stream of 188- or
/// 192-byte packets.
///
/// Only a map that fits in one packet is read -- every one this was written
/// for does, and one that does not is left unread rather than pieced
/// together: the answer it would give is only ever "open it again".
fn sound_in_maps(head: &[u8]) -> Vec<u16> {
    const SYNC: u8 = 0x47;
    let Some((base, stride)) = (0..192usize).find_map(|at| {
        [188usize, 192].into_iter().find_map(|stride| {
            let lead = stride - 188;
            (0..4)
                .all(|k| head.get(at + lead + k * stride) == Some(&SYNC))
                .then_some((at + lead, stride))
        })
    }) else {
        return Vec::new();
    };
    let packets = || {
        head.get(base..)
            .unwrap_or(&[])
            .chunks(stride)
            .filter(|p| p.len() >= 188 && p[0] == SYNC)
    };
    let pid_of = |p: &[u8]| (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
    // The section a packet starts, where it starts one and holds it whole.
    let section = |p: &[u8]| -> Option<Vec<u8>> {
        if p[1] & 0x40 == 0 {
            return None;
        }
        let mut at = 4;
        if p[3] & 0x20 != 0 {
            at += 1 + usize::from(*p.get(4)?);
        }
        if p[3] & 0x10 == 0 {
            return None;
        }
        at += 1 + usize::from(*p.get(at)?);
        let sec = p.get(at..188)?;
        let len = 3 + ((usize::from(*sec.get(1)? & 0x0F) << 8) | usize::from(*sec.get(2)?));
        sec.get(..len).map(<[u8]>::to_vec)
    };
    // The service's map is on the PID the table names for it.
    let mut maps: Vec<u16> = Vec::new();
    for p in packets().filter(|p| pid_of(p) == 0) {
        let Some(sec) = section(p) else { continue };
        if sec[0] != 0x00 || sec.len() < 12 {
            continue;
        }
        let mut i = 8;
        while i + 4 <= sec.len() - 4 {
            let number = (u16::from(sec[i]) << 8) | u16::from(sec[i + 1]);
            let pid = (u16::from(sec[i + 2] & 0x1F) << 8) | u16::from(sec[i + 3]);
            if number != 0 && !maps.contains(&pid) {
                maps.push(pid);
            }
            i += 4;
        }
        break;
    }
    let [map] = maps[..] else {
        return Vec::new();
    };
    let mut sound: Vec<u16> = Vec::new();
    for p in packets().filter(|p| pid_of(p) == map) {
        let Some(sec) = section(p) else { continue };
        if sec[0] != 0x02 || sec.len() < 16 {
            continue;
        }
        let end = sec.len() - 4;
        let info = (usize::from(sec[10] & 0x0F) << 8) | usize::from(sec[11]);
        let mut i = 12 + info;
        while i + 5 <= end {
            let kind = sec[i];
            let pid = (u16::from(sec[i + 1] & 0x1F) << 8) | u16::from(sec[i + 2]);
            let len = (usize::from(sec[i + 3] & 0x0F) << 8) | usize::from(sec[i + 4]);
            if is_sound(kind) && !sound.contains(&pid) {
                sound.push(pid);
            }
            i += 5 + len;
        }
    }
    sound
}

/// Whether a stream type in a map is sound by its number alone: MPEG audio,
/// AAC in ADTS or LATM, and what a Blu-ray numbers its own (LPCM, AC-3, DTS,
/// TrueHD, E-AC-3, DTS-HD and the secondary tracks). Not 0x06, whose meaning
/// is in its descriptors.
fn is_sound(kind: u8) -> bool {
    matches!(kind, 0x03 | 0x04 | 0x0F | 0x11 | 0x80..=0x87 | 0xA1 | 0xA2)
}

/// Leave the demuxer only the streams the caller is going to read.
///
/// Everything else in the container is marked to be thrown away before it
/// is assembled, which is what `ffmpeg -map` does to the streams it was not
/// asked for. The obvious gain is the work saved on a stream nobody reads.
///
/// **The gain that matters is the streams that are read.** libavformat's
/// Matroska demuxer wants a WebVTT block to be `identifier\nsettings\ntext`,
/// and answers a block that is not with "invalid data" -- on which the
/// demuxer gives up on the cluster that block sits in and resumes at the
/// next thing that looks like a top-level element. That is usually the real
/// next cluster, which begins on a key picture, and sometimes a false match
/// inside coded picture data. Everything in between is dropped, from every
/// stream it was delivering, and the packets that do arrive are whole and
/// correctly timed, so nothing downstream can tell.
///
/// Recordings off a video site are written this way. Measured on one of
/// them: 10798 of 18782 pictures arrive, the rest lost in 125 runs of one to
/// four seconds, 76 of which end on a key picture; the sound loses the same
/// share. Playback stopped part way through, the film strip drew stretches it
/// had no picture for, the frame rate read as varying when it does not, and
/// a cut wrote three frames in five. libavformat says nothing at all about it
/// on that recording; on another it reports reading a block as 795 MB and an
/// element overrunning the one containing it. `ffmpeg` reading every stream
/// of these files loses them too, and `ffmpeg -map 0:v` does not. A subtitle
/// track thrown away here is never parsed, so the blocks it cannot read are
/// never read. See `examples/demuxdiag.rs`, which measures it, and
/// `tests/run_demux_tests.sh`, which makes such a file and holds a cut of it
/// to the plain one's pictures.
///
/// So this is not a tidiness rule: **a reader that does not say what it
/// reads is a reader that can be handed less than the recording holds.**
///
/// **Seek before calling this, not after.** A recording is seeked by one of
/// its streams and libavformat will not seek one that has been thrown away.
/// See [`crate::cut`]'s look back over the subtitles, where that was learnt.
pub fn keep_only(ictx: &mut Demux, keep: &[usize]) {
    for stream in ictx.streams() {
        if keep.contains(&stream.index()) {
            continue;
        }
        // Through the pointer because the binding offers no setter for it on
        // a borrowed stream. The field is a plain enum and nothing is being
        // read out of the context while this runs.
        unsafe {
            (*(stream.as_ptr() as *mut ff::ffi::AVStream)).discard = ff::Discard::All.into();
        }
    }
}

/// Packets, read the way [`ff::format::context::Input::packets`] reads them
/// but with an end to it.
///
/// That iterator answers the end of the file by stopping and every other
/// error by reading again, at once and for ever. A recording on a share that
/// goes away while it is being read answers every read with the same error,
/// and the pass that was reading it spun one core at full speed and could
/// not be stopped -- the checks for a stop are in the loops' bodies, and the
/// spinning was inside `next`. A damaged recording can fail a read and then
/// carry on, so a few failures in a row are read past; a run of them is the
/// end of what can be read, and is said once.
///
/// What stops the reading is kept: a pass that only looks can use what it
/// read, but one that writes a cut must not call a recording that went away
/// half way through "the end of the file". See [`Packets::finished`].
pub struct Packets<'a> {
    ctx: &'a mut ff::format::context::Input,
    failures: u32,
    failed: Option<String>,
    read: u32,
    /// Whether an AVI is being read. See [`avi_place`].
    avi: bool,
}

thread_local! {
    /// What a pass on this thread is to be stopped by. See [`stop_reads_when`].
    static STOP_READS: std::cell::RefCell<Option<Box<dyn Fn() -> bool>>> =
        const { std::cell::RefCell::new(None) };
    static READS_STOPPED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static READS_FAILED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// How many reads on this thread a stop or a run of errors has ended,
    /// inside a pass or not. See [`remembered`].
    static READS_CUT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Count a read on this thread ended short. See [`READS_CUT`].
fn read_cut() {
    READS_CUT.with(|c| c.set(c.get().wrapping_add(1)));
}

/// Stop every read on this thread once `stop` says so, until the answer is
/// dropped.
///
/// **For a pass with no stop of its own.** The commercial detection and the
/// two flat passes read a recording several times over and took no stop
/// anywhere inside, so 解析を中止 in the list landed only when the pass had
/// finished -- three minutes on a two-and-a-half-hour broadcast, with the
/// button saying nothing meanwhile. Every read here goes through [`Packets`],
/// so it is asked there, and each read ends as though at a failure: a pass
/// that writes says so ([`Packets::finished`]), and one that only looks comes
/// back early with part of an answer, which its caller throws away on
/// seeing the stop -- see [`reads_stopped`].
pub fn stop_reads_when(stop: impl Fn() -> bool + 'static) -> StopReads {
    STOP_READS.with(|s| *s.borrow_mut() = Some(Box::new(stop)));
    READS_STOPPED.with(|s| s.set(false));
    READS_FAILED.with(|s| s.set(false));
    StopReads(())
}

/// Whether a read on this thread was ended by [`stop_reads_when`]: an answer
/// made since then is only part of one.
pub fn reads_stopped() -> bool {
    READS_STOPPED.with(|s| s.get())
}

/// Whether a read on this thread, since [`stop_reads_when`], gave up at
/// errors the recording kept giving. The pass still answers with what it
/// read, but that answer is not the recording's and is not to be cached
/// under the recording's size and time: a share that dropped half way would
/// have its half answer served until the file changed.
pub fn reads_failed() -> bool {
    READS_FAILED.with(|s| s.get())
}

/// Held for as long as [`stop_reads_when`] is to apply.
pub struct StopReads(());

impl Drop for StopReads {
    fn drop(&mut self) {
        STOP_READS.with(|s| *s.borrow_mut() = None);
        READS_STOPPED.with(|s| s.set(false));
        READS_FAILED.with(|s| s.set(false));
    }
}

/// Asked every this many packets: a few milliseconds of reading.
const STOP_EVERY: u32 = 64;

fn asked_to_stop() -> bool {
    STOP_READS.with(|s| s.borrow().as_ref().is_some_and(|f| f()))
}

impl Packets<'_> {
    /// Whether the reading got to the end of the file, or was stopped by the
    /// errors described above. For the loops that write: a share that went
    /// away left a cut that ended there and said it had succeeded.
    pub fn finished(&self) -> anyhow::Result<()> {
        match &self.failed {
            None => Ok(()),
            Some(e) => anyhow::bail!("the recording could not be read to the end ({e})"),
        }
    }
}

/// How many reads in a row may fail before the reading is over.
const MOST_FAILURES: u32 = 64;

/// How many "try again"s count as one failure. See [`Packets`].
const EAGAIN_WORTH: u32 = 1024;

/// EAGAIN as libavutil numbers it on this platform.
fn libc_eagain() -> i32 {
    ff::util::error::EAGAIN
}

impl<'a> Iterator for Packets<'a> {
    type Item = (ff::format::stream::Stream<'a>, ff::Packet);

    fn next(&mut self) -> Option<Self::Item> {
        let mut packet = ff::Packet::empty();
        loop {
            match packet.read(self.ctx) {
                Ok(()) => {
                    self.failures = 0;
                    self.read = self.read.wrapping_add(1);
                    if self.read % STOP_EVERY == 1 && asked_to_stop() {
                        READS_STOPPED.with(|s| s.set(true));
                        read_cut();
                        self.failed = Some("stopped".to_string());
                        return None;
                    }
                    // As ffmpeg-next's own iterator does: the stream borrows
                    // the context for as long as the iterator does, and
                    // nothing reads from the context while it is held.
                    let ctx: &'a ff::format::context::Input =
                        unsafe { &*(self.ctx as *const ff::format::context::Input) };
                    let stream = unsafe { ff::format::stream::Stream::wrap(ctx, packet.stream()) };
                    if self.avi {
                        avi_place(&stream, &mut packet);
                    }
                    return Some((stream, packet));
                }
                Err(ff::Error::Eof) => return None,
                Err(e) => {
                    // "Try again" is what the transport stream demuxer says
                    // while it resynchronises over damage, many times in a
                    // row and then carries on; every other error in a row
                    // this long is a read that is not going to succeed.
                    let again = matches!(
                        e,
                        ff::Error::Other { errno } if errno == libc_eagain()
                    );
                    self.failures += if again { 1 } else { EAGAIN_WORTH };
                    if self.failures >= MOST_FAILURES * EAGAIN_WORTH {
                        self.failed = Some(e.to_string());
                        read_cut();
                        // Only inside a pass that asks: a thread from a pool
                        // with no pass on it would keep the mark for the next.
                        if STOP_READS.with(|s| s.borrow().is_some()) {
                            READS_FAILED.with(|s| s.set(true));
                        }
                        // Which recording, as the demuxer was handed it: the
                        // note is said once a line, so a second recording
                        // that failed the same way -- the same share going
                        // away -- was said nowhere, nor in the run's log.
                        let url = unsafe {
                            let u = (*self.ctx.as_ptr()).url;
                            if u.is_null() {
                                String::new()
                            } else {
                                std::ffi::CStr::from_ptr(u).to_string_lossy().into_owned()
                            }
                        };
                        let of = if url.is_empty() { String::new() } else { format!(" of {url}") };
                        crate::note_once(format!(
                            "note: reading{of} stopped at an error the recording kept giving \
                             ({e}); what was read before it is used"
                        ));
                        return None;
                    }
                }
            }
        }
    }
}

/// **A picture of an AVI read after a seek, at the time the file's own index
/// has it.**
///
/// An AVI states no times: a picture's is the number of chunks before it,
/// the empty ones that stand for "the picture before, still up" counted too.
/// libavformat's seek sets that count to the first picture's own and then
/// starts reading a little before it, at the sound beside it, so the empty
/// chunks on the way are counted a second time and every picture of that read
/// comes as many ticks late. An `ffmpeg -c copy` of a Matroska file counts in
/// milliseconds and fills them with empty chunks, up to a picture's worth:
/// cut, it kept a picture the cut had taken away, was refused ("the entry
/// point ... was passed without being met") or failed a right `--verify`.
///
/// **And whether it is a key picture is the entry's to say too.** libavformat
/// asks its index by the time it has counted: a picture as many ticks late as
/// there are to the next one was asked about as that one, and the key picture
/// a copy was to start on was no key ("could not find the entry point"); at
/// any other lateness no entry is found, and every picture was one.
///
/// The index counts the same chunks from the head of the file, so a picture
/// read from there, or of a file with no empty chunk in it, is where the index
/// has it already. **Unless the index leaves the empty chunks out**: then it
/// is the index that is early, by every picture dropped before, and a read
/// from the head that is right. Such a one has no gap in its times, and it is
/// not gone by; nor has the index of a file with no empty chunk, which has
/// nothing to say here. DV that holds its sound inside the pictures ("type
/// 1") is left alone: libavformat counts its frames by its DV reader, not by
/// chunks. That reader states no tag; DV with its sound beside it ("type 2")
/// is an AVI like any other, and has the one its header gives.
fn avi_place(stream: &ff::format::stream::Stream, packet: &mut ff::Packet) {
    let (Some(dts), at) = (packet.dts(), packet.position() as i64 - 8) else { return };
    if at < 0 {
        return;
    }
    // SAFETY: the stream of an open context, whose index is only read here;
    // each entry is looked at before the next call.
    let (place, key) = unsafe {
        let st = stream.as_ptr() as *mut ff::ffi::AVStream;
        let codec = (*st).codecpar;
        if (*codec).codec_type != ff::ffi::AVMediaType::AVMEDIA_TYPE_VIDEO
            || ((*codec).codec_id == ff::ffi::AVCodecID::AV_CODEC_ID_DVVIDEO && (*codec).codec_tag == 0)
        {
            return;
        }
        let entry = |k: c_int| {
            let e = ff::ffi::avformat_index_get_entry(st, k);
            (!e.is_null()).then(|| ((*e).pos, ((*e).timestamp, (*e).flags() & ff::ffi::AVINDEX_KEYFRAME != 0)))
        };
        let (mut low, mut high) = (0, ff::ffi::avformat_index_get_entries_count(st));
        match (entry(0), entry(high - 1)) {
            (Some((_, (first, _))), Some((_, (last, _)))) if last - first >= i64::from(high) => {}
            _ => return,
        }
        while low < high {
            let mid = low + (high - low) / 2;
            match entry(mid) {
                Some((pos, _)) if pos < at => low = mid + 1,
                Some(_) => high = mid,
                None => return,
            }
        }
        let Some((_, found)) = entry(low).filter(|&(pos, _)| pos == at) else { return };
        found
    };
    let late = dts - place;
    if late > 0 {
        packet.set_dts(Some(place));
        packet.set_pts(packet.pts().map(|pts| pts - late));
        let mut flags = packet.flags();
        flags.set(ff::packet::Flags::KEY, key);
        packet.set_flags(flags);
    }
}

/// The reading every pass here does. See [`Packets`].
pub trait ReadPackets {
    fn read_packets(&mut self) -> Packets<'_>;
}

impl ReadPackets for ff::format::context::Input {
    fn read_packets(&mut self) -> Packets<'_> {
        let avi = is_avi(self);
        Packets { ctx: self, failures: 0, failed: None, read: 0, avi }
    }
}

/// As [`keep_only`], and the pictures as well.
///
/// **For a read that stops by counting packets, or by the clock.** With
/// every other stream thrown away, libavformat hands back nothing until it
/// finds a packet of the ones kept -- and a broadcast's second sound track
/// is often there only for the programme before this one, in the first
/// minute of the recording. A read for it anywhere after that went on to the
/// end of the file without returning, once per place it was asked about: a
/// two-and-a-half-hour recording was read some thirty times over while it
/// was being added to the list, and every seam of a cut did it again. The
/// pictures are in every stretch of a recording, so with them kept a count
/// runs out and a clock moves on whether the track is there or not.
pub fn keep_with_pictures(ictx: &mut Demux, keep: &[usize]) {
    let mut keep = keep.to_vec();
    if let Some(video) = main_pictures(ictx) {
        keep.push(video.index());
    }
    keep_only(ictx, &keep);
}

/// When a packet of any stream is presented, on the recording's own clock --
/// what a read kept with [`keep_with_pictures`] watches to know it has gone
/// past what it was looking for.
pub fn packet_time(
    stream: &ff::format::stream::Stream,
    packet: &ff::Packet,
    start_time: f64,
) -> Option<f64> {
    packet
        .pts()
        .or(packet.dts())
        .map(|p| p as f64 * f64::from(stream.time_base()) - start_time)
}

/// Put every stream back, so the recording can be seeked again.
///
/// A pass that seeks more than once has to: libavformat will not seek by a
/// stream it has been told to discard, and the note on [`keep_only`] is
/// about doing the two in the right order the first time. Doing them in that
/// order every time is this.
pub fn keep_everything(ictx: &mut Demux) {
    for stream in ictx.streams() {
        // SAFETY: as in [`keep_only`].
        unsafe {
            (*(stream.as_ptr() as *mut ff::ffi::AVStream)).discard = ff::Discard::Default.into();
        }
    }
}

/// How far into a recording to look for a stream the first program map did
/// not mention. libavformat's own limit is five megabytes.
///
/// **Read in full, not a ceiling.** The analysis itself stops at five
/// seconds of stream, about ten megabytes on a Japanese broadcast; but a
/// recording that carries a data broadcast has a stream libavformat cannot
/// name, and every packet behind its first is held back until the probe's
/// bytes are spent. So every open with this reads 35 to 46 MB before it
/// hands over a packet (measured with `ffprobe -probesize 32000000` on a
/// dozen stations: the same analysis, five seconds and the same pictures,
/// at 10 MB and at 32 MB, reading 11 MB and 34 MB). The second and later
/// opens of a file read those bytes out of memory: see [`HeadReader`].
const DEEP_PROBE: &str = "32000000";

/// How long into a broadcast recording the reading of every map goes on
/// looking for what a sound track is, in microseconds, against libavformat's
/// five seconds. See [`sound_named_later`]: a programme with commentary that
/// names it in the map six megabytes in may not send a frame of it until
/// past seven, and five seconds of analysis ends before then. Still held to
/// [`DEEP_PROBE`]'s bytes, so it reads no further than the deeper probe may.
const LONGER_ANALYSIS: &str = "20000000";

/// Whether this recording may be carrying streams libavformat has not listed.
///
/// **A recorder starts before the programme does, and a broadcast announces
/// what it is sending when the programme starts.** The program map at the
/// head of the file describes whatever was on before -- often the video and
/// one sound track and nothing else; a few seconds in, it is replaced by one
/// that names the rest. libavformat probes the head of the file and stops
/// after five megabytes, which on a Japanese broadcast is about two and a
/// half seconds, so it never sees the second map and the recording arrives
/// here with those streams invisible.
///
/// Two kinds of stream arrive that way, and both were measured.
///
/// **The captions.** Over 300 recordings, two from each of 32 channels: 279
/// carry captions and 7 of them are announced between 8.4 and 8.8 megabytes
/// in -- just past where the probe stops. Invisible captions mean nothing to
/// draw over the preview, nothing for the commercial detector's caption
/// marks, and nothing named for the cut to carry.
///
/// **The second sound track.** Over 400 recordings: 37 carry two, which is
/// how a Japanese broadcast sends a programme in two languages -- the first
/// track the original, the second the dub, on their own pids. **22 of those
/// 37 name the second track only past the probe**, one of them 7.2 megabytes
/// in. Those 22 arrived here as ordinary single-track recordings: the second
/// language was not listed, not described, and not carried into the cut.
///
/// A narrower question was asked here before -- only of a recording that
/// came back with no subtitles at all -- because that is what it cost
/// nothing to ask. The sound cannot be asked the same way: three quarters of
/// the recordings that turn out to have two tracks look exactly like the
/// ones that have one until the deeper probe is spent. So it is spent on
/// every broadcast recording, which is measured at a fifth of a second on a
/// file being read cold off a network share and nothing at all on one
/// already in the page cache.
///
/// Not on a disc, though. A clip on a Blu-ray is a transport stream too, and
/// its map is written once by an authoring tool: everything it carries is in
/// the first copy of it, so a deeper probe there reads more of an image for
/// an answer that cannot change.
fn announced_late(url: &str, ictx: &ff::format::context::Input) -> bool {
    is_transport_stream(ictx) && !off_a_disc(url)
}

/// Whether a URL names a clip on a disc rather than a recording off the air.
///
/// Two shapes, because a disc is read two ways: the clip's own path, when the
/// disc is a folder, and the wrapper this module writes around a range of an
/// image, which is the only thing that produces one.
fn off_a_disc(url: &str) -> bool {
    // A recorder's clip whose clocks are put back together is a `restamp:`
    // URL wrapping one of the other two, and it is off a disc as much as
    // they are: taken for a broadcast, it was opened a second time with the
    // deep probe on every open.
    let url = split_restamp(url).map_or(url, |(_, under)| under);
    url.starts_with("subfile,") || crate::disc::clip_on_a_disc(url).is_some()
}

/// Whether what is open is a transport stream: a broadcast recording, or a
/// clip off a Blu-ray.
fn is_transport_stream(ictx: &ff::format::context::Input) -> bool {
    ictx.format()
        .name()
        .split(',')
        .any(|n| n.trim() == "mpegts")
}

/// Did the container come back knowing how often pictures arrive?
///
/// libavformat works this out while it probes, and stops probing at the
/// first program map unless it is told otherwise. On a Blu-ray written in
/// VC-1 that is too early: the answer comes back unset, and a frame rate of
/// "not a number" makes nonsense of every duration derived from it. Reading
/// every map fixes it, but it also turns up the second program a Japanese
/// broadcast carries -- the phone-sized copy of the same material, on its own
/// pids -- which is a different recording than the one that was asked for.
/// So the thorough read is kept for the recordings that need it, which is
/// what this asks.
fn states_frame_rate(ictx: &ff::format::context::Input) -> bool {
    main_pictures(ictx)
        .map(|s| s.avg_frame_rate())
        .is_some_and(|r| r.numerator() > 0 && r.denominator() > 0)
}

/// The recording's pictures: the video stream every pass reads, cuts and
/// carries, where a file holds more than one.
///
/// libavformat's best stream, unless another stream of moving pictures is
/// larger. libav weighs how many pictures its probe decoded of each, and a
/// broadcast sent in two layers (ARIB's hierarchical transmission, the low
/// layer that is still received in heavy rain) carries a 352x240 copy of
/// the programme beside its 1440x1080 one, in the same program and on pids
/// of its own. An hour of NHK BS was opened as the small copy: the editor
/// showed it, and every cut wrote it and left the HD pictures out as
/// "another video stream". Never a cover picture, a thumbnail track or a
/// still for a larger one -- they are not the recording's pictures -- and
/// where two are the same size libav's choice stands, as it always has.
///
/// **Nor a cover that is not flagged as one.** `ffmpeg -i v.mp4 -i cover.jpg
/// -map 0 -map 1 -c copy` writes the picture as a track of its own, of one
/// picture and not the default, with no cover flag: a 1280x720 one beside
/// 640x360 pictures was taken for the recording, and the cut wrote that one
/// picture and left the video out. So a stream its container says holds one
/// picture is a still, and so is a picture format that does not say it
/// holds more.
///
/// **The default flag does not hold the smaller back.** A `.mkv` or `.mp4`
/// of two moving tracks, the first flagged default as muxers flag it, is
/// read by its larger one like the two layers of a broadcast, which flag
/// neither. A track for the impaired still stays below one that is not, as
/// libav ranks it.
pub fn main_pictures<'a>(ictx: &'a ff::format::context::Input) -> Option<ff::format::stream::Stream<'a>> {
    pictures_and_smaller(ictx).map(|(s, _)| s)
}

/// Whether [`main_pictures`] chose the larger of two or more tracks of
/// moving pictures of the recording, whoever ranked it first: libav as well
/// as this program. A fragmented `.mp4` (OBS's "Fragmented MP4") of a webcam
/// and a screen share is read by libav as its larger track already, and
/// [`pictures_chosen_by_size`] is false of it -- but its screen share need
/// not run as long as the file any more than in a `.mkv` of the same
/// streams. See [`crate::chosen_pictures_span`].
pub(crate) fn pictures_among_sizes(ictx: &ff::format::context::Input) -> bool {
    pictures_and_smaller(ictx).is_some_and(|(_, smaller)| smaller)
}

/// [`main_pictures`], and whether another track of moving pictures of the
/// same service is smaller than it.
fn pictures_and_smaller<'a>(ictx: &'a ff::format::context::Input) -> Option<(ff::format::stream::Stream<'a>, bool)> {
    let best = ictx.streams().best(ff::media::Type::Video)?;
    // SAFETY: the streams and their parameters belong to the open context.
    let area = |s: &ff::format::stream::Stream| unsafe {
        let par = s.parameters().as_ptr();
        i64::from((*par).width.max(0)) * i64::from((*par).height.max(0))
    };
    // SAFETY: as above.
    let disposition = |s: &ff::format::stream::Stream| unsafe { (*s.as_ptr()).disposition };
    let moving = |s: &ff::format::stream::Stream| {
        let still = ff::ffi::AV_DISPOSITION_ATTACHED_PIC
            | ff::ffi::AV_DISPOSITION_TIMED_THUMBNAILS
            | ff::ffi::AV_DISPOSITION_STILL_IMAGE;
        // SAFETY: as above.
        s.parameters().medium() == ff::media::Type::Video
            && disposition(s) & still == 0
            && unsafe { (*s.as_ptr()).nb_frames } != 1
            && ff::codec::decoder::find(s.parameters().id()).is_some()
            // **A picture format is a cover until it says otherwise.** A
            // .mkv states no frame count, and its cover may carry the default
            // flag like the video: by size it would be the cover that is cut.
            && (!matches!(
                s.parameters().id(),
                ff::codec::Id::MJPEG
                    | ff::codec::Id::PNG
                    | ff::codec::Id::BMP
                    | ff::codec::Id::TIFF
                    | ff::codec::Id::WEBP
                    | ff::codec::Id::GIF
                    | ff::codec::Id::JPEG2000
                    | ff::codec::Id::JPEGLS
            ) || unsafe { (*s.as_ptr()).nb_frames } > 1)
    };
    // As `av_find_best_stream` ranks, less the default flag (above).
    let rank = |s: &ff::format::stream::Stream| {
        let impaired = ff::ffi::AV_DISPOSITION_HEARING_IMPAIRED | ff::ffi::AV_DISPOSITION_VISUAL_IMPAIRED;
        i32::from(disposition(s) & impaired == 0)
    };
    // **And of the same service.** A transport stream of a whole multiplex
    // holds other channels' pictures as well, in programs of their own: the
    // larger of those is another recording, which 0.9.9 did not cut either.
    // The two layers of a broadcast are one program.
    let programs = |index: usize| -> Vec<usize> {
        // SAFETY: the context is open; its programs are only read.
        unsafe {
            let ctx = ictx.as_ptr();
            (0..(*ctx).nb_programs as usize)
                .filter(|&p| {
                    let program = *(*ctx).programs.add(p);
                    !program.is_null()
                        && !(*program).stream_index.is_null()
                        && (0..(*program).nb_stream_indexes as usize)
                            .any(|k| *(*program).stream_index.add(k) as usize == index)
                })
                .collect()
        }
    };
    let served = programs(best.index());
    let beside = |s: &ff::format::stream::Stream| served.is_empty() || programs(s.index()).iter().any(|p| served.contains(p));
    // **And it runs as long as the programme.** A cover re-encoded as it is
    // muxed -- `ffmpeg -i v.mp4 -i song.mp3 -map 0:v -map 1 out.mkv`, whose
    // album art becomes a one- or two-picture H.264 or VP9 track -- is in no
    // still format, and a Matroska file states no frame count: a 1500x1500
    // cover beside 640x360 pictures was cut as one picture and the sound.
    // What a container says each track lasts tells it from the programme:
    // a candidate is taken only where it says so for both and the candidate
    // lasts at least half as long. Where it says nothing, libav's choice
    // stands, as in 0.9.9. Not asked of a transport stream, which carries no
    // cover and states no length of its own (libav's is a guess off the
    // stamps): the two layers of a broadcast go by size whatever the rain
    // took from the larger.
    let transport = is_transport_stream(ictx);
    let lasts_too = |s: &ff::format::stream::Stream| transport || lasts(ictx, s).zip(lasts(ictx, &best)).is_some_and(|(c, b)| c >= b / 2.0);
    let larger = ictx
        .streams()
        .filter(|s| moving(s) && rank(s) >= rank(&best) && area(s) > area(&best) && beside(s) && lasts_too(s))
        // The first of the largest: `max_by_key` keeps the last of equals.
        .fold(None::<ff::format::stream::Stream>, |kept, s| match kept {
            Some(k) if area(&k) >= area(&s) => Some(k),
            _ => Some(s),
        });
    let chosen = larger.unwrap_or(best);
    let smaller = moving(&chosen)
        && ictx
            .streams()
            .any(|s| s.index() != chosen.index() && moving(&s) && beside(&s) && area(&s) < area(&chosen));
    Some((chosen, smaller))
}

/// How long the container says the stream `s` lasts, in seconds, where it
/// says: in a Matroska file the track's `DURATION` tag (which ffmpeg and
/// mkvmerge write; libavformat may fill a track's own duration in from the
/// whole file's, so that is not taken there), elsewhere the track's own
/// duration (an MP4's or a QuickTime file's from its sample table).
pub(crate) fn lasts(ictx: &ff::format::context::Input, s: &ff::format::stream::Stream) -> Option<f64> {
    let matroska = ictx.format().name().split(',').any(|n| n.trim() == "matroska");
    if matroska {
        // HH:MM:SS.fraction
        let time = |v: &str| {
            let mut parts = v.trim().split(':');
            let (h, m, sec) = (parts.next()?, parts.next()?, parts.next()?);
            if parts.next().is_some() {
                return None;
            }
            let t = h.parse::<f64>().ok()? * 3600.0 + m.parse::<f64>().ok()? * 60.0 + sec.parse::<f64>().ok()?;
            (t.is_finite() && t > 0.0).then_some(t)
        };
        // **The muxer's own first.** A track copied out of a MakeMKV file
        // keeps that file's `DURATION-eng` -- the whole film's length --
        // and ffmpeg, which does not write over a tag in another language,
        // puts its own `DURATION` after it: read first, the stale one made
        // a one-picture cover cut that way last as long as the film. One in
        // a language only where there is no other (MakeMKV's own files).
        let tagged = |own: bool| {
            s.metadata().iter().find_map(|(k, v)| {
                let k = k.to_ascii_uppercase();
                let named = if own { k == "DURATION" } else { k.starts_with("DURATION-") };
                named.then(|| time(v)).flatten()
            })
        };
        return tagged(true).or_else(|| tagged(false));
    }
    // SAFETY: the stream belongs to the open context and is only read.
    let d = unsafe { (*s.as_ptr()).duration };
    let tb = f64::from(s.time_base());
    (d > 0 && d != ff::ffi::AV_NOPTS_VALUE && tb > 0.0).then_some(d as f64 * tb).filter(|t| t.is_finite())
}

/// Whether [`main_pictures`] chose other pictures than libavformat would:
/// a recording that every version before 0.9.10 read as its smaller copy.
/// See [`crate::seek_index::Unfit::Pictures`].
pub(crate) fn pictures_chosen_by_size(ictx: &ff::format::context::Input) -> bool {
    match (main_pictures(ictx), ictx.streams().best(ff::media::Type::Video)) {
        (Some(ours), Some(libav)) => ours.index() != libav.index(),
        _ => false,
    }
}

/// Whether what is open is an MPEG program stream: a `.vob`, a `.mpg`, or a
/// DVD title read out of either.
fn is_program_stream(ictx: &ff::format::context::Input) -> bool {
    ictx.format().name().split(',').any(|n| n.trim() == "mpeg")
}

/// Whether what is open is an AVI.
pub(crate) fn is_avi(ictx: &ff::format::context::Input) -> bool {
    ictx.format().name().split(',').any(|n| n.trim() == "avi")
}

/// **An AVI whose pictures libavformat hands over with no presentation
/// time**, and which it times right when asked to: MPEG-1, MPEG-2, and
/// MPEG-4 Part 2 with B pictures. An AVI keeps one time per chunk, in the
/// order the chunks are stored, and nothing else; for a codec whose pictures
/// may be shown out of that order libavformat leaves every presentation time
/// off, and every such `.avi` was refused with "no random access points
/// found" -- an MPEG-2 one with no B pictures as well. Asked (`+genpts`), it
/// gives a picture that is not a B picture the next such picture's stored
/// time and a B picture its own: the order a decoder hands them back in,
/// at the chunk it hands each back at, which is when a player shows them --
/// wherever no B picture is a reference and each has a chunk of its own.
/// Measured against flashes and clicks: MPEG-2 with and without B pictures
/// and lavc MPEG-4 with them are cut with their sound where the source plays
/// it.
///
/// **Not H.264**: its decoder hands a picture back at its own chunk where
/// nothing is reordered, and the rule above put every picture of a B-less
/// x264 `.avi` a frame (40 ms) behind its sound; with B pictures, which may
/// be references, the order is in the slices and libavformat does not read
/// it. Nor MPEG-4 B pictures packed into the chunk before them. Both are
/// refused by name in [`crate::outline_of`].
///
/// Nothing else is asked: an MPEG-4 encode with no B pictures (an Xvid `.avi`
/// in its usual shape) comes with its times and opens as it did.
pub(crate) fn avi_untimed(ictx: &ff::format::context::Input) -> bool {
    use ff::codec::Id;
    is_avi(ictx)
        && main_pictures(ictx).is_some_and(|s| {
            let par = s.parameters();
            match par.id() {
                Id::MPEG1VIDEO | Id::MPEG2VIDEO => true,
                // SAFETY: the parameters of a stream of a context still open.
                Id::MPEG4 => unsafe { (*par.as_ptr()).video_delay > 0 },
                _ => false,
            }
        })
}

/// Sound frames of an MPEG program stream that came stamped a frame late.
///
/// **libavformat's program stream reader hands an AC-3 frame whose start
/// straddles two packs the stamp of the next pack**, so two frames arrive
/// with one stamp and the first of them is really the frame before: a frame
/// later than where the track has reached, with a hole of a frame behind it.
/// An `ffmpeg -f vob` file with AC-3 has some ten of them in 90 s; a pressed
/// DVD none. A transport stream or an MP4 refuses a frame at the instant of
/// the one before, so the second -- the real frame of that instant -- was
/// left out (`Writer::push_audio` in [`crate::cut`]): a frame of sound lost and a frame of
/// silence where the first belonged, each time, and the "do not follow" note.
///
/// So on a program stream, a sound frame that comes a frame past where its
/// track has reached is held back until the next frame of that track is
/// read. Where that one has the same stamp, the held one goes where the
/// track had reached -- end to end, which is where it belongs -- and both
/// are kept. Otherwise it goes on as it came, a frame of the recording's
/// own silence. Nothing else is held, and on any other container nothing
/// at all, so what reaches the cut's `take_audio` there is what was read.
pub(crate) struct LateFrames {
    on: bool,
    /// Per sound track the caller numbers (the cut's: one per track of the
    /// segment), the stamp and length of the last frame passed on, and the frame held back.
    tracks: Vec<(Option<Passed>, Option<ff::Packet>)>,
}

/// The stamp and length of a sound frame passed on, in its stream's ticks.
type Passed = (i64, i64);

impl LateFrames {
    pub(crate) fn new(ictx: &ff::format::context::Input, tracks: usize) -> LateFrames {
        LateFrames {
            on: is_program_stream(ictx),
            tracks: (0..tracks).map(|_| (None, None)).collect(),
        }
    }

    /// What of track `k` is to go on now that `packet` has been read: the
    /// frame held back before it, if any, and then this one, unless it is
    /// held in its turn.
    pub(crate) fn pass(&mut self, k: usize, packet: ff::Packet) -> [Option<ff::Packet>; 2] {
        if !self.on {
            return [Some(packet), None];
        }
        let Some((last, held)) = self.tracks.get_mut(k) else {
            return [Some(packet), None];
        };
        let mut out = [None, None];
        if let Some(mut h) = held.take() {
            if let (Some(hp), Some(p), Some((lp, ld))) = (h.pts(), packet.pts(), *last) {
                if p == hp {
                    h.set_pts(Some(lp + ld));
                    if h.dts() == Some(hp) {
                        h.set_dts(Some(lp + ld));
                    }
                }
            }
            *last = h.pts().map(|p| (p, h.duration()));
            out[0] = Some(h);
        }
        // A frame past where the track reached, by half a frame to a frame
        // and a half: one frame late, or a frame of the recording missing.
        let late = match (packet.pts(), *last) {
            (Some(p), Some((lp, ld))) if ld > 0 => {
                let gap = p - (lp + ld);
                2 * gap >= ld && 2 * gap <= 3 * ld
            }
            _ => false,
        };
        if late {
            *held = Some(packet);
        } else {
            if let Some(p) = packet.pts() {
                *last = Some((p, packet.duration()));
            }
            out[1] = Some(packet);
        }
        out
    }

    /// The frames still held when the read ends, by track: a frame held back
    /// is not one to lose.
    pub(crate) fn rest(&mut self) -> Vec<(usize, ff::Packet)> {
        self.tracks
            .iter_mut()
            .enumerate()
            .filter_map(|(k, (_, held))| held.take().map(|p| (k, p)))
            .collect()
    }
}

/// What libavformat may open to read a recording. See [`open_with`].
pub(crate) const LOCAL_PROTOCOLS: &str = "file,subfile,concat";

/// How [`dvd_title`] names the pieces of a title in a folder whose path holds
/// a '|', which `concat` would split a piece's name on: one name per line,
/// read by `concatf` out of the URL itself.
const PIECES_LISTED: &str = "concatf:data:text/plain,";

/// A piece's name as a line of [`PIECES_LISTED`]: `concatf` reads each line
/// through `av_get_token`, which takes a backslash as an escape, drops a
/// quote as quoting and whitespace at either end -- a folder `a|b's` or
/// `a|b\c` opened a name that is not there. Each of those is escaped.
fn listed(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if matches!(c, '\\' | '\'' | ' ' | '\t') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// What libavformat may open to read `url`: [`LOCAL_PROTOCOLS`], and for the
/// list [`PIECES_LISTED`] the two protocols it is read through as well --
/// `data` reads nothing but the URL, and `concatf` opens what the list names
/// under this same list. For no other URL.
fn protocols_for(url: &str) -> &'static str {
    if url.contains(PIECES_LISTED) {
        "file,subfile,concat,concatf,data"
    } else {
        LOCAL_PROTOCOLS
    }
}

/// Open a file that is not a recording -- an image, a stream this program
/// has just written -- under the same rule as [`open_with`].
pub fn open_local(path: &str) -> Result<ff::format::context::Input> {
    no_nul(path)?;
    let mut opts = ff::Dictionary::new();
    opts.set("protocol_whitelist", LOCAL_PROTOCOLS);
    Ok(ff::format::input_with_dictionary(&*as_local(path), opts)?)
}

/// As [`open_local`], for one still image: a file whose name has a `%` in
/// it (`a%03d.png`) is that file, not a numbered sequence libavformat's image
/// reader would look for -- and find none of, and refuse.
pub(crate) fn open_still(path: &str) -> Result<ff::format::context::Input> {
    no_nul(path)?;
    let mut opts = ff::Dictionary::new();
    opts.set("protocol_whitelist", LOCAL_PROTOCOLS);
    opts.set("pattern_type", "none");
    Ok(ff::format::input_with_dictionary(&*as_local(path), opts)?)
}

/// A name with a NUL in it cannot be handed to libavformat, and ffmpeg-next
/// unwraps the conversion: it would panic rather than fail.
fn no_nul(name: &str) -> Result<()> {
    if name.contains('\0') {
        bail!("that name has a NUL character in it and cannot be opened");
    }
    Ok(())
}

/// The name libavformat is to be handed for `url`: `file:` in front of a file
/// on disk that it would otherwise read as a protocol.
///
/// libavformat takes whatever stands before the first colon for a protocol
/// wherever that is all letters, digits and `+-.`, so a recording named
/// `12:00.ts` and given relative, as a command line gives it, was opened as
/// the protocol `12` and refused with "Protocol not found". Everything else --
/// an absolute path, a drive letter, a URL this module wrote -- is handed on
/// as it stands.
fn as_local(url: &str) -> std::borrow::Cow<'_, str> {
    if Path::new(url).is_file() {
        if let Ok(name) = CString::new(url) {
            let protocol = unsafe { ff::ffi::avio_find_protocol_name(name.as_ptr()) };
            let file = !protocol.is_null()
                && unsafe { std::ffi::CStr::from_ptr(protocol) }.to_bytes() == b"file";
            // A file whose own name begins `file:` is read as the protocol
            // too, which takes the prefix off and opens a different file.
            if !file || url.starts_with("file:") {
                return format!("file:{url}").into();
            }
        }
    }
    url.into()
}

/// The name to hand the muxer for an output that has passed
/// [`refuse_url_output`]: [`as_local`]'s other half. `13:00.ts` names no
/// protocol anyone has, which is why it passed, and is then opened as one
/// anyway -- "Protocol not found", after the whole cut has been worked out.
///
/// A name that begins `file:` is written under that name too, as every other
/// part of this program -- the check against overwriting the recording, the
/// files written beside the output -- takes it: handed on as it stands, the
/// muxer took the prefix off and wrote `-o file:rec.ts` over `rec.ts`, the
/// recording being read, which the check had passed as a different file.
pub fn as_output(output: &str) -> std::borrow::Cow<'_, str> {
    let named = CString::new(output)
        .map(|name| unsafe { ff::ffi::avio_find_protocol_name(name.as_ptr()) })
        .map_or(true, |p| !p.is_null());
    if (!named && output.contains(':')) || output.starts_with("file:") {
        format!("file:{output}").into()
    } else {
        output.into()
    }
}

/// Refuse an output that is not a file on this machine.
///
/// libavformat opens an output by name, and a name that is a URL is opened
/// as one: `http://host/x.ts` would have the cut sent there. Nothing in this
/// program writes anywhere but a file, and a project or a batch job that
/// says otherwise is not to be taken at its word.
pub fn refuse_url_output(output: &str) -> Result<()> {
    let name = CString::new(output).context("that name cannot be written")?;
    let protocol = unsafe {
        let p = ff::ffi::avio_find_protocol_name(name.as_ptr());
        (!p.is_null()).then(|| std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned())
    };
    match protocol.as_deref() {
        None | Some("file") => Ok(()),
        Some(other) => bail!("{output} names a {other} address; the output has to be a file"),
    }
}

fn open(url: &str, generate_pts: bool) -> Result<Demux> {
    open_with(url, generate_pts, false, None, None)
}

fn open_with(
    url: &str,
    generate_pts: bool,
    all_maps: bool,
    probe: Option<&str>,
    analysis: Option<&str>,
) -> Result<Demux> {
    if let Some((table, under)) = split_restamp(url) {
        return restamped(under, table, generate_pts, all_maps, probe, analysis);
    }
    no_nul(url)?;
    let mut opts = ff::Dictionary::new();
    // Local files and the two ways this program names a part of one, and
    // nothing else -- here and in everything the demuxer opens on its own
    // behalf. A "recording" can be a playlist in disguise: an HLS or concat
    // file named `.ts` has libavformat fetch whatever it lists, over the
    // network if it says so, as soon as a list or a batch opens it.
    opts.set("protocol_whitelist", protocols_for(url));
    if all_maps {
        opts.set("scan_all_pmts", "1");
    }
    if let Some(probe) = probe {
        opts.set("probesize", probe);
    }
    if let Some(analysis) = analysis {
        opts.set("analyzeduration", analysis);
    }
    if generate_pts {
        opts.set("fflags", "+genpts");
    }
    // A broadcast recording -- the one kind of file opened with the deeper
    // probe -- is read through the copy of its head the last open kept. See
    // [`HeadReader`].
    //
    // **`file:` in front of a file too**, which is that file ([`Input::parse`]):
    // opened by the protocol instead, its 32 MiB head was read again at every
    // open, ~70 MB more a run than the same recording named bare.
    if probe == Some(DEEP_PROBE) {
        let local = Some(url)
            .filter(|u| Path::new(u).is_file())
            .or_else(|| url.strip_prefix("file:").filter(|r| Path::new(r).is_file()));
        if let Some(local) = local {
            return open_through_head(Path::new(local), &as_local(url), opts);
        }
    }
    let again = opts.clone();
    let name = as_local(url);
    match input_stoppable(&name, opts) {
        Ok(ictx) if first_packet_hidden(&ictx, &name) => drop(ictx),
        // One so short that every packet of it was hidden is no recording
        // to libavformat at all.
        Err(e) if e != ff::Error::Exit && opens_on_a_stamp(&name) => {}
        opened => {
            let mut ictx = opened?;
            mpeg_layers(&mut ictx);
            return Ok(Demux::plain(ictx));
        }
    }
    Ok(Demux::plain(input_past_the_stamp(&name, again)?))
}

/// How many of a track's frames [`mpeg_layers`] looks at, and the fewest it
/// answers on.
const LAYERS_ASKED: i32 = 16;
const LAYERS_ENOUGH: usize = 4;

/// Name MPEG sound in an MP4 or a QuickTime file by the layer it is in.
///
/// An MP4 has one object type for all three layers, and libavformat calls it
/// MP3 whichever it holds. MP2 -- a DVB recording copied into an `.mp4`, or
/// this program's own cut of one -- was taken for MP3: the cut put Layer III
/// frames at the seams of the Layer II track, 12-24 ms of wrong sound at
/// each, and `--sound-only` refused to write it to an `.mp2`.
///
/// Told by the frames themselves, at the places the sample table gives, and
/// only where they agree: see [`layer_agreed`].
fn mpeg_layers(ictx: &mut ff::format::context::Input) {
    use ff::ffi::AVCodecID as I;
    if !ictx.format().name().split(',').any(|n| n == "mov") {
        return;
    }
    // SAFETY: the context is open and nothing else holds it; its entries are
    // read by an index below their count, and the read position is put back.
    unsafe {
        let ctx = ictx.as_mut_ptr();
        let pb = (*ctx).pb;
        if pb.is_null() {
            return;
        }
        for i in 0..(*ctx).nb_streams as usize {
            let st = *(*ctx).streams.add(i);
            if st.is_null() || (*st).codecpar.is_null() || (*(*st).codecpar).codec_id != I::AV_CODEC_ID_MP3 {
                continue;
            }
            let back = ff::ffi::avio_seek(pb, 0, 1);
            let n = ff::ffi::avformat_index_get_entries_count(st).min(LAYERS_ASKED);
            let mut heads = Vec::new();
            for k in 0..n {
                let e = ff::ffi::avformat_index_get_entry(st, k);
                if e.is_null() || ff::ffi::avio_seek(pb, (*e).pos, 0) < 0 {
                    continue;
                }
                let mut head = [0u8; 4];
                if ff::ffi::avio_read(pb, head.as_mut_ptr(), 4) == 4 {
                    heads.push((head, (*e).size()));
                }
            }
            if back >= 0 {
                ff::ffi::avio_seek(pb, back, 0);
            }
            let par = (*st).codecpar;
            match layer_agreed(&heads) {
                Some(2) => (*par).codec_id = I::AV_CODEC_ID_MP2,
                Some(1) => (*par).codec_id = I::AV_CODEC_ID_MP1,
                _ => continue,
            }
            // As the open of the same track in a transport stream leaves it.
            (*par).format = ff::ffi::AVSampleFormat::AV_SAMPLE_FMT_S16P as i32;
        }
    }
}

/// The layer these frames are in, 1 to 3, by their first four bytes and
/// their sizes: the one three in four of them state, of at least
/// [`LAYERS_ENOUGH`]. A damaged header, or the few Layer III frames an
/// earlier cut left at a seam, does not decide it.
fn layer_agreed(heads: &[([u8; 4], i32)]) -> Option<u8> {
    let layers: Vec<_> = heads.iter().filter_map(|&(h, size)| mpeg_layer(h, size)).collect();
    (1..=3).find(|&l| {
        let of = layers.iter().filter(|&&x| x == l).count();
        of >= LAYERS_ENOUGH && of * 4 >= heads.len() * 3
    })
}

/// The layer an MPEG sound frame's header states, where it is one: the sync,
/// a version, bit rate and sampling rate there are, and a frame no longer
/// than the `size` bytes it was stored in.
fn mpeg_layer(h: [u8; 4], size: i32) -> Option<u8> {
    let (version, layer) = (h[1] >> 3 & 3, 4 - (h[1] >> 1 & 3));
    let (rate, hz) = (usize::from(h[2] >> 4), usize::from(h[2] >> 2 & 3));
    if h[0] != 0xff || h[1] & 0xe0 != 0xe0 || version == 1 || layer == 4 || !(1..15).contains(&rate) || hz == 3 {
        return None;
    }
    let mpeg1 = version == 3;
    #[rustfmt::skip]
    let kbps: [i32; 14] = match (mpeg1, layer) {
        (true, 1) => [32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448],
        (true, 2) => [32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384],
        (true, _) => [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320],
        (false, 1) => [32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256],
        (false, _) => [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
    };
    let hz = [44_100, 48_000, 32_000][hz] >> (3 - i32::from(version)).min(2);
    let bits = kbps[rate - 1] * 1000;
    let long = match layer {
        1 => 12 * bits / hz * 4,
        3 if !mpeg1 => 72 * bits / hz,
        _ => 144 * bits / hz,
    };
    (long <= size).then_some(layer)
}

/// What [`Input::cache_salt`] ends with for a recording that opens on a stamp
/// hiding its first packet.
pub(crate) const PAST_THE_STAMP: &str = " past the first stamp";

/// The most of a recording's head read to see how it opens.
const OPENING_BYTES: usize = 3 * 192 + 5;

/// Whether these bytes open on an arrival stamp that hides its packet from
/// libavformat: a 0x47 in it, the byte a packet opens on.
///
/// **A read from the first byte then starts wrong, and stays so.** The stamps
/// that follow within 2.4 ms hold the same byte in the same place, so every
/// packet up to there was misread -- the tables and the first key picture
/// among them: 55 packets of a Blu-ray clip, whose first three pictures and
/// 0.1 s of sound were in no cut of it, the rest of its first GOP written with
/// nothing to decode it from. One `.m2ts` in 256 opens so.
/// [`crate::index::seek_byte`] is the same for a read that starts elsewhere,
/// and says what the 0x80 is.
fn opens_hidden(head: &[u8]) -> bool {
    let runs = |from: usize, step: usize| {
        head.len() > from && head[from..].iter().step_by(step).all(|&b| b == 0x47)
    };
    runs(4, 192)
        && !runs(0, 188)
        && (head[..4].contains(&0x47) || (head[0] == 0x80 && head.get(12) == Some(&0x47)))
}

/// Puts `pb`, at the start of its stream and not read yet, on the first
/// packet where [`opens_hidden`]; answers the format to open it as, which
/// libavformat is not to look for from there, or null with `pb` at the start
/// again. What is read here is read again out of the buffer.
///
/// # Safety
/// `pb` is open.
unsafe fn past_the_first_stamp(pb: *mut ff::ffi::AVIOContext) -> *const ff::ffi::AVInputFormat {
    let mut head = [0u8; OPENING_BYTES];
    let got = ff::ffi::avio_read(pb, head.as_mut_ptr(), head.len() as c_int).max(0) as usize;
    let hidden = opens_hidden(&head[..got]);
    ff::ffi::avio_seek(pb, if hidden { 4 } else { 0 }, SEEK_SET);
    if hidden { ff::ffi::av_find_input_format(c"mpegts".as_ptr()) } else { ptr::null() }
}

/// Whether the open of `name` as `ictx` met [`opens_hidden`]. Asked only of a
/// stream in packets of 192 bytes: `ictx` is left as it is.
fn first_packet_hidden(ictx: &ff::format::context::Input, name: &str) -> bool {
    if ictx.format().name() != "mpegts" {
        return false;
    }
    let mut size = 0i64;
    // SAFETY: the context is open, and its option is only read.
    let asked = unsafe {
        ff::ffi::av_opt_get_int((*ictx.as_ptr()).priv_data, c"ts_packetsize".as_ptr(), 0, &mut size)
    };
    asked >= 0 && size == 192 && opens_on_a_stamp(name)
}

/// [`opens_hidden`] of the file `name`, read through a reader of its own that
/// takes no more than the look needs.
fn opens_on_a_stamp(name: &str) -> bool {
    let mut head = [0u8; OPENING_BYTES];
    // SAFETY: the reader is closed here, and `head` holds what is asked for.
    unsafe {
        let Ok(mut pb) = reader_on(name, ff::ffi::AVIO_FLAG_DIRECT as c_int, None) else {
            return false;
        };
        let got = ff::ffi::avio_read(pb, head.as_mut_ptr(), head.len() as c_int).max(0) as usize;
        ff::ffi::avio_closep(&mut pb);
        opens_hidden(&head[..got])
    }
}

/// A reader of `name`, under the rule [`open_with`] opens a recording by. The
/// caller's to close.
///
/// # Safety
/// Nothing to keep but that.
unsafe fn reader_on(
    name: &str,
    flags: c_int,
    stop: Option<&ff::ffi::AVIOInterruptCB>,
) -> Result<*mut ff::ffi::AVIOContext, ff::Error> {
    let named = CString::new(name).map_err(|_| ff::Error::InvalidData)?;
    let mut opts: *mut ff::ffi::AVDictionary = ptr::null_mut();
    set(&mut opts, "protocol_whitelist", protocols_for(name));
    let mut pb: *mut ff::ffi::AVIOContext = ptr::null_mut();
    let res = ff::ffi::avio_open2(
        &mut pb,
        named.as_ptr(),
        ff::ffi::AVIO_FLAG_READ as c_int | flags,
        stop.map_or(ptr::null(), |s| s as *const _),
        &mut opts,
    );
    ff::ffi::av_dict_free(&mut opts);
    if res < 0 { Err(ff::Error::from(res)) } else { Ok(pb) }
}

/// [`input_stoppable`] from the first packet on, past its stamp.
fn input_past_the_stamp(path: &str, opts: ff::Dictionary) -> Result<ff::format::context::Input, ff::Error> {
    let name = CString::new(path).map_err(|_| ff::Error::InvalidData)?;
    let watched = STOP_READS.try_with(|s| s.try_borrow().ok().is_some_and(|f| f.is_some())).unwrap_or(false);
    let stop = ff::ffi::AVIOInterruptCB {
        callback: if watched { Some(open_interrupted) } else { None },
        opaque: ptr::null_mut(),
    };
    let failed = |e: ff::Error| {
        if watched && asked_to_stop() {
            READS_STOPPED.with(|s| s.set(true));
            read_cut();
            return ff::Error::Exit;
        }
        e
    };
    // SAFETY: what is opened here is closed on every way out, by the context
    // once it is its own.
    unsafe {
        let opening = Opening::new();
        let mut pb = reader_on(path, 0, Some(&stop)).map_err(failed)?;
        let mut ps = ff::ffi::avformat_alloc_context();
        if ps.is_null() {
            ff::ffi::avio_closep(&mut pb);
            return Err(ff::Error::Other { errno: ff::util::error::ENOMEM });
        }
        let format = past_the_first_stamp(pb);
        (*ps).interrupt_callback = stop;
        (*ps).pb = pb;
        let mut opts = opts.disown();
        let res = ff::ffi::avformat_open_input(&mut ps, name.as_ptr(), format, &mut opts);
        ff::Dictionary::own(opts);
        if res < 0 {
            // libavformat has freed the context and left the i/o alone.
            ff::ffi::avio_closep(&mut pb);
            return Err(failed(ff::Error::from(res)));
        }
        // The context's own from here on, to close with it.
        (*ps).flags &= !(ff::ffi::AVFMT_FLAG_CUSTOM_IO as c_int);
        let res = ff::ffi::avformat_find_stream_info(ps, ptr::null_mut());
        drop(opening);
        if res < 0 || (watched && asked_to_stop()) {
            ff::ffi::avformat_close_input(&mut ps);
            return Err(failed(ff::Error::from(res)));
        }
        Ok(ff::format::context::Input::wrap(ps))
    }
}

/// What libavformat asks while it opens a file on a thread that
/// [`stop_reads_when`] watches. See [`input_stoppable`].
///
/// **Only while the open is going on.** The callback stays with the context
/// -- and with the file's own reader, which took a copy of it -- for as long
/// as the recording is open, so every read after the open asked it too, and
/// a stop that came during a pass's reading ended the read there as an
/// error, sixty-four of them in a row, before [`Packets`] had asked for
/// itself: the pass said "stopped at an error the recording kept giving",
/// [`reads_failed`] said yes and [`reads_stopped`] no, and the editor's
/// detection closed with half an answer as though a share had gone away.
/// After the open a stop is [`Packets`]' to see, as it was before the open
/// was stoppable. See [`Opening`].
unsafe extern "C" fn open_interrupted(_: *mut c_void) -> c_int {
    if OPENING.try_with(|o| o.get()).unwrap_or(0) == 0 {
        return 0;
    }
    let stop = STOP_READS
        .try_with(|s| s.try_borrow().ok().is_some_and(|f| f.as_ref().is_some_and(|f| f())))
        .unwrap_or(false);
    c_int::from(stop)
}

thread_local! {
    /// How many opens this thread is inside. See [`open_interrupted`].
    static OPENING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Held while a stoppable open runs: [`open_interrupted`] answers only then.
struct Opening(());

impl Opening {
    fn new() -> Opening {
        OPENING.with(|o| o.set(o.get().saturating_add(1)));
        Opening(())
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        OPENING.with(|o| o.set(o.get().saturating_sub(1)));
    }
}

/// `input_with_dictionary`, stopped where [`stop_reads_when`] says so.
///
/// **The open is a read too, and it can be a long one.** Where the pictures
/// begin far in, the open that looks for them ([`pictures_undescribed`]) reads
/// up to [`LATE_PROBE`] -- 132 MB on a recording whose first key picture is
/// 120 MB in -- and none of it went through [`Packets`], where a stop is
/// asked: closing 分割 on such a row read all of it twice (the container's
/// table, then the walk) before the walk could see the stop. Asked here
/// through libavformat's own interrupt, which every read of the open passes;
/// an open stopped part way is no open at all, and is said to have been
/// stopped as a read is.
///
/// Only on a thread that is watched. Every other open -- the whole of the
/// command line -- is libavformat's own, exactly as before.
fn input_stoppable(path: &str, opts: ff::Dictionary) -> Result<ff::format::context::Input, ff::Error> {
    let watched = STOP_READS.try_with(|s| s.try_borrow().ok().is_some_and(|f| f.is_some())).unwrap_or(false);
    if !watched {
        return ff::format::input_with_dictionary(path, opts);
    }
    let name = CString::new(path).map_err(|_| ff::Error::InvalidData)?;
    let stopped = || {
        READS_STOPPED.with(|s| s.set(true));
        read_cut();
        ff::Error::Exit
    };
    unsafe {
        let mut ps = ff::ffi::avformat_alloc_context();
        if ps.is_null() {
            return Err(ff::Error::Other { errno: ff::util::error::ENOMEM });
        }
        (*ps).interrupt_callback = ff::ffi::AVIOInterruptCB {
            callback: Some(open_interrupted),
            opaque: ptr::null_mut(),
        };
        let opening = Opening::new();
        let mut opts = opts.disown();
        let res = ff::ffi::avformat_open_input(&mut ps, name.as_ptr(), ptr::null_mut(), &mut opts);
        ff::Dictionary::own(opts);
        if res < 0 {
            // libavformat has freed the context.
            return Err(if asked_to_stop() { stopped() } else { ff::Error::from(res) });
        }
        let res = ff::ffi::avformat_find_stream_info(ps, ptr::null_mut());
        drop(opening);
        if res < 0 || asked_to_stop() {
            ff::ffi::avformat_close_input(&mut ps);
            return Err(if asked_to_stop() { stopped() } else { ff::Error::from(res) });
        }
        Ok(ff::format::context::Input::wrap(ps))
    }
}

/// The seams in a recording, timed on the clock the demuxer will report.
/// Empty for everything that is one run of time, which is every recording but
/// a recorder's clip written in several stretches.
///
/// Read back out of the name rather than off the disc a second time: the
/// table travelled there when the recording was parsed, and this is the one
/// place downstream that needs it. See [`crate::restamp::Restamp::seams`].
pub fn joins(input: &Input) -> Vec<crate::restamp::Seam> {
    split_restamp(&input.url).map_or_else(Vec::new, |(table, _)| table.seams())
}

/// Split a `restamp:` URL into the table and the URL it wraps. `None` for
/// every other URL, which is nearly all of them.
fn split_restamp(url: &str) -> Option<(Restamp, &str)> {
    let rest = url.strip_prefix(RESTAMP)?;
    let (table, under) = rest.split_once(UNDER)?;
    Some((Restamp::decode(table)?, under))
}

/// An open demuxer, and whatever had to be built to open it.
///
/// A recording is nearly always opened straight off a URL, and then this is
/// libavformat's own context and nothing else. A recorder's clip whose
/// clocks are being put back together needs a reader of this program's own
/// in front of it -- see [`Bridge`] -- and that reader has to live exactly as
/// long as the demuxer reading through it. Holding both here is what says so.
///
/// It stands in for the context everywhere one was used before, because it
/// hands out the context on demand.
pub struct Demux {
    ictx: std::mem::ManuallyDrop<ff::format::context::Input>,
    /// The reader underneath, when there is one. libavformat is told the i/o
    /// is not its own -- `AVFMT_FLAG_CUSTOM_IO` -- so closing the context
    /// leaves this alone and it is freed here, with what frees the reader's
    /// own state (a [`Bridge`] or a [`HeadReader`]).
    io: Option<ReaderIo>,
}

/// A reader libavformat reads through, and what frees its state.
type ReaderIo = (*mut ff::ffi::AVIOContext, unsafe fn(*mut c_void));

/// Free a reader's state that was handed to libavformat as a `Box<T>`'s raw
/// pointer. See [`Demux`]'s `io`.
unsafe fn free_reader<T>(opaque: *mut c_void) {
    if !opaque.is_null() {
        drop(Box::from_raw(opaque as *mut T));
    }
}

// The context is `Send` and so is everything hung off it here: the reader is
// reached only through the context, which is only ever used from one thread
// at a time.
unsafe impl Send for Demux {}

impl Demux {
    fn plain(ictx: ff::format::context::Input) -> Demux {
        Demux {
            ictx: std::mem::ManuallyDrop::new(ictx),
            io: None,
        }
    }
}

impl Deref for Demux {
    type Target = ff::format::context::Input;
    fn deref(&self) -> &Self::Target {
        &self.ictx
    }
}

impl DerefMut for Demux {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.ictx
    }
}

impl Drop for Demux {
    fn drop(&mut self) {
        // The context goes first: it may still read while it is being closed,
        // and what it would read through is freed below.
        unsafe { std::mem::ManuallyDrop::drop(&mut self.ictx) };
        let Some((pb, free)) = self.io.take() else { return };
        unsafe {
            // The buffer is freed as it stands rather than as it was handed
            // over, because libavformat is free to have grown it.
            let reader = (*pb).opaque;
            ff::ffi::av_freep(std::ptr::addr_of_mut!((*pb).buffer) as *mut c_void);
            let mut pb = pb;
            ff::ffi::avio_context_free(&mut pb);
            free(reader);
        }
    }
}

/// How much of the stream this program's own reader hands over at a time.
/// A multiple of a source packet, so that a read that starts on one ends on
/// one and the next begins where a packet does.
const BRIDGE_BUFFER: usize = crate::restamp::SOURCE_PACKET * 256;

/// The reader that sits between libavformat and the bytes, correcting the
/// times as they go past.
///
/// It reads through an ordinary libavformat i/o context of its own, so the
/// `subfile` and `concat` protocols keep doing what they do and this has no
/// opinion about where the bytes are. What it adds is alignment -- a
/// correction is applied to whole source packets, and libavformat asks for
/// whatever it likes -- and the correction itself.
struct Bridge {
    under: *mut ff::ffi::AVIOContext,
    table: Restamp,
    /// Whole packets, read and corrected before any of them is handed over.
    scratch: Vec<u8>,
    /// For each piece of a table found by reading the stream, once a read
    /// has come near its start: what at its head only continues a unit of
    /// the recording before. See [`crate::restamp::Leads`].
    leads: Vec<Option<crate::restamp::Leads>>,
    /// What the leads found here are kept under for every other open of the
    /// same file in this process ([`LEADS_KEPT`]); `None` where what is
    /// underneath is not a file of its own.
    kept_as: Option<LeadsKey>,
}

/// A file, by its name, size and time, and the table it is read through.
type LeadsKey = (String, u64, Option<std::time::SystemTime>, String);

/// The leads of each join every [`Bridge`] of this process has read, with
/// the piece they belong to: a cut opens the same joined file half a dozen
/// times, and each open read the same 7 MB again near every join.
static LEADS_KEPT: std::sync::Mutex<Vec<(LeadsKey, usize, crate::restamp::Leads)>> =
    std::sync::Mutex::new(Vec::new());

/// How many joins' leads [`LEADS_KEPT`] holds: a few files' worth.
const LEADS_KEPT_MAX: usize = 256;

/// [`Bridge::kept_as`] for `under` read through `table`.
fn leads_key(under: &str, table: &Restamp) -> Option<LeadsKey> {
    let meta = std::fs::metadata(under).ok().filter(|m| m.is_file())?;
    Some((under.to_string(), meta.len(), meta.modified().ok(), table.encode()))
}

/// libavformat's two flags for a seek that is not a seek: one asks how long
/// the stream is, the other insists on moving even where moving is dear.
const AVSEEK_SIZE: c_int = 0x10000;
const AVSEEK_FORCE: c_int = 0x20000;

/// Seek from where the reader stands, and seek from the start.
const SEEK_CUR: c_int = 1;
const SEEK_SET: c_int = 0;

impl Bridge {
    fn read(&mut self, out: *mut u8, size: c_int) -> c_int {
        let size = size.max(0) as usize;
        // Where the reader underneath stands. `avio_tell` is a header's
        // one-liner rather than a function to call, so it is written out.
        let at = unsafe { ff::ffi::avio_seek(self.under, 0, SEEK_CUR) };
        if at < 0 || size == 0 {
            return ff::ffi::AVERROR_EOF;
        }
        let packet = self.table.packet();
        // Where the packet this read starts inside begins, and how much of
        // it has already gone by.
        let past = at as usize % packet;
        let want = (past + size).div_ceil(packet) * packet;
        if self.scratch.len() < want {
            self.scratch.resize(want, 0);
        }
        if past != 0 {
            unsafe { ff::ffi::avio_seek(self.under, at - past as i64, SEEK_SET) };
        }
        let mut got = 0usize;
        let mut failed = None;
        while got < want {
            let n = unsafe {
                ff::ffi::avio_read(
                    self.under,
                    self.scratch[got..].as_mut_ptr(),
                    (want - got) as c_int,
                )
            };
            if n <= 0 {
                if n < 0 && n != ff::ffi::AVERROR_EOF {
                    failed = Some(n);
                }
                break;
            }
            got += n as usize;
        }
        // A read that failed is handed up as the failure it is, not as the
        // end of the stream: said as the end, a share that went away part way
        // through a recorder's clip was a clip that ended there -- the cut
        // stopped short and said it had succeeded, and the walk's half was
        // kept as the clip's index under an image that never changes.
        // Whatever was read before the failure is handed over first; the
        // next read meets the failure again.
        if got <= past {
            return failed.unwrap_or(ff::ffi::AVERROR_EOF);
        }
        self.table.apply(at as u64 - past as u64, &mut self.scratch[..got]);
        if self.table.found() {
            self.cut_leads(at as u64 - past as u64, got);
        }
        let mut n = (got - past).min(size);
        // Whole packets wherever there are any, so that the next read starts
        // where a packet does and nothing has to be read twice.
        if n >= packet {
            n -= n % packet;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(self.scratch[past..].as_ptr(), out, n);
            ff::ffi::avio_seek(self.under, at + n as i64, SEEK_SET);
        }
        n as c_int
    }

    /// Leave out, in the `got` bytes of scratch read from `from`, the half
    /// units on either side of a join of recordings. Only a table found by
    /// reading the stream: the stretches of a recorder's clip run on from
    /// one another unit by unit. See [`crate::restamp::Leads`].
    fn cut_leads(&mut self, from: u64, got: usize) {
        use crate::restamp::{Leads, LEAD_SCAN, LEAD_SETTLED, TAIL_SCAN};
        let packet = self.table.packet();
        let to = from + got as u64;
        for i in 1..self.table.pieces().len() {
            let start = self.table.pieces()[i].at;
            // No further back than the piece before begins: a piece shorter
            // than TAIL_SCAN is not to be read as part of the one before it.
            let back = (start - self.table.pieces()[i - 1].at).min(TAIL_SCAN as u64 / packet as u64 * packet as u64);
            if start - back >= to || start + LEAD_SCAN as u64 <= from {
                continue;
            }
            if self.leads.len() <= i {
                self.leads.resize(i + 1, None);
            }
            if self.leads[i].is_none() {
                if let Some(key) = &self.kept_as {
                    let kept = LEADS_KEPT.lock().unwrap_or_else(|e| e.into_inner());
                    self.leads[i] = kept.iter().find(|k| k.0 == *key && k.1 == i).map(|k| k.2.clone());
                }
            }
            if self.leads[i].is_none() {
                // A read that failed is asked again next time rather than
                // taken for a join with nothing to leave out.
                let mut ahead = LEAD_SETTLED;
                let found = loop {
                    let Some(near) = self.read_at(start - back, back as usize + ahead) else {
                        break None;
                    };
                    let split = (back as usize).min(near.len());
                    let leads = Leads::read(start, &near[..split], &near[split..], packet);
                    // The end of the file settles it as well as a unit does.
                    if !leads.waiting || near.len() < back as usize + ahead || ahead >= LEAD_SCAN {
                        break Some(leads);
                    }
                    ahead = (ahead * 4).min(LEAD_SCAN);
                };
                let Some(found) = found else { continue };
                if let Some(key) = &self.kept_as {
                    let mut kept = LEADS_KEPT.lock().unwrap_or_else(|e| e.into_inner());
                    if !kept.iter().any(|k| k.0 == *key && k.1 == i) {
                        if kept.len() >= LEADS_KEPT_MAX {
                            kept.remove(0);
                        }
                        kept.push((key.clone(), i, found.clone()));
                    }
                }
                self.leads[i] = Some(found);
            }
            if let Some(leads) = &self.leads[i] {
                leads.cut(from, &mut self.scratch[..got], packet);
            }
        }
    }

    /// Up to `len` bytes from `at` of what is underneath, uncorrected;
    /// `None` where the read failed rather than ended. Leaves the reader
    /// underneath wherever it stopped: [`Bridge::read`] puts it back.
    fn read_at(&mut self, at: u64, len: usize) -> Option<Vec<u8>> {
        if unsafe { ff::ffi::avio_seek(self.under, at as i64, SEEK_SET) } < 0 {
            return None;
        }
        let mut buf = vec![0u8; len];
        let mut n = 0usize;
        while n < len {
            let r = unsafe { ff::ffi::avio_read(self.under, buf[n..].as_mut_ptr(), (len - n) as c_int) };
            if r <= 0 {
                if r < 0 && r != ff::ffi::AVERROR_EOF {
                    return None;
                }
                break;
            }
            n += r as usize;
        }
        buf.truncate(n);
        Some(buf)
    }

    fn seek(&mut self, to: i64, whence: c_int) -> i64 {
        if whence & AVSEEK_SIZE != 0 {
            return unsafe { ff::ffi::avio_size(self.under) };
        }
        unsafe { ff::ffi::avio_seek(self.under, to, whence & !AVSEEK_FORCE) }
    }
}

impl Drop for Bridge {
    /// The reader underneath is this one's to close, and closing it is what
    /// gives the file handle back.
    fn drop(&mut self) {
        unsafe { ff::ffi::avio_closep(&mut self.under) };
    }
}

unsafe extern "C" fn bridge_read(opaque: *mut c_void, out: *mut u8, size: c_int) -> c_int {
    (*(opaque as *mut Bridge)).read(out, size)
}

unsafe extern "C" fn bridge_seek(opaque: *mut c_void, to: i64, whence: c_int) -> i64 {
    (*(opaque as *mut Bridge)).seek(to, whence)
}

/// Open `under` with the clocks in it corrected as it is read.
///
/// The same three questions the ordinary path answers are answered here --
/// whether to invent presentation times, whether to read every program map,
/// how far to probe -- because the caller has already asked them of a first
/// open and is asking for a second.
fn restamped(
    under: &str,
    table: Restamp,
    generate_pts: bool,
    all_maps: bool,
    probe: Option<&str>,
    analysis: Option<&str>,
) -> Result<Demux> {
    unsafe {
        let mut below: *mut ff::ffi::AVIOContext = ptr::null_mut();
        let name = CString::new(&*as_local(under)).context("that name cannot be opened")?;
        let mut opts: *mut ff::ffi::AVDictionary = ptr::null_mut();
        set(&mut opts, "protocol_whitelist", LOCAL_PROTOCOLS);
        let err = ff::ffi::avio_open2(
            &mut below,
            name.as_ptr(),
            ff::ffi::AVIO_FLAG_READ as c_int,
            ptr::null(),
            &mut opts,
        );
        ff::ffi::av_dict_free(&mut opts);
        if err < 0 {
            bail!("cannot open {under}: {}", ff::Error::from(err));
        }

        let buffer = ff::ffi::av_malloc(BRIDGE_BUFFER) as *mut u8;
        let kept_as = if table.found() { leads_key(under, &table) } else { None };
        let bridge = Box::into_raw(Box::new(Bridge {
            under: below,
            table,
            scratch: Vec::new(),
            leads: Vec::new(),
            kept_as,
        }));
        let pb = ff::ffi::avio_alloc_context(
            buffer,
            BRIDGE_BUFFER as c_int,
            0,
            bridge as *mut c_void,
            Some(bridge_read),
            None,
            Some(bridge_seek),
        );

        let mut ctx = ff::ffi::avformat_alloc_context();
        (*ctx).pb = pb;
        (*ctx).flags |= ff::ffi::AVFMT_FLAG_CUSTOM_IO as c_int;
        let mut opts: *mut ff::ffi::AVDictionary = ptr::null_mut();
        set(&mut opts, "protocol_whitelist", LOCAL_PROTOCOLS);
        if all_maps {
            set(&mut opts, "scan_all_pmts", "1");
        }
        if let Some(probe) = probe {
            set(&mut opts, "probesize", probe);
        }
        if let Some(analysis) = analysis {
            set(&mut opts, "analyzeduration", analysis);
        }
        if generate_pts {
            set(&mut opts, "fflags", "+genpts");
        }
        let err = ff::ffi::avformat_open_input(&mut ctx, ptr::null(), past_the_first_stamp(pb), &mut opts);
        ff::ffi::av_dict_free(&mut opts);
        if err < 0 {
            // `avformat_open_input` has freed the context and left the i/o
            // alone, so what this module made is what this module takes back.
            ff::ffi::av_freep(std::ptr::addr_of_mut!((*pb).buffer) as *mut c_void);
            let mut pb = pb;
            ff::ffi::avio_context_free(&mut pb);
            drop(Box::from_raw(bridge));
            bail!("cannot open {under}: {}", ff::Error::from(err));
        }
        let demux = Demux {
            ictx: std::mem::ManuallyDrop::new(ff::format::context::Input::wrap(ctx)),
            io: Some((pb, free_reader::<Bridge>)),
        };
        let err = ff::ffi::avformat_find_stream_info(ctx, ptr::null_mut());
        if err < 0 {
            bail!("cannot read {under}: {}", ff::Error::from(err));
        }
        Ok(demux)
    }
}

/// One option, said the way libavformat wants to hear it.
unsafe fn set(opts: *mut *mut ff::ffi::AVDictionary, key: &str, value: &str) {
    let (Ok(key), Ok(value)) = (CString::new(key), CString::new(value)) else {
        return;
    };
    ff::ffi::av_dict_set(opts, key.as_ptr(), value.as_ptr(), 0);
}

/// How much of the head of a broadcast recording is kept in memory once read,
/// for the next open of the same file. See [`HeadReader`].
const HEAD_HELD: u64 = 48 << 20;

/// The pieces it is kept in: read whole, kept whole.
const HEAD_BLOCK: usize = 1 << 20;

/// How many recordings' heads are kept: the one being cut, and one more for
/// a join or a list that goes back and forth between two.
const HEADS_KEPT: usize = 2;

/// The head of one recording as it is now, as far as the opens have read it.
struct Head {
    path: PathBuf,
    identity: (u64, u128),
    blocks: std::sync::Mutex<Vec<Option<std::sync::Arc<[u8]>>>>,
}

/// The heads of the recordings opened last, newest at the end.
static HEADS: std::sync::Mutex<Vec<std::sync::Arc<Head>>> = std::sync::Mutex::new(Vec::new());

/// The head of `path` as it is now, kept or new.
fn kept_head(path: &Path, identity: (u64, u128)) -> std::sync::Arc<Head> {
    let mut heads = HEADS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(at) = heads.iter().position(|h| h.path == path && h.identity == identity) {
        let head = heads.remove(at);
        heads.push(head.clone());
        return head;
    }
    // A file that changed is a different head: the one kept for it goes.
    heads.retain(|h| h.path != path);
    if heads.len() >= HEADS_KEPT {
        heads.remove(0);
    }
    let head = std::sync::Arc::new(Head {
        path: path.to_path_buf(),
        identity,
        blocks: std::sync::Mutex::new(vec![None; (HEAD_HELD as usize).div_ceil(HEAD_BLOCK)]),
    });
    heads.push(head.clone());
    head
}

/// A broadcast recording read through a copy of its head kept in memory.
///
/// **Every open of a broadcast recording reads 35 to 46 MB before it hands
/// over a packet**, and a cut opens its recording again some seven times a
/// range -- to look for the pictures around a range's ends, to look back for
/// a caption line already up, for each copied and re-encoded stretch -- so
/// half a gigabyte a range went past on a 30-minute recording before anything
/// useful was read. The reason is the deeper probe ([`DEEP_PROBE`]): the
/// data broadcast's stream is one libavformat cannot name, and it holds back
/// every packet behind its first one until either it is named or the probe's
/// bytes are spent, which they always are. Spending fewer of them would
/// change what the open finds (streams announced late, the sound's rate), so
/// the open reads what it read before, and only the second and later ones
/// read it out of memory.
///
/// The bytes handed over are the file's own, from the same places, so the
/// demuxer sees the same stream and every output is the same. Kept while
/// the file keeps its size and time (as [`first_answers`] is), and only in
/// whole blocks: a recording still being written is a new head on every
/// open, and a block the end of the file cut short is read again.
struct HeadReader {
    file: File,
    head: std::sync::Arc<Head>,
    at: u64,
    /// Whether the open was made on a thread that [`stop_reads_when`]
    /// watches, where a read is to be stopped as the file protocol's is.
    watched: bool,
    /// The first block this reader found the file could not fill. Not
    /// loaded again by it, nor any after it: read straight off the file.
    /// Asked for again on every read, the last block of a recording shorter
    /// than the head -- a 47 MB clip -- was read from its start to the end
    /// of the file for each 32 KiB libavformat took out of it, some thirty
    /// times over, on every open.
    short: Option<usize>,
}

impl HeadReader {
    fn read(&mut self, out: *mut u8, size: c_int) -> c_int {
        if self.watched && unsafe { open_interrupted(ptr::null_mut()) } != 0 {
            return c_int::from(ff::Error::Exit);
        }
        let size = size.max(0) as usize;
        if size == 0 {
            return ff::ffi::AVERROR_EOF;
        }
        let out = unsafe { std::slice::from_raw_parts_mut(out, size) };
        if self.at < HEAD_HELD {
            let n = self.at as usize / HEAD_BLOCK;
            let kept = self.head.blocks.lock().unwrap_or_else(|e| e.into_inner())[n].clone();
            let block = match kept {
                Some(block) => Some(block),
                None if self.short.is_some_and(|s| n >= s) => None,
                None => {
                    let block = self.load(n);
                    if block.is_none() {
                        self.short = Some(n);
                    }
                    block
                }
            };
            if let Some(block) = block {
                let from = self.at as usize - n * HEAD_BLOCK;
                let take = size.min(HEAD_BLOCK - from);
                out[..take].copy_from_slice(&block[from..from + take]);
                self.at += take as u64;
                return take as c_int;
            }
        }
        self.direct(out)
    }

    /// Block `n` of the head, read and kept, or `None` where the file does
    /// not hold all of it (or could not be read: the plain read below meets
    /// the failure and says it).
    fn load(&self, n: usize) -> Option<std::sync::Arc<[u8]>> {
        let mut block = vec![0u8; HEAD_BLOCK];
        let mut got = 0;
        while got < HEAD_BLOCK {
            match read_at(&self.file, &mut block[got..], (n * HEAD_BLOCK + got) as u64) {
                Ok(0) => return None,
                Ok(k) => got += k,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
        let block: std::sync::Arc<[u8]> = block.into();
        let mut blocks = self.head.blocks.lock().unwrap_or_else(|e| e.into_inner());
        Some(blocks[n].get_or_insert(block).clone())
    }

    fn direct(&mut self, out: &mut [u8]) -> c_int {
        loop {
            match read_at(&self.file, out, self.at) {
                Ok(0) => return ff::ffi::AVERROR_EOF,
                Ok(k) => {
                    self.at += k as u64;
                    return k as c_int;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                // As an errno where there is one; EIO otherwise.
                Err(e) => return -(if cfg!(unix) { e.raw_os_error().unwrap_or(5) } else { 5 }),
            }
        }
    }

    fn seek(&mut self, to: i64, whence: c_int) -> i64 {
        let size = || self.file.metadata().map(|m| m.len() as i64).unwrap_or(-5);
        if whence & AVSEEK_SIZE != 0 {
            return size();
        }
        const SEEK_END: c_int = 2;
        let at = match whence & !AVSEEK_FORCE {
            SEEK_SET => Some(to),
            SEEK_CUR => (self.at as i64).checked_add(to),
            SEEK_END => size().checked_add(to),
            _ => None,
        };
        match at {
            Some(at) if at >= 0 => {
                self.at = at as u64;
                at
            }
            _ => -22,
        }
    }
}

/// A read at a place in the file, leaving no position behind that matters.
fn read_at(file: &File, buf: &mut [u8], at: u64) -> std::io::Result<usize> {
    #[cfg(unix)]
    {
        std::os::unix::fs::FileExt::read_at(file, buf, at)
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::FileExt::seek_read(file, buf, at)
    }
}

unsafe extern "C" fn kept_head_read(opaque: *mut c_void, out: *mut u8, size: c_int) -> c_int {
    (*(opaque as *mut HeadReader)).read(out, size)
}

unsafe extern "C" fn kept_head_seek(opaque: *mut c_void, to: i64, whence: c_int) -> i64 {
    (*(opaque as *mut HeadReader)).seek(to, whence)
}

/// The buffer libavformat's own file reader is given, so that it asks for
/// what it asked for before.
const HEAD_BUFFER: usize = 32768;

/// Open `path` -- a broadcast recording, opened with the deeper probe -- as
/// [`input_stoppable`] opens it, but reading through a [`HeadReader`]. `name`
/// is what libavformat is told the file is called, as before.
fn open_through_head(path: &Path, name: &str, opts: ff::Dictionary) -> Result<Demux> {
    let identity = file_identity(&path.to_string_lossy());
    let file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let watched = STOP_READS.try_with(|s| s.try_borrow().ok().is_some_and(|f| f.is_some())).unwrap_or(false);
    let reader = Box::into_raw(Box::new(HeadReader {
        file,
        head: kept_head(path, identity),
        at: 0,
        watched,
        short: None,
    }));
    let name = CString::new(name).context("that name cannot be opened")?;
    let stopped = || {
        READS_STOPPED.with(|s| s.set(true));
        read_cut();
        anyhow::Error::from(ff::Error::Exit)
    };
    unsafe {
        let buffer = ff::ffi::av_malloc(HEAD_BUFFER) as *mut u8;
        let pb = ff::ffi::avio_alloc_context(
            buffer,
            HEAD_BUFFER as c_int,
            0,
            reader as *mut c_void,
            Some(kept_head_read),
            None,
            Some(kept_head_seek),
        );
        let mut ps = ff::ffi::avformat_alloc_context();
        if buffer.is_null() || pb.is_null() || ps.is_null() {
            bail!("out of memory opening {}", path.display());
        }
        (*ps).pb = pb;
        (*ps).flags |= ff::ffi::AVFMT_FLAG_CUSTOM_IO as c_int;
        if watched {
            (*ps).interrupt_callback = ff::ffi::AVIOInterruptCB {
                callback: Some(open_interrupted),
                opaque: ptr::null_mut(),
            };
        }
        let opening = Opening::new();
        let mut opts = opts.disown();
        let format = past_the_first_stamp(pb);
        let res = ff::ffi::avformat_open_input(&mut ps, name.as_ptr(), format, &mut opts);
        ff::Dictionary::own(opts);
        if res < 0 {
            // libavformat has freed the context and left the i/o alone.
            ff::ffi::av_freep(std::ptr::addr_of_mut!((*pb).buffer) as *mut c_void);
            let mut pb = pb;
            ff::ffi::avio_context_free(&mut pb);
            free_reader::<HeadReader>(reader as *mut c_void);
            if watched && asked_to_stop() {
                return Err(stopped());
            }
            return Err(ff::Error::from(res).into());
        }
        let demux = Demux {
            ictx: std::mem::ManuallyDrop::new(ff::format::context::Input::wrap(ps)),
            io: Some((pb, free_reader::<HeadReader>)),
        };
        let res = ff::ffi::avformat_find_stream_info(ps, ptr::null_mut());
        drop(opening);
        if res < 0 || (watched && asked_to_stop()) {
            return Err(if watched && asked_to_stop() { stopped() } else { ff::Error::from(res).into() });
        }
        Ok(demux)
    }
}

/// Split a DVD title's name into the stream it plays and the sectors of it.
///
/// `…/VTS_01_1.VOB@0-2082359` becomes the path and the pair. Anything else --
/// including a real file whose name happens to hold an `@` -- comes back
/// `None`, because the suffix only counts on a name that ends in a `.VOB`
/// with two sector numbers behind it.
fn split_at_sectors(spec: &str) -> Option<(&str, u64, u64)> {
    let (base, range) = spec.rsplit_once('@')?;
    if !base.to_ascii_uppercase().ends_with(".VOB") {
        return None;
    }
    let (first, last) = range.split_once('-')?;
    let (first, last): (u64, u64) = (first.parse().ok()?, last.parse().ok()?);
    // A number too large to be a byte offset is no sector of any disc, and
    // multiplied out it would overflow.
    last.checked_add(1)?.checked_mul(SECTOR)?;
    (first <= last).then_some((base, first, last))
}

/// The clip a name plays a stretch of, and which source packets those are.
///
/// `None` for every other name, the bare clip included: a clip whose clock
/// never restarts is played whole and named whole.
pub fn clip_window(spec: &str) -> Option<(&str, u64, u64)> {
    let (base, range) = spec.rsplit_once('@')?;
    if !base.to_ascii_uppercase().ends_with(".M2TS") {
        return None;
    }
    let (first, last) = range.split_once('-')?;
    let (first, last): (u64, u64) = (first.parse().ok()?, last.parse().ok()?);
    last.checked_add(1)?.checked_mul(SOURCE_PACKET)?;
    (first <= last).then_some((base, first, last))
}

/// One sequence of a clip: the bytes its source packets occupy.
///
/// The clip is parsed first and the stretch taken out of the answer, so that
/// a clip inside an image and a clip beside one are the same case here --
/// the first arrives as a range of the image and the second as a whole file,
/// and a stretch of either is a range of one file.
fn clip_sequence(spec: &str, base: &str, first: u64, last: u64) -> Result<Input> {
    let clip = Input::parse(base)?;
    if !clip.parts.is_empty() {
        bail!("{spec}: a clip written in pieces cannot be played a sequence at a time");
    }
    let whole = match clip.range {
        Some(r) => r.len,
        None => std::fs::metadata(&clip.file)
            .with_context(|| format!("cannot measure {}", clip.file.display()))?
            .len(),
    };
    let at = clip.range.map_or(0, |r| r.at);
    let want = Range {
        at: first * SOURCE_PACKET,
        len: (last + 1 - first) * SOURCE_PACKET,
    };
    let range = clamp(want, whole)
        .ok_or_else(|| anyhow!("{spec}: those packets are not in this clip"))?;
    let url = format!(
        "subfile,,start,{},end,{},,:file:{}",
        at + range.at,
        at + range.at + range.len,
        clip.file.to_string_lossy()
    );
    Ok(Input {
        spec: spec.to_string(),
        url,
        file: clip.file,
        range: Some(Range {
            at: at + range.at,
            len: range.len,
        }),
        parts: Vec::new(),
        looked: None,
    })
}

/// Where a DVD title's bytes are, and how to hand them to a demuxer.
///
/// The name points at the first of the pieces the title set's stream is
/// written in; the rest are its numbered siblings, and the sectors are
/// counted across all of them together. So the pieces are found first and the
/// range is taken out of the whole.
fn dvd_title(spec: &str, base: &str, first: u64, last: u64) -> Result<Input> {
    let want = Range {
        at: first * SECTOR,
        len: (last + 1 - first) * SECTOR,
    };
    let path = Path::new(base);
    match split_at_image(path) {
        // Inside an image the pieces are laid down end to end, so the title
        // is one range of the image and the demuxer never learns there was a
        // filesystem, let alone nine files.
        Some((image, inside)) => {
            let img = udf::Image::open(&image)?;
            let (at, whole) = vobs_in_image(&img, &inside, &image)?;
            let range = clamp(want, whole)
                .ok_or_else(|| anyhow!("{spec}: those sectors are not on this disc"))?;
            let url = format!(
                "subfile,,start,{},end,{},,:file:{}",
                at + range.at,
                at + range.at + range.len,
                image.to_string_lossy()
            );
            Ok(Input {
                spec: spec.to_string(),
                url,
                file: image,
                range: Some(Range {
                    at: at + range.at,
                    len: range.len,
                }),
                parts: Vec::new(),
                looked: None,
            })
        }
        // On a folder they are nine files, and putting them back together is
        // libavformat's `concat`.
        None => {
            let parts = vobs_beside(path)?;
            let whole: u64 = parts.iter().map(|(_, len)| len).sum();
            let range = clamp(want, whole)
                .ok_or_else(|| anyhow!("{spec}: those sectors are not on this disc"))?;
            // Each piece as [`as_local`] spells it: `concat` opens every one
            // as a URL of its own, and a folder given relative whose first
            // name holds a colon (`12:00/VIDEO_TS/...`) was the protocol `12`.
            let joined: Vec<String> = parts
                .iter()
                .map(|(p, _)| as_local(&p.to_string_lossy()).into_owned())
                .collect();
            // `concat` splits its list on '|' and has no escape for one, so a
            // folder whose path holds one ("a|b/VIDEO_TS") is handed over as
            // a list of lines instead: `concatf` reading it from a `data:`
            // URL. See [`protocols_for`].
            let concat = if joined.iter().any(|p| p.contains('|')) {
                if joined.iter().any(|p| p.contains(['\n', '\r'])) {
                    bail!("{spec}: a folder whose name holds both '|' and a line break cannot be read");
                }
                let lines: Vec<String> = joined.iter().map(|p| listed(p)).collect();
                format!("{PIECES_LISTED}{}", lines.join("\n"))
            } else {
                format!("concat:{}", joined.join("|"))
            };
            // A title that is the whole stream needs no window around the
            // join, and one protocol is worth more than two.
            let url = if range.at == 0 && range.len == whole {
                concat
            } else {
                format!(
                    "subfile,,start,{},end,{},,:{concat}",
                    range.at,
                    range.at + range.len
                )
            };
            Ok(Input {
                spec: spec.to_string(),
                url,
                file: parts[0].0.clone(),
                range: Some(range),
                parts: parts.into_iter().map(|(p, _)| p).collect(),
                looked: None,
            })
        }
    }
}

/// A range held to what is actually there.
///
/// The last cell of a title runs to the end of the last VOBU, and an index
/// that rounds that up past the end of the stream is a disc that was written
/// slightly wrong rather than one that cannot be played.
fn clamp(want: Range, whole: u64) -> Option<Range> {
    if want.at >= whole {
        return None;
    }
    Some(Range {
        at: want.at,
        len: want.len.min(whole - want.at),
    })
}

/// Where a title set's stream begins inside an image, and how long it is.
///
/// The pieces have to be one unbroken run for this to be a byte range at all.
/// The format makes them one -- a title set's stream is written in one go,
/// and the gigabyte boundary is a limit on file size and not on layout -- so
/// an image where they are not is one that was assembled by something that
/// took the files apart, and saying so is better than reading the pieces in
/// whatever order they happen to lie in.
fn vobs_in_image(img: &udf::Image, inside: &str, image: &Path) -> Result<(u64, u64)> {
    let mut at = 0u64;
    let mut whole = 0u64;
    for (n, name) in vob_names(inside).into_iter().enumerate() {
        let Some(entry) = img.find(&name) else { break };
        let run = entry.contiguous().ok_or_else(|| {
            anyhow!(
                "{name} is written in pieces on {}, which cannot be read in place",
                image.display()
            )
        })?;
        if n == 0 {
            at = run.at;
        } else if run.at != at + whole {
            bail!(
                "{name} does not follow the piece before it on {}",
                image.display()
            );
        }
        whole += run.len;
    }
    if whole == 0 {
        bail!("{inside} is not on {}", image.display());
    }
    Ok((at, whole))
}

/// The pieces of a title set's stream in a folder, in order, with their
/// lengths.
fn vobs_beside(first: &Path) -> Result<Vec<(PathBuf, u64)>> {
    let dir = first.parent().unwrap_or(Path::new("."));
    let name = first
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut out = Vec::new();
    for want in vob_names(&name) {
        let path = dir.join(&want);
        let path = if path.exists() {
            path
        } else {
            dir.join(want.to_ascii_lowercase())
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            break;
        };
        out.push((path, meta.len()));
    }
    if out.is_empty() {
        bail!("cannot open {}", first.display());
    }
    Ok(out)
}

/// `VTS_01_1.VOB` and the eight names that may follow it, keeping whatever
/// path was in front.
fn vob_names(first: &str) -> Vec<String> {
    let Some(at) = first.to_ascii_uppercase().rfind(".VOB") else {
        return Vec::new();
    };
    // The piece number is the character before the extension.
    let Some(number) = first[..at].chars().last() else {
        return Vec::new();
    };
    if !number.is_ascii_digit() {
        return Vec::new();
    }
    let stem = &first[..at - 1];
    let ext = &first[at..];
    (1..=MAX_VOB).map(|n| format!("{stem}{n}{ext}")).collect()
}

/// Whether two paths name one file: the same name, a link to it, or on Unix
/// a hard link. A path that does not exist names nothing yet.
pub fn same_file(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ma.dev() == mb.dev() && ma.ino() == mb.ino()
    }
    #[cfg(not(unix))]
    {
        let _ = (ma, mb);
        match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(x), Ok(y)) => x == y,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// One 192-byte packet carrying a whole section on `pid`.
    fn section_packet(pid: u16, sec: &[u8]) -> Vec<u8> {
        let mut p = vec![0u8; 4];
        p.extend_from_slice(&[0x47, 0x40 | (pid >> 8) as u8, pid as u8, 0x10, 0x00]);
        p.extend_from_slice(sec);
        p.resize(192, 0xFF);
        p
    }

    /// A section with its length filled in and a CRC's four bytes (unchecked).
    fn section(table: u8, id: u16, body: &[u8]) -> Vec<u8> {
        let len = 5 + body.len() + 4;
        let mut s = vec![table, 0xB0 | (len >> 8) as u8, len as u8, (id >> 8) as u8, id as u8, 0xC1, 0, 0];
        s.extend_from_slice(body);
        s.extend_from_slice(&[0, 0, 0, 0]);
        s
    }

    fn pmt(streams: &[(u8, u16)]) -> Vec<u8> {
        let mut body = vec![0xE1, 0x00, 0xF0, 0x00];
        for (kind, pid) in streams {
            body.extend_from_slice(&[*kind, 0xE0 | (pid >> 8) as u8, *pid as u8, 0xF0, 0x00]);
        }
        section(0x02, 0x1820, &body)
    }

    /// The recorder's disc this was written against: the first map names
    /// the picture, the main sound and the captions; a later one adds the
    /// commentary. Both copies are read.
    #[test]
    fn a_later_map_names_its_sound() {
        let pat = section(0x00, 1, &[0x00, 0x00, 0xE0, 0x1F, 0x18, 0x20, 0xE1, 0x00]);
        let first = pmt(&[(0x1B, 0x1011), (0x0F, 0x1100), (0x06, 0x1110)]);
        let later = pmt(&[(0x1B, 0x1011), (0x0F, 0x1100), (0x0F, 0x1101), (0x06, 0x1110)]);
        let mut ts = Vec::new();
        for _ in 0..3 {
            ts.extend(section_packet(0, &pat));
            ts.extend(section_packet(0x100, &first));
        }
        ts.extend(section_packet(0x100, &later));
        assert_eq!(sound_in_maps(&ts), vec![0x1100, 0x1101]);
        // A table naming two services is not read at all.
        let two = section(
            0x00,
            1,
            &[0x18, 0x20, 0xE1, 0x00, 0x18, 0x21, 0xE1, 0x01],
        );
        let mut ts = Vec::new();
        for _ in 0..4 {
            ts.extend(section_packet(0, &two));
            ts.extend(section_packet(0x100, &later));
        }
        assert!(sound_in_maps(&ts).is_empty());
    }

    /// An open on a thread watched by [`stop_reads_when`] is stopped there,
    /// and says so; watched by a stop that never comes, it opens as an open
    /// that is not watched does.
    #[test]
    fn an_open_is_stopped_where_the_reads_are() {
        crate::init().ok();
        let pat = section(0x00, 1, &[0x00, 0x00, 0xE0, 0x1F, 0x18, 0x20, 0xE1, 0x00]);
        let map = pmt(&[(0x1B, 0x1011), (0x0F, 0x1100)]);
        let mut ts = Vec::new();
        for _ in 0..200 {
            ts.extend_from_slice(&section_packet(0, &pat)[4..]);
            ts.extend_from_slice(&section_packet(0x100, &map)[4..]);
        }
        let path = std::env::temp_dir().join(format!("smartcut-open-stop-{}.ts", std::process::id()));
        std::fs::File::create(&path).unwrap().write_all(&ts).unwrap();
        let name = path.to_str().unwrap();
        let plain = open(name, false).map(|d| d.nb_streams());
        {
            let _reads = stop_reads_when(|| false);
            assert_eq!(open(name, false).map(|d| d.nb_streams()).ok(), plain.as_ref().ok().copied());
            assert!(!reads_stopped());
        }
        {
            let _reads = stop_reads_when(|| true);
            assert!(open(name, false).is_err());
            assert!(reads_stopped());
        }
        assert!(!reads_stopped());
        std::fs::remove_file(&path).ok();
    }

    /// A stop that comes after the open, while the recording is being read,
    /// is the reading's own: said as a stop, not as a recording that kept
    /// failing. The open's interrupt answered every read after it too, and
    /// the pass ended at sixty-four errors in a row with [`reads_failed`].
    #[test]
    fn a_stop_after_the_open_is_a_stop() {
        crate::init().ok();
        // Four megabytes of silence, read in packets far smaller than what
        // the reader underneath fetches at a time.
        let data = 4u32 << 20;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&48000u32.to_le_bytes());
        wav.extend_from_slice(&(48000u32 * 4).to_le_bytes());
        wav.extend_from_slice(&4u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data.to_le_bytes());
        wav.resize(wav.len() + data as usize, 0);
        let path = std::env::temp_dir().join(format!("smartcut-read-stop-{}.wav", std::process::id()));
        std::fs::File::create(&path).unwrap().write_all(&wav).unwrap();
        let name = path.to_str().unwrap();
        let stop = std::rc::Rc::new(std::cell::Cell::new(false));
        {
            let asked = stop.clone();
            let _reads = stop_reads_when(move || asked.get());
            let mut d = open(name, false).unwrap();
            let mut read = 0;
            for _ in d.read_packets() {
                read += 1;
                if read == 10 {
                    stop.set(true);
                }
            }
            assert!(read < 200, "read {read} packets after the stop");
            assert!(reads_stopped() && !reads_failed());
        }
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn an_output_is_written_under_the_name_it_is_given() {
        assert_eq!(as_output("/a/rec.ts"), "/a/rec.ts");
        assert_eq!(as_output("13:00.ts"), "file:13:00.ts");
        // Not `rec.ts`, which is what the muxer makes of it as it stands.
        assert_eq!(as_output("file:rec.ts"), "file:file:rec.ts");
        assert!(refuse_url_output("http://host/x.ts").is_err());
    }

    #[test]
    fn a_file_url_is_the_file_it_names() {
        let dir = std::env::temp_dir().join("smartcut-input-file-url");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("rec.ts");
        File::create(&path).unwrap().write_all(b"0123456789").unwrap();
        let input = Input::parse(&format!("file:{}", path.display())).unwrap();
        assert!(input.refuse_as_output(&path.to_string_lossy()).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_ordinary_path_is_left_alone() {
        let dir = std::env::temp_dir().join("smartcut-input-plain");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("rec.ts");
        let mut f = File::create(&path).unwrap();
        f.write_all(b"0123456789").unwrap();

        let spec = path.to_string_lossy().into_owned();
        let input = Input::parse(&spec).unwrap();
        assert_eq!(input.url, spec);
        assert!(!input.nested());
        assert_eq!(input.bytes().unwrap(), 10);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn one_sequence_of_a_clip_names_the_packets_it_plays() {
        assert_eq!(
            clip_window("/rec/R.iso/BDAV/STREAM/00001.m2ts@8960-4605951"),
            Some(("/rec/R.iso/BDAV/STREAM/00001.m2ts", 8960, 4_605_951))
        );
        // A clip named whole, a title of a DVD, and a recording whose own
        // name holds an at-sign are none of them this.
        assert_eq!(clip_window("/rec/R.iso/BDAV/STREAM/00001.m2ts"), None);
        assert_eq!(clip_window("/rec/D.iso/VIDEO_TS/VTS_01_1.VOB@0-2267"), None);
        assert_eq!(clip_window("/rec/2026-08-17@22.ts"), None);
        // Backwards, and not a pair of numbers at all.
        assert_eq!(clip_window("/x/00001.m2ts@900-100"), None);
        assert_eq!(clip_window("/x/00001.m2ts@first-last"), None);
    }

    #[test]
    fn a_sequence_is_read_as_the_bytes_it_occupies() {
        let dir = std::env::temp_dir().join("smartcut-input-sequence");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("00001.m2ts");
        let mut f = File::create(&path).unwrap();
        f.write_all(&vec![0u8; 10 * SOURCE_PACKET as usize]).unwrap();

        let input = Input::parse(&format!("{}@2-5", path.to_string_lossy())).unwrap();
        assert!(input.nested());
        let range = input.range.unwrap();
        assert_eq!(range.at, 2 * SOURCE_PACKET);
        assert_eq!(range.len, 4 * SOURCE_PACKET);
        // A stretch that runs off the end is cut to what is there rather
        // than asked for past it.
        let input = Input::parse(&format!("{}@8-99", path.to_string_lossy())).unwrap();
        assert_eq!(input.range.unwrap().len, 2 * SOURCE_PACKET);
        // And one that begins past the end is refused.
        assert!(Input::parse(&format!("{}@20-30", path.to_string_lossy())).is_err());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_dvd_title_names_the_sectors_it_plays() {
        assert_eq!(
            split_at_sectors("/rec/Denshi.iso/VIDEO_TS/VTS_01_1.VOB@0-2082359"),
            Some(("/rec/Denshi.iso/VIDEO_TS/VTS_01_1.VOB", 0, 2082359))
        );
        // A recording whose own name holds an at-sign is not one of these.
        assert_eq!(split_at_sectors("/rec/2026-08-17@22.ts"), None);
        assert_eq!(split_at_sectors("/rec/VTS_01_1.VOB@nine-ten"), None);
        // Backwards is not a range.
        assert_eq!(split_at_sectors("/rec/VTS_01_1.VOB@9-8"), None);
    }

    #[test]
    fn a_title_sets_stream_is_nine_files_at_the_most() {
        let names = vob_names("VTS_01_1.VOB");
        assert_eq!(names.len(), 9);
        assert_eq!(names[0], "VTS_01_1.VOB");
        assert_eq!(names[8], "VTS_01_9.VOB");
        // The path in front is kept, and the piece number is the one digit
        // that changes.
        assert_eq!(
            vob_names("VIDEO_TS/VTS_12_1.VOB")[1],
            "VIDEO_TS/VTS_12_2.VOB"
        );
        assert!(vob_names("recording.ts").is_empty());
    }

    #[test]
    fn a_dvd_title_in_a_folder_is_the_pieces_joined_and_a_window_on_them() {
        let dir = std::env::temp_dir().join("smartcut-input-dvd");
        let _ = std::fs::create_dir_all(&dir);
        // Two pieces of one sector each, so that a title of the second sector
        // is a range that begins inside the second file.
        for (n, fill) in [(1u8, b'A'), (2, b'B')] {
            let mut f = File::create(dir.join(format!("VTS_01_{n}.VOB"))).unwrap();
            f.write_all(&vec![fill; SECTOR as usize]).unwrap();
        }
        let first = dir.join("VTS_01_1.VOB");
        let spec = format!("{}@1-1", first.to_string_lossy());
        let input = Input::parse(&spec).unwrap();

        assert_eq!(input.parts.len(), 2);
        assert_eq!(
            input.range,
            Some(Range {
                at: SECTOR,
                len: SECTOR
            })
        );
        assert!(
            input
                .url
                .starts_with("subfile,,start,2048,end,4096,,:concat:"),
            "{}",
            input.url
        );
        assert_eq!(input.bytes().unwrap(), SECTOR);

        // And the window reads out of the second file, which is the whole
        // point of joining them.
        let mut buf = vec![0u8; SECTOR as usize + 1];
        let n = input.open().unwrap().read(&mut buf).unwrap();
        assert_eq!(&buf[..n], &vec![b'B'; n][..]);

        // A title that is the whole stream needs no window around the join.
        let spec = format!("{}@0-1", first.to_string_lossy());
        assert!(Input::parse(&spec).unwrap().url.starts_with("concat:"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_kept_head_hands_over_the_files_own_bytes() {
        let dir = std::env::temp_dir().join(format!("smartcut-input-head-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("rec.ts");
        // Past the part that is kept, and not a whole number of blocks.
        let len = HEAD_HELD as usize + 3 * HEAD_BLOCK + 12345;
        let bytes: Vec<u8> = (0..len).map(|i| (i * 7 + i / 977) as u8).collect();
        File::create(&path).unwrap().write_all(&bytes).unwrap();
        let identity = file_identity(&path.to_string_lossy());
        let reader = || HeadReader {
            file: File::open(&path).unwrap(),
            head: kept_head(&path, identity),
            at: 0,
            watched: false,
            short: None,
        };
        let read = |r: &mut HeadReader, size: usize| {
            let mut buf = vec![0u8; size];
            let n = r.read(buf.as_mut_ptr(), size as c_int);
            buf.truncate(n.max(0) as usize);
            (n, buf)
        };
        // Twice: the first reads the file, the second the copy it kept.
        for _ in 0..2 {
            let mut r = reader();
            assert_eq!(r.seek(0, AVSEEK_SIZE), len as i64);
            let mut got = Vec::new();
            loop {
                let (n, buf) = read(&mut r, 32768 + 17);
                if n == ff::ffi::AVERROR_EOF {
                    break;
                }
                assert!(n > 0);
                got.extend_from_slice(&buf);
            }
            assert!(got == bytes);
            // Seeks to across a block's end, past the kept part, and back.
            for at in [HEAD_BLOCK as i64 - 5, HEAD_HELD as i64 - 3, 17, len as i64 - 4] {
                assert_eq!(r.seek(at, SEEK_SET), at);
                let (_, buf) = read(&mut r, 100);
                assert!(!buf.is_empty());
                assert_eq!(&buf[..], &bytes[at as usize..at as usize + buf.len()]);
            }
            assert_eq!(r.seek(-10, 2), len as i64 - 10);
            assert_eq!(r.seek(-1, SEEK_SET), -22);
        }
        // Kept whole blocks only: the head is full, none was short.
        let head = kept_head(&path, identity);
        assert!(head.blocks.lock().unwrap().iter().all(|b| b.as_ref().is_some_and(|b| b.len() == HEAD_BLOCK)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A recording shorter than the head: its last block, which the file
    /// cannot fill, is read straight off the file after the first try, and
    /// what is handed over is the file's own bytes.
    #[test]
    fn a_recording_shorter_than_the_head() {
        let dir = std::env::temp_dir().join(format!("smartcut-input-short-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("rec.ts");
        let len = 3 * HEAD_BLOCK + 54321;
        let bytes: Vec<u8> = (0..len).map(|i| (i * 13 + i / 1009) as u8).collect();
        File::create(&path).unwrap().write_all(&bytes).unwrap();
        let identity = file_identity(&path.to_string_lossy());
        let mut last = None;
        for _ in 0..2 {
            let mut r = HeadReader {
                file: File::open(&path).unwrap(),
                head: kept_head(&path, identity),
                at: 0,
                watched: false,
                short: None,
            };
            last = Some(r.head.clone());
            let mut got = Vec::new();
            loop {
                let mut buf = vec![0u8; 32768];
                let n = r.read(buf.as_mut_ptr(), buf.len() as c_int);
                if n == ff::ffi::AVERROR_EOF {
                    break;
                }
                assert!(n > 0);
                got.extend_from_slice(&buf[..n as usize]);
            }
            assert!(got == bytes);
            assert_eq!(r.short, Some(3));
            assert_eq!(r.seek(3 * HEAD_BLOCK as i64 + 7, SEEK_SET), 3 * HEAD_BLOCK as i64 + 7);
            let mut buf = vec![0u8; 100];
            assert_eq!(r.read(buf.as_mut_ptr(), 100), 100);
            assert_eq!(&buf[..], &bytes[3 * HEAD_BLOCK + 7..3 * HEAD_BLOCK + 107]);
        }
        // The reader's own: other tests can push it out of [`HEADS`].
        let head = last.unwrap();
        let kept: Vec<bool> = head.blocks.lock().unwrap().iter().take(5).map(|b| b.is_some()).collect();
        assert_eq!(kept, [true, true, true, false, false]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_name_that_is_nothing_yet_is_handed_on() {
        // libavformat opens more than files; this is not the place to say no.
        let input = Input::parse("http://example.invalid/a.ts").unwrap();
        assert_eq!(input.url, "http://example.invalid/a.ts");
    }

    #[test]
    fn a_window_reads_and_seeks_inside_its_own_bounds() {
        let dir = std::env::temp_dir().join("smartcut-input-window");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("image.bin");
        File::create(&path)
            .unwrap()
            .write_all(b"AAAAhello worldZZZZ")
            .unwrap();

        let input = Input {
            spec: "x".into(),
            url: "x".into(),
            file: path.clone(),
            range: Some(Range { at: 4, len: 11 }),
            parts: Vec::new(),
            looked: None,
        };
        let mut r = input.open().unwrap();
        let mut buf = [0u8; 32];
        let n = r.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"hello world");
        // The window ends where it ends: the Zs are another clip's.
        assert_eq!(r.read(&mut buf).unwrap(), 0);
        r.seek(SeekFrom::Start(6)).unwrap();
        let n = r.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"world");
        let _ = std::fs::remove_file(&path);
    }

    /// A reader underneath that fails part way through: the bytes before
    /// the failure are handed over, and then the failure itself rather than
    /// the end of the stream, again on every read after it.
    #[test]
    fn a_failed_read_is_not_the_end() {
        const HAS: usize = 1000;
        const FAIL: c_int = -5;
        struct Fake {
            at: usize,
        }
        unsafe extern "C" fn fake_read(opaque: *mut c_void, out: *mut u8, size: c_int) -> c_int {
            let fake = &mut *(opaque as *mut Fake);
            let n = (size.max(0) as usize).min(HAS.saturating_sub(fake.at));
            if n == 0 {
                return FAIL;
            }
            ptr::write_bytes(out, 0x47, n);
            fake.at += n;
            n as c_int
        }
        unsafe extern "C" fn fake_seek(opaque: *mut c_void, to: i64, whence: c_int) -> i64 {
            if whence & AVSEEK_SIZE != 0 {
                return -1;
            }
            (*(opaque as *mut Fake)).at = to as usize;
            to
        }
        let mut fake = Fake { at: 0 };
        let mut bridge = unsafe {
            let buffer = ff::ffi::av_malloc(4096) as *mut u8;
            Bridge {
                under: ff::ffi::avio_alloc_context(
                    buffer,
                    4096,
                    0,
                    &mut fake as *mut Fake as *mut c_void,
                    Some(fake_read),
                    None,
                    Some(fake_seek),
                ),
                table: Restamp::default(),
                scratch: Vec::new(),
                leads: Vec::new(),
                kept_as: None,
            }
        };
        let mut out = vec![0u8; 768];
        let mut total = 0usize;
        let last = loop {
            let n = bridge.read(out.as_mut_ptr(), out.len() as c_int);
            if n <= 0 || total > HAS {
                break n;
            }
            total += n as usize;
        };
        let again = bridge.read(out.as_mut_ptr(), out.len() as c_int);
        // Not a context `avio_closep` may close, its opaque being no URL:
        // taken apart here, before anything can fail and drop it.
        unsafe {
            ff::ffi::av_freep(std::ptr::addr_of_mut!((*bridge.under).buffer) as *mut c_void);
            ff::ffi::avio_context_free(&mut bridge.under);
        }
        assert_eq!(total, HAS);
        assert_eq!(last, FAIL);
        assert_eq!(again, FAIL);
    }

    /// The shape an `ffmpeg -f vob` AC-3 track has: 798824 ends at 801958,
    /// and the next two frames both say 805094. The first goes back to
    /// 801958; a lone frame a frame late (a real gap) goes on as it came.
    #[test]
    fn late_frames_put_back() {
        let frame = |pts: i64| {
            let mut p = ff::Packet::empty();
            p.set_pts(Some(pts));
            p.set_dts(Some(pts));
            p.set_duration(3134);
            p
        };
        let mut late = LateFrames { on: true, tracks: vec![(None, None)] };
        let mut out = Vec::new();
        for pts in [795690, 798824, 805094, 805094, 808228, 814498, 817632] {
            for p in late.pass(0, frame(pts)).into_iter().flatten() {
                out.push(p.pts().unwrap());
            }
        }
        out.extend(late.rest().into_iter().map(|(_, p)| p.pts().unwrap()));
        assert_eq!(out, [795690, 798824, 801958, 805094, 808228, 814498, 817632]);

        // Held at the end of the read, it is still handed over.
        let mut late = LateFrames { on: true, tracks: vec![(None, None)] };
        let first = late.pass(0, frame(0));
        assert!(first[0].is_none() && first[1].is_some());
        assert!(late.pass(0, frame(6268)).iter().all(Option::is_none));
        let rest = late.rest();
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].1.pts(), Some(6268));
    }

    /// A `.m2ts` whose first stamps hold a 0x47 -- or a 0x80 with one twelve
    /// bytes on -- hands over its first packet, as one whose stamps do not;
    /// and its kept work is told apart from an older version's.
    #[test]
    fn a_first_stamp_does_not_hide_its_packet() {
        crate::init().ok();
        fn table(pid: u8, mut body: Vec<u8>) -> Vec<u8> {
            body.extend(crate::si::crc32(&body).to_be_bytes());
            let mut p = [&[0x47, 0x40, pid, 0x10, 0][..], &body].concat();
            p.resize(188, 0xFF);
            p
        }
        // One programme, its one stream of private data in units of a packet.
        let named = |stream: u8| table(0, vec![0, 0xB0, 13, stream, 1, 0xC1, 0, 0, 0, 1, 0xE0, 0x20]);
        let mut packets = vec![
            named(0),
            table(0x20, vec![2, 0xB0, 18, 0, 1, 0xC1, 0, 0, 0xE1, 0x01, 0xF0, 0, 6, 0xE1, 0x01, 0xF0, 0]),
        ];
        for k in 0..60u8 {
            let mut p = vec![0x47, 0x41, 0x01, 0x10 | (k & 15), 0, 0, 1, 0xBD, 0, 178, 0x80, 0x80, 5];
            p.extend([0x21, 0, 0x21 | k << 1, 0, 1]);
            p.resize(188, k);
            packets.push(p);
        }
        let at = std::env::temp_dir().join(format!("first-stamp-{}.m2ts", std::process::id()));
        let spec = at.to_string_lossy().to_string();
        let met = |stamp: [u8; 4], packets: &[Vec<u8>]| {
            // The clock goes on: the byte is there for the first few.
            let stamps = std::iter::repeat_n(stamp, 8).chain(std::iter::repeat([0x10, 0, 0, 0]));
            let bytes: Vec<u8> = packets.iter().zip(stamps).flat_map(|(p, s)| [&s[..], p].concat()).collect();
            std::fs::write(&at, &bytes).unwrap();
            let read = |mut ictx: Demux| {
                let first = ictx.read_packets().next();
                first.map(|(_, p)| (p.position(), p.data().map(|d| d[0])))
            };
            let through = open_through_head(&at, &spec, ff::Dictionary::new()).unwrap();
            let salted = Input::parse(&spec).unwrap().cache_salt().is_some();
            (read(demux(&spec).unwrap()), read(through), salted)
        };
        let want = Some((2 * 192, Some(0)));
        // Eight packets, every one of them behind such a stamp.
        assert_eq!(met([0x10, 0x47, 0, 0], &packets[..8]), (want, want, true));
        assert_eq!(met([0x10, 0, 0, 0], &packets), (want, want, false));
        for n in 0..4 {
            let mut stamp = [0x10, 0, 0, 0];
            stamp[n] = 0x47;
            assert_eq!(met(stamp, &packets), (want, want, true), "a 0x47 at {n}");
        }
        assert_eq!(met([0x80, 0, 0, 0], &packets), (want, want, false));
        // The table's own ninth byte, the first of the stream's number.
        packets[0] = named(0x47);
        assert_eq!(met([0x80, 0, 0, 0], &packets), (want, want, true));
        let _ = std::fs::remove_file(&at);
    }

    /// The open past a first stamp is stopped wherever the stop comes, in the
    /// open before it, in the look or in itself, and says so; and leaves
    /// nothing open behind it.
    #[test]
    fn an_open_past_a_first_stamp_is_stopped() {
        crate::init().ok();
        let pat = section(0x00, 1, &[0x00, 0x00, 0xE0, 0x1F, 0x18, 0x20, 0xE1, 0x00]);
        let map = pmt(&[(0x1B, 0x1011), (0x0F, 0x1100)]);
        let mut ts = Vec::new();
        for k in 0..400u32 {
            let p = if k % 2 == 0 { section_packet(0, &pat) } else { section_packet(0x100, &map) };
            ts.extend(if k < 8 { [0x10, 0x47, 0, k as u8] } else { [0x10, 0x48, 0, k as u8] });
            ts.extend_from_slice(&p[4..]);
        }
        let path = std::env::temp_dir().join(format!("smartcut-stamp-stop-{}.m2ts", std::process::id()));
        std::fs::write(&path, &ts).unwrap();
        let name = path.to_str().unwrap();
        // Of this file alone: other tests open theirs meanwhile.
        #[cfg(target_os = "linux")]
        let held = || {
            let fds = std::fs::read_dir("/proc/self/fd").unwrap().flatten();
            fds.filter(|f| std::fs::read_link(f.path()).is_ok_and(|to| to == path)).count()
        };
        let whole = open(name, false).map(|d| d.nb_streams()).unwrap();
        let (mut at, mut stopped) = (0u32, 0);
        loop {
            let asked = std::rc::Rc::new(std::cell::Cell::new(0u32));
            let seen = asked.clone();
            let _reads = stop_reads_when(move || {
                seen.set(seen.get() + 1);
                seen.get() > at
            });
            match open(name, false) {
                Ok(d) => {
                    assert_eq!(d.nb_streams(), whole);
                    assert!(!reads_stopped());
                    // Never asked as often as that: every place was tried.
                    if asked.get() <= at {
                        break;
                    }
                }
                Err(_) => {
                    assert!(reads_stopped(), "stopped at question {at} and not said");
                    stopped += 1;
                }
            }
            #[cfg(target_os = "linux")]
            assert_eq!(held(), 0, "left open by a stop at question {at}");
            at += 1;
            assert!(at < 100_000);
        }
        assert!(stopped > 2, "{stopped} of {at}");
        std::fs::remove_file(&path).ok();
    }

    /// Packets of 188 bytes with a 0x47 where a stamp's packet would be, and
    /// a head too short to tell.
    #[test]
    fn only_a_stamp_hides_a_packet() {
        let mut plain = vec![0u8; OPENING_BYTES];
        plain.iter_mut().step_by(188).for_each(|b| *b = 0x47);
        plain.iter_mut().skip(4).step_by(192).for_each(|b| *b = 0x47);
        assert!(!opens_hidden(&plain));
        assert!(!opens_hidden(&[]) && !opens_hidden(&[0x47; 4]));
        let mut stamped = vec![0u8; OPENING_BYTES];
        stamped.iter_mut().skip(4).step_by(192).for_each(|b| *b = 0x47);
        assert!(!opens_hidden(&stamped));
        stamped[2] = 0x47;
        assert!(opens_hidden(&stamped));
    }

    /// MPEG sound in an MP4 is named by its frames, not by one of them.
    #[test]
    fn mpeg_sound_is_named_by_the_layer_most_frames_state() {
        // 48 kHz: MP2 at 192 kb/s, MP3 at 128 kb/s, MP1 at 384 kb/s; 24 kHz.
        let (two, three, one) = (([0xff, 0xfd, 0xa4, 0], 576), ([0xff, 0xfb, 0x94, 0], 384), ([0xff, 0xff, 0xc4, 0], 384));
        assert_eq!(mpeg_layer(two.0, two.1), Some(2));
        assert_eq!(mpeg_layer(three.0, three.1), Some(3));
        assert_eq!(mpeg_layer(one.0, one.1), Some(1));
        assert_eq!(mpeg_layer([0xff, 0xf5, 0x84, 0], 384), Some(2));
        assert_eq!(mpeg_layer([0xff, 0xf3, 0x84, 0], 192), Some(3));
        // Longer than its sample, AAC in ADTS, no rate, nothing at all.
        for (h, size) in [(two.0, 575), ([0xff, 0xf1, 0x4c, 0x80], 400), ([0xff, 0xfd, 0xf4, 0], 9999), ([0; 4], 400)] {
            assert_eq!(mpeg_layer(h, size), None, "{h:?}");
        }
        assert_eq!(layer_agreed(&[two; 16]), Some(2));
        assert_eq!(layer_agreed(&[one; 4]), Some(1));
        assert_eq!(layer_agreed(&[two; 3]), None);
        // A damaged header makes no MP3 an MP2, nor three of them.
        let mut frames = vec![three; 16];
        frames[0] = two;
        assert_eq!(layer_agreed(&frames), Some(3));
        frames[1] = two;
        frames[2] = two;
        assert_eq!(layer_agreed(&frames), Some(3));
        // An earlier cut's Layer III frames at the head of an MP2 track.
        let mut frames = vec![two; 16];
        frames[..3].fill(three);
        assert_eq!(layer_agreed(&frames), Some(2));
        frames[..5].fill(([0; 4], 576));
        assert_eq!(layer_agreed(&frames), None);
        assert_eq!(layer_agreed(&[]), None);
    }

    /// A named pipe is refused, not opened: opening one waits for a writer.
    #[cfg(unix)]
    #[test]
    fn a_pipe_is_refused_unopened() {
        let at = std::env::temp_dir().join(format!("smartcut-pipe-{}.ts", std::process::id()));
        let _ = std::fs::remove_file(&at);
        if !std::process::Command::new("mkfifo").arg(&at).status().is_ok_and(|s| s.success()) {
            return;
        }
        let name = at.to_string_lossy().into_owned();
        let said = [name.clone(), format!("file:{name}")].map(|n| Input::parse(&n).unwrap_err().to_string());
        let _ = std::fs::remove_file(&at);
        assert!(said.iter().all(|s| s.contains("is a pipe")), "{said:?}");
    }

    /// A DVD folder's piece as a `concatf` line: what `av_get_token` would
    /// take as an escape, a quote or the ends' whitespace is escaped, and
    /// nothing else changes ('|', ',', '%', '#', non-ASCII).
    #[test]
    fn listed_escapes_what_concatf_reads_as_syntax() {
        assert_eq!(listed("/m/a|b, %41#x 日本/VIDEO_TS/VTS_01_1.VOB"), "/m/a|b,\\ %41#x\\ 日本/VIDEO_TS/VTS_01_1.VOB");
        assert_eq!(listed("c:\\w|in's\tx"), "c:\\\\w|in\\'s\\\tx");
    }
}
