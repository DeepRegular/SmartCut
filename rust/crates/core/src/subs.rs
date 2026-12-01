//! The subtitles a preview draws over the picture.
//!
//! Nothing here is part of a cut. A cut carries subtitles from one file to
//! another without ever asking what they say -- see [`crate::pgs`] and
//! [`crate::vobsub`] -- and that is the right way to move them. This is the
//! other question, and the window asks it: **what is on screen at this
//! instant**, so that the frame under the playhead can be shown the way a
//! player would show it. Which is what a cut is judged by: a break that
//! lands in the middle of a line is a break in the wrong place, and the only
//! way to see that is to see the line.
//!
//! Three kinds arrive here and two answers come out.
//!
//! A broadcast carries **ARIB captions**, which are characters and where to
//! put them. Nothing decodes those -- libavcodec has no decoder for them in
//! any build this program is shipped against -- so they are read here, by
//! [`crate::caption::Layout`], and handed over as text with positions. The
//! window draws them with the fonts it already has, which is also why they
//! come out sharp at any size.
//!
//! A disc carries **pictures**: a Blu-ray's display sets and a DVD's units.
//! libavcodec decodes both, and what comes back is one byte per pixel and a
//! table of colours. That is turned into a PNG here -- cropped to the
//! subtitle's own rectangle, which is a fraction of the screen -- because a
//! PNG is what a webview can put over an image without being told anything
//! about palettes.
//!
//! ## Reading a window rather than the file
//!
//! A timeline is scrubbed, and a preview has to answer at whatever instant
//! the pointer lands on. Indexing the whole recording first would be minutes
//! of reading for a disc, most of it never asked about; decoding from
//! scratch at every frame would be a seek and a decode per preview.
//!
//! So a stretch is read at a time -- [`LOOKBACK`] before the instant and
//! [`AHEAD`] after it -- and kept. Scrubbing inside that stretch is a lookup
//! and playback runs off the end of it once a minute. The lookback is what
//! makes the answer right rather than merely quick: a subtitle that went up
//! twenty seconds ago is still on screen, and a reader that started at the
//! playhead would say there was none.

use anyhow::{anyhow, Result};
use ffmpeg_next as ff;

use crate::caption;
use crate::input::ReadPackets;
use crate::vobsub::{self, Drawn};
use crate::Source;

/// How far before the instant a window begins.
///
/// A subtitle is on screen because something before it put it there, and
/// nothing says how long before. Thirty seconds covers every subtitle
/// measured here twice over -- a broadcast caption stands for a few seconds
/// and a disc's for less -- and covers the one that is left up over a long
/// silent shot, which is the case a shorter lookback loses.
pub const LOOKBACK: f64 = 30.0;

/// The lookback for a 4K recording's subtitles, which stand far longer.
///
/// A TTML document names its own end, and a 4K drama's music mark stands
/// for the whole of the music: over its opening titles 40 to 54 s, and in
/// the middle of an episode up to 157 s, on the recordings measured here
/// (one to four documents over 40 s in each). Read with [`LOOKBACK`], a
/// window filled 30 s or more into one of those had not read the document
/// and showed nothing for the rest of it. Kept equal to the cut's own look
/// back for these (`TTML_LOOKBACK` in `cut.rs`), so that the preview shows
/// a line where a range opening there carries it.
///
/// Read this far back only where the playhead was put down; playback that
/// runs off the end of a window carries what is still up across instead
/// (see [`Reader::fill`]), and reads as little as any other kind.
pub const TTML_LOOKBACK: f64 = 180.0;

/// The most a window holds of pictures not yet made into PNGs, in bytes;
/// past it they are made as they are read, as they always were. A Blu-ray's
/// minute of subtitles is a few megabytes of them.
const HELD_MOST: usize = 64 << 20;

/// And how far past it the window is read on.
///
/// Long enough that playback crosses a window edge once a minute rather than
/// once a second, and short enough that a jump costs a fraction of a second.
pub const AHEAD: f64 = 30.0;

/// Which kind of subtitle a track carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A broadcast's ARIB captions: characters, read here.
    Caption,
    /// The crawl a station writes across whatever is on air, in the same
    /// characters on a stream of its own. Read exactly as the captions are;
    /// kept apart because it belongs to the hour rather than to the
    /// programme, and a viewer looking for a line of dialogue should not be
    /// shown an earthquake instead.
    Superimpose,
    /// A 4K recording's subtitles, which are TTML documents rather than ARIB
    /// text. See [`crate::ttml`].
    Ttml,
    /// A Blu-ray's graphics: pictures, decoded by libavcodec.
    Graphics,
    /// A DVD's subtitles: pictures too, and a palette that is not in the
    /// stream. See [`crate::vobsub::Palette`].
    Subpicture,
}

/// One subtitle track, as something to choose from a list.
#[derive(Debug, Clone)]
pub struct Track {
    /// What the recording calls it: a PID in a transport stream, a
    /// substream id on a DVD. The same number the track chooser uses.
    ///
    /// **Unless another track goes by the same number.** Only a transport
    /// stream and a DVD number their streams; every other container leaves
    /// the number at 0, so a Matroska file with two subtitle tracks named
    /// both of them 0. The menu had two lines that put up the same one, and
    /// what it put up was every track of the file read as one: the display
    /// sets of both, in turn, into one decoder. Such a track is called by
    /// its stream instead, as a negative number no stream is ever given, and
    /// read by its stream (see `stream`).
    pub id: i32,
    pub kind: Kind,
    pub language: Option<String>,
    /// The stream a track that had to be renumbered is read from, and
    /// `None` for every track that keeps its own number, which is read by
    /// that number as it always was.
    pub stream: Option<usize>,
}

/// Every subtitle track a recording carries: the subtitles first, then the
/// crawl, then what a disc draws.
///
/// **Not the order the recording names them in.** A broadcast puts its
/// caption stream and its crawl in the map in whichever order it pleases,
/// and it is not the same order twice: of twenty-five recordings taken at
/// random off one shelf, six list the crawl first. A list that reshuffles
/// itself between one recording and the next is one nobody can reach into
/// without reading it, and the subtitles are what somebody opening this is
/// nearly always after -- the crawl belongs to the hour rather than to the
/// programme. So the kind decides the order, and the recording's own order
/// decides it within a kind, which is what tells two languages apart.
///
/// Takes the three lists rather than the recording, because the window asks
/// this of a file it has only glanced at: an [`crate::Outline`] carries the
/// same three and no index. See `audio_tracks_of` in the window, which is
/// the same arrangement for the same reason.
pub fn tracks(
    captions: &[crate::CaptionInfo],
    graphics: &[crate::GraphicsInfo],
    subpictures: &[crate::SubpictureInfo],
) -> Vec<Track> {
    let captions = captions.iter().map(|c| Track {
        id: c.pid,
        stream: Some(c.stream_index),
        kind: match (c.kind, c.format) {
            (crate::TextKind::Superimpose, _) => Kind::Superimpose,
            (_, crate::TextFormat::Ttml) => Kind::Ttml,
            _ => Kind::Caption,
        },
        language: c.language.clone(),
    });
    let graphics = graphics.iter().map(|g| Track {
        id: g.pid,
        stream: Some(g.stream_index),
        kind: Kind::Graphics,
        language: g.language.clone(),
    });
    // A DVD's are matched on what the stream is, by its id: the streams may
    // not exist until the read has gone a long way in. See
    // [`crate::SubpictureInfo`].
    let subpictures = subpictures.iter().map(|s| Track {
        id: s.id,
        stream: None,
        kind: Kind::Subpicture,
        language: s.language.clone(),
    });
    let mut out: Vec<Track> = captions.chain(graphics).chain(subpictures).collect();
    // A stable sort, so that two tracks of one kind stay in the order the
    // recording named them in.
    out.sort_by_key(|t| match t.kind {
        Kind::Caption => 0,
        Kind::Ttml => 1,
        Kind::Superimpose => 2,
        Kind::Graphics => 3,
        Kind::Subpicture => 4,
    });
    // Called by the stream where the number does not tell two apart, and by
    // the number everywhere else -- every transport stream and every disc,
    // whose menus and reads stay exactly as they were.
    let ids: Vec<i32> = out.iter().map(|t| t.id).collect();
    for t in out.iter_mut() {
        let shared = ids.iter().filter(|&&id| id == t.id).count() > 1;
        match t.stream {
            Some(index) if shared => t.id = -1 - i32::try_from(index).unwrap_or(i32::MAX - 1),
            // Alone on 0 in the menu, but not in the file: a container that
            // numbers nothing gives 0 to the subtitles the menu leaves out as
            // well (a SubRip, an ASS, a DVD's beside a .mkv's PGS), and read
            // by the number their packets went into this track's decoder.
            // No transport stream or disc names a track 0.
            Some(_) if t.id == 0 => {}
            _ => t.stream = None,
        }
    }
    out
}

/// What is on screen: characters to draw, or a picture to put up.
#[derive(Debug, Clone)]
pub enum Shown {
    /// Characters and where they go, on the plane they were laid out for.
    Text {
        plane: (u16, u16),
        runs: Vec<caption::Run>,
    },
    /// A picture, cropped to itself, and where on the screen it sits.
    Picture {
        /// The screen the position is measured against.
        screen: (u16, u16),
        x: u16,
        y: u16,
        width: u16,
        height: u16,
        png: Vec<u8>,
    },
}

/// One thing the stream said, at the moment it said it.
struct Event {
    at: f64,
    /// When it takes itself down, where it says so. A caption says so by
    /// sending the next statement; a disc's subtitle often carries its own
    /// end.
    until: Option<f64>,
    said: Said,
}

/// What an [`Event`] puts on screen.
enum Said {
    /// Nothing: the statement or the display set that only clears the
    /// screen, which is how a subtitle comes down.
    Clear,
    Shown(Shown),
    /// A disc's picture, not yet made into the PNG a window puts up. Made
    /// when it is first asked for ([`Reader::at`]): a window holds a minute
    /// of a disc's subtitles, and a Blu-ray sends its standing one again
    /// every second or two, so making every picture read into a PNG was
    /// dozens of encodes per window for the one or two that are looked at.
    Drawn { screen: (u16, u16), drawn: Drawn },
}

impl Said {
    fn shows(&self) -> bool {
        !matches!(self, Said::Clear)
    }
}

/// One subtitle track, read a window at a time.
///
/// Held open between questions: the file stays open, the decoder stays
/// built, and a question inside the window already read is answered without
/// touching the disc.
pub struct Reader {
    url: String,
    start_time: f64,
    /// Which track, by the number the recording gives it.
    id: i32,
    /// Or by its stream, where that number is another track's as well. See
    /// [`Track::stream`].
    stream: Option<usize>,
    /// See [`crate::CaptionInfo::base`].
    base: f64,
    /// The recording's entry pictures, for a 4K recording's subtitles: what
    /// places a document is where in the file it arrives. See
    /// [`crate::ttml::shown_at`]. Empty for every other kind.
    points: Vec<crate::AccessPoint>,
    kind: Kind,
    /// The picture the subtitles are drawn over, which is what a disc's
    /// positions are measured against.
    screen: (u16, u16),
    /// A DVD's colours, which are on the disc rather than in the stream.
    palette: Option<vobsub::Palette>,
    /// Which stream the pictures are on. See [`Reader::fill`]: they are the
    /// clock a window is read against.
    video: usize,
    /// The sound track the cut seeks the head by. See [`Reader::fill`].
    sound: Option<usize>,
    /// Where each recording but the last stops, on the joined clock, in a
    /// file of several put end to end ([`crate::restamp::cat_of`]); empty
    /// for every other recording, and for every kind but ARIB captions. See
    /// [`Reader::fill`]. With each, the first byte of the recording after
    /// it ([`crate::restamp::Seam::at`]), and, where the two are one
    /// channel's overlapping recordings, how far the later one's clock is
    /// ahead of the earlier's for one instant of the broadcast (0 for every
    /// other join).
    cat_seams: Vec<(f64, u64, f64)>,
    ictx: Option<crate::input::Demux>,
    /// The stretch [`Reader::events`] answers for, which starts a little
    /// after where the read did; see [`Reader::fill`]. Empty until the first
    /// read.
    window: Option<(f64, f64)>,
    events: Vec<Event>,
}

impl Reader {
    /// Open a reader on one of the recording's subtitle tracks.
    ///
    /// The palette is read here rather than per window: a DVD keeps it in
    /// the index beside the cells, and reading that is one small read of a
    /// file that is not the stream.
    pub fn open(src: &Source, id: i32) -> Result<Reader> {
        let track = tracks(&src.captions, &src.graphics, &src.subpictures)
            .into_iter()
            .find(|t| t.id == id)
            .ok_or_else(|| anyhow!("no subtitle track {id} in this recording"))?;
        let palette = (track.kind == Kind::Subpicture)
            .then(|| {
                crate::dvd::subtitles_of(&src.path)
                    .map(|s| s.palette)
                    .unwrap_or_else(vobsub::Palette::grey)
            });
        // Where a TTML document's times are counted from. Zero for
        // everything else, whose packets carry times of their own.
        let base = src
            .captions
            .iter()
            .find(|c| match track.stream {
                Some(index) => c.stream_index == index,
                None => c.pid == id,
            })
            .map_or(0.0, |c| c.base);
        let points = match track.kind {
            Kind::Ttml => src.points.clone(),
            _ => Vec::new(),
        };
        Ok(Reader {
            url: src.input.url.clone(),
            start_time: src.start_time,
            id,
            stream: track.stream,
            base,
            points,
            kind: track.kind,
            screen: (src.video.width as u16, src.video.height as u16),
            palette,
            video: src.video.stream_index,
            sound: src.audios.first().map(|a| a.stream_index),
            cat_seams: match track.kind {
                // Where the recording before stops: where the one after
                // begins, or, where the two overlap, sooner.
                Kind::Caption | Kind::Superimpose if src.input.found_joined().is_some() => src
                    .joins
                    .iter()
                    .map(|j| (j.ends.min(j.time), j.at, overlap_shift(src, j)))
                    .collect(),
                _ => Vec::new(),
            },
            ictx: None,
            window: None,
            events: Vec::new(),
        })
    }

    /// What is on screen at `t`, reading the recording if it has to.
    pub fn at(&mut self, t: f64) -> Result<Option<&Shown>> {
        let inside = self
            .window
            .is_some_and(|(from, to)| t >= from && t < to);
        if !inside {
            self.fill(t)?;
        }
        // The last thing said before this instant, and only if it is still
        // standing: a subtitle that named its own end has gone by then, and
        // one the next statement replaced is not in the way of it either.
        let i = self.events.partition_point(|e| e.at <= t);
        let Some(j) = self.events[..i].iter().rposition(|e| e.said.shows()) else {
            return Ok(None);
        };
        let event = &self.events[j];
        if event.until.is_some_and(|u| t >= u) {
            return Ok(None);
        }
        // Anything after it that clears the screen takes it down.
        if self.events[..i].iter().any(|e| e.at > event.at) {
            return Ok(None);
        }
        if let Said::Drawn { screen, drawn } = &event.said {
            self.events[j].said = Said::Shown(picture(*screen, drawn)?);
        }
        match &self.events[j].said {
            Said::Shown(shown) => Ok(Some(shown)),
            _ => Ok(None),
        }
    }

    /// Read the stretch around `t` into [`Reader::events`].
    fn fill(&mut self, t: f64) -> Result<()> {
        // Playback that ran off the end of the window before: what that
        // window read covers everything up to its end, so a 4K recording's
        // documents still up are carried over rather than read again from
        // [`TTML_LOOKBACK`] back, once a minute, all through a recording.
        // A document read by both is in twice, the same both times, which
        // [`Reader::at`] answers for as it would for one.
        let ran_on = self.kind == Kind::Ttml
            && self
                .window
                .is_some_and(|(_, end)| t >= end && t < end + AHEAD);
        let lookback = match self.kind {
            Kind::Ttml if !ran_on => TTML_LOOKBACK,
            _ => LOOKBACK,
        };
        let from = (t - lookback).max(0.0);
        let to = t + AHEAD;
        let (id, kind, screen, start_time) = (self.id, self.kind, self.screen, self.start_time);
        let by_stream = self.stream;
        let ours = move |stream: &ff::format::stream::Stream| match by_stream {
            Some(index) => stream.index() == index,
            None => stream.id() == id,
        };
        let base = self.base;
        let video = self.video;
        let sound = self.sound;
        // A window from the very front is read from a demuxer just opened,
        // as the cut reads it (`cut::seek_to`): a seek to the head of a
        // Matroska file lands on the first key picture's cluster, and a
        // display set in a cluster of its own ahead of that one -- up before
        // the first picture -- was never shown here, while a range opening
        // there carried it. So a demuxer that has read elsewhere is opened
        // afresh for it.
        if from <= 0.0 {
            self.ictx = None;
        }
        let ictx = match self.ictx.as_mut() {
            Some(c) => c,
            None => {
                let mut c = crate::input::demux(&self.url)?;
                // From the very front, sought only where the open lost part
                // of the head (`sound::sought_at_head`), and then as the cut
                // seeks it (`cut::seek_to`): from the cluster the first sound
                // track starts in where that is ahead of the first key
                // picture's ([`crate::sound::sound_from_head`]), so a display
                // set in that cluster is shown where the cut carries it.
                // Before the discards, as there.
                if from <= 0.0 && crate::sound::sought_at_head(&c, &self.url) {
                    let target = crate::input::head_seek(&c);
                    match sound {
                        Some(track) => {
                            if crate::sound::sound_from_head(&mut c, &self.url, track).is_err() {
                                c = crate::input::demux(&self.url)?;
                                let _ = c.seek(target, ..target);
                            }
                        }
                        None => {
                            let _ = c.seek(target, ..target);
                        }
                    }
                }
                // The pictures and the sound are the whole file; nothing
                // here reads a byte of either, so the demuxer is told not
                // to hand them over. Without this a window costs the file.
                //
                // The pictures are the exception, and only their entry
                // points: a window ends at a time, and a track that says
                // nothing for a minute -- a subtitle stream on a scene with
                // no dialogue, or a second language that subtitles almost
                // nothing -- would otherwise be read to the end of the
                // recording looking for a packet to end on. An entry point
                // every half second is a clock to stop against, and costs
                // the demuxer nothing to hand over.
                let pictures = video;
                for stream in c.streams() {
                    // A crawl and a 4K recording's subtitles arrive as data
                    // rather than as subtitles -- libav has no name for
                    // either -- so what makes a stream this reader's is its
                    // number, and the medium only says which it cannot be.
                    let mine = matches!(
                        stream.parameters().medium(),
                        ff::media::Type::Subtitle | ff::media::Type::Data
                    ) && ours(&stream);
                    let discard = match () {
                        _ if mine => continue,
                        _ if stream.index() == pictures => ff::Discard::NonKey,
                        _ => ff::Discard::All,
                    };
                    unsafe {
                        (*(stream.as_ptr() as *mut ff::ffi::AVStream)).discard = discard.into();
                    }
                }
                self.ictx.insert(c)
            }
        };
        // A window from the very front is read from the front, as
        // `cut::seek_to` does it: aimed at the container's own start, a
        // transport stream's seek lands past its first entry point, and a
        // subtitle up in the opening second of the recording was not there.
        // There the open is read on, or sought as the cut seeks it (above).
        if from > 0.0 {
            // As far back into the recording before an overlap join as into
            // the broadcast (`read_caption_before` in `cut.rs` reads it so):
            // aimed on the joined clock, the read landed in the stretch the
            // later recording holds again, after every line the earlier one
            // put up before it.
            let back = self
                .cat_seams
                .iter()
                .filter(|&&(s, _, shift)| shift > 0.0 && s + shift <= t && from < s + shift)
                .map(|&(_, _, shift)| shift)
                .next_back()
                .unwrap_or(0.0);
            let target = (((from - back).max(0.0) + self.start_time) * ff::ffi::AV_TIME_BASE as f64) as i64;
            let _ = ictx.seek(target, ..target);
        }

        // **A line of the recording before a join of recordings put end to
        // end comes down there** ([`crate::restamp::cat_of`]): the next
        // recording's receiver had shown nothing yet, and the cut carries
        // nothing of the one before into a range that opens after the join
        // (`read_caption_before` in `cut.rs`). Looked at from the second
        // recording's head, the preview showed the first one's last caption
        // until the second's first statement. Every join up to the window's
        // end, a seek landing in front of one included; put in first, so a
        // statement the next recording makes at that very instant still goes
        // up.
        //
        // **Not where the two are one channel whose recordings overlapped**:
        // there the later recording begins at the instant of the broadcast
        // the earlier one stops at, and the line up then is still up -- the
        // cut carries it into a range opening there (`read_caption_before`
        // in `cut.rs`). The earlier recording's lines stand on over the
        // stretch no cut writes, and one that takes itself down does so that
        // much later, on the later recording's clock.
        let mut events: Vec<Event> = self
            .cat_seams
            .iter()
            .filter(|&&(s, _, shift)| s <= to && shift <= 0.0)
            .map(|&(s, _, _)| Event { at: s, until: None, said: Said::Clear })
            .collect();
        let cat_seams = self.cat_seams.clone();
        let mut layout = caption::Layout::default();
        let mut decoder = match kind {
            Kind::Caption | Kind::Superimpose | Kind::Ttml => None,
            Kind::Graphics => Some(pictures_decoder(
                ff::codec::Id::HDMV_PGS_SUBTITLE,
                screen,
                None,
            )?),
            Kind::Subpicture => Some(pictures_decoder(
                ff::codec::Id::DVD_SUBTITLE,
                screen,
                self.palette.as_ref(),
            )?),
        };
        // Taken only once the read is sure to happen, so that a failure to
        // open the file leaves what the last window read where it was.
        let carried: Vec<Event> = if ran_on {
            std::mem::take(&mut self.events)
                .into_iter()
                // Not only the ones up before `from`: one sent well ahead
                // of its time ([`crate::ttml::placed`]) begins after its
                // bytes, which can lie in front of where this read starts.
                .filter(|e| e.until.is_some_and(|u| u > from))
                .collect()
        } else {
            Vec::new()
        };
        let mut units: Vec<u8> = Vec::new();
        // The last picture's time, for a packet that carries none: see the
        // crawl below.
        let mut clock: Option<f64> = None;
        // One entry point passed over as damage. See where the pictures stop
        // the read.
        let mut past_stop = crate::index::PastStop::default();
        // The time of the composition the display set being read opened
        // with. See the graphics below.
        let mut composed: Option<f64> = None;
        // The bytes of the pictures held for [`Said::Drawn`].
        let mut held = 0usize;
        // Read through [`crate::input::Packets`], which reads past the
        // "try again" a transport stream answers with over damage: stopping
        // at the first error left everything after a dropout without its
        // subtitles for as long as the window lasted.
        //
        // Each packet's stream is asked of the packet, not of a list taken
        // before the read. A DVD's subtitles are not streams until the
        // demuxer meets their first unit (see [`crate::SubpictureInfo`]). A
        // list taken up front did not have them, so the first window read
        // -- the one the playhead was first put down in -- passed every
        // unit over as nobody's and showed none, and only a window read
        // after that one found them.
        for (stream, packet) in ictx.read_packets() {
            let (tb, medium) = (f64::from(stream.time_base()), stream.parameters().medium());
            let mine = ours(&stream)
                && matches!(
                    medium,
                    ff::media::Type::Subtitle | ff::media::Type::Data
                );
            if !mine {
                // A picture's entry point, which is here to be a clock.
                if packet.stream() == video {
                    if let Some(pts) = packet.pts() {
                        let t = pts as f64 * tb - start_time;
                        // A 4K recording's document arrives up to
                        // `OWN_TIME_SLACK` after the time it goes up at
                        // ([`crate::ttml::decided_at`]), so one going up
                        // just before `to` has its bytes just after the
                        // pictures there: stopped on those, the window's
                        // last second showed the line late, where the cut
                        // (which reads on as far) has it in place.
                        let past = if kind == Kind::Ttml {
                            to + crate::ttml::DECIDED_SPREAD
                        } else {
                            to
                        };
                        // **A picture that is not an entry point stops the
                        // read by when it is decoded, not by when it is
                        // shown.** The discard above is not kept by every
                        // demuxer -- a Matroska file hands over every
                        // picture, and so does the head a transport stream's
                        // open has already read -- and in a slide show coded
                        // with B pictures the decode order runs far ahead of
                        // the screen: the picture shown at 80 s is decoded at
                        // 30 s. Stopped on that, a window read up to 80 s
                        // ended at 30 s, and every subtitle after it was left
                        // up or missing for the rest of the window. One that
                        // states no decode time does not stop it at all.
                        let decoded = if packet.is_key() {
                            Some(t)
                        } else {
                            packet.dts().map(|d| d as f64 * tb - start_time)
                        };
                        if let Some(d) = decoded {
                            // **Not on one entry point whose time alone is
                            // damage** ([`crate::index::PastStop`], the rule
                            // the cut's look-backs stop by): stopped there, a
                            // window read across a damaged key of a broadcast
                            // showed none of the captions after it, which the
                            // cut carries where they are. Passed over once,
                            // not as the clock.
                            if past_stop.ends(d, past, d > past) {
                                break;
                            }
                            // Nor is the picture before it the clock until
                            // one in the window comes: where the time is real
                            // -- a recording paused, a picture held -- a crawl
                            // sent after it was timed by the last picture
                            // before the hold, up to the hold's length early,
                            // where the read stopped before it up to 0.9.0.
                            if d > past {
                                clock = None;
                                continue;
                            }
                        }
                        // Shown past the window, decoded inside it: no clock.
                        if t > past {
                            continue;
                        }
                        clock = Some(t);
                    }
                }
                continue;
            }
            let Some(data) = packet.data() else {
                continue;
            };
            if kind == Kind::Ttml {
                // The packet's own stamp is a counter, so it is not read at
                // all, which is why this comes before it: read as a time, a
                // counter of 1, 2, 3 can be taken by the demuxer for a clock
                // that has wrapped -- a clip whose own clock starts more than
                // a minute in -- and moved 26 hours on.
                //
                // Nor are the document's own times always what place it:
                // where they have drifted from the pictures it arrives
                // beside, it goes up where it arrives and stands for as long
                // as it says. See [`crate::ttml::shown_at`] and
                // [`crate::ttml::placed`], which the cut places it by too
                // (`take_ttml` in `cut.rs`).
                let shown = crate::ttml::shown_at(&self.points, packet.position() as i64);
                let Some((begin, end, _)) = crate::ttml::placed(data, shown, base) else {
                    continue;
                };
                // Stopped as the cut stops (`take_ttml` in `cut.rs`): by
                // where it is decided, which is within
                // [`crate::ttml::DECIDED_SPREAD`] of every document after
                // it, not by `begin`. A document sent well ahead of its time
                // and held to it begins past `to` while a line sent after it
                // still goes up inside the window, and stopping on the first
                // left the second out of the window's last seconds.
                if crate::ttml::decided_at(begin, shown) > to + crate::ttml::DECIDED_SPREAD {
                    break;
                }
                if let Some(written) = crate::ttml::written(data) {
                    // A document is one page, timed by the document's own
                    // pair of times (see [`crate::ttml::written`]), and those
                    // are what `begin` and `end` are, moved.
                    for page in written.pages {
                        events.push(Event {
                            at: begin,
                            until: Some(end),
                            said: Said::Shown(Shown::Text {
                                plane: written.plane,
                                runs: page.runs,
                            }),
                        });
                    }
                }
                continue;
            }
            let at = match packet.pts() {
                Some(pts) => pts as f64 * tb - start_time,
                // A crawl is sent asynchronously -- a PES packet with no
                // header and so no time -- and every one of them was passed
                // over here, so the crawl track never showed anything. A
                // receiver puts it up as it arrives, so it is timed by the
                // last picture read before it: within a second or so, which
                // for a crawl is near enough.
                None if kind == Kind::Superimpose => match clock {
                    Some(t) => t,
                    None => continue,
                },
                None => continue,
            };
            if at > to {
                break;
            }
            // **Nor is anything the recording before a join says after it
            // stops** -- the tail of two overlapping reservations of one
            // channel, which the later recording holds again and no cut
            // writes (`Source::unwritten`). The editor closes over that
            // stretch, so a line sent there, put up after the join's Clear,
            // stood over the later recording until its first statement.
            // Told apart by where its bytes lie, as the cut's look-back tells
            // them (`read_caption_before` in `cut.rs`).
            let pos = u64::try_from(packet.position()).ok();
            if cat_seams
                .iter()
                .any(|&(s, first, _)| at >= s && pos.is_some_and(|p| p < first))
            {
                continue;
            }
            // The overlap seam that ends this packet's recording, if it is
            // one: what it puts up that is timed past where the recording
            // stops is moved onto the later recording's clock (see above).
            let moved = pos.and_then(|p| {
                cat_seams
                    .iter()
                    .filter(|&&(_, first, _)| p < first)
                    .min_by_key(|&&(_, first, _)| first)
                    .filter(|&&(_, _, shift)| shift > 0.0)
                    .map(|&(s, _, shift)| (s, shift))
            });
            let past = |t: f64| match moved {
                Some((s, shift)) if t >= s => t + shift,
                _ => t,
            };
            match decoder.as_mut() {
                None => {
                    // A caption's PES payload can carry several data groups
                    // and only the statements are of any interest. See
                    // [`crate::caption`].
                    caption::data_groups(data, |id, body| {
                        if !caption::is_statement(id) {
                            return;
                        }
                        // The pictures of the characters no code stands
                        // for, which arrive beside the words and are taken
                        // in first: the cell a line writes is defined in
                        // the statement that writes it.
                        layout.glyphs(body);
                        caption::text_units(body, &mut units);
                        if units.is_empty() {
                            return;
                        }
                        let written = layout.statement(&units);
                        if written.pages.is_empty() {
                            // The statement that only clears the plane,
                            // which is how a caption comes down.
                            events.push(Event {
                                at,
                                until: None,
                                said: Said::Clear,
                            });
                        }
                        // A statement that times itself carries more than
                        // one, each with its own moment. See
                        // [`caption::Page`].
                        for page in written.pages {
                            events.push(Event {
                                at: past(at + f64::from(page.at)),
                                until: page.until.map(|u| past(at + f64::from(u))),
                                said: Said::Shown(Shown::Text {
                                    plane: written.plane,
                                    runs: page.runs,
                                }),
                            });
                        }
                    });
                }
                Some(decoder) => {
                    // Not decoded at all: see `pgs::oversized`.
                    if kind == Kind::Graphics && crate::pgs::oversized(data) {
                        continue;
                    }
                    // A display set is shown at its composition's time. The
                    // decoder answers at the set's END, whose packet is timed
                    // for when the set has been decoded -- up to 70 ms before
                    // the composition's -- and a line timed by it went up
                    // that much before the cut, which carries the
                    // composition's time, shows it.
                    if kind == Kind::Graphics
                        && crate::pgs::segments(data).any(|(k, _)| k == crate::pgs::PCS)
                    {
                        composed = Some(at);
                    }
                    let mut sub = ff::codec::subtitle::Subtitle::new();
                    if !decoder.decode(&packet, &mut sub).unwrap_or(false) {
                        // A DVD's unit with nothing to show is one that takes
                        // the last down (see `convert_subpicture` in
                        // `cut.rs`) where it acts: a stop can run at a delay
                        // of its own, and the cut takes the line down there.
                        // A Blu-ray's graphics decode nothing for every
                        // segment but the last of a set, so there it is only
                        // a packet read.
                        if kind == Kind::Subpicture {
                            events.push(Event {
                                at: at + vobsub::acts_after(data),
                                until: None,
                                said: Said::Clear,
                            });
                        }
                        continue;
                    }
                    let drawn = match kind {
                        // A unit is timed by itself: up at its start, down at
                        // the stop it names, as the cut converts it
                        // (`pgs::write::Composer::show_drawn`).
                        Kind::Subpicture => {
                            vobsub::drawn_from(&sub).map(|d| vobsub::timed_by(d, data))
                        }
                        _ => vobsub::drawn_from(&sub),
                    };
                    let at = match kind {
                        Kind::Graphics => composed.take().unwrap_or(at),
                        _ => at,
                    };
                    let placed = placed_on(decoder, screen);
                    let (from, until) = drawn
                        .as_ref()
                        .map_or((0.0, None), |d| (d.from, d.until.map(|u| at + u)));
                    // All of it off the screen is nothing to see.
                    let said = match drawn.and_then(|d| on_screen(placed, d)) {
                        // Made into its PNG now only where the window holds
                        // a great deal of pictures not made yet: a stream of
                        // full-screen ones, which no disc sends.
                        Some(drawn) if held > HELD_MOST => Said::Shown(picture(placed, &drawn)?),
                        Some(drawn) => {
                            held += drawn.indices.len();
                            Said::Drawn {
                                screen: placed,
                                drawn,
                            }
                        }
                        None => Said::Clear,
                    };
                    events.push(Event {
                        at: at + from,
                        until,
                        said,
                    });
                }
            }
        }
        // A page a statement times for itself goes up after the statement
        // that carried it, and the next statement may have arrived by then.
        // Put back in order, because that is what [`Reader::at`] searches;
        // stable, so two things said at the same instant stay in the order
        // the recording said them.
        events.extend(carried);
        events.sort_by(|a, b| a.at.partial_cmp(&b.at).unwrap_or(std::cmp::Ordering::Equal));
        self.events = events;
        // Answered from here only where some of the lookback is still behind
        // the instant: an instant a second after `from` has a second of it,
        // and a subtitle that went up before `from` and is still standing
        // was answered as nothing. Stepping back past this reads again.
        let near = if from > 0.0 { from + lookback / 3.0 } else { from };
        self.window = Some((near, to));
        Ok(())
    }

}

/// How far the recording after a join of two overlapping recordings of one
/// channel is ahead of the one before it, for one instant of the broadcast:
/// from where the earlier one stops (`ends`) to the later one's first entry
/// point, as `read_caption_before` in `cut.rs` measures it. 0 for every other
/// join.
fn overlap_shift(src: &crate::Source, j: &crate::restamp::Seam) -> f64 {
    if j.ends >= j.time {
        return 0.0;
    }
    let fd = src.video.frame_duration();
    let first = src.points.iter().find(|p| p.time >= j.time - fd / 2.0).map(|p| p.time);
    let shift = first.map_or(j.time - j.ends, |f| f - j.ends);
    if shift.is_finite() && shift > 0.0 { shift } else { 0.0 }
}

/// The part of a decoded subtitle that lies on the screen, or `None` where
/// none of it does.
///
/// A DVD's unit states its corners in twelve bits, so one can ask for 4096
/// dots square over a picture of 720 x 480 -- sixteen megabytes held and
/// sixty-four made into a PNG, a picture, for dots nobody sees. A disc
/// draws inside its screen, so for every real one this is the whole picture
/// as it was.
fn on_screen(screen: (u16, u16), drawn: Drawn) -> Option<Drawn> {
    let width = drawn.width.min(screen.0.saturating_sub(drawn.x));
    let height = drawn.height.min(screen.1.saturating_sub(drawn.y));
    if width == 0 || height == 0 {
        return None;
    }
    if (width, height) == (drawn.width, drawn.height) {
        return Some(drawn);
    }
    let (w, h) = (usize::from(width), usize::from(height));
    let indices = drawn
        .indices
        .chunks_exact(usize::from(drawn.width))
        .take(h)
        .flat_map(|row| &row[..w])
        .copied()
        .collect();
    Some(Drawn {
        width,
        height,
        indices,
        ..drawn
    })
}

/// One decoded subtitle, as a picture a window can put up.
fn picture(screen: (u16, u16), drawn: &Drawn) -> Result<Shown> {
    Ok(Shown::Picture {
        screen,
        x: drawn.x,
        y: drawn.y,
        width: drawn.width,
        height: drawn.height,
        png: png(drawn)?,
    })
}

/// The screen a decoded picture's position is measured against.
///
/// Not always the picture the subtitles are drawn over. A display set names
/// the screen it was composed for, and the decoder takes that on as its own
/// size: a UHD disc's graphics are composed for 1920 x 1080 over a picture
/// twice that, and placed against the picture they came out at half the
/// size, in the top left quarter of it. A DVD's decoder keeps the size it
/// was opened with, which is the picture's.
fn placed_on(decoder: &ff::codec::decoder::Subtitle, picture: (u16, u16)) -> (u16, u16) {
    let (w, h) = unsafe {
        let p = decoder.as_ptr();
        ((*p).width, (*p).height)
    };
    match (u16::try_from(w), u16::try_from(h)) {
        (Ok(w), Ok(h)) if w > 0 && h > 0 => (w, h),
        _ => picture,
    }
}

/// A decoder for the pictures one of the disc formats carries.
///
/// A DVD's needs the palette handed to it in the text an `.idx` is written
/// in, which is the one thing about a DVD's subtitles that is not in the
/// stream at all; a Blu-ray's carries its own colours and needs only the
/// screen.
fn pictures_decoder(
    id: ff::codec::Id,
    screen: (u16, u16),
    palette: Option<&vobsub::Palette>,
) -> Result<ff::codec::decoder::Subtitle> {
    let mut ctx = ff::codec::context::Context::new();
    let told = palette.map(|p| {
        let colours: Vec<String> = p.0.iter().map(|c| format!("{c:06x}")).collect();
        format!(
            "size: {}x{}\npalette: {}\n",
            screen.0,
            screen.1,
            colours.join(", ")
        )
    });
    unsafe {
        let p = ctx.as_mut_ptr();
        (*p).codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_SUBTITLE;
        (*p).codec_id = id.into();
        (*p).width = screen.0 as i32;
        (*p).height = screen.1 as i32;
        if let Some(told) = told {
            let n = told.len();
            let room = n + ff::ffi::AV_INPUT_BUFFER_PADDING_SIZE as usize;
            let buf = ff::ffi::av_mallocz(room) as *mut u8;
            if buf.is_null() {
                return Err(anyhow!("no room for the palette"));
            }
            std::ptr::copy_nonoverlapping(told.as_ptr(), buf, n);
            (*p).extradata = buf;
            (*p).extradata_size = n as i32;
        }
    }
    Ok(ctx.decoder().subtitle()?)
}

/// A decoded subtitle written as a PNG.
///
/// Cropped to the subtitle's own rectangle, which is where it was already:
/// what libavcodec hands back is the picture and where on the screen it
/// goes, and a page can place a small image far more cheaply than it can
/// place a screen-sized one that is transparent nearly everywhere.
fn png(drawn: &Drawn) -> Result<Vec<u8>> {
    let (w, h) = (drawn.width as u32, drawn.height as u32);
    if w == 0 || h == 0 {
        return Err(anyhow!("a subtitle with no picture in it"));
    }
    let codec = ff::encoder::find(ff::codec::Id::PNG).ok_or_else(|| anyhow!("no PNG encoder"))?;
    let mut enc = ff::codec::context::Context::new_with_codec(codec)
        .encoder()
        .video()?;
    enc.set_width(w);
    enc.set_height(h);
    enc.set_format(ff::format::Pixel::RGBA);
    enc.set_time_base(ff::Rational::new(1, 25));
    let mut enc = enc.open_as(codec)?;

    let mut frame = ff::frame::Video::new(ff::format::Pixel::RGBA, w, h);
    let stride = frame.stride(0);
    let data = frame.data_mut(0);
    for row in 0..h as usize {
        for col in 0..w as usize {
            let index = drawn.indices[row * w as usize + col] as usize;
            let (r, g, b, a) = drawn.palette.get(index).copied().unwrap_or((0, 0, 0, 0));
            let at = row * stride + col * 4;
            data[at] = r;
            data[at + 1] = g;
            data[at + 2] = b;
            data[at + 3] = a;
        }
    }
    frame.set_pts(Some(0));
    enc.send_frame(&frame)?;
    enc.send_eof()?;
    let mut out = Vec::new();
    let mut packet = ff::Packet::empty();
    while enc.receive_packet(&mut packet).is_ok() {
        out.extend_from_slice(packet.data().unwrap_or(&[]));
        packet = ff::Packet::empty();
    }
    if out.is_empty() {
        return Err(anyhow!("the PNG encoder produced nothing"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(pid: i32, kind: crate::TextKind, format: crate::TextFormat) -> crate::CaptionInfo {
        crate::CaptionInfo {
            stream_index: 0,
            pid,
            language: None,
            time_base: 0.0,
            kind,
            format,
            base: 0.0,
        }
    }

    fn drawn(pid: i32) -> crate::GraphicsInfo {
        crate::GraphicsInfo {
            stream_index: 0,
            pid,
            language: Some("eng".into()),
            time_base: 0.0,
        }
    }

    /// A broadcast lists its caption stream and its crawl in the map in
    /// whichever order it pleases. The list a window offers does not.
    #[test]
    fn the_subtitles_come_before_the_crawl_whichever_way_the_map_had_them() {
        use crate::{TextFormat::Arib, TextKind::*};
        let crawl_first = [text(0x1c02, Superimpose, Arib), text(0x120f, Caption, Arib)];
        assert_eq!(
            tracks(&crawl_first, &[], &[])
                .iter()
                .map(|t| (t.kind, t.id))
                .collect::<Vec<_>>(),
            [(Kind::Caption, 0x120f), (Kind::Superimpose, 0x1c02)]
        );
        // And the other way round comes out the same, rather than reversed.
        let caption_first = [text(0x0130, Caption, Arib), text(0x0138, Superimpose, Arib)];
        assert_eq!(
            tracks(&caption_first, &[], &[])
                .iter()
                .map(|t| (t.kind, t.id))
                .collect::<Vec<_>>(),
            [(Kind::Caption, 0x0130), (Kind::Superimpose, 0x0138)]
        );
        // A 4K recording's subtitles are subtitles, and go where those go.
        use crate::TextFormat::Ttml;
        let four_k = [text(0x1c00, Superimpose, Arib), text(0x1c01, Caption, Ttml)];
        assert_eq!(
            tracks(&four_k, &[], &[])
                .iter()
                .map(|t| t.kind)
                .collect::<Vec<_>>(),
            [Kind::Ttml, Kind::Superimpose]
        );
    }

    /// A Matroska file numbers none of its streams, so its two subtitle
    /// tracks both came in as 0. Each is told apart by its stream; a
    /// transport stream's keep their PIDs.
    #[test]
    fn two_tracks_of_one_number_are_told_apart_by_their_streams() {
        let at = |pid: i32, stream_index: usize| crate::GraphicsInfo {
            stream_index,
            ..drawn(pid)
        };
        let got = tracks(&[], &[at(0, 2), at(0, 3)], &[]);
        assert_eq!(
            got.iter().map(|t| (t.id, t.stream)).collect::<Vec<_>>(),
            [(-3, Some(2)), (-4, Some(3))]
        );
        let got = tracks(&[], &[at(0x1200, 3), at(0x1201, 4)], &[]);
        assert_eq!(
            got.iter().map(|t| (t.id, t.stream)).collect::<Vec<_>>(),
            [(0x1200, None), (0x1201, None)]
        );
        // One alone on 0 keeps its number in the menu and is read by its
        // stream: the subtitles the menu leaves out are on 0 as well.
        let got = tracks(&[], &[at(0, 1)], &[]);
        assert_eq!(
            got.iter().map(|t| (t.id, t.stream)).collect::<Vec<_>>(),
            [(0, Some(1))]
        );
        // A caption and a display set on one number: both renumbered, and
        // the one alone keeps its own.
        let caption = crate::CaptionInfo {
            stream_index: 2,
            ..text(0, crate::TextKind::Caption, crate::TextFormat::Arib)
        };
        let got = tracks(&[caption], &[at(0, 3), at(7, 4)], &[]);
        assert_eq!(
            got.iter().map(|t| t.id).collect::<Vec<_>>(),
            [-3, -4, 7]
        );
    }

    /// A UHD disc's graphics are composed for 1920 x 1080 over a picture
    /// twice that, and a subtitle is placed on the screen its set names.
    /// And a set naming a screen no disc has is not drawn out at that size.
    #[test]
    fn a_display_set_is_placed_on_the_screen_it_names() {
        crate::init().expect("libav");
        let set = |screen: (u16, u16), width: u16, height: u16| -> Vec<u8> {
            let indices = vec![1u8; usize::from(width) * usize::from(height)];
            let palette = [(0, 0, 0, 0), (255, 255, 255, 255)];
            let picture = crate::pgs::write::Picture {
                x: 100,
                y: 900,
                width,
                height,
                indices: &indices,
                palette: &palette,
            };
            crate::pgs::write::draw(screen, 1, 1.0, &picture)
                .into_iter()
                .flat_map(|h| h.data)
                .collect()
        };
        let uhd = (3840, 2160);
        let mut decoder =
            pictures_decoder(ff::codec::Id::HDMV_PGS_SUBTITLE, uhd, None).expect("a decoder");
        let mut sub = ff::codec::subtitle::Subtitle::new();
        let packet = ff::Packet::copy(&set((1920, 1080), 64, 8));
        assert!(!crate::pgs::oversized(packet.data().expect("data")));
        assert!(crate::pgs::oversized(&set((16000, 16000), 5000, 8)));
        assert!(decoder.decode(&packet, &mut sub).expect("decodes"));
        let drawn = vobsub::drawn_from(&sub).expect("draws");
        assert_eq!((drawn.x, drawn.y, drawn.width), (100, 900, 64));
        assert_eq!(placed_on(&decoder, uhd), (1920, 1080));

        let mut sub = ff::codec::subtitle::Subtitle::new();
        let packet = ff::Packet::copy(&set((16000, 16000), 5000, 5000));
        assert!(decoder.decode(&packet, &mut sub).expect("decodes"));
        assert!(vobsub::drawn_from(&sub).is_none(), "5000 dots square is no subtitle");
    }

    /// A unit can state corners far off its screen; only what is on the
    /// screen is made into the picture a window puts up.
    #[test]
    fn a_picture_is_cut_to_its_screen() {
        crate::init().expect("libav");
        let big = Drawn {
            x: 700,
            y: 0,
            width: 4096,
            height: 4096,
            indices: vec![1; 4096 * 4096],
            palette: vec![(0, 0, 0, 0), (255, 255, 255, 255)],
            until: None,
            from: 0.0,
            forced: false,
        };
        let off = Drawn { x: 720, indices: vec![1; 4], width: 2, height: 2, palette: big.palette.clone(), ..big };
        let cut = on_screen((720, 480), big).expect("on the screen");
        assert_eq!((cut.x, cut.width, cut.height, cut.indices.len()), (700, 20, 480, 20 * 480));
        let Shown::Picture { width, height, .. } = picture((720, 480), &cut).expect("drawn") else {
            panic!("a picture");
        };
        assert_eq!((width, height), (20, 480));
        assert!(on_screen((720, 480), off).is_none());
    }

    /// Two tracks of one kind keep the order the recording named them in:
    /// that is all a disc says about which of its two English subtitles is
    /// which.
    #[test]
    fn two_of_a_kind_stay_as_the_recording_had_them() {
        let two = [drawn(0x1201), drawn(0x1200)];
        assert_eq!(
            tracks(&[], &two, &[]).iter().map(|t| t.id).collect::<Vec<_>>(),
            [0x1201, 0x1200]
        );
    }
}
