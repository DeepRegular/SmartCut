//! The graphics a Blu-ray draws its subtitles with, and what a cut owes them
//! at either end of a kept range.
//!
//! A broadcast writes its subtitles: each ARIB statement is one packet that
//! says what to put on the plane, and carrying one across a cut is carrying
//! one packet. A disc draws them instead. What travels is a *display set* --
//! a composition saying where things go, a window, a palette, and the
//! picture itself run-length coded -- and each piece is its own PES packet
//! with its own timestamp:
//!
//!   PCS  WDS  PDS  ODS  END      the subtitle appears
//!   PCS  WDS  END                and later, the plane is cleared
//!
//! So the packets are timed the way a caption's are and travel the same way,
//! but they are timed *in groups*, and a group means nothing in halves. That
//! is the whole of the difference, and it comes to three rules:
//!
//!   * a display set is carried whole or not at all,
//!   * what was on screen when a range opens has to be put up again, since
//!     the set that drew it was left behind with the material before the cut,
//!   * and what is on screen when a range ends has to be taken down, since
//!     the set that would have cleared it was left behind with the material
//!     after the cut.
//!
//! Both ends are answered with bytes already in the stream. The set to put
//! up is one that was read and held; the set to take down is the standing
//! one's own composition with its objects removed, which is what the disc
//! itself sends to clear a plane.
//!
//! ## What a disc actually sends
//!
//! Measured over half an hour of one disc's feature: 1334 display sets, of
//! which 386 open an epoch, 561 are acquisition points -- the same subtitle
//! sent again, whole, so that a player joining mid-way has it -- and 387
//! clear the plane. A subtitle stands for 2.3 seconds at the median and for
//! 116 at the longest, but the gap between one self-contained set and the
//! next never exceeds 2.8 seconds: however long a subtitle stays up, this
//! disc keeps re-sending it.
//!
//! That is what makes the opening rule cheap. The set to put up again is
//! nearly always a few seconds back, and [`LOOKBACK`] is the window the
//! cutter reads before a range for it. Not every disc sends acquisition
//! points, and on one that does not a subtitle standing longer than the
//! window is lost at that one boundary -- which is what happens today to
//! every subtitle on every disc.

use anyhow::Result;
use std::io::Write;

/// A composition: where the objects go and what state the epoch is in.
pub const PCS: u8 = 0x16;
/// A window: the rectangle of the plane the composition draws inside.
pub const WDS: u8 = 0x17;
/// The end of a display set. Every set has one and it carries nothing.
pub const END: u8 = 0x80;

/// How far before a kept range the graphics are read, so that whatever is on
/// screen at the cut can be put up again.
///
/// Eight seconds, from what discs do rather than from what the format
/// allows: the disc measured in this module's notes never leaves more than
/// 2.8 seconds between one self-contained display set and the next, and 99
/// subtitles in 100 stand for less than 6 seconds. So this covers a disc
/// that re-sends its subtitles several times over, and covers all but the
/// longest-standing subtitle on a disc that never re-sends one at all.
///
/// It is read, not decoded: eight seconds of a disc's stream is a second of
/// reading, once per kept range, and only where the recording has graphics
/// in it at all.
pub const LOOKBACK: f64 = 8.0;

/// One packet of a display set, held for as long as it may need to be sent
/// again.
///
/// The times are the recording's own, rebased: seconds from the start of the
/// recording, which is what everything else in the cutter is measured in.
#[derive(Debug, Clone)]
pub struct Held {
    pub pts: f64,
    pub dts: f64,
    pub data: Vec<u8>,
}

/// The segments one packet carries.
///
/// Usually exactly one -- a disc gives every segment its own PES packet --
/// but the format allows several to share one and a demuxer hands over what
/// it was given, so this reads a run rather than a single header.
pub fn segments(data: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    let mut at = 0usize;
    std::iter::from_fn(move || {
        let head = data.get(at..at.checked_add(3)?)?;
        let len = u16::from_be_bytes([head[1], head[2]]) as usize;
        let body = data.get(at + 3..at + 3 + len)?;
        at += 3 + len;
        Some((head[0], body))
    })
}

/// The widest and tallest picture a display set may carry here, which is
/// what [`crate::vobsub::drawn_from`] takes out of a decoder: a disc composes
/// on 1920 x 1080.
const MOST_DOTS: u16 = 4096;

/// Whether this packet carries a picture bigger than any disc draws.
///
/// The decoder takes the screen a composition names as its own limit, so a
/// crafted set can name 16000 dots square and an object that size -- and
/// libavcodec lays that out as one byte a dot before anything here can turn
/// it away: a quarter of a gigabyte per set, from a set of a few kilobytes
/// of long runs. Such a packet is not handed to the decoder at all.
pub fn oversized(data: &[u8]) -> bool {
    segments(data).any(|(kind, body)| {
        // The shape is in the first segment of an object only: its id, its
        // version, the flags, three bytes of length, then the width and
        // height.
        kind == write::ODS
            && body.get(3).is_some_and(|flags| flags & 0x80 != 0)
            && body.get(7..11).is_some_and(|shape| {
                u16::from_be_bytes([shape[0], shape[1]]) > MOST_DOTS
                    || u16::from_be_bytes([shape[2], shape[3]]) > MOST_DOTS
            })
    })
}

/// What a composition says about itself.
///
/// Only the three fields a cut has to act on, out of the eleven bytes every
/// composition opens with: the screen it is drawn on, the rate it is shown
/// at, its own number, its state, its palette, and how many objects it puts
/// up. `state` is why a set can be put up again at all -- an epoch start or
/// an acquisition point carries its own palette and its own picture, and a
/// normal case does not: it changes a composition whose pieces arrived
/// earlier and cannot stand alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Composition {
    pub number: u16,
    pub state: u8,
    pub objects: u8,
}

/// A composition that carries everything it needs: an epoch start.
pub const EPOCH_START: u8 = 0x80;
/// The same subtitle sent again, whole, for a player that joined late.
pub const ACQUISITION: u8 = 0x40;
/// The epoch of the clip before carried on into this one. See [`Plane::feed`].
const EPOCH_CONTINUE: u8 = 0xC0;

impl Composition {
    /// Whether this set can be put up on its own, without whatever came
    /// before it.
    pub fn self_contained(&self) -> bool {
        matches!(self.state, EPOCH_START | ACQUISITION)
    }
}

/// Read a composition off a PCS body. `None` where the body is too short to
/// be one, which is a damaged recording rather than a format this does not
/// know: the fields read here have been in the same places since the format
/// was written.
pub fn composition(body: &[u8]) -> Option<Composition> {
    Some(Composition {
        number: u16::from_be_bytes([*body.get(5)?, *body.get(6)?]),
        state: *body.get(7)? & 0xC0,
        objects: *body.get(10)?,
    })
}

/// Rewrite a composition body as the one that clears the plane.
///
/// The disc's own clear is this and nothing else: the same screen, the same
/// palette, a fresh composition number, no objects. Copying the standing
/// composition rather than writing eleven bytes from nothing keeps the
/// screen size and the frame rate the disc declared, which are the two
/// fields a player has been known to check.
fn cleared(body: &[u8]) -> Vec<u8> {
    let mut out = body[..11.min(body.len())].to_vec();
    out.resize(11, 0);
    let next = composition(body).map_or(0, |c| c.number.wrapping_add(1));
    out[5..7].copy_from_slice(&next.to_be_bytes());
    out[7] = 0x00; // a normal case: the epoch continues, with nothing in it
    out[8] = 0x00; // and no palette update
    out[10] = 0x00; // and no objects, which is what empties the plane
    out
}

/// Whether this display set changes a subtitle that is up -- moves it, fades
/// it by its palette -- rather than bringing its own or taking it down: it
/// draws nothing for a player that was not sent what it changes.
///
/// An acquisition point is one of these. It carries all it shows, but it is
/// for a player that begins there: one playing on from the set before it
/// passes it over, having the line already. A range that opened a picture
/// before one wrote it straight after the clear of the range before, with
/// nothing that opens an epoch in between, and the line it repeats was not
/// put up at all by a player that keeps to that.
pub fn builds_on_another(set: &[Held]) -> bool {
    set.iter()
        .flat_map(|h| segments(&h.data))
        .find(|(kind, _)| *kind == PCS)
        .and_then(|(_, body)| composition(body))
        .is_some_and(|c| c.state != EPOCH_START && c.objects > 0)
}

/// The object each place of a composition puts up, in order. `None` where the
/// composition stops short of what it says it holds.
fn shows(opening: &[u8]) -> Option<Vec<[u8; 2]>> {
    // Each object's place: its id, its window, whether it is cropped, and
    // where it goes; eight bytes, and eight more of a crop.
    let mut at = 11;
    let mut out = Vec::new();
    for _ in 0..*opening.get(10)? {
        let place = opening.get(at..at + 8)?;
        out.push([place[0], place[1]]);
        at += if place[3] & 0x80 != 0 { 16 } else { 8 };
    }
    Some(out)
}

/// Whether a set brings the palette and every picture its composition names.
fn brings_all(set: &[Held], opening: &[u8]) -> bool {
    let has = |kind: u8, id: &[u8]| {
        set.iter().flat_map(|h| segments(&h.data)).any(|(k, body)| k == kind && body.starts_with(id))
    };
    opening.get(9..10).is_some_and(|palette| has(write::PDS, palette))
        && shows(opening).is_some_and(|ids| !ids.is_empty() && ids.iter().all(|id| has(write::ODS, id)))
}

/// A line and the changes made to it since, as one set that puts it up the
/// way it last stood: the last one's composition and window, with the colours
/// and the pictures as they ended up, at the first one's times.
///
/// A line that fades in is one of these for as long as it stands. Sent again
/// step by step it faded in again where every range inside it opened, over a
/// tenth to a third of a second, and one a second picture was added to stood
/// without it for the first picture or two.
///
/// Every palette and picture the epoch sent is kept, not only those on
/// screen: what the recording sends next may show one again without sending
/// it again.
///
/// `None` where there is nothing to fold, or where the last composition shows
/// a picture none of the sets brought: those are sent again as they came.
fn folded(sets: &[Vec<Held>]) -> Option<Vec<Held>> {
    let (first, changes) = sets.split_first().filter(|(_, changes)| !changes.is_empty())?;
    let of = |set: &'_ [Held], kind: u8| -> Vec<Vec<u8>> {
        set.iter()
            .flat_map(|h| segments(&h.data))
            .filter(|(k, _)| *k == kind)
            .map(|(_, body)| body.to_vec())
            .collect()
    };
    let mut opening = of(changes.last()?, PCS).pop()?;
    // A picture is one or more segments behind its id, the first of them
    // marked; sent again it replaces the one before.
    let mut pictures: Vec<([u8; 2], Vec<Vec<u8>>)> = Vec::new();
    for body in sets.iter().flat_map(|set| of(set, write::ODS)) {
        let (id, opens) = ([*body.first()?, *body.get(1)?], body.get(3)? & 0x80 != 0);
        match pictures.iter_mut().find(|(had, _)| *had == id) {
            Some((_, parts)) if opens => *parts = vec![body],
            Some((_, parts)) => parts.push(body),
            None => pictures.push((id, vec![body])),
        }
    }
    if !shows(&opening)?.iter().all(|id| pictures.iter().any(|(had, _)| had == id)) {
        return None;
    }
    *opening.get_mut(8)? = 0x00; // the colours come with it, and not on their own
    // A palette segment gives some of a palette's 256 colours, five bytes
    // each behind its id and version, and leaves the others as they were.
    type Colours = std::collections::BTreeMap<u8, Vec<u8>>;
    let mut palettes: Vec<(Vec<u8>, Colours)> = Vec::new();
    for body in sets.iter().flat_map(|set| of(set, write::PDS)) {
        let head = body.get(..2)?;
        let k = match palettes.iter().position(|(h, _)| h[0] == head[0]) {
            Some(k) => k,
            None => {
                palettes.push((head.to_vec(), Colours::new()));
                palettes.len() - 1
            }
        };
        palettes[k].0 = head.to_vec();
        for colour in body[2..].chunks_exact(5) {
            palettes[k].1.insert(colour[0], colour.to_vec());
        }
    }
    let window = sets.iter().rev().find_map(|set| of(set, WDS).pop());
    let colours = palettes
        .into_iter()
        .map(|(head, colours)| head.into_iter().chain(colours.into_values().flatten()).collect());
    // One segment to a packet, as a disc has them, each at the time the first
    // set gave that kind: the nth at its nth, and one more than it had at its
    // last, or where it had none at the time the segment before is decoded.
    let mut out: Vec<Held> = Vec::new();
    let mut put = |kind: u8, bodies: Vec<Vec<u8>>| {
        let times: Vec<(f64, f64)> = first
            .iter()
            .flat_map(|h| segments(&h.data).filter(|(k, _)| *k == kind).map(|_| (h.pts, h.dts)))
            .collect();
        for (n, body) in bodies.iter().enumerate() {
            let at = times.get(n).or(times.last()).copied();
            let (pts, dts) = at.or(out.last().map(|h| (h.dts, h.dts)))?;
            out.push(Held { pts, dts, data: packed(kind, body) });
        }
        Some(())
    };
    put(PCS, vec![opening])?;
    put(WDS, window.into_iter().collect())?;
    put(write::PDS, colours.collect())?;
    put(write::ODS, pictures.into_iter().flat_map(|(_, parts)| parts).collect())?;
    put(END, vec![Vec::new()])?;
    Some(out)
}

/// A packet that carries several segments, as one packet for each.
///
/// A disc gives every segment a PES packet of its own. A Matroska file has a
/// whole display set in one block, and written on as it came the set went
/// into a disc or an `.m2ts` as a single PES packet: libavcodec reads on
/// through it, but a player that takes one segment out of a packet, which is
/// all the format has it expect, was given a composition and no picture.
///
/// One whose bytes are not all segments is damage, and stays as it is. So does
/// one of more segments than any set has: a Matroska block can be all empty
/// ones, three bytes each, and taken apart it held twenty times its size.
fn apart(held: Held) -> Vec<Held> {
    if segments(&held.data).nth(MAX_SET_PACKETS).is_some() {
        return vec![held];
    }
    let parts: Vec<Vec<u8>> = segments(&held.data).map(|(kind, body)| packed(kind, body)).collect();
    if parts.len() < 2 || parts.iter().map(Vec::len).sum::<usize>() != held.data.len() {
        return vec![held];
    }
    parts.into_iter().map(|data| Held { pts: held.pts, dts: held.dts, data }).collect()
}

/// One segment wrapped back up as a packet's worth of bytes.
fn packed(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(3 + body.len());
    out.push(kind);
    out.extend_from_slice(&(body.len() as u16).to_be_bytes());
    out.extend_from_slice(body);
    out
}

/// What one graphics stream has on screen, and what it would take to say so
/// again.
///
/// Fed every packet of the stream in the order the recording carries them,
/// including the ones before a kept range begins -- which is the point: the
/// set that drew what is on screen at the cut is one of those.
#[derive(Debug, Default, Clone)]
pub struct Plane {
    /// Packets of the set being read, which is not a set until its END.
    building: Vec<Held>,
    /// What `building` holds, in bytes of payload, kept as it grows.
    building_bytes: usize,
    /// The composition and the window that set carries, as they arrive.
    /// A set with no composition in it is not a set at all: that is what a
    /// read joining half way through hands over.
    opening: Option<Vec<u8>>,
    framing: Option<Vec<u8>>,
    /// Whether the last complete set left anything on screen.
    occupied: bool,
    /// The last complete set that could stand alone, and every set since
    /// that changed what it put up -- a normal case that moves a subtitle,
    /// fades it by its palette, or shows an object the epoch sent earlier.
    /// Kept whole, because putting it up again is sending them again: the
    /// self-contained set alone put up what was there before the changes.
    standing: Vec<Vec<Held>>,
    /// What `standing` holds, in bytes of payload.
    standing_bytes: usize,
    /// The composition and window of the last complete set, whatever it did,
    /// which is what the clear is built out of. Taken from the last rather
    /// than from the standing one so that a composition which moved a
    /// subtitle is cleared out of the window it was moved to.
    last: Option<(Vec<u8>, Option<Vec<u8>>)>,
}

/// The most a display set being put together is allowed to hold.
const MAX_SET_BYTES: usize = 64 << 20;
/// The most sets kept to put one subtitle up again: its own and the changes
/// made to it since. A fade is a few dozen palette updates; past this they
/// are made one set ([`folded`]), and where they cannot be the later ones are
/// not sent again.
const MAX_CHAIN: usize = 64;
/// And the most packets: a set of the largest objects is a few thousand.
const MAX_SET_PACKETS: usize = 1 << 16;

impl Plane {
    /// Forget everything, for a read that starts somewhere else.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Take one packet of the stream, and hand back the display set it
    /// completes.
    ///
    /// Nothing comes back until the END arrives, which is what makes a set
    /// the unit a cut carries: what is handed over is whole or is not handed
    /// over. A read that begins in the middle of one contributes to nothing
    /// and changes nothing.
    ///
    /// The same packets may be fed twice -- the lookback and the range's own
    /// read overlap -- and a set completed twice is the same set with the
    /// same effect on the plane. What decides whether it is *written* twice
    /// is where its first packet falls, which is the caller's business.
    pub fn feed(&mut self, held: Held) -> Option<Vec<Held>> {
        let mut ends = false;
        for (kind, body) in segments(&held.data) {
            match kind {
                // A composition opens a set. Anything still being built when
                // one arrives was never finished -- a read that began in the
                // middle of a set -- and is not part of this one.
                PCS => {
                    self.building.clear();
                    self.building_bytes = 0;
                    self.opening = Some(body.to_vec());
                    self.framing = None;
                }
                WDS => self.framing = Some(body.to_vec()),
                END => ends = true,
                _ => {}
            }
        }
        self.building_bytes += held.data.len();
        self.building.extend(apart(held));
        if !ends {
            // A set is a screenful of subtitle: a few megabytes on a UHD disc
            // at the very most. One that has not ended by far more than that
            // is not going to, and holding every packet of the stream until
            // it does was memory without limit. Counted in packets too: a
            // stream of tiny ones stays under the bytes and still grows.
            if self.building_bytes > MAX_SET_BYTES || self.building.len() > MAX_SET_PACKETS {
                self.building.clear();
                self.building_bytes = 0;
                // What was being built is gone, and an END that turns up
                // later closes nothing it began.
                self.opening = None;
                self.framing = None;
            }
            return None;
        }
        self.building_bytes = 0;
        let set = std::mem::take(&mut self.building);
        let opening = self.opening.take()?;
        let framing = self.framing.take();
        let c = composition(&opening)?;
        self.occupied = c.objects > 0;
        let bytes: usize = set.iter().map(|h| h.data.len()).sum();
        // The other state that carries everything, at the head of a clip that
        // plays on from the one before it: opened on its own, that clip has
        // nothing in front of it for the set to change. Where there is, it is
        // a change like any other: the epoch goes on, and what it sent before
        // may be shown again without being sent again.
        let alone = self.standing.is_empty();
        let whole = c.self_contained()
            || (c.state == EPOCH_CONTINUE && alone && brings_all(&set, &opening));
        if whole {
            self.standing = vec![set.clone()];
            self.standing_bytes = bytes;
        } else if !self.standing.is_empty() {
            if self.standing.len() >= MAX_CHAIN {
                if let Some(whole) = folded(&self.standing) {
                    self.standing_bytes = whole.iter().map(|h| h.data.len()).sum();
                    self.standing = vec![whole];
                }
            }
            // Only a chain that has its beginning: a normal case on its own
            // changes pieces this read never saw.
            if self.standing.len() < MAX_CHAIN && self.standing_bytes + bytes <= MAX_SET_BYTES {
                self.standing.push(set.clone());
                self.standing_bytes += bytes;
            }
        }
        self.last = Some((opening, framing));
        Some(set)
    }

    /// Whether anything is on screen.
    pub fn occupied(&self) -> bool {
        self.occupied
    }

    /// Whether a display set is part-read: packets have arrived and the END
    /// that completes them has not.
    ///
    /// What a reader does with this is finish the set before it stops. A set
    /// straddling the end of a stretch being read is one set, and the reader
    /// that began it is the only one that will ever have all of it: the next
    /// read starts inside it and, having missed the composition, throws the
    /// rest away.
    pub fn building(&self) -> bool {
        !self.building.is_empty()
    }

    /// The set to send again so that a range opens with what was on screen,
    /// timed to land at `at`.
    ///
    /// The set keeps its own internal spacing -- a display set decodes over
    /// several milliseconds and its pieces say so -- and is moved bodily so
    /// that the earliest of those instants is `at`. So the subtitle appears
    /// the same fraction of a second into the range that it would have taken
    /// to decode anywhere else, which is under a tenth of one.
    ///
    /// The composition is marked as opening an epoch whatever it was before.
    /// It is: nothing of this stream reached the output before it.
    ///
    /// The sets that changed it since are folded into it (see [`folded`]).
    /// Where they cannot be they follow it, each moved the same way to begin just after the one
    /// before it has been shown, so the subtitle is put up as it last stood
    /// within a few hundredths of a second.
    pub fn replay(&self, at: f64) -> Vec<Held> {
        if !self.occupied || self.standing.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut at = at;
        let whole = folded(&self.standing).map(|set| [set]);
        let sets = whole.as_ref().map_or(&self.standing[..], |one| &one[..]);
        for (k, set) in sets.iter().enumerate() {
            let first = set
                .iter()
                .map(|h| h.dts.min(h.pts))
                .fold(f64::INFINITY, f64::min);
            let last = set
                .iter()
                .map(|h| h.dts.max(h.pts))
                .fold(f64::NEG_INFINITY, f64::max);
            if !first.is_finite() || !last.is_finite() {
                return if k == 0 { Vec::new() } else { out };
            }
            out.extend(set.iter().map(|h| {
                let mut data = h.data.clone();
                // The one byte that is not a copy, and only in the first.
                // See above.
                let state_at = segments(&data)
                    .next()
                    .and_then(|(kind, body)| (kind == PCS && body.len() > 7).then_some(3 + 7));
                if let (0, Some(at)) = (k, state_at) {
                    data[at] = EPOCH_START;
                }
                Held {
                    pts: at + (h.pts - first),
                    dts: at + (h.dts - first),
                    data,
                }
            }));
            at += last - first + 0.001;
        }
        out
    }

    /// [`Plane::replay`] with every piece at `at` itself, which is how a
    /// disc times the set that takes a subtitle down.
    ///
    /// For a range whose next display set is shown before the replay would
    /// be. The spacing a disc leaves itself is up to 70 ms, two pictures and
    /// more, and the set that takes the line down has next to none: a range
    /// opening one picture before a line goes off wrote the clear for 33 ms
    /// in and the line itself for 67 ms in, and the line then stood until the
    /// next one, seconds after the recording had taken it down.
    pub fn replay_at_once(&self, at: f64) -> Vec<Held> {
        let mut out = self.replay(at);
        for held in &mut out {
            (held.pts, held.dts) = (at, at);
        }
        out
    }

    /// The set that takes down what is on screen, timed to land at `at`.
    ///
    /// Empty where the plane is already clear, which is the ordinary case: a
    /// range that ends between two subtitles needs nothing.
    pub fn clear(&self, at: f64) -> Vec<Held> {
        if !self.occupied {
            return Vec::new();
        }
        let Some((opening, framing)) = self.last.as_ref() else {
            return Vec::new();
        };
        let mut out = vec![packed(PCS, &cleared(opening))];
        if let Some(window) = framing {
            out.push(packed(WDS, window));
        }
        out.push(packed(END, &[]));
        out.into_iter()
            .map(|data| Held {
                pts: at,
                dts: at,
                data,
            })
            .collect()
    }
}

/// A PGS elementary stream, written beside the cut.
///
/// The third destination, and the one that converts nothing at all. A `.sup`
/// is what a display set looks like outside a container: every segment as it
/// travelled, each behind ten bytes saying when it is decoded and when it is
/// shown. What goes in is the disc's own bytes, so a Blu-ray's subtitles come
/// out of this byte for byte -- and BDSup2Sub, Subtitle Edit and everything
/// else that works on a disc's subtitles read it without being taught
/// anything.
///
/// ```text
/// "PG"  pts  dts  type  length  [ the segment ]
///  2     4    4    1      2
/// ```
///
/// It holds **one stream**, where the pair a DVD's subtitles go in holds as
/// many as the disc had. A recording with two of them is written as two
/// files; see [`Sup::write`].
#[derive(Debug)]
pub struct Sup {
    /// What the file is called beside the cut, where the cut's own name will
    /// not do because another stream has taken it. See [`Sup::write`].
    tag: Option<String>,
    out: Vec<u8>,
    segments: usize,
    /// The decode time of the last segment written, which the next one may
    /// not come before. See [`Sup::take`].
    last_dts: Option<u32>,
}

impl Sup {
    pub fn new(tag: Option<String>) -> Sup {
        Sup {
            tag,
            out: Vec::new(),
            segments: 0,
            last_dts: None,
        }
    }

    /// Take one packet of a display set, moved onto the output's clock by
    /// `offset`.
    ///
    /// A packet is usually one segment and the format allows it to be
    /// several, so this writes a header per segment rather than per packet.
    /// Both times are the packet's: every segment of a set is handed over
    /// and shown together, which is what the set being a set means.
    pub fn take(&mut self, held: &Held, offset: f64) {
        let stamp = |t: f64| {
            ((t + offset).max(0.0) * 90_000.0)
                .round()
                .min(u32::MAX as f64) as u32
        };
        let (mut pts, mut dts) = (stamp(held.pts), stamp(held.dts));
        // Never decoded before the segment written ahead of it. The set that
        // takes a range's last subtitle down is written at the range's end,
        // and the set the next range opens with is shown at that same
        // instant and so handed over a little before it -- 60 ms back, which
        // a `.sup` reader that checks the decode times calls a broken file.
        // The transport stream path nudges the same thing (`push_graphics`
        // in `cut.rs`); here an equal time is no fault, since every segment
        // of one set shares one. The show time follows only where it would
        // otherwise come before the decode time.
        if let Some(last) = self.last_dts {
            dts = dts.max(last);
            pts = pts.max(dts);
        }
        self.last_dts = Some(dts);
        for (kind, body) in segments(&held.data) {
            self.out.extend_from_slice(b"PG");
            self.out.extend_from_slice(&pts.to_be_bytes());
            self.out.extend_from_slice(&dts.to_be_bytes());
            self.out.push(kind);
            self.out
                .extend_from_slice(&(body.len() as u16).to_be_bytes());
            self.out.extend_from_slice(body);
            self.segments += 1;
        }
    }

    /// Whether anything at all was written. Nothing means no file.
    pub fn is_empty(&self) -> bool {
        self.segments == 0
    }

    /// How many segments it carries, for the note that says so.
    pub fn count(&self) -> usize {
        self.segments
    }

    /// Write it. `beside` is the cut itself; the file takes its name, which
    /// is what makes a tool that opens the cut find them together.
    ///
    /// Where a recording carries more than one of these they cannot all be
    /// that name, so each takes the language the disc says it is in --
    /// `cut_title.eng.sup` -- or the number it sits on where the disc says
    /// nothing or says the same thing twice.
    pub fn write(&self, beside: &str) -> Result<String> {
        let at = self.named_after(beside);
        std::fs::File::create(&at)?.write_all(&self.out)?;
        Ok(at.to_string_lossy().into_owned())
    }

    /// Where [`Sup::write`] puts it.
    pub fn named_after(&self, beside: &str) -> std::path::PathBuf {
        match &self.tag {
            None => crate::vobsub::named_after(beside, "sup"),
            Some(tag) => crate::vobsub::named_after(beside, &format!("{tag}.sup")),
        }
    }
}

/// Reading a display set back into the picture it draws.
///
/// The other direction from [`write`], and for the other destination. A
/// Blu-ray's subtitles can travel inside a cut untouched, which is what
/// [`Plane`] is for, and they are not always wanted there: a `.idx` and
/// `.sub` pair beside the cut is what an editor, a subtitle tool, or a player
/// that has never heard of a display set reads without being taught anything.
/// So the set is decoded here and written back out as a DVD's kind of unit --
/// see [`crate::vobsub::unit`], which is the other half of this.
///
/// libavcodec's own decoder does the reading, and unlike a DVD's it needs
/// nothing told to it: a display set carries its own colours. What it does
/// need is **every set, in order**. A set that is not self-contained changes
/// a composition whose picture and palette arrived earlier, so a decoder that
/// was not shown those has nothing to change; the same decoder is kept for
/// the whole of a stream for that reason.
pub mod read {
    use anyhow::Result;
    use ffmpeg_next as ff;

    /// One graphics stream being read back into pictures.
    pub struct Reader {
        decoder: ff::codec::decoder::Subtitle,
    }

    impl Reader {
        /// Open one for a recording of this screen size.
        pub fn open(screen: (u16, u16)) -> Result<Reader> {
            let mut ctx = ff::codec::context::Context::new();
            unsafe {
                let p = ctx.as_mut_ptr();
                (*p).codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_SUBTITLE;
                (*p).codec_id = ff::ffi::AVCodecID::AV_CODEC_ID_HDMV_PGS_SUBTITLE;
                (*p).width = screen.0 as i32;
                (*p).height = screen.1 as i32;
            }
            Ok(Reader {
                decoder: ctx.decoder().subtitle()?,
            })
        }

        /// The picture one display set puts up, or `None` where it puts up
        /// none -- which is what the set that clears the plane amounts to.
        ///
        /// `set` is the segments of one whole set, end to end, which is how
        /// the decoder wants them: it reads a run of segments and answers at
        /// the END that finishes them.
        pub fn read(&mut self, set: &[u8]) -> Result<Option<crate::vobsub::Drawn>> {
            if super::oversized(set) {
                anyhow::bail!("a picture bigger than any disc draws");
            }
            let packet = ff::Packet::copy(set);
            let mut sub = ff::codec::subtitle::Subtitle::new();
            if !self.decoder.decode(&packet, &mut sub)? {
                return Ok(None);
            }
            Ok(crate::vobsub::drawn_from(&sub))
        }

        /// The screen the last set read was composed for, which is what the
        /// position of its picture is measured against: the decoder takes
        /// each composition's size on as its own, and a UHD disc composes
        /// for 1920 x 1080 over a picture twice that.
        pub fn screen(&self) -> Option<(u16, u16)> {
            let (w, h) = unsafe {
                let p = self.decoder.as_ptr();
                ((*p).width, (*p).height)
            };
            match (u16::try_from(w), u16::try_from(h)) {
                (Ok(w), Ok(h)) if w > 0 && h > 0 => Some((w, h)),
                _ => None,
            }
        }
    }
}

/// Writing display sets, rather than reading them.
///
/// A cut of a Blu-ray never needs this: the sets it carries were written by
/// the disc. A cut of a **DVD** does, if its subtitles are to travel inside
/// the file at all -- a DVD's own subtitle format has no stream type a
/// transport stream can carry, so the picture is taken out of one and put
/// into the other. See [`crate::vobsub`] for the other answer to the same
/// problem, which is not to convert at all.
///
/// What is converted is a picture and a palette, and both formats hold
/// exactly that: an index per pixel, run-length coded, and a table of
/// colours. Neither is resampled and neither loses a pixel. What changes is
/// how the runs are spelled and how the colours are written down -- a DVD
/// says red, green, blue and how opaque; a Blu-ray says luma, two colour
/// differences and how opaque.
pub mod write {
    use super::{Held, END, EPOCH_START, PCS, WDS};

    /// Where on the screen a subtitle is drawn: from the left, from the
    /// top, and how wide and how tall.
    pub type Window = (u16, u16, u16, u16);

    /// A palette entry: what the disc drew with.
    pub const PDS: u8 = 0x14;
    /// The picture itself.
    pub const ODS: u8 = 0x15;

    /// How far in front of the moment it is shown a display set is handed
    /// over, so a decoder has it ready.
    ///
    /// A disc leaves itself between two and seventy milliseconds, depending
    /// on how big the picture is. This is the same order and one number: it
    /// costs nothing to be early, and the first subtitle of a cut has its
    /// lead clipped at the start of the file rather than being late.
    const LEAD: f64 = 0.06;

    /// One picture to put on the screen.
    pub struct Picture<'a> {
        /// Where it goes, from the top left of the screen.
        pub x: u16,
        pub y: u16,
        pub width: u16,
        pub height: u16,
        /// One byte per pixel, rows first, `width` of them to a row.
        pub indices: &'a [u8],
        /// What each of those bytes means: red, green, blue, and how opaque.
        pub palette: &'a [(u8, u8, u8, u8)],
    }

    /// The display set that puts `picture` up at `at`, on a screen of
    /// `screen`.
    ///
    /// Five segments, which is what a disc sends: the composition, the
    /// window it draws inside, the palette, the picture, and the end. The
    /// composition opens an epoch, because a converted subtitle stands on
    /// nothing that came before it.
    pub fn draw(screen: (u16, u16), number: u16, at: f64, picture: &Picture) -> Vec<Held> {
        drawn_as(screen, number, at, picture, false)
    }

    /// [`draw`], saying whether the subtitle is a forced one: shown even to
    /// a viewer who has subtitles off, which is what a DVD's forced start
    /// says and what a composition's forced flag says on a Blu-ray.
    fn drawn_as(
        screen: (u16, u16),
        number: u16,
        at: f64,
        picture: &Picture,
        forced: bool,
    ) -> Vec<Held> {
        let dts = (at - LEAD).max(0.0);
        let window = (picture.x, picture.y, picture.width, picture.height);
        // A picture whose runs do not fit the twenty-four bits an object
        // states its length in is not written as one: the length would wrap
        // and a decoder read the rest of the set as picture. Only a crafted
        // unit gets there -- the most a DVD's corners allow, coded at its
        // worst, a byte a dot -- and it is put up as nothing, an epoch with
        // no object in it, rather than as a set no reader can make sense of.
        let Some(objects) = objects(picture) else {
            return vec![
                held(dts, at, PCS, &composition(screen, number, EPOCH_START, None, false)),
                held(dts, dts, WDS, &windows(window)),
                held(dts, dts, END, &[]),
            ];
        };
        let mut out = vec![
            held(
                dts,
                at,
                PCS,
                &composition(screen, number, EPOCH_START, Some(picture), forced),
            ),
            held(dts, dts, WDS, &windows(window)),
            held(dts, dts, PDS, &palette(picture.palette)),
        ];
        for segment in objects {
            out.push(held(dts, dts, ODS, &segment));
        }
        out.push(held(dts, dts, END, &[]));
        out
    }

    /// The display set that takes it down again.
    ///
    /// The same shape a disc's own clear has: a composition with no objects
    /// in it, and the window it is clearing.
    pub fn erase(screen: (u16, u16), number: u16, at: f64, window: Window) -> Vec<Held> {
        vec![
            held(at, at, PCS, &composition(screen, number, 0x00, None, false)),
            held(at, at, WDS, &windows(window)),
            held(at, at, END, &[]),
        ]
    }

    fn held(dts: f64, pts: f64, kind: u8, body: &[u8]) -> Held {
        let mut data = Vec::with_capacity(3 + body.len());
        data.push(kind);
        data.extend_from_slice(&(body.len() as u16).to_be_bytes());
        data.extend_from_slice(body);
        Held { pts, dts, data }
    }

    /// The eleven bytes every composition opens with, and the object it puts
    /// up where there is one.
    fn composition(
        screen: (u16, u16),
        number: u16,
        state: u8,
        picture: Option<&Picture>,
        forced: bool,
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(19);
        out.extend_from_slice(&screen.0.to_be_bytes());
        out.extend_from_slice(&screen.1.to_be_bytes());
        // The rate the pictures under it arrive at, which a composition
        // states and nothing here varies: a subtitle is shown for as long as
        // its own timing says, whatever the pictures are doing.
        out.push(0x10);
        out.extend_from_slice(&number.to_be_bytes());
        out.push(state);
        out.push(0x00); // no palette update
        out.push(0x00); // palette zero, which is the only one written
        match picture {
            None => out.push(0),
            Some(p) => {
                out.push(1);
                out.extend_from_slice(&0u16.to_be_bytes()); // object zero, likewise
                out.push(0x00); // in window zero
                // Not cropped, and forced only where the disc said so.
                out.push(if forced { 0x40 } else { 0x00 });
                out.extend_from_slice(&p.x.to_be_bytes());
                out.extend_from_slice(&p.y.to_be_bytes());
            }
        }
        out
    }

    /// One window, which is all a subtitle needs.
    fn windows(window: Window) -> Vec<u8> {
        let mut out = Vec::with_capacity(10);
        out.push(1);
        out.push(0);
        for v in [window.0, window.1, window.2, window.3] {
            out.extend_from_slice(&v.to_be_bytes());
        }
        out
    }

    /// The colours, as luma, two colour differences and an opacity.
    ///
    /// The conversion is the one television has used since colour: the same
    /// coefficients a DVD's own palette is written in, run the other way.
    /// Entries that are fully transparent are written anyway -- a decoder
    /// reads the table by index, and a gap in it is a colour that means
    /// nothing.
    fn palette(colours: &[(u8, u8, u8, u8)]) -> Vec<u8> {
        let mut out = Vec::with_capacity(2 + colours.len() * 5);
        out.push(0x00); // palette zero
        out.push(0x00); // version zero
        for (i, &(r, g, b, a)) in colours.iter().enumerate().take(255) {
            let (r, g, b) = (r as f64, g as f64, b as f64);
            let y = 16.0 + 0.257 * r + 0.504 * g + 0.098 * b;
            let cb = 128.0 - 0.148 * r - 0.291 * g + 0.439 * b;
            let cr = 128.0 + 0.439 * r - 0.368 * g - 0.071 * b;
            let byte = |v: f64| v.round().clamp(0.0, 255.0) as u8;
            out.push(i as u8);
            out.push(byte(y));
            out.push(byte(cr));
            out.push(byte(cb));
            out.push(a);
        }
        out
    }

    /// The picture, run-length coded, in as many segments as it takes.
    ///
    /// One is the ordinary answer: a subtitle compresses to a few kilobytes
    /// and a segment holds sixty. The split is here because the format's
    /// length field is sixteen bits and a full-screen picture of noise would
    /// not fit -- and because a reader that meets a split it does not expect
    /// shows nothing at all.
    fn objects(picture: &Picture) -> Option<Vec<Vec<u8>>> {
        let data = rle(
            picture.indices,
            picture.width as usize,
            picture.height as usize,
        );
        // Everything but the run: the object, its version, the flags, the
        // length, and the shape. A continuation carries only the first four.
        const HEAD: usize = 2 + 1 + 1 + 3;
        const ROOM: usize = 0xFFE0;
        // The length the *whole* object comes to, which only the first
        // segment states, in three bytes: the shape and the run together.
        let whole = u32::try_from(data.len() + 4)
            .ok()
            .filter(|&n| n <= 0xFF_FFFF)?;
        let mut out = Vec::new();
        let mut rest = &data[..];
        let mut first = true;
        while first || !rest.is_empty() {
            let room = ROOM - HEAD - if first { 4 } else { 0 };
            let take = rest.len().min(room);
            let last = take == rest.len();
            let mut seg = Vec::with_capacity(HEAD + 4 + take);
            seg.extend_from_slice(&0u16.to_be_bytes()); // object zero
            seg.push(0x00); // version zero
            seg.push(match (first, last) {
                (true, true) => 0xC0,
                (true, false) => 0x80,
                (false, true) => 0x40,
                (false, false) => 0x00,
            });
            if first {
                seg.extend_from_slice(&whole.to_be_bytes()[1..]);
                seg.extend_from_slice(&picture.width.to_be_bytes());
                seg.extend_from_slice(&picture.height.to_be_bytes());
            }
            seg.extend_from_slice(&rest[..take]);
            out.push(seg);
            rest = &rest[take..];
            first = false;
        }
        Some(out)
    }

    /// Run-length code one picture, a row at a time.
    ///
    /// Four ways to write a run, and the shortest that fits is the one used:
    /// a single pixel of a colour is that colour's own byte, and everything
    /// else is an escape, a length, and -- unless the colour is the
    /// transparent zero -- the colour. Every row ends with the escape twice.
    fn rle(indices: &[u8], width: usize, height: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for row in 0..height {
            let Some(line) = indices.get(row * width..row * width + width) else {
                break;
            };
            let mut at = 0;
            while at < width {
                let colour = line[at];
                let mut run = 1;
                while at + run < width && line[at + run] == colour {
                    run += 1;
                }
                write_run(&mut out, colour, run);
                at += run;
            }
            out.push(0x00);
            out.push(0x00);
        }
        out
    }

    fn write_run(out: &mut Vec<u8>, colour: u8, mut run: usize) {
        while run > 0 {
            let take = run.min(0x3FFF);
            match (colour, take) {
                // Two of a colour cost two bytes either way; written plainly
                // they cost nothing to read.
                (c, n) if c != 0 && n <= 2 => out.extend(std::iter::repeat_n(c, n)),
                (0, n) if n <= 0x3F => out.extend_from_slice(&[0x00, n as u8]),
                (0, n) => out.extend_from_slice(&[0x00, 0x40 | (n >> 8) as u8, n as u8]),
                (c, n) if n <= 0x3F => out.extend_from_slice(&[0x00, 0x80 | n as u8, c]),
                (c, n) => out.extend_from_slice(&[0x00, 0xC0 | (n >> 8) as u8, n as u8, c]),
            }
            run -= take;
        }
    }

    /// Read a run-length coded picture back. **For the tests**, which is
    /// where the only reader of one of these lives: nothing in the program
    /// decodes a subtitle it has just written.
    #[cfg(test)]
    pub fn unrle(data: &[u8], width: usize, height: usize) -> Vec<u8> {
        let mut out = vec![0u8; width * height];
        let (mut at, mut x, mut y) = (0usize, 0usize, 0usize);
        while at < data.len() && y < height {
            let (colour, run, step) = if data[at] != 0 {
                (data[at], 1usize, 1usize)
            } else {
                let b = *data.get(at + 1).unwrap_or(&0);
                match (b & 0xC0, b) {
                    (_, 0) => {
                        y += 1;
                        x = 0;
                        at += 2;
                        continue;
                    }
                    (0x00, _) => (0, (b & 0x3F) as usize, 2),
                    (0x40, _) => (0, (((b & 0x3F) as usize) << 8) | data[at + 2] as usize, 3),
                    (0x80, _) => (data[at + 2], (b & 0x3F) as usize, 3),
                    _ => (
                        data[at + 3],
                        (((b & 0x3F) as usize) << 8) | data[at + 2] as usize,
                        4,
                    ),
                }
            };
            for _ in 0..run {
                if x < width {
                    out[y * width + x] = colour;
                }
                x += 1;
            }
            at += step;
        }
        out
    }

    /// The state a converted stream is in, so that one subtitle replaces the
    /// last and the last is taken down when a range ends.
    ///
    /// A DVD's units say when to appear and, sometimes, when to go; a
    /// Blu-ray's sets have to be told. This is what remembers the
    /// difference.
    #[derive(Debug, Default)]
    pub struct Composer {
        /// The next composition number. A disc counts these up across the
        /// whole recording and so does this.
        number: u16,
        /// The window the standing picture is drawn in, and when it should
        /// come down -- `None` where nothing said, which leaves it standing
        /// until the next one or the end of the range.
        standing: Option<(Window, Option<f64>)>,
        /// When the standing picture went up. A DVD's unit can put its
        /// picture up some way after its own time (see
        /// [`Composer::show_drawn`]), past the end of the range it was read
        /// in: taken down at that end, the clear came before the picture it
        /// clears, which then stood into the next range.
        up_at: f64,
        /// DVD units read but not yet up, their starts running at a delay of
        /// their own, in the order they go up: each put up once the clock
        /// reaches it (see [`Composer::due`]) or a later picture arrives,
        /// and never where the range ends first.
        /// Written at once, a picture going up past the end of its range had
        /// its sets in front of the clear that ends it and of the next
        /// range's first line, which the writer then held back behind them:
        /// a DVD whose units start 1.0 s after they are handed over, `--keep
        /// 80-84.5 --keep 86-95`, had the second range's opening line up
        /// 0.57 s late, and the line before the late one standing past the
        /// first range's end.
        late: Vec<Late>,
        /// How many pictures went up, for the note that counts them: one
        /// held back and then dropped at a range's end is not in the cut.
        put_ups: usize,
        /// Where a DVD's unit that only stops, with a delay of its own, takes
        /// down whatever is up by then: a picture put up before it is taken
        /// down there, as the preview (`subs`) has it. See
        /// [`Composer::stop`]. In the order they come, each still to come:
        /// two such units can be running at once, and a picture put up
        /// between the first one's stop and the second's comes down at the
        /// second's.
        stop_at: Vec<f64>,
    }

    /// See [`Composer::late`]: the picture, owned, and when it goes up and
    /// comes down.
    #[derive(Debug)]
    struct Late {
        at: f64,
        until: Option<f64>,
        window: Window,
        indices: Vec<u8>,
        palette: Vec<(u8, u8, u8, u8)>,
        forced: bool,
    }

    impl Composer {
        /// Put a picture up at `at`, taking down whatever was there if its
        /// time has come. `until` is when this one should go.
        pub fn show(
            &mut self,
            screen: (u16, u16),
            at: f64,
            until: Option<f64>,
            picture: &Picture,
        ) -> Vec<Held> {
            let mut out = self.release(screen, |up| up <= at);
            out.extend(self.put_up(screen, at, until, picture, false));
            out
        }

        /// [`Composer::show`] for a DVD's unit read at `at`, as the unit
        /// itself times it: up where its start says, which a unit may put
        /// some way after its own time, down where its stop says, counted
        /// from that same time, and forced where it says it is forced.
        pub fn show_drawn(
            &mut self,
            screen: (u16, u16),
            at: f64,
            drawn: &crate::vobsub::Drawn,
        ) -> Vec<Held> {
            let picture = Picture {
                x: drawn.x,
                y: drawn.y,
                width: drawn.width,
                height: drawn.height,
                indices: &drawn.indices,
                palette: &drawn.palette,
            };
            let until = drawn.until.map(|d| at + d);
            // What is held back goes up by the clock, which is this unit's
            // own time: not by when this one goes up, which would write one
            // the range's end is still to drop.
            let up = at + drawn.from;
            let mut out = self.release(screen, |late| late <= at);
            if drawn.from > 0.0 {
                let k = self.late.partition_point(|l| l.at <= up);
                self.late.insert(
                    k,
                    Late {
                        at: up,
                        until,
                        window: (drawn.x, drawn.y, drawn.width, drawn.height),
                        indices: drawn.indices.clone(),
                        palette: drawn.palette.clone(),
                        forced: drawn.forced,
                    },
                );
                return out;
            }
            out.extend(self.put_up(screen, up, until, &picture, drawn.forced));
            out
        }

        /// Put up, in turn, the pictures held back in [`Composer::late`]
        /// whose time `goes` says has come.
        fn release(&mut self, screen: (u16, u16), goes: impl Fn(f64) -> bool) -> Vec<Held> {
            let mut out = Vec::new();
            while self.late.first().is_some_and(|l| goes(l.at)) {
                let late = self.late.remove(0);
                let (x, y, width, height) = late.window;
                let picture = Picture {
                    x,
                    y,
                    width,
                    height,
                    indices: &late.indices,
                    palette: &late.palette,
                };
                out.extend(self.put_up(screen, late.at, late.until, &picture, late.forced));
            }
            out
        }

        fn put_up(
            &mut self,
            screen: (u16, u16),
            at: f64,
            until: Option<f64>,
            picture: &Picture,
            forced: bool,
        ) -> Vec<Held> {
            let mut out = self.take_down_before(screen, at);
            self.number = self.number.wrapping_add(1);
            out.extend(drawn_as(screen, self.number, at, picture, forced));
            self.stop_at.retain(|&stop| at < stop);
            let until = match self.stop_at.first() {
                Some(&stop) => Some(until.map_or(stop, |u| u.min(stop))),
                None => until,
            };
            self.standing = Some(((picture.x, picture.y, picture.width, picture.height), until));
            self.up_at = at;
            self.put_ups += 1;
            out
        }

        /// How many pictures have gone up so far.
        pub fn put_ups(&self) -> usize {
            self.put_ups
        }

        /// Take down whatever is standing, at the moment it was due or at
        /// `at`, whichever comes first. A picture still to go up goes up
        /// first if it does so before `at`, and is dropped otherwise: none
        /// of it would be shown.
        pub fn take_down(&mut self, screen: (u16, u16), at: f64) -> Vec<Held> {
            let mut out = self.release(screen, |up| up < at);
            self.late.clear();
            self.stop_at.clear();
            out.extend(self.clear(screen, at));
            out
        }

        /// For a DVD's unit that only takes the last picture down, read at
        /// `at`: what is standing comes down there, and a picture held back
        /// to go up later still goes up at its own time. Not dropped as at a
        /// range's end: the preview (`subs`) and the `.idx`/`.sub` beside the
        /// cut, which keep the unit as it is, both show it.
        ///
        /// **Its stop can run at a delay of its own**, `after` seconds from
        /// `at`, as a picture's can: the `.idx`/`.sub` keeps the unit and a
        /// player takes the line down there. Taken down at `at`, the line
        /// came down that much early. What is up then, or goes up before
        /// then, comes down at `at + after`, by the clock as a picture's own
        /// stop does ([`Composer::due`]) -- never written at once, which
        /// would put the clear ahead of a picture still to go up before it.
        pub fn stop(&mut self, screen: (u16, u16), at: f64, after: f64) -> Vec<Held> {
            let mut out = self.release(screen, |up| up <= at);
            if after > 0.0 {
                let stop = at + after;
                if let Some((_, until)) = self.standing.as_mut() {
                    *until = Some(until.map_or(stop, |u| u.min(stop)));
                }
                let k = self.stop_at.partition_point(|&s| s <= stop);
                self.stop_at.insert(k, stop);
                return out;
            }
            out.extend(self.clear(screen, at));
            out
        }

        /// [`Composer::take_down`] of what is standing alone.
        fn clear(&mut self, screen: (u16, u16), at: f64) -> Vec<Held> {
            let Some((window, until)) = self.standing.take() else {
                return Vec::new();
            };
            self.number = self.number.wrapping_add(1);
            // Never before it went up: a clear in front of its picture
            // clears nothing.
            let when = until.filter(|&u| u < at).unwrap_or(at).max(self.up_at);
            erase(screen, self.number, when, window)
        }

        /// The set that takes down a picture whose own time to go has come
        /// by `now`, timed at that time; nothing otherwise.
        ///
        /// For a reader to ask as its clock moves on. A DVD's unit says when
        /// it comes down, and left to [`Composer::show`] the set that says so
        /// was written only when the next unit arrived -- on a disc, half a
        /// minute later at times. The muxer holds ten seconds of the other
        /// streams for it and then lets them go, so a set due at 6 s reached
        /// the file at 15 s, and a player kept the line up until it got there.
        /// Asked as the pictures pass, it is written where it is due, and the
        /// numbering and the bytes are those `show` would have written.
        pub fn due(&mut self, screen: (u16, u16), now: f64) -> Vec<Held> {
            // A picture held back until its own start goes up first, and
            // takes down what it replaces as it would have written at once.
            let mut out = self.release(screen, |up| up <= now);
            match self.standing {
                Some((_, Some(until))) if until <= now => out.extend(self.clear(screen, until)),
                _ => {}
            }
            out
        }

        /// Whether anything is on screen, or held back to go up.
        pub fn standing(&self) -> bool {
            self.standing.is_some() || !self.late.is_empty()
        }

        fn take_down_before(&mut self, screen: (u16, u16), at: f64) -> Vec<Held> {
            match self.standing {
                // The one that is up says when it goes, and it goes before
                // this one arrives: an empty screen in between, as the disc
                // had it.
                Some((_, Some(until))) if until <= at => self.clear(screen, until),
                // Otherwise the new composition replaces it, which is what a
                // fresh epoch means.
                _ => {
                    self.standing = None;
                    Vec::new()
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcs(number: u16, state: u8, objects: u8) -> Vec<u8> {
        // The eleven bytes every composition opens with: the screen, the
        // rate it is shown at, the number, the state, the palette, and how
        // many objects go up.
        let mut body = vec![0u8; 11];
        body[0..2].copy_from_slice(&1920u16.to_be_bytes());
        body[2..4].copy_from_slice(&1080u16.to_be_bytes());
        body[4] = 0x10;
        body[5..7].copy_from_slice(&number.to_be_bytes());
        body[7] = state;
        body[10] = objects;
        packed(PCS, &body)
    }

    fn one(kind: u8, len: usize) -> Vec<u8> {
        packed(kind, &vec![0u8; len])
    }

    fn held(at: f64, data: Vec<u8>) -> Held {
        Held {
            pts: at,
            dts: at,
            data,
        }
    }

    /// What a `.sup` is: every segment as it travelled, behind ten bytes
    /// saying when it is decoded and when it is shown.
    ///
    /// Read back here the way the readers that matter read it -- the magic,
    /// the two times, the type and the length -- because nothing else in
    /// this program ever reads one.
    #[test]
    fn a_sup_is_the_segments_with_their_times_in_front() {
        let mut sup = Sup::new(None);
        let mut set = pcs(7, EPOCH_START, 1);
        set.extend(one(WDS, 10));
        // One packet carrying three segments, which the format allows and a
        // demuxer hands over as it was given: three records, not one.
        set.extend(one(END, 0));
        sup.take(&held(2.0, set), 0.5);
        assert_eq!(sup.count(), 3);
        assert!(!sup.is_empty());

        let mut at = 0usize;
        let mut kinds = Vec::new();
        while at < sup.out.len() {
            assert_eq!(&sup.out[at..at + 2], b"PG", "every record opens with it");
            let stamp = |from: usize| {
                u32::from_be_bytes(sup.out[from..from + 4].try_into().expect("four bytes"))
            };
            // 2.0 seconds and half a second of offset, in 90 kHz.
            assert_eq!(stamp(at + 2), 225_000);
            assert_eq!(stamp(at + 6), 225_000);
            let len = u16::from_be_bytes([sup.out[at + 11], sup.out[at + 12]]) as usize;
            kinds.push(sup.out[at + 10]);
            at += 13 + len;
        }
        assert_eq!(kinds, [PCS, WDS, END]);
        assert_eq!(at, sup.out.len(), "and nothing left over");
    }

    /// The only stream takes the cut's own name; where there is a second,
    /// each takes something of its own. What that is, is the caller's.
    #[test]
    fn a_sup_is_named_after_the_cut() {
        let at = std::env::temp_dir().join("smartcut-sup-test");
        std::fs::create_dir_all(&at).expect("a place to write");
        let cut = at.join("cut_title.ts");
        let cut = cut.to_string_lossy().into_owned();

        let mut only = Sup::new(None);
        only.take(&held(0.0, one(END, 0)), 0.0);
        let wrote = only.write(&cut).expect("writes");
        assert!(wrote.ends_with("cut_title.sup"), "{wrote}");

        let mut second = Sup::new(Some("eng".into()));
        second.take(&held(0.0, one(END, 0)), 0.0);
        let wrote = second.write(&cut).expect("writes");
        assert!(wrote.ends_with("cut_title.eng.sup"), "{wrote}");
        let _ = std::fs::remove_dir_all(&at);
    }

    /// A packet that carries several segments at once is read as several.
    #[test]
    fn reads_a_run_of_segments() {
        let mut data = pcs(1, EPOCH_START, 1);
        data.extend(one(WDS, 10));
        data.extend(one(END, 0));
        let kinds: Vec<u8> = segments(&data).map(|(k, _)| k).collect();
        assert_eq!(kinds, [PCS, WDS, END]);
    }

    /// A length that runs past the end of the packet stops the read rather
    /// than reading whatever is next in memory.
    #[test]
    fn a_truncated_segment_ends_the_run() {
        let data = vec![PCS, 0xFF, 0xFF, 0x00];
        assert_eq!(segments(&data).count(), 0);
    }

    /// The plane follows what the sets say: up on an epoch start, still up
    /// through an acquisition point, down on a composition with no objects.
    #[test]
    fn follows_what_is_on_screen() {
        let mut plane = Plane::default();
        for (at, data) in [(1.0, pcs(1, EPOCH_START, 1)), (1.1, one(END, 0))] {
            plane.feed(held(at, data));
        }
        assert!(plane.occupied());
        plane.feed(held(2.0, pcs(2, 0x00, 0)));
        plane.feed(held(2.1, one(END, 0)));
        assert!(!plane.occupied());
    }

    /// A set is not a set until its END. Half of one leaves the plane as it
    /// was, which is what a read that begins mid-set hands over.
    #[test]
    fn half_a_set_changes_nothing() {
        let mut plane = Plane::default();
        plane.feed(held(1.0, pcs(1, EPOCH_START, 1)));
        assert!(!plane.occupied());
    }

    /// What is put up again is the last set that could stand alone, timed to
    /// the instant asked for and keeping its own spacing.
    #[test]
    fn puts_the_standing_set_up_again() {
        let mut plane = Plane::default();
        plane.feed(Held {
            pts: 10.07,
            dts: 10.0,
            data: pcs(1, ACQUISITION, 1),
        });
        plane.feed(held(10.02, one(END, 0)));
        let again = plane.replay(100.0);
        assert_eq!(again.len(), 2);
        assert!((again[0].dts - 100.0).abs() < 1e-9);
        assert!((again[0].pts - 100.07).abs() < 1e-9);
        assert!((again[1].pts - 100.02).abs() < 1e-9);
        // And it says it opens an epoch, whatever it said before.
        let (kind, body) = segments(&again[0].data).next().unwrap();
        assert_eq!(kind, PCS);
        assert_eq!(composition(body).unwrap().state, EPOCH_START);
    }

    /// Where the set that takes the line down is shown sooner than a disc's
    /// own spacing would have the line up, it goes up where the range opens.
    #[test]
    fn a_line_soon_gone_is_put_up_at_once() {
        let mut plane = Plane::default();
        plane.feed(Held { pts: 10.07, dts: 10.0, data: pcs(1, EPOCH_START, 1) });
        plane.feed(held(10.02, one(END, 0)));
        let (spaced, at_once) = (plane.replay(100.0), plane.replay_at_once(100.0));
        assert!(at_once.iter().all(|h| h.pts == 100.0 && h.dts == 100.0));
        assert!(spaced.iter().zip(&at_once).all(|(a, b)| a.data == b.data));
        assert_eq!(spaced.len(), at_once.len());
    }

    /// A fade's step needs the picture it fades, and a line sent again the
    /// one it repeats; a line of its own and a clear do not.
    #[test]
    fn a_change_to_a_line_is_told_from_a_line() {
        let set = |state, objects| [held(1.0, pcs(1, state, objects)), held(1.0, one(END, 0))];
        assert!(builds_on_another(&set(0x00, 1)));
        assert!(!builds_on_another(&set(0x00, 0)));
        assert!(!builds_on_another(&set(EPOCH_START, 1)));
        assert!(builds_on_another(&set(ACQUISITION, 1)));
        assert!(!builds_on_another(&[held(1.0, one(END, 0))]));
    }

    /// A composition that changes a subtitle drawn earlier cannot stand on
    /// its own, so it is not what gets put up again.
    #[test]
    fn only_a_self_contained_set_is_put_up_again() {
        let mut plane = Plane::default();
        plane.feed(held(1.0, pcs(1, EPOCH_START, 1)));
        plane.feed(held(1.1, one(END, 0)));
        plane.feed(held(2.0, pcs(2, 0x00, 1)));
        plane.feed(held(2.1, one(END, 0)));
        assert!(plane.occupied());
        let again = plane.replay(50.0);
        let (_, body) = segments(&again[0].data).next().unwrap();
        assert_eq!(composition(body).unwrap().number, 1);
    }

    /// A line that has faded in is put up again as it stands, in one set and
    /// not step by step; one a picture was added to, with both.
    #[test]
    fn a_line_that_faded_in_is_put_up_as_it_stands() {
        let pcs = |number: u16, state, object: u16, y: u8| {
            let mut data = super::tests::pcs(number, state, 1);
            data[2] += 8;
            data.extend([object.to_be_bytes()[0], object.to_be_bytes()[1], 0, 0, 0, 100, 0, y]);
            data
        };
        let pds = |entries: &[[u8; 5]]| {
            packed(write::PDS, &[&[0, 1], &entries.concat()[..]].concat())
        };
        let ods = |id: u8| packed(write::ODS, &[0, id, 0, 0xC0, 0, 0, 5, 0, 1, 0, 1, 9]);
        let mut plane = Plane::default();
        let set = [pcs(1, EPOCH_START, 0, 10), one(WDS, 10), pds(&[[1, 9, 9, 9, 0], [2, 8, 8, 8, 0]]), ods(0), one(END, 0)];
        for data in set {
            plane.feed(held(1.0, data));
        }
        for (k, alpha) in [100, 255].into_iter().enumerate() {
            let k = k as u16;
            for data in [pcs(2 + k, 0, 0, 20), pds(&[[1, 9, 9, 9, alpha]]), one(END, 0)] {
                plane.feed(held(1.1 + f64::from(k) / 10.0, data));
            }
        }
        let again = plane.replay(50.0);
        let bodies: Vec<(u8, &[u8])> = again.iter().flat_map(|h| segments(&h.data)).collect();
        let kinds: Vec<u8> = bodies.iter().map(|(k, _)| *k).collect();
        assert_eq!(kinds, [PCS, WDS, write::PDS, write::ODS, END]);
        let up = composition(bodies[0].1).unwrap();
        assert_eq!((up.number, up.state, up.objects), (3, EPOCH_START, 1));
        assert_eq!(bodies[0].1[18], 20, "where it was moved to");
        assert_eq!(bodies[2].1, [0, 1, 1, 9, 9, 9, 255, 2, 8, 8, 8, 0]);
        // And however many steps the change took.
        for alpha in (0..200).chain([77]) {
            for data in [pcs(3, 0, 0, 20), pds(&[[1, 9, 9, 9, alpha]]), one(END, 0)] {
                plane.feed(held(2.0, data));
            }
        }
        let again = plane.replay(50.0);
        let colours = again.iter().flat_map(|h| segments(&h.data)).find(|(k, _)| *k == write::PDS).unwrap();
        assert_eq!((again.len(), colours.1), (5, &[0, 1, 1, 9, 9, 9, 77, 2, 8, 8, 8, 0][..]));
        // A change that brings a picture of its own, in one packet as a
        // Matroska file has it: both pictures, for the one not shown now may
        // be shown again.
        plane.feed(held(3.0, [pcs(4, 0, 1, 20), ods(1), one(END, 0)].concat()));
        let again = plane.replay(50.0);
        let kinds: Vec<Vec<u8>> =
            again.iter().map(|h| segments(&h.data).map(|(k, _)| k).collect()).collect();
        assert_eq!(kinds, [[PCS], [WDS], [write::PDS], [write::ODS], [write::ODS], [END]]);
        // And one that shows a picture nobody sent: as they came.
        let steps = plane.standing.len();
        for data in [pcs(5, 0, 7, 20), one(END, 0)] {
            plane.feed(held(4.0, data));
        }
        assert!(plane.replay(50.0).len() > 2 * steps);
    }

    /// A display set in one packet, as a Matroska file has it, is handed on
    /// a segment to a packet; and the one a clip that plays on opens with
    /// stands without what came before it.
    #[test]
    fn a_set_in_one_packet_is_taken_apart() {
        let mut opening = pcs(1, EPOCH_CONTINUE, 1);
        opening[2] += 8;
        opening.extend([0, 0, 0, 0, 0, 100, 0, 10]);
        let picture = packed(write::ODS, &[0, 0, 0, 0xC0, 0, 0, 5, 0, 1, 0, 1, 9]);
        let parts = [opening, one(WDS, 10), one(write::PDS, 7), picture, one(END, 0)];
        let mut plane = Plane::default();
        let set = plane.feed(held(1.0, parts.concat())).unwrap();
        assert_eq!(set.iter().map(|h| &h.data).collect::<Vec<_>>(), parts.iter().collect::<Vec<_>>());
        assert_eq!(plane.replay(5.0).len(), 5);
        // With the epoch it continues read, what that sent stays known: the
        // first picture can be shown again.
        let picture = |id: u8| packed(write::ODS, &[0, id, 0, 0xC0, 0, 0, 5, 0, 1, 0, 1, 9]);
        let place = |mut set: Vec<u8>, id: u8| {
            set[2] += 8;
            set.extend([0, id, 0, 0, 0, 100, 0, 10]);
            set
        };
        let mut plane = Plane::default();
        for (n, state, id, sent) in
            [(1, EPOCH_START, 3, Some(3)), (2, EPOCH_CONTINUE, 0, Some(0)), (3, 0, 3, None)]
        {
            let mut set = [place(pcs(n, state, 1), id), one(WDS, 10), one(write::PDS, 7)].concat();
            set.extend(sent.map(picture).unwrap_or_default());
            set.extend(one(END, 0));
            plane.feed(held(f64::from(n), set));
        }
        let again: Vec<u8> = plane.replay(5.0).into_iter().flat_map(|h| h.data).collect();
        assert_eq!(segments(&again).filter(|(k, _)| *k == write::ODS).count(), 2);
        // Without its picture it does not.
        let mut plane = Plane::default();
        plane.feed(held(1.0, [&parts[0][..], &parts[2], &parts[4]].concat()));
        assert!(plane.replay(5.0).is_empty());
        // Damage is left as it came.
        let torn = [&parts[1][..], &[1, 2]].concat();
        assert_eq!(apart(held(1.0, torn.clone()))[0].data, torn);
        // So is a packet of more segments than any set has.
        let most = one(0, 0).repeat(MAX_SET_PACKETS);
        assert_eq!(apart(held(1.0, most.clone())).len(), MAX_SET_PACKETS);
        assert_eq!(apart(held(1.0, [most, one(END, 0)].concat())).len(), 1);
    }

    /// The clear is the standing composition with its objects taken out, and
    /// the window it drew in.
    #[test]
    fn takes_down_what_is_on_screen() {
        let mut plane = Plane::default();
        plane.feed(held(1.0, pcs(7, EPOCH_START, 1)));
        plane.feed(held(1.1, one(WDS, 10)));
        plane.feed(held(1.2, one(END, 0)));
        let down = plane.clear(9.0);
        let kinds: Vec<u8> = down
            .iter()
            .filter_map(|h| segments(&h.data).next())
            .map(|(k, _)| k)
            .collect();
        assert_eq!(kinds, [PCS, WDS, END]);
        let (_, body) = segments(&down[0].data).next().unwrap();
        let c = composition(body).unwrap();
        assert_eq!(c.objects, 0);
        assert_eq!(c.state, 0x00);
        assert_eq!(c.number, 8);
        // The screen the disc declared travels with it.
        assert_eq!(&body[..5], &[0x07, 0x80, 0x04, 0x38, 0x10]);
        assert!(down.iter().all(|h| (h.pts - 9.0).abs() < 1e-9));
    }

    /// A range that ends with the plane already clear needs nothing.
    #[test]
    fn an_empty_plane_is_not_taken_down() {
        let mut plane = Plane::default();
        plane.feed(held(1.0, pcs(1, EPOCH_START, 0)));
        plane.feed(held(1.1, one(END, 0)));
        assert!(plane.clear(9.0).is_empty());
    }

    /// A picture written as a display set comes back as the same pixels.
    ///
    /// The whole of what the conversion has to get right: the runs, the
    /// row ends, and the shape stated in front of them.
    #[test]
    fn a_picture_survives_being_written() {
        // Two rows of a long transparent run, a word of colour, and a single
        // pixel -- which is each of the four ways a run can be spelled.
        let mut indices = vec![0u8; 200 * 4];
        indices[40..100].fill(2);
        indices[150] = 3;
        indices[200..400].fill(1);
        indices[400 + 7] = 4;
        let palette = [
            (0, 0, 0, 0),
            (255, 255, 255, 255),
            (255, 0, 0, 255),
            (0, 255, 0, 128),
            (0, 0, 255, 255),
        ];
        let picture = write::Picture {
            x: 10,
            y: 20,
            width: 200,
            height: 4,
            indices: &indices,
            palette: &palette,
        };
        let set = write::draw((720, 480), 7, 5.0, &picture);
        let kinds: Vec<u8> = set
            .iter()
            .filter_map(|h| segments(&h.data).next())
            .map(|(k, _)| k)
            .collect();
        assert_eq!(kinds, [PCS, WDS, write::PDS, write::ODS, END]);

        let (_, body) = segments(&set[0].data).next().unwrap();
        let c = composition(body).unwrap();
        assert_eq!((c.number, c.state, c.objects), (7, EPOCH_START, 1));
        // Where it goes on the screen, which is the last four bytes of the
        // composition's one object.
        assert_eq!(&body[15..19], [0x00, 0x0A, 0x00, 0x14]);

        let (_, ods) = segments(&set[3].data).next().unwrap();
        assert_eq!(&ods[7..11], [0x00, 0xC8, 0x00, 0x04], "the shape it states");
        let back = write::unrle(&ods[11..], 200, 4);
        assert_eq!(back, indices, "the pixels have to survive the round trip");
    }

    /// The picture is timed to be decoded before it is shown, and the
    /// composition that puts it up is the only piece shown at all.
    #[test]
    fn a_set_is_handed_over_before_it_is_shown() {
        let indices = [0u8; 4];
        let picture = write::Picture {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
            indices: &indices,
            palette: &[(0, 0, 0, 0)],
        };
        let set = write::draw((720, 480), 1, 5.0, &picture);
        assert!((set[0].pts - 5.0).abs() < 1e-9);
        assert!(set[0].dts < set[0].pts, "decoded first, shown after");
        assert!(set.iter().skip(1).all(|h| h.pts <= set[0].dts + 1e-9));
        // And at the very start of a file there is nowhere earlier to be.
        let set = write::draw((720, 480), 1, 0.0, &picture);
        assert!(set.iter().all(|h| h.dts >= 0.0 && h.pts >= 0.0));
    }

    /// One subtitle replaces the last where the last had no end of its own,
    /// and the last is taken down at its own time where it had one.
    #[test]
    fn a_composer_keeps_one_thing_on_screen() {
        let indices = [1u8; 4];
        let palette = [(0, 0, 0, 0), (255, 255, 255, 255)];
        let picture = |x: u16| write::Picture {
            x,
            y: 0,
            width: 2,
            height: 2,
            indices: &indices,
            palette: &palette,
        };
        let mut composer = write::Composer::default();
        // Nothing said about when the first goes, so the second replaces it
        // and nothing is written in between.
        let first = composer.show((720, 480), 1.0, None, &picture(0));
        assert_eq!(first.len(), 5);
        let second = composer.show((720, 480), 2.0, Some(2.5), &picture(4));
        assert_eq!(second.len(), 5, "no clear between two that abut");
        // This one does say, so it is taken down at its own time.
        let third = composer.show((720, 480), 3.0, None, &picture(8));
        assert_eq!(third.len(), 8, "a clear, and then the next picture");
        assert!((third[0].pts - 2.5).abs() < 1e-9);
        // And what is left standing comes down when the range ends.
        assert!(composer.standing());
        let last = composer.take_down((720, 480), 9.0);
        assert_eq!(last.len(), 3);
        assert!((last[0].pts - 9.0).abs() < 1e-9);
        assert!(!composer.standing());
        assert!(composer.take_down((720, 480), 10.0).is_empty());
        // One that goes up after the range it was read in has ended is
        // cleared where it went up, not in front of it.
        let late = composer.show((720, 480), 12.0, None, &picture(0));
        assert_eq!(late.len(), 5);
        let cleared = composer.take_down((720, 480), 11.0);
        assert!((cleared[0].pts - 12.0).abs() < 1e-9, "{}", cleared[0].pts);
    }

    /// A DVD's unit whose start runs at a delay goes up when the clock gets
    /// there, and not at all where the range ends before it does: the line
    /// before it is taken down at the end, and nothing is written in front
    /// of what comes next.
    #[test]
    fn a_late_start_waits_for_its_time() {
        let screen = (720, 480);
        let drawn = |from: f64| crate::vobsub::Drawn {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
            indices: vec![1; 4],
            palette: vec![(0, 0, 0, 0), (255, 255, 255, 255)],
            until: None,
            from,
            forced: false,
        };
        let mut composer = write::Composer::default();
        assert_eq!(composer.show_drawn(screen, 5.0, &drawn(0.0)).len(), 5);
        // Read at 10.0, up at 11.0: the range ends at 10.5 first.
        assert!(composer.show_drawn(screen, 10.0, &drawn(1.0)).is_empty());
        let end = composer.take_down(screen, 10.5);
        assert_eq!(end.len(), 3, "the line before it, cleared");
        assert!(end.iter().all(|h| (h.pts - 10.5).abs() < 1e-9));
        assert!(!composer.standing());
        // Read at 20.0, up at 21.0, inside the range: up when due.
        assert!(composer.show_drawn(screen, 20.0, &drawn(1.0)).is_empty());
        assert!(composer.standing());
        assert!(composer.due(screen, 20.9).is_empty());
        let up = composer.due(screen, 21.0);
        assert_eq!(up.len(), 5);
        assert!((up[0].pts - 21.0).abs() < 1e-9);
        // And the same bytes as one written at once.
        let mut at_once = write::Composer::default();
        at_once.show_drawn(screen, 5.0, &drawn(0.0));
        at_once.take_down(screen, 10.5);
        let now = at_once.show_drawn(screen, 21.0, &drawn(0.0));
        let bytes = |sets: &[Held]| -> Vec<(u64, u64, Vec<u8>)> {
            sets.iter().map(|h| (h.pts.to_bits(), h.dts.to_bits(), h.data.clone())).collect()
        };
        assert_eq!(bytes(&up), bytes(&now));
        // One still waiting when a later one arrives that goes up sooner
        // goes up at its own time, after it.
        assert!(composer.show_drawn(screen, 30.0, &drawn(1.0)).is_empty());
        let next = composer.show_drawn(screen, 30.5, &drawn(0.0));
        assert_eq!(next.len(), 5);
        assert!((next[0].pts - 30.5).abs() < 1e-9);
        let then = composer.due(screen, 31.0);
        assert_eq!(then.len(), 5);
        assert!((then[0].pts - 31.0).abs() < 1e-9);
        // Two waiting where the range ends: neither is written.
        assert!(composer.show_drawn(screen, 32.0, &drawn(1.0)).is_empty());
        assert!(composer.show_drawn(screen, 32.5, &drawn(1.0)).is_empty());
        let end = composer.take_down(screen, 32.9);
        assert_eq!(end.len(), 3);
        assert!((end[0].pts - 32.9).abs() < 1e-9);
        assert!(!composer.standing());
        // And one up before the range ends is up, then cleared.
        assert!(composer.show_drawn(screen, 40.0, &drawn(1.0)).is_empty());
        let end = composer.take_down(screen, 42.0);
        assert_eq!(end.len(), 8);
        assert!((end[0].pts - 41.0).abs() < 1e-9 && (end[5].pts - 42.0).abs() < 1e-9);
        // Up: at 5.0, 21.0, 30.5, 31.0, 41.0. The two dropped at 32.9 and
        // the one at 11.0 are not counted.
        assert_eq!(composer.put_ups(), 5);
    }

    /// A unit that only takes the last picture down clears what stands, and
    /// leaves a picture held back to go up at its own time, as the preview
    /// and the `.idx`/`.sub` beside the cut show it.
    #[test]
    fn a_stop_leaves_a_late_start_to_go_up() {
        let screen = (720, 480);
        let drawn = |from: f64| crate::vobsub::Drawn {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
            indices: vec![1; 4],
            palette: vec![(0, 0, 0, 0), (255, 255, 255, 255)],
            until: None,
            from,
            forced: false,
        };
        let mut composer = write::Composer::default();
        assert_eq!(composer.show_drawn(screen, 5.0, &drawn(0.0)).len(), 5);
        assert!(composer.show_drawn(screen, 10.0, &drawn(1.0)).is_empty());
        let stop = composer.stop(screen, 10.5, 0.0);
        assert_eq!(stop.len(), 3, "the line before it, cleared");
        assert!((stop[0].pts - 10.5).abs() < 1e-9);
        assert!(composer.standing(), "still to go up");
        let up = composer.due(screen, 11.0);
        assert_eq!(up.len(), 5);
        assert!((up[0].pts - 11.0).abs() < 1e-9);
        // One due by then goes up first and is cleared at the stop.
        assert!(composer.show_drawn(screen, 20.0, &drawn(0.2)).is_empty());
        let stop = composer.stop(screen, 20.5, 0.0);
        assert_eq!(stop.len(), 8);
        assert!((stop[0].pts - 20.2).abs() < 1e-9 && (stop[5].pts - 20.5).abs() < 1e-9);
        assert!(!composer.standing());
        assert_eq!(composer.put_ups(), 3);
    }

    /// A stop that runs at a delay of its own takes down what is up when it
    /// comes, there -- by the clock, never ahead of a picture going up first
    /// -- and leaves alone what goes up after it.
    #[test]
    fn a_delayed_stop_takes_down_at_its_own_time() {
        let screen = (720, 480);
        let drawn = |from: f64| crate::vobsub::Drawn {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
            indices: vec![1; 4],
            palette: vec![(0, 0, 0, 0), (255, 255, 255, 255)],
            until: None,
            from,
            forced: false,
        };
        let mut composer = write::Composer::default();
        assert_eq!(composer.show_drawn(screen, 5.0, &drawn(0.0)).len(), 5);
        assert!(composer.stop(screen, 10.0, 1.0).is_empty(), "nothing written yet");
        assert!(composer.due(screen, 10.9).is_empty());
        let down = composer.due(screen, 11.0);
        assert_eq!(down.len(), 3);
        assert!((down[0].pts - 11.0).abs() < 1e-9);
        // One put up before the stop's time comes down there too.
        assert!(composer.stop(screen, 20.0, 1.0).is_empty());
        assert_eq!(composer.show_drawn(screen, 20.5, &drawn(0.0)).len(), 5);
        let down = composer.take_down(screen, 25.0);
        assert_eq!(down.len(), 3);
        assert!((down[0].pts - 21.0).abs() < 1e-9);
        // One put up after it stands.
        assert!(composer.stop(screen, 30.0, 0.5).is_empty());
        assert_eq!(composer.show_drawn(screen, 31.0, &drawn(0.0)).len(), 5);
        assert!(composer.due(screen, 34.0).is_empty());
        let down = composer.take_down(screen, 35.0);
        assert!((down[0].pts - 35.0).abs() < 1e-9);
    }

    /// Two delayed stops running at once: a picture put up before the first
    /// one's time comes down there, one put up between the two at the
    /// second's -- whichever of the two was handed over first.
    #[test]
    fn two_delayed_stops_each_take_down_at_their_own_time() {
        let screen = (720, 480);
        let drawn = || crate::vobsub::Drawn {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
            indices: vec![1; 4],
            palette: vec![(0, 0, 0, 0), (255, 255, 255, 255)],
            until: None,
            from: 0.0,
            forced: false,
        };
        for (first, second) in [((10.0, 2.0), (10.5, 3.5)), ((10.0, 4.0), (10.5, 1.5))] {
            let mut composer = write::Composer::default();
            assert!(composer.stop(screen, first.0, first.1).is_empty());
            assert!(composer.stop(screen, second.0, second.1).is_empty());
            // Up at 11.0, before both: down at 12.0.
            assert_eq!(composer.show_drawn(screen, 11.0, &drawn()).len(), 5);
            let down = composer.due(screen, 12.5);
            assert_eq!(down.len(), 3);
            assert!((down[0].pts - 12.0).abs() < 1e-9);
            // Up at 13.0, between them: down at 14.0.
            assert_eq!(composer.show_drawn(screen, 13.0, &drawn()).len(), 5);
            assert!(composer.due(screen, 13.9).is_empty());
            let down = composer.due(screen, 14.0);
            assert_eq!(down.len(), 3);
            assert!((down[0].pts - 14.0).abs() < 1e-9);
            // Up after both: it stands.
            assert_eq!(composer.show_drawn(screen, 15.0, &drawn()).len(), 5);
            assert!(composer.due(screen, 20.0).is_empty());
        }
    }

    /// A picture that says when it goes is taken down once the clock has
    /// passed that, at that time, and the bytes are those the next picture
    /// would have brought with it.
    #[test]
    fn a_picture_that_names_its_end_comes_down_as_the_clock_passes_it() {
        let indices = [1u8; 4];
        let palette = [(0, 0, 0, 0), (255, 255, 255, 255)];
        let picture = write::Picture {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
            indices: &indices,
            palette: &palette,
        };
        let screen = (720, 480);
        let mut late = write::Composer::default();
        let mut asked = write::Composer::default();
        late.show(screen, 1.0, Some(4.0), &picture);
        asked.show(screen, 1.0, Some(4.0), &picture);
        assert!(asked.due(screen, 3.9).is_empty(), "not yet");
        let cleared = asked.due(screen, 4.1);
        assert_eq!(cleared.len(), 3);
        assert!(asked.due(screen, 30.0).is_empty(), "once");
        let then = late.show(screen, 30.0, None, &picture);
        let now = asked.show(screen, 30.0, None, &picture);
        let bytes = |sets: &[Held]| -> Vec<(u64, Vec<u8>)> {
            sets.iter().map(|h| (h.pts.to_bits(), h.data.clone())).collect()
        };
        assert_eq!(bytes(&then[..3]), bytes(&cleared));
        assert_eq!(bytes(&then[3..]), bytes(&now));
        // One that says nothing stands until the next.
        let mut open = write::Composer::default();
        open.show(screen, 1.0, None, &picture);
        assert!(open.due(screen, 1e6).is_empty());
    }

    /// A `.sup` never decodes a segment before the one written ahead of it:
    /// the set a range opens with is handed over before the instant the
    /// last range's clear is written at, and was written 60 ms back.
    #[test]
    fn a_sup_never_steps_back() {
        let mut sup = Sup::new(None);
        let stamps = |sup: &Sup| -> Vec<(u32, u32)> {
            let mut at = 0usize;
            let mut out = Vec::new();
            while at < sup.out.len() {
                let word = |from: usize| {
                    u32::from_be_bytes(sup.out[from..from + 4].try_into().expect("four"))
                };
                out.push((word(at + 2), word(at + 6)));
                let len = u16::from_be_bytes([sup.out[at + 11], sup.out[at + 12]]) as usize;
                at += 13 + len;
            }
            out
        };
        // The clear at a range's end, at 25.025 ...
        sup.take(&held(25.025, pcs(6, 0x00, 0)), 0.0);
        // ... and the next range's set, shown then and decoded 60 ms before.
        sup.take(
            &Held {
                pts: 25.025,
                dts: 24.965,
                data: pcs(7, EPOCH_START, 1),
            },
            0.0,
        );
        sup.take(&held(25.1, one(END, 0)), 0.0);
        let got = stamps(&sup);
        assert_eq!(got[0], (2_252_250, 2_252_250));
        assert_eq!(got[1], (2_252_250, 2_252_250), "held at the clear's, shown as it was");
        assert!(got.windows(2).all(|w| w[1].1 >= w[0].1 && w[1].0 >= w[1].1));
        // A set in order is written as it came.
        let mut plain = Sup::new(None);
        plain.take(&Held { pts: 1.07, dts: 1.0, data: pcs(1, EPOCH_START, 1) }, 0.0);
        plain.take(&held(1.02, one(END, 0)), 0.0);
        assert_eq!(stamps(&plain), [(96_300, 90_000), (91_800, 91_800)]);
    }

    /// A subtitle a normal case changed after its epoch -- moved, faded,
    /// or shown from an object the epoch sent -- is put up again as it
    /// stood, the changes sent after the set that began it.
    #[test]
    fn a_changed_subtitle_is_put_up_as_it_stands() {
        let mut plane = Plane::default();
        plane.feed(held(1.0, pcs(1, EPOCH_START, 1)));
        plane.feed(held(1.05, one(END, 0)));
        plane.feed(held(2.0, pcs(2, 0x00, 1)));
        plane.feed(held(2.02, one(END, 0)));
        let again = plane.replay(50.0);
        let numbers: Vec<(u16, u8)> = again
            .iter()
            .filter_map(|h| segments(&h.data).next())
            .filter(|(k, _)| *k == PCS)
            .filter_map(|(_, body)| composition(body))
            .map(|c| (c.number, c.state))
            .collect();
        assert_eq!(numbers, [(1, EPOCH_START), (2, 0x00)]);
        assert!((again[0].pts - 50.0).abs() < 1e-9);
        assert!(again.windows(2).all(|w| w[1].pts > w[0].pts));
        assert!(again.last().unwrap().pts < 50.1);
        // And one that stood alone is put up alone, as before.
        plane.feed(held(3.0, pcs(3, ACQUISITION, 1)));
        plane.feed(held(3.05, one(END, 0)));
        assert_eq!(plane.replay(60.0).len(), 2);
        // An epoch that showed nothing and a normal case that shows what it
        // sent: both, where the epoch alone put up nothing at all.
        let mut plane = Plane::default();
        plane.feed(held(1.0, pcs(1, EPOCH_START, 0)));
        plane.feed(held(1.05, one(END, 0)));
        plane.feed(held(2.0, pcs(2, 0x00, 1)));
        plane.feed(held(2.05, one(END, 0)));
        assert_eq!(plane.replay(9.0).len(), 4);
    }

    /// A picture whose runs do not fit an object's twenty-four bits of
    /// length is put up as nothing rather than as a set that says it is a
    /// few bytes long.
    #[test]
    fn a_picture_too_long_to_state_is_not_written() {
        let (w, h) = (4096usize, 4096usize);
        // Three colours in turn: a byte a dot, the most the runs can cost.
        let indices: Vec<u8> = (0..w * h).map(|i| (i % 3) as u8 + 1).collect();
        let palette = [(0, 0, 0, 0), (255, 0, 0, 255), (0, 255, 0, 255), (0, 0, 255, 255)];
        let picture = write::Picture {
            x: 0,
            y: 0,
            width: w as u16,
            height: h as u16,
            indices: &indices,
            palette: &palette,
        };
        let set = write::draw((720, 480), 1, 5.0, &picture);
        let kinds: Vec<u8> = set
            .iter()
            .filter_map(|h| segments(&h.data).next())
            .map(|(k, _)| k)
            .collect();
        assert_eq!(kinds, [PCS, WDS, END]);
        let (_, body) = segments(&set[0].data).next().unwrap();
        assert_eq!(composition(body).unwrap().objects, 0);
    }

    /// A DVD unit's own start delay and forced start reach the set: shown
    /// at its start, down at its stop counted from the unit's time, and
    /// the composition's object marked forced.
    #[test]
    fn a_unit_is_shown_at_its_start_and_marked_forced() {
        let drawn = crate::vobsub::Drawn {
            x: 4,
            y: 8,
            width: 2,
            height: 2,
            indices: vec![1; 4],
            palette: vec![(0, 0, 0, 0), (255, 255, 255, 255)],
            until: Some(3.0),
            from: 0.5,
            forced: true,
        };
        let screen = (720, 480);
        let mut composer = write::Composer::default();
        // Held back until the clock reaches its start.
        assert!(composer.show_drawn(screen, 10.0, &drawn).is_empty());
        let set = composer.due(screen, 10.5);
        assert!((set[0].pts - 10.5).abs() < 1e-9);
        let (_, body) = segments(&set[0].data).next().unwrap();
        assert_eq!(body[14], 0x40, "the object is forced");
        let down = composer.due(screen, 13.5);
        assert!((down[0].pts - 13.0).abs() < 1e-9);
        // And a reader of display sets reads it back as forced.
        crate::init().expect("libav");
        let mut reader = read::Reader::open(screen).expect("a decoder");
        let whole: Vec<u8> = set.iter().flat_map(|h| h.data.clone()).collect();
        let back = reader.read(&whole).expect("decodes").expect("draws");
        assert!(back.forced);
        // A plain one is written as `show` writes it, byte for byte.
        let plain = crate::vobsub::Drawn { from: 0.0, forced: false, until: None, ..drawn };
        let picture = write::Picture {
            x: 4,
            y: 8,
            width: 2,
            height: 2,
            indices: &plain.indices,
            palette: &plain.palette,
        };
        let a = write::Composer::default().show_drawn(screen, 1.0, &plain);
        let b = write::Composer::default().show(screen, 1.0, None, &picture);
        let bytes = |s: &[Held]| -> Vec<(u64, u64, Vec<u8>)> {
            s.iter().map(|h| (h.pts.to_bits(), h.dts.to_bits(), h.data.clone())).collect()
        };
        assert_eq!(bytes(&a), bytes(&b));
    }

    /// A part-read set says so, which is how a reader knows not to stop in
    /// the middle of one.
    #[test]
    fn a_part_read_set_says_so() {
        let mut plane = Plane::default();
        assert!(!plane.building());
        plane.feed(held(1.0, pcs(1, EPOCH_START, 1)));
        assert!(plane.building());
        plane.feed(held(1.2, one(END, 0)));
        assert!(!plane.building());
    }

    /// A set comes back whole at its END and not before, which is what lets
    /// the caller carry sets rather than packets.
    #[test]
    fn a_set_comes_back_at_its_end() {
        let mut plane = Plane::default();
        assert!(plane.feed(held(1.0, pcs(1, EPOCH_START, 1))).is_none());
        assert!(plane.feed(held(1.1, one(WDS, 10))).is_none());
        let set = plane
            .feed(held(1.2, one(END, 0)))
            .expect("the END completes it");
        assert_eq!(set.len(), 3);
        assert!((set[0].pts - 1.0).abs() < 1e-9);
    }

    /// A read that joins in the middle of a set contributes nothing: the
    /// pieces before the next composition are not a set and never become
    /// one.
    #[test]
    fn a_read_that_joins_mid_set_hands_over_nothing() {
        let mut plane = Plane::default();
        assert!(plane.feed(held(1.0, one(WDS, 10))).is_none());
        assert!(plane.feed(held(1.1, one(END, 0))).is_none());
        assert!(!plane.occupied());
    }
}
