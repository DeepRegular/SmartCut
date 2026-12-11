//! Make a clip whose clock restarts read as one recording.
//!
//! **A recorder's clip is not always one run of time.** It stops and starts
//! -- the viewer paused it, or it was told to leave the commercials out --
//! and every time it does, the stream inside the file begins a fresh
//! sequence with a clock of its own. The bytes carry straight on; the times
//! do not. On the discs this was measured against, a forty-five minute
//! programme is five, six or seven such sequences in a single `.m2ts`, and
//! the playlist beside it plays them one after another as that many items.
//!
//! Handed the file whole, libavformat cannot even say how long it is: the
//! last timestamp in the file is 1.1 seconds and the first is 8.3, so the
//! duration comes back unknown and every seek lands somewhere else. That is
//! why such a clip used to be offered a sequence at a time, one row of the
//! list each -- see [`crate::disc`], and the `@` names in [`crate::input`].
//!
//! This is the other answer, and the one a player gives: put the sequences
//! back on one clock while the bytes are being read.
//!
//! **Nothing moves.** A presentation time lives in a fixed five bytes of a
//! PES header and a program clock reference in a fixed six of an adaptation
//! field, so adding to them changes no length and no offset. The clip's own
//! entry-point map still points where it pointed, the seek index still
//! addresses the same bytes, and the demuxer reads a stream whose clock runs
//! from one end to the other.
//!
//! **And nothing is remembered.** Which sequence a byte belongs to is a
//! property of where it is in the file, so the correction for any packet can
//! be worked out from its position alone. That is what makes the thing
//! seekable: libavformat may jump anywhere it likes, and the packet it lands
//! on is corrected by the same amount it would have been corrected by if the
//! file had been read from the beginning.

/// A source packet: the transport packet and the four bytes in front of it
/// that say when it arrived.
pub const SOURCE_PACKET: usize = 192;

/// The clock a transport stream states its times on, in ticks per second.
const TICK: f64 = 90_000.0;

/// The clock wraps here. Thirty-three bits is about 26.5 hours, which no
/// recording reaches and every arithmetic on one has to respect anyway:
/// a correction that pushes a time past the end starts again at the
/// beginning, exactly as the stream itself would.
const WRAP: i64 = 1 << 33;

/// What a table found by reading the stream is written down as beginning
/// with, ahead of its packet size. See [`Restamp::encode`].
const CAT: &str = "cat";

/// One stretch of a clip that keeps a single clock, and what to add to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Piece {
    /// Where the stretch begins, in bytes from the start of what is opened.
    /// It runs to the next piece, and the last one runs to the end.
    pub at: u64,
    /// What to add to every time inside it, in 90 kHz ticks. Negative where
    /// a sequence's own clock starts later than the place it has been given
    /// on the joined one.
    pub shift: i64,
    /// Where it begins on the joined clock, in 90 kHz ticks. The first piece
    /// begins where the clip's own clock begins; each one after it begins
    /// where the one before it ended.
    ///
    /// Carried because a join is a seam and a cut has to know: the pictures
    /// on either side belong to two recordings the recorder made minutes
    /// apart, and copying across one hands the decoder pictures whose
    /// references are not there. See [`crate::plan::plan_on`].
    pub from: i64,
}

/// Where one stretch of a joined clip gives way to the next.
///
/// **Both halves are needed and they answer different questions.** The time
/// is what the planner cuts at, because a range is a range of times. The byte
/// is what says which stretch a packet belongs to, and only it can: where a
/// stretch begins is read off an index that understates it at both ends, so
/// two stretches can overlap by a fraction of a second on the joined clock
/// and a time then picks out both of them. The byte is the boundary the
/// recorder actually wrote.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Seam {
    /// The first byte of the stretch after the seam, counted from the front
    /// of the clip.
    pub at: u64,
    /// When that stretch begins, in seconds on the joined clock.
    pub time: f64,
    /// When the stretch *before* it stops, on the same clock: where its last
    /// picture stops being shown, where that is in front of `time`.
    ///
    /// The same instant as `time` on every clip whose sequence table can be
    /// believed, which is why it is written down separately only here: a
    /// recorder that gives a sequence a span longer than the pictures in it
    /// leaves a range planned to `time` asking for pictures the stretch does
    /// not have. See [`crate::index::mend_stretches`], which is the one place
    /// that moves this, and only ever earlier.
    pub ends: f64,
}

/// The correction to apply to a clip, piece by piece.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Restamp {
    /// In order, first at zero. A table with fewer than two pieces corrects
    /// nothing and is not built: see [`Restamp::wanted`].
    pieces: Vec<Piece>,
    /// How long the packets are, where it is not a disc's 192: a transport
    /// stream of recordings joined end to end ([`cat_of`]) is 188 bytes to the
    /// packet as often as not. Zero is 192, the disc's size, which is what
    /// every table built from a clip index is.
    packet: usize,
    /// Whether this table was found by reading the stream ([`cat_of`]) rather
    /// than off a disc's own index. Such a recording reads on another clock
    /// than it did before 0.9.2, so what is kept for it is kept apart; see
    /// [`crate::input::Input::cache_salt`].
    found: bool,
    /// For each piece, in ticks, how much of the time before it the piece
    /// itself holds again: two recordings of one channel whose reservations
    /// overlapped, joined, carry the same minutes of broadcast twice, and the
    /// one before the join is cut short by this much ([`Restamp::seams`]).
    /// Empty where no piece does -- every disc's table and every join but
    /// those ([`overlap_at`]).
    overlaps: Vec<i64>,
}

impl Restamp {
    /// Build one from pieces already in order.
    pub fn new(pieces: Vec<Piece>) -> Restamp {
        Restamp {
            pieces,
            packet: 0,
            found: false,
            overlaps: Vec::new(),
        }
    }

    /// How much of the time before piece `i` it holds again. See `overlaps`.
    fn overlap(&self, i: usize) -> i64 {
        self.overlaps.get(i).copied().unwrap_or(0)
    }

    /// The packet size the corrections are applied in.
    pub fn packet(&self) -> usize {
        if self.packet == 0 {
            SOURCE_PACKET
        } else {
            self.packet
        }
    }

    /// Whether the table was found by reading the stream. See `found`.
    pub fn found(&self) -> bool {
        self.found
    }

    /// Whether there is anything to do. One piece is a clip that already
    /// reads straight through and is read as it always was.
    ///
    /// Several pieces is a table even where every correction in it is zero,
    /// which is a clip whose stretches happen to run on from one another to
    /// the tick. The seams are still seams -- a copy cannot be carried across
    /// one, see [`crate::plan::plan_on`] -- and a correction of nothing costs
    /// nothing: [`Restamp::apply`] leaves such a packet alone.
    pub fn wanted(&self) -> bool {
        self.pieces.len() > 1
    }

    pub fn pieces(&self) -> &[Piece] {
        &self.pieces
    }

    /// The seams: where each stretch after the first begins, in bytes into
    /// the clip and in seconds on the joined clock. Empty where there is only
    /// one stretch.
    ///
    /// **Where the recording after a join begins earlier than the one before
    /// it ended** -- two reservations of one channel that overlapped -- the
    /// one before stops where the one after begins, by the broadcast's own
    /// clock: `ends` is that far ahead of `time`, and the planner leaves out
    /// what lies between, as it does a recorder's stretch that stops short of
    /// its seam. [`crate::assemble`] moves it on to the first picture the
    /// recording after can be cut from, once that is known.
    pub fn seams(&self) -> Vec<Seam> {
        self.pieces
            .iter()
            .enumerate()
            .skip(1)
            .map(|(i, p)| Seam {
                at: p.at,
                time: p.from as f64 / TICK,
                ends: (p.from - self.overlap(i)) as f64 / TICK,
            })
            .collect()
    }

    /// For each seam ([`Restamp::seams`], in order), how far the clock the
    /// file states steps back there, in seconds: the recording after the
    /// join stamps its first picture this much before where the joined clock
    /// puts it, relative to the recording before. The amount
    /// [`overlap_at`] weighs before it drops an overlap; negative where the
    /// stated clock leaps forward. Read only.
    pub fn steps(&self) -> Vec<f64> {
        self.pieces.windows(2).map(|w| apart(w[1].shift, w[0].shift) as f64 / TICK).collect()
    }

    /// What to add to a time read at `at` bytes into the clip.
    pub fn shift_at(&self, at: u64) -> i64 {
        match self.pieces.binary_search_by_key(&at, |p| p.at) {
            Ok(i) => self.pieces[i].shift,
            // Before the first piece there is nothing to go on, so the first
            // piece's own correction is used: a clip is named from its start
            // and there are no bytes before it to read.
            Err(0) => self.pieces.first().map_or(0, |p| p.shift),
            Err(i) => self.pieces[i - 1].shift,
        }
    }

    /// The same, in seconds, for the times this program works in.
    pub fn seconds_at(&self, at: u64) -> f64 {
        self.shift_at(at) as f64 / TICK
    }

    /// Correct every timestamp in `buf`, which holds whole source packets
    /// beginning at `at` bytes into the clip.
    ///
    /// A partial packet at the end is left alone: the caller reads in whole
    /// packets, and a tail shorter than one is the end of the file.
    pub fn apply(&self, at: u64, buf: &mut [u8]) {
        let size = self.packet();
        for (i, packet) in buf.chunks_exact_mut(size).enumerate() {
            let shift = self.shift_at(at + (i * size) as u64);
            if shift != 0 {
                // The four bytes in front are the arrival time, which is on
                // the recorder's own clock rather than the stream's and is
                // read by nothing here. Left as the recorder wrote it.
                stamp(&mut packet[size - 188..], shift);
            }
        }
    }

    /// Encode as text, for the name a demuxer is opened by.
    ///
    /// The table has to travel with the recording, and everything in this
    /// program travels as one string -- so it is written into the URL rather
    /// than read again at the other end. See [`crate::input::demux`].
    pub fn encode(&self) -> String {
        // The overlap only where there is one, so that every table without
        // one is written exactly as 0.9.2 wrote it.
        let pieces = self
            .pieces
            .iter()
            .enumerate()
            .map(|(i, p)| match self.overlap(i) {
                0 => format!("{}:{}:{}", p.at, p.shift, p.from),
                d => format!("{}:{}:{}:{d}", p.at, p.shift, p.from),
            })
            .collect::<Vec<_>>()
            .join(",");
        // A disc's table is written exactly as it always was.
        if self.found {
            format!("{CAT}{};{pieces}", self.packet())
        } else {
            pieces
        }
    }

    /// Read back what [`Restamp::encode`] wrote. `None` for anything that is
    /// not a table, which is a URL this module did not write.
    pub fn decode(text: &str) -> Option<Restamp> {
        let (packet, found, text) = match text.strip_prefix(CAT) {
            Some(rest) => {
                let (size, rest) = rest.split_once(';')?;
                let size: usize = size.parse().ok()?;
                if size != 188 && size != SOURCE_PACKET {
                    return None;
                }
                (size, true, rest)
            }
            None => (0, false, text),
        };
        let mut pieces = Vec::new();
        let mut overlaps = Vec::new();
        for one in text.split(',') {
            let (at, rest) = one.split_once(':')?;
            let (shift, rest) = rest.split_once(':')?;
            // A fourth number is an overlap, which only a table found by
            // reading a stream has, and never on its first piece.
            let (from, overlap) = match rest.split_once(':') {
                Some((from, d)) if found && !pieces.is_empty() => (from, d.parse::<i64>().ok()?),
                Some(_) => return None,
                None => (rest, 0),
            };
            if !(0..WRAP).contains(&overlap) {
                return None;
            }
            pieces.push(Piece {
                at: at.parse().ok()?,
                shift: shift.parse().ok()?,
                from: from.parse().ok()?,
            });
            overlaps.push(overlap);
        }
        if overlaps.iter().all(|&d| d == 0) {
            overlaps.clear();
        }
        (!pieces.is_empty() && pieces.windows(2).all(|w| w[0].at < w[1].at)).then_some(Restamp {
            pieces,
            packet,
            found,
            overlaps,
        })
    }
}

/// Correct the times in one 188-byte transport packet.
///
/// Two places carry one: the adaptation field's program clock reference,
/// which is what a decoder sets its own clock by, and the PES header's
/// presentation and decode times, which say when each picture and each
/// sound frame is wanted. Both are fixed-width fields at fixed offsets, so
/// both are read, added to, and written back where they were.
fn stamp(ts: &mut [u8], shift: i64) {
    if ts.len() < 188 || ts[0] != 0x47 {
        return; // not a transport packet; a clip is padded with these
    }
    let control = (ts[3] >> 4) & 0x3;
    let mut payload = 4;
    if control & 0x2 != 0 {
        let len = ts[4] as usize;
        payload = 5 + len;
        // A program clock reference is 33 bits of the 90 kHz clock and 9 of
        // the 27 MHz one under it. Only the top half moves.
        if len >= 7 && ts[5] & 0x10 != 0 && ts.len() >= 12 {
            let base = ((ts[6] as i64) << 25)
                | ((ts[7] as i64) << 17)
                | ((ts[8] as i64) << 9)
                | ((ts[9] as i64) << 1)
                | ((ts[10] as i64) >> 7);
            let moved = wrap(base.wrapping_add(shift));
            ts[6] = (moved >> 25) as u8;
            ts[7] = (moved >> 17) as u8;
            ts[8] = (moved >> 9) as u8;
            ts[9] = (moved >> 1) as u8;
            ts[10] = ((moved as u8) << 7) | (ts[10] & 0x7F);
        }
    }
    if control & 0x1 == 0 || payload >= ts.len() {
        return; // adaptation field only, or one that ran off the end
    }
    // A PES header only ever begins where a payload begins, and only in a
    // packet that says a unit starts in it.
    if ts[1] & 0x40 == 0 {
        return;
    }
    let pes = &mut ts[payload..];
    if pes.len() < 14 || pes[0] != 0 || pes[1] != 0 || pes[2] != 1 {
        return;
    }
    if !timed(pes[3]) || pes[6] & 0xC0 != 0x80 {
        return;
    }
    let flags = pes[7] >> 6;
    // Ten bits of PES header follow the flags, and the times are the first
    // thing in them: five bytes of presentation time, and five more of
    // decode time where the two differ.
    let header = pes[8] as usize;
    if flags & 0x2 != 0 && header >= 5 && pes.len() >= 14 {
        shift_time(&mut pes[9..14], shift);
    }
    if flags == 0x3 && header >= 10 && pes.len() >= 19 {
        shift_time(&mut pes[14..19], shift);
    }
}

/// Whether a PES packet with this stream id carries a header with times in
/// it. The seven that do not are tables and padding, and their fourth byte
/// is a length and then payload.
fn timed(stream_id: u8) -> bool {
    !matches!(
        stream_id,
        0xBC | 0xBE | 0xBF | 0xF0 | 0xF1 | 0xF2 | 0xF8 | 0xFF
    )
}

/// Add to one of the five-byte times a PES header states.
///
/// The value is 33 bits broken across the five with a marker bit at the end
/// of each of the last three and a four-bit tag at the front. Only the value
/// changes: the tag says whether this is a presentation time, a decode time,
/// or a presentation time with a decode time behind it, and that is still
/// true afterwards.
fn shift_time(at: &mut [u8], shift: i64) {
    let v = (((at[0] & 0x0E) as i64) << 29)
        | ((at[1] as i64) << 22)
        | (((at[2] & 0xFE) as i64) << 14)
        | ((at[3] as i64) << 7)
        | ((at[4] & 0xFE) as i64 >> 1);
    let moved = wrap(v.wrapping_add(shift));
    at[0] = (at[0] & 0xF0) | (((moved >> 30) as u8) << 1) | 0x01;
    at[1] = (moved >> 22) as u8;
    at[2] = (((moved >> 15) as u8) << 1) | 0x01;
    at[3] = (moved >> 7) as u8;
    at[4] = ((moved as u8) << 1) | 0x01;
}

/// A time that ran off either end of the clock comes back on at the other,
/// which is what the clock itself does.
///
/// Its callers add with `wrapping_add`: a shift comes out of a URL, and one
/// read as nearly `i64::MAX` would otherwise overflow before it got here.
/// Two to the sixty-four is a whole number of turns of this clock, so the
/// wrapped sum lands where the true one would.
fn wrap(v: i64) -> i64 {
    v.rem_euclid(WRAP)
}

// --- recordings joined end to end --------------------------------------

/// What reading a bare transport stream for a clock that goes back found.
///
/// **Two recordings in one transport stream.** Files joined end to end --
/// `cat a.ts b.ts`, the clips of a dashcam or a camera put together, the
/// parts of a capture saved one after another -- each bring a clock of their
/// own, usually from the same starting value, and read as one recording their
/// pictures were placed on top of each other: every cut, even of the whole
/// file, kept one of the parts and said the rest "could not be placed". A
/// recorder's clip is the same thing with an index that says so
/// ([`crate::disc::clip_restamp`]); here the stream itself is the only
/// witness, so it is read for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cat {
    /// One clock from end to end, or nothing this could read: the
    /// recording is opened as it always was. Every recording but the joined
    /// ones.
    One,
    /// Recordings one after another, and the table that puts them on one
    /// clock in the order the file holds them.
    Joined(Restamp),
    /// The clock goes back and the two sides cannot be told apart safely
    /// (too small a step, or packets of both clocks mixed together). Said
    /// rather than cut: a cut would quietly lose one side.
    Tangled(String),
}

/// How many places a large file's clock is looked at where its clock ends
/// short of its bytes; see [`cat_of`].
const CAT_SAMPLES: u64 = 64;

/// What is read at each of them, and the size past which [`sample_on`] stops
/// growing the read looking for a clock reference there (it grows fourfold
/// each time, so its last read is up to twice this).
const CAT_WINDOW: usize = 128 << 10;
const CAT_WINDOW_MAX: usize = 1 << 20;

/// A file this size or smaller is read whole rather than looked at in places:
/// that costs no more than the places would.
const CAT_WHOLE: u64 = 16 << 20;

/// A clock reference this far behind the one before it is a clock that went
/// back. Within one recording the reference never goes back at all.
const CAT_BACK: i64 = 4_500;

/// The smallest step back the two sides of a join can be told apart across:
/// a picture is sent up to a second or two ahead of the moment it is shown,
/// so the first stamps of the recording after the join can sit that far
/// above its clock, and below this step they reach back up into the end of
/// the recording before it.
const CAT_APART: i64 = 4 * 90_000;

/// How near the stretch's own first clock reference a clock that steps back
/// by less than [`CAT_APART`] has to start for it to be a recording starting
/// over rather than an overlap: a tenth of a second. A segmenter starts each
/// part from the same reference to the tick; a broadcast whose clock steps
/// back a second or two just after a recording began is not that.
const CAT_RESTART: i64 = 9_000;

/// How many clock references in a row a new clock has to hold for before it
/// is believed. A single reference hit by reception damage is off by a power
/// of two and the next one is back where it was.
const CAT_HOLD: usize = 3;

/// How far a picture's stamp can sit from the clock it was sent by before it
/// is not believed as a picture's (reception damage) when the ends of a
/// stretch are measured.
const CAT_SANE: (i64, i64) = (-90_000, 5 * 90_000);

/// How many units a picture or sound PID has to begin in [`whole`]'s read
/// for its span to say where a recording on it begins and ends: a second and
/// a half of pictures, and a second of sound where each unit is one frame (a
/// broadcast's AAC on BS and terrestrial); a channel that packs several
/// frames into a unit (the CS channels measured send about nine a second)
/// needs about five seconds of sound for it. No packet damage makes that of
/// a PID.
const CAT_MOVE_UNITS: u32 = 48;

/// How many runs of PIDs [`whole`] keeps to say what lies between two leaps
/// of the clock: a few for each reference off the clock, which an ordinary
/// recording sends a handful of.
const CAT_MARKS: usize = 1 << 16;

/// The distance from `from` to `to` on the 33-bit clock, the short way round.
fn apart(to: i64, from: i64) -> i64 {
    let d = (to - from).rem_euclid(WRAP);
    if d >= WRAP / 2 {
        d - WRAP
    } else {
        d
    }
}

/// A clock reference whole, as [`whole`] remembers the ones it has met: the
/// PID it came on, the 90 kHz part and the 27 MHz part under it. Two the
/// same are the same packet of the same broadcast sent twice.
type Heard = (u16, i64, u16);

/// The clock reference a transport packet carries, with its PID and the
/// 27 MHz part, where [`pcr_in`] finds one.
fn heard_in(ts: &[u8], pcr: i64) -> Heard {
    ((((ts[1] & 0x1F) as u16) << 8) | ts[2] as u16, pcr, (((ts[10] & 0x01) as u16) << 8) | ts[11] as u16)
}

/// The clock reference a transport packet carries, if any.
fn pcr_in(ts: &[u8]) -> Option<i64> {
    let control = (ts[3] >> 4) & 0x3;
    if control & 0x2 == 0 || ts[4] < 7 || ts[5] & 0x10 == 0 {
        return None;
    }
    Some(
        ((ts[6] as i64) << 25)
            | ((ts[7] as i64) << 17)
            | ((ts[8] as i64) << 9)
            | ((ts[9] as i64) << 1)
            | ((ts[10] as i64) >> 7),
    )
}

/// What a PES carries, as far as its stream id says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Picture,
    /// MPEG audio or AAC.
    Sound,
    /// Anything else with a time: AC-3 and captions alike (`0xBD`), VC-1.
    Other,
}

/// The presentation and decode times a PES header starting in this packet
/// carries (the decode time is the presentation time where it states none),
/// and what it carries.
fn stamp_in(ts: &[u8]) -> Option<(i64, i64, Kind)> {
    if ts[1] & 0x40 == 0 {
        return None;
    }
    let control = (ts[3] >> 4) & 0x3;
    if control & 0x1 == 0 {
        return None;
    }
    let payload = if control & 0x2 != 0 { 5 + ts[4] as usize } else { 4 };
    let pes = ts.get(payload..)?;
    if pes.len() < 14 || pes[0] != 0 || pes[1] != 0 || pes[2] != 1 {
        return None;
    }
    if !timed(pes[3]) || pes[6] & 0xC0 != 0x80 {
        return None;
    }
    let flags = pes[7] >> 6;
    let read = |at: &[u8]| {
        (((at[0] & 0x0E) as i64) << 29)
            | ((at[1] as i64) << 22)
            | (((at[2] & 0xFE) as i64) << 14)
            | ((at[3] as i64) << 7)
            | ((at[4] & 0xFE) as i64 >> 1)
    };
    if flags & 0x2 == 0 || pes[8] < 5 {
        return None;
    }
    let pts = read(&pes[9..14]);
    let dts = (flags == 0x3 && pes[8] >= 10 && pes.len() >= 19).then(|| read(&pes[14..19]));
    let kind = match pes[3] {
        0xE0..=0xEF => Kind::Picture,
        0xC0..=0xDF => Kind::Sound,
        _ => Kind::Other,
    };
    Some((pts, dts.unwrap_or(pts), kind))
}

/// The file being read, and how its packets are laid out.
struct Stream {
    file: std::fs::File,
    len: u64,
    /// 188, or 192 with the four arrival-time bytes in front.
    packet: u64,
}

/// `pread` where there is one, so that a read is one request and threads
/// sharing nothing but the file never move one another's place.
#[cfg(unix)]
fn read_at(file: &std::fs::File, buf: &mut [u8], at: u64) -> std::io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buf, at)
}
#[cfg(windows)]
fn read_at(file: &std::fs::File, buf: &mut [u8], at: u64) -> std::io::Result<usize> {
    // Windows' positioned read moves the file's place too; nothing here
    // relies on it.
    std::os::windows::fs::FileExt::seek_read(file, buf, at)
}

impl Stream {
    /// Up to `n` bytes from `at`, fewer at the end of the file.
    ///
    /// **In one request where the file gives it**, not in the growing steps
    /// `read_to_end` asks in (eight kilobytes, then the rest): on a share
    /// each request is a round trip, and the places [`cat_of`] looks at on
    /// every open of a large recording took two each -- 0.8 s of a cold
    /// open over CIFS, as much again as the open without them.
    fn read(&mut self, at: u64, n: usize) -> std::io::Result<Vec<u8>> {
        // As much as asked, as before: a recording still being written can
        // hold more than it did when `len` was taken.
        let len = n;
        let mut buf = vec![0u8; len];
        let mut got = 0;
        while got < len {
            match read_at(&self.file, &mut buf[got..], at + got as u64) {
                Ok(0) => break,
                Ok(k) => got += k,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        buf.truncate(got);
        Ok(buf)
    }

    /// The transport packets of `buf`, which begins on a packet, with the
    /// byte each begins at. `None` for one that is not where a packet
    /// should be: the file is not laid out on one grid from its start.
    fn packets<'a>(&self, at: u64, buf: &'a [u8]) -> impl Iterator<Item = Option<(u64, &'a [u8])>> {
        let size = self.packet as usize;
        let lead = size - 188;
        buf.chunks_exact(size).enumerate().map(move |(i, p)| {
            let ts = &p[lead..];
            (ts[0] == 0x47).then_some((at + (i * size) as u64, ts))
        })
    }

    /// Where the packet that holds byte `at` begins.
    fn grid(&self, at: u64) -> u64 {
        at / self.packet * self.packet
    }
}

/// What one place in a file says about its clock.
enum Sample {
    /// A clock reference that the next one agrees with.
    Clock(i64),
    /// No reference to be believed here.
    Nothing,
    /// The packets are not on the grid from the file's start, or several
    /// programs' clocks are mixed (a whole multiplex): nothing here can say.
    Unreadable,
}

/// The clock where `at` lands, with the PID it came on and the PIDs that
/// begin a picture or a sound unit in what was read ([`carriers`]).
fn sample_on(s: &mut Stream, at: u64) -> (Sample, Option<u16>, Vec<(u16, Kind)>) {
    let mut read = CAT_WINDOW;
    loop {
        let Ok(buf) = s.read(at, read) else { return (Sample::Unreadable, None, Vec::new()) };
        let mut clocks: Vec<(u16, i64)> = Vec::new();
        for p in s.packets(at, &buf) {
            let Some((_, ts)) = p else { return (Sample::Unreadable, None, Vec::new()) };
            if let Some(pcr) = pcr_in(ts) {
                clocks.push(((((ts[1] & 0x1F) as u16) << 8) | ts[2] as u16, pcr));
            }
        }
        // Two programs' references taking turns is a whole multiplex, whose
        // clocks have nothing to do with one another.
        if clocks.windows(2).filter(|w| w[0].0 != w[1].0).count() > 1 {
            return (Sample::Unreadable, None, Vec::new());
        }
        let first = clocks.first().map(|c| c.0);
        let mine: Vec<i64> = clocks.iter().filter(|c| Some(c.0) == first).map(|c| c.1).collect();
        if let Some(w) = mine.windows(2).find(|w| (0..=45_000).contains(&apart(w[1], w[0]))) {
            return (Sample::Clock(w[0]), first, carriers(s, at, &buf));
        }
        if read >= CAT_WINDOW_MAX || (buf.len() as u64) < read as u64 {
            return (Sample::Nothing, None, Vec::new());
        }
        read *= 4;
    }
}

/// The PIDs that begin a picture or a sound unit with a time in `buf` (read
/// from `at`), each with what it carries.
fn carriers(s: &Stream, at: u64, buf: &[u8]) -> Vec<(u16, Kind)> {
    let mut out: Vec<(u16, Kind)> = Vec::new();
    for (_, ts) in s.packets(at, buf).map_while(|p| p) {
        // Not a packet the receiver marked damaged: its PID can be another
        // than it was sent on, and a look in a dropout that met only that
        // one read the whole file in every process.
        if ts[1] & 0x80 != 0 {
            continue;
        }
        if let Some((_, _, kind)) = stamp_in(ts) {
            let pid = (((ts[1] & 0x1F) as u16) << 8) | ts[2] as u16;
            if kind != Kind::Other && !out.contains(&(pid, kind)) && out.len() < 64 {
                out.push((pid, kind));
            }
        }
    }
    out
}

/// Where the pictures and the sound of one stretch begin and end, on its own
/// clock.
#[derive(Default)]
struct Ends {
    tracks: Vec<Track>,
}

/// One stream's stamps in a stretch.
struct Track {
    pid: u16,
    video: bool,
    /// MPEG audio or AAC by its PES stream id: sound for certain, where
    /// `0xBD` can be sound or captions.
    heard: bool,
    lo: i64,
    hi: i64,
    /// The last few stamps, for the step between two: where each PES began,
    /// its time, and how many bytes it carried once that is known.
    recent: Vec<(u64, i64, Option<u64>)>,
}

impl Track {
    /// How long one unit of it lasts: the shortest step between two
    /// pictures (a field, where pictures are sent a field at a time), the
    /// usual one between two units of sound. `None` for a stream with too
    /// few stamps or too uneven a step to be sound (captions, subtitles).
    fn step(&self) -> Option<i64> {
        let mut sorted: Vec<i64> = self.recent.iter().map(|r| r.1).collect();
        sorted.sort_unstable();
        let mut steps: Vec<i64> = sorted.windows(2).map(|w| w[1] - w[0]).filter(|d| *d >= 300).collect();
        if self.video {
            // As long as a recording of stills shows each one: a timelapse or
            // a camera at one picture a second, cut at half a second, lost
            // half of each part's last picture and its sound at every join.
            return Some(steps.iter().copied().min().unwrap_or(3_003).min(10 * 90_000));
        }
        if steps.len() < 8 {
            return None;
        }
        steps.sort_unstable();
        let usual = steps[steps.len() / 2];
        let even = steps.iter().filter(|d| (usual / 2..=usual * 2).contains(*d)).count();
        (usual <= 90_000 && even * 4 >= steps.len() * 3).then_some(usual)
    }

    /// Where the last unit ends. For sound, whose PES headers can be many
    /// frames apart (a muxer gathers frames into one), the last PES lasts as
    /// long as its bytes do at the rate the PES before it were sent at.
    fn end(&self) -> Option<i64> {
        let step = self.step()?;
        if self.video {
            return Some(self.hi + step);
        }
        let last = self.recent.iter().max_by_key(|r| r.1)?;
        let (mut time, mut bytes) = (0i64, 0u64);
        for w in self.recent.windows(2) {
            if let (true, Some(b)) = (w[1].1 > w[0].1, w[0].2) {
                time += w[1].1 - w[0].1;
                bytes += b;
            }
        }
        let lasts = match last.2 {
            Some(b) if bytes > 0 && time > 0 => ((b as f64 * time as f64 / bytes as f64) as i64).min(2 * step),
            _ => step,
        };
        Some(self.hi.max(last.1 + lasts))
    }
}

impl Ends {
    /// How many bytes the PES that began at `at` carried.
    fn size(&mut self, at: u64, pid: u16, bytes: u64) {
        if let Some(k) = self.tracks.iter_mut().find(|k| k.pid == pid) {
            if let Some(r) = k.recent.iter_mut().rev().find(|r| r.0 == at) {
                r.2 = Some(bytes);
            }
        }
    }

    fn feed(&mut self, at: u64, pid: u16, t: i64, video: bool, heard: bool) {
        let track = match self.tracks.iter().position(|k| k.pid == pid) {
            Some(i) => &mut self.tracks[i],
            None => {
                self.tracks.push(Track {
                    pid,
                    video,
                    heard,
                    lo: t,
                    hi: t,
                    recent: Vec::new(),
                });
                self.tracks.last_mut().unwrap()
            }
        };
        track.lo = track.lo.min(t);
        track.hi = track.hi.max(t);
        track.recent.push((at, t, None));
        if track.recent.len() > 48 {
            track.recent.remove(0);
        }
    }

    /// Where the stretch begins and where it ends, in ticks: where its
    /// pictures do, unless its sound runs on (or starts) more than two
    /// pictures away from them -- a recording played on its own goes on
    /// sounding over its last picture, and the next is not to be laid over
    /// that.
    fn span(&self) -> Option<(i64, i64)> {
        let ends = |video: bool| {
            self.tracks
                .iter()
                .filter(|k| k.video == video)
                .filter_map(|k| Some((k.lo, k.end()?)))
                .reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
        };
        let step = self
            .tracks
            .iter()
            .filter(|k| k.video)
            .filter_map(Track::step)
            .min()
            .unwrap_or(3_003);
        match (ends(true), ends(false)) {
            (Some((lo, hi)), None) => Some((lo, hi)),
            (Some((lo, hi)), Some((slo, shi))) => Some((
                if slo < lo - 2 * step { slo } else { lo },
                if shi > hi + 2 * step { shi } else { hi },
            )),
            (None, sound) => sound,
        }
    }
}

/// One stretch as the whole read found it.
struct Stretch {
    at: u64,
    /// Its first clock reference, which everything in it is measured from.
    origin: i64,
    /// Where that reference was met: a table sent between `at` and here is
    /// sent by this recording and timed by the one before it.
    clocked: u64,
    ends: Ends,
    /// Whether its first clock references were sent, to the 27 MHz tick on
    /// the same PID, by the stretch before it: the same packets of one
    /// broadcast held twice, which nothing but two recordings of it does.
    ///
    /// **And sent again up to where that stretch ends**: one of its last
    /// [`CAT_TAIL`] references is met in this one too. A later recording
    /// holds every packet the earlier one holds from where it began; a
    /// stretch that repeats a few references and then leaps ahead -- packets
    /// a receiver sent twice, a fraction of a second from seconds back --
    /// holds none of what lies between, and dropped as an overlap, those
    /// seconds were cut out of the only copy of them.
    repeats: bool,
}

/// How many of a stretch's last clock references the one after it has to
/// send again, one of them, to be held as repeating it ([`Stretch::repeats`]).
const CAT_TAIL: usize = 8;

/// A clock reference that disagreed with the clock so far, waiting to be
/// believed or not.
struct Doubt {
    at: u64,
    first: i64,
    last: i64,
    /// The references it is made of, with where each was met.
    clocks: Vec<(u64, i64)>,
    /// The same, whole ([`Heard`]).
    heard: Vec<Heard>,
}

/// What the whole read met, in the order of the bytes, and not yet put in a
/// stretch.
#[derive(Clone, Copy)]
enum Met {
    /// A clock reference.
    Clock(u64, i64),
    /// A PES header's presentation and decode times, whether a picture's,
    /// and whether its decode time agreed with the clock reference sent last
    /// (a stamp hit by damage does not, and says nothing about where a
    /// stretch ends). The decode time is what is judged: a unit is decoded
    /// soon after it arrives, while a picture can be shown long after -- a
    /// still in a variable-rate recording with B pictures is shown as many
    /// seconds after it is sent as the still lasts.
    Stamp(u64, u16, i64, i64, Kind, bool),
    /// How many bytes the PES that began at the byte given carried, known
    /// when the next one on its PID begins.
    Size(u64, u16, u64),
}

impl Met {
    fn at(&self) -> u64 {
        match *self {
            Met::Clock(at, _) | Met::Stamp(at, ..) | Met::Size(at, ..) => at,
        }
    }
}

/// Put what was met into `stretch`, on the clock `clock` (its raw value, and
/// how far that is from the stretch's origin). Answers the clock afterwards.
fn settle(stretch: &mut Stretch, mut clock: (i64, i64), met: &mut Vec<Met>) -> (i64, i64) {
    for m in met.drain(..) {
        match m {
            Met::Clock(_, v) => {
                let d = apart(v, clock.0);
                if d >= 0 {
                    clock = (v, clock.1 + d);
                }
            }
            Met::Stamp(at, pid, t, _, kind, sane) => {
                if sane {
                    let (video, heard) = (kind == Kind::Picture, kind == Kind::Sound);
                    stretch.ends.feed(at, pid, clock.1 + apart(t, clock.0), video, heard);
                }
            }
            Met::Size(at, pid, bytes) => stretch.ends.size(at, pid, bytes),
        }
    }
    clock
}

/// Read the whole of the stream for where its clock goes back.
///
/// **And again, for two recordings of one channel that overlap by a little
/// more than [`CAT_APART`]**, where their clock steps back by a little less:
/// the step is measured between clock references, the overlap between the
/// pictures the two hold, and the pictures are sent up to a second ahead of
/// their clock. Kept on one clock, such a join was cut with pictures of the
/// two out of place or broken there, and a note calling an undamaged file
/// damaged, although the broadcast's own clock says
/// what the two both hold. Read again with such steps taken as joins, and
/// that answer kept only where every join it adds is one [`overlap_at`]
/// drops -- the same channel, by the time and offset tables, overlapping by
/// [`CAT_APART`] or more. Anything else is answered as the first read did.
///
/// **And for an overlap of one to four seconds** ([`CAT_APART_REPEAT`]),
/// where the recording after the join sends again the very clock references
/// the one before it sent: such a join was read as one clock, its pictures
/// laid among the other recording's and a few of them broken.
fn whole(s: &mut Stream) -> Cat {
    let mut near = false;
    let found = whole_read(s, CAT_APART, CAT_APART, &mut near);
    if !near || matches!(found, Cat::Tangled(_)) {
        return found;
    }
    let Cat::Joined(again) = whole_read(s, CAT_APART_SEEN, CAT_APART_REPEAT, &mut false) else { return found };
    let had: Vec<u64> = match &found {
        Cat::Joined(t) => t.pieces.iter().map(|p| p.at).collect(),
        _ => vec![0],
    };
    let ats: Vec<u64> = again.pieces.iter().map(|p| p.at).collect();
    let kept = had.iter().all(|a| ats.contains(a));
    let added = ats.len() > had.len();
    let dropped = (1..ats.len()).filter(|&i| !had.contains(&ats[i])).all(|i| again.overlap(i) > 0);
    if kept && added && dropped {
        Cat::Joined(again)
    } else {
        found
    }
}

/// How far a clock has to step back to be taken as a join on the second read
/// [`whole`] makes: a second less than [`CAT_APART`], which is as far ahead of
/// its clock as a broadcast sends a picture.
const CAT_APART_SEEN: i64 = 3 * 90_000;

/// **Under that, only where the recording after the join sends again the very
/// clock references the one before it sent** ([`Stretch::repeats`]), and the
/// time and offset tables agree as for any overlap: two reservations of one
/// channel whose margins overlap by a second or two. The tables alone state
/// whole seconds within [`TOT_SLACK`], so a broadcast whose own clock steps
/// back by up to about two and a half seconds -- an encoder switched at a
/// programme change -- passes them; the same references to the 27 MHz tick
/// on the same PID it never sends again. Below a second the stamps of the two
/// sides of the join cannot be told apart reliably ([`CAT_APART`]), and the
/// file is read as one clock, as before.
const CAT_APART_REPEAT: i64 = 90_000;

/// How many clock references [`whole`] remembers to tell a repeat by: many
/// seconds of them at the closest any broadcast sends them.
const CAT_HEARD: usize = 4_096;

/// [`whole`]'s read, with `cat_apart` the smallest step back taken as a join,
/// and `repeat_apart` the smallest where the references after the step repeat
/// the ones before it. `near_step` is set where a step of [`CAT_APART_SEEN`]
/// or more (or of [`CAT_APART_REPEAT`] or more that repeats) but under
/// `cat_apart` was read as one clock in a stream that sends time and offset
/// tables: where a second read could find an overlap.
fn whole_read(s: &mut Stream, cat_apart: i64, repeat_apart: i64, near_step: &mut bool) -> Cat {
    const BLOCK: usize = 4 << 20;
    let mut stretches: Vec<Stretch> = Vec::new();
    // The clock as last believed.
    let mut clock: Option<(i64, i64)> = None;
    let mut doubt: Option<Doubt> = None;
    // The references believed on the clock of the stretch read now, the
    // latest last: what a repeat is told by.
    let mut heard: std::collections::VecDeque<Heard> = std::collections::VecDeque::new();
    // The last references of the stretch before, while the stretch read now
    // repeats its first ones and has not yet sent one of these again
    // ([`Stretch::repeats`]).
    let mut owed: Vec<Heard> = Vec::new();
    // How far ahead of the clock each PID's stamps were sent, as last met
    // before a reference on the clock: see `theirs` below.
    let mut leads: Vec<(u16, i64)> = Vec::new();
    // Where a step that a second read could take as an overlap was read as
    // one clock: see `near_step`.
    let mut near_at: Vec<(u64, u64)> = Vec::new();
    let hear = |heard: &mut std::collections::VecDeque<Heard>, owed: &mut Vec<Heard>, h: Heard| {
        if heard.len() >= CAT_HEARD {
            heard.pop_front();
        }
        heard.push_back(h);
        if owed.contains(&h) {
            owed.clear();
        }
    };
    // The reference met last, believed or not: what a stamp is judged by.
    let mut near: Option<i64> = None;
    let mut met: Vec<Met> = Vec::new();
    // Each PID's PES in progress: where it began and the bytes so far.
    let mut open: Vec<(u16, u64, u64)> = Vec::new();
    // Where the program maps are, and every (PID, stream type) they named.
    let (mut maps, mut types): (Vec<u16>, Vec<(u16, u8)>) = (Vec::new(), Vec::new());
    // Each sound PID's sampling rate as its frames state it, in runs: where a
    // run begins, the PID, the rate's code ([`rate_of`]) and how many units.
    let mut rates: Vec<(u64, u16, u8, u32)> = Vec::new();
    // What says which recording of which channel each is, for
    // [`overlap_at`]: every time and offset table, with the clock reference
    // met last before it, and every program association table, as an index
    // into the different ones met.
    let mut tots: Vec<Tot> = Vec::new();
    let mut pats: Vec<(u64, usize)> = Vec::new();
    let mut services: Vec<Vec<u8>> = Vec::new();
    let mut crowded = false;
    // Where the clock leapt forwards and stayed there (read on as one
    // recording), and each picture and sound PID's first stamp on the clock
    // it was sent with (`u64::MAX` until there is one) and last stamp: see
    // `leaps` below.
    let mut leaps: Vec<u64> = Vec::new();
    let mut stamped: Vec<(u16, Kind, u64, u64)> = Vec::new();
    // And every picture and sound PID's first and last stamp in the file,
    // whatever clock it was sent with, and how many it sent: see `moves`
    // below.
    let mut spans: Vec<(u16, Kind, u64, u64, u32)> = Vec::new();
    // And how many units each picture and sound PID sent between one change
    // of the program association table's service and the next (where the
    // service changes, the service it changes to, and the counts): see
    // `serviced` below.
    let mut served: Vec<Served> = vec![(0, None, Vec::new())];
    // And each picture and sound PID's stamps on the clock they were sent
    // with, once per run of bytes from one reference off the clock to the
    // next (where it was first met in it, and how many times): what lies
    // between two leaps, see `leaps` below. `marks_from` is where the run
    // read now begins in `marks`; `marks_full` where there were too many.
    let mut marks: Vec<(u16, Kind, u64, u32)> = Vec::new();
    let mut marks_from = 0usize;
    let mut marks_full = false;
    let mut pos = 0u64;
    while pos < s.len {
        let Ok(buf) = s.read(pos, BLOCK) else { return Cat::One };
        if buf.len() < s.packet as usize {
            break;
        }
        for p in s.packets(pos, &buf) {
            let Some((at, ts)) = p else { return Cat::One };
            let pid = (((ts[1] & 0x1F) as u16) << 8) | ts[2] as u16;
            if pid == 0 || maps.contains(&pid) {
                tables(ts, &mut maps, &mut types);
            }
            let control = (ts[3] >> 4) & 0x3;
            let carried = match control {
                1 => 184,
                3 => 183u64.saturating_sub(ts[4] as u64),
                _ => 0,
            };
            let unit = ts[1] & 0x40 != 0 && carried > 0;
            match open.iter().position(|o| o.0 == pid) {
                Some(i) if unit => {
                    let (_, began, bytes) = open[i];
                    met.push(Met::Size(began, pid, bytes));
                    open[i] = (pid, at, carried);
                }
                Some(i) => open[i].2 += carried,
                None if unit => open.push((pid, at, carried)),
                None => {}
            }
            let pcr = pcr_in(ts);
            if let Some(v) = pcr {
                near = Some(v);
            }
            if pid == 0 && !crowded && pats.len() < 1 << 22 {
                if let Some(service) = pat_in(ts) {
                    match services.iter().position(|s| *s == service) {
                        Some(i) => pats.push((at, i)),
                        None if services.len() < CAT_SERVICES => {
                            services.push(service);
                            pats.push((at, services.len() - 1));
                        }
                        // More different maps than any recordings put end to
                        // end carry: no witness of one service, and each new
                        // one searched for among all the others made the read
                        // grow with its square.
                        None => crowded = true,
                    }
                    if let Some(&(_, i)) = pats.last().filter(|p| p.0 == at) {
                        let now = served.last().map(|p| p.1);
                        match now {
                            Some(Some(j)) if j == i => {}
                            Some(None) => served.last_mut().unwrap().1 = Some(i),
                            _ if served.len() < CAT_SERVICES => served.push((at, Some(i), Vec::new())),
                            _ => {}
                        }
                    }
                }
            }
            if pid == TOT_PID && tots.len() < 1 << 22 {
                if let (Some(time), Some(near)) = (tot_in(ts), near) {
                    tots.push((at, time, near));
                }
            }
            if let Some(code) = rate_of(ts) {
                match rates.iter().rposition(|r| r.1 == pid) {
                    Some(i) if rates[i].2 == code => rates[i].3 += 1,
                    _ if rates.len() < 1 << 16 => rates.push((at, pid, code, 1)),
                    _ => {}
                }
            }
            if let Some((pts, dts, kind)) = stamp_in(ts) {
                let sane =
                    near.is_none_or(|n| (CAT_SANE.0..=CAT_SANE.1).contains(&apart(dts, n)));
                // From its first stamp on the clock it was sent with: a
                // recording joined on begins at any byte, and its pictures
                // and sound sent before its first clock reference (in five of
                // twelve broadcasts' first packets, its pictures; in seven,
                // its sound) were counted on the side before the leap, so it
                // seemed to share them with the one before and was left out
                // of every cut as before. Judged by the reference met last,
                // the one before's, they are seconds or hours off.
                if kind != Kind::Other {
                    match spans.iter().position(|k| k.0 == pid && k.1 == kind) {
                        _ if ts[1] & 0x80 != 0 => {}
                        Some(i) => {
                            spans[i].3 = at;
                            spans[i].4 = spans[i].4.saturating_add(1);
                        }
                        None if spans.len() < 64 => spans.push((pid, kind, at, at, 1)),
                        None => {}
                    }
                    if let Some(p) = served.last_mut().filter(|_| ts[1] & 0x80 == 0) {
                        match p.2.iter().position(|k| k.0 == pid && k.1 == kind) {
                            Some(i) => p.2[i].2 = p.2[i].2.saturating_add(1),
                            None if p.2.len() < 64 => p.2.push((pid, kind, 1)),
                            None => {}
                        }
                    }
                    match stamped.iter().position(|k| k.0 == pid && k.1 == kind) {
                        Some(i) => {
                            stamped[i].3 = at;
                            if sane && stamped[i].2 == u64::MAX {
                                stamped[i].2 = at;
                            }
                        }
                        None if stamped.len() < 64 => {
                            stamped.push((pid, kind, if sane { at } else { u64::MAX }, at))
                        }
                        None => {}
                    }
                    if sane && !marks_full {
                        match marks[marks_from..].iter().position(|m| m.0 == pid && m.1 == kind) {
                            Some(i) => marks[marks_from + i].3 = marks[marks_from + i].3.saturating_add(1),
                            None if marks.len() < CAT_MARKS => marks.push((pid, kind, at, 1)),
                            None => marks_full = true,
                        }
                    }
                }
                met.push(Met::Stamp(at, pid, pts, dts, kind, sane));
                if met.len() > 1 << 20 {
                    // A million stamps with no reference believed between
                    // them: not a stream this can read for its clock.
                    return Cat::One;
                }
            }
            let Some(pcr) = pcr else { continue };
            let whole_pcr = heard_in(ts, pcr);
            let Some(now) = clock else {
                hear(&mut heard, &mut owed, whole_pcr);
                stretches.push(Stretch {
                    at: 0,
                    origin: pcr,
                    clocked: at,
                    ends: Ends::default(),
                    repeats: false,
                });
                met.push(Met::Clock(at, pcr));
                clock = Some(settle(stretches.last_mut().unwrap(), (pcr, 0), &mut met));
                continue;
            };
            let d = apart(pcr, now.0);
            // On the clock so far: forwards, by no more than a reference can
            // be late, or back by no more than it can be early.
            if (-CAT_BACK..=90_000).contains(&d) {
                doubt = None;
                for m in &met {
                    if let Met::Stamp(_, pid, _, t, _, true) = *m {
                        let lead = apart(t, now.0);
                        match leads.iter().position(|l| l.0 == pid) {
                            Some(i) => leads[i].1 = lead,
                            None if leads.len() < 64 => leads.push((pid, lead)),
                            None => {}
                        }
                    }
                }
                hear(&mut heard, &mut owed, whole_pcr);
                met.push(Met::Clock(at, pcr));
                clock = Some(settle(stretches.last_mut().unwrap(), now, &mut met));
                continue;
            }
            // Off the clock: where a leap (or a step back) can be put, so
            // where a run of `marks` begins.
            marks_from = marks.len();
            match &mut doubt {
                Some(o) if (0..=60 * 90_000).contains(&apart(pcr, o.last)) => {
                    o.last = pcr;
                    o.clocks.push((at, pcr));
                    o.heard.push(whole_pcr);
                }
                _ => {
                    doubt = Some(Doubt {
                        at,
                        first: pcr,
                        last: pcr,
                        clocks: vec![(at, pcr)],
                        heard: vec![whole_pcr],
                    })
                }
            }
            if doubt.as_ref().is_some_and(|o| o.clocks.len() < CAT_HOLD) {
                continue;
            }
            let mut o = doubt.take().unwrap();
            // All but one of them: a reference of the recording before that
            // reception damage reached is not sent again as it was met.
            let repeats = o.heard.iter().filter(|h| heard.contains(h)).count() + 1 >= o.heard.len();
            // **Where that one is the first**, it is the last reference of the
            // recording before, hit by damage, and the ones after it -- sent
            // again -- began the doubt only by following it: measured from it,
            // the step was the damage's (a power of two, eleven seconds for
            // one bit) and the next recording's first stamps were not judged
            // its own, so the overlap was kept twice, or the sound of its
            // first second lost. The step is measured from the first one sent
            // again. Nothing that does not repeat references gets here.
            if repeats && o.clocks.len() > 1 && !heard.contains(&o.heard[0]) {
                o.at = o.clocks[1].0;
                o.first = o.clocks[1].1;
            }
            let step = apart(o.first, now.0);
            // The references go back in where they were met.
            let with = |met: &mut Vec<Met>| {
                met.extend(o.clocks.iter().map(|&(at, v)| Met::Clock(at, v)));
                met.sort_by_key(Met::at);
            };
            if step > 0 {
                // A clock that leapt forwards and stayed there: a pause, a
                // still with nothing sent, packets lost. One recording still,
                // read as it always was.
                if leaps.len() < 64 {
                    leaps.push(o.at);
                }
                for &h in &o.heard {
                    hear(&mut heard, &mut owed, h);
                }
                with(&mut met);
                clock = Some(settle(stretches.last_mut().unwrap(), now, &mut met));
                continue;
            }
            let restarts = stretches.last().is_some_and(|st| apart(o.first, st.origin).abs() <= CAT_RESTART);
            // Where the next recording begins: its first stamp, which is
            // more than half the step below the clock it leaves. Nothing of
            // the recording before it may come after that.
            //
            // **Under [`CAT_APART`], measured from as far ahead of the clock
            // as its stream was sending.** A picture is sent up to a second
            // ahead of its clock, so with a step of a second or two the first
            // pictures of the recording after the join sat above half the
            // step and were taken as the end of the one before it: two
            // recordings of one channel overlapping by a second and a half
            // were read as one clock, or cut with two of the later one's
            // pictures among the earlier one's. A larger step, and a part
            // starting over, are judged as they always were.
            let by_lead = !restarts && -step < CAT_APART;
            let lead = |pid: u16| {
                if by_lead {
                    leads.iter().find(|l| l.0 == pid).map_or(0, |l| l.1.clamp(0, 90_000))
                } else {
                    0
                }
            };
            let theirs = |pid: u16, t: i64| apart(t, now.0) - lead(pid) < step / 2;
            let first = met
                .iter()
                .position(|m| matches!(*m, Met::Stamp(at, pid, _, t, ..) if at < o.at && theirs(pid, t)));
            let begin = first.map_or(o.at, |i| met[i].at().min(o.at));
            let mixed = first.is_some_and(|i| {
                met[i..]
                    .iter()
                    .any(|m| matches!(*m, Met::Stamp(at, pid, _, t, _, true) if at < o.at && !theirs(pid, t)))
            });
            // **Unless the clock starts again where this stretch's began**: a
            // part of two seconds, cut by the software that wrote the parts
            // (ffmpeg's segments, a camera's, HLS), each from the same first
            // reference, steps back by its own length. That is a recording
            // starting over, not two reservations overlapping -- their second
            // recording's clock is wherever the broadcast's was -- and kept on
            // one clock its pictures were laid on the part before it and lost.
            // Where its packets mix with the part before it, it is read as
            // below, as before. (`restarts`, above.)
            let floor = if repeats { repeat_apart } else { cat_apart };
            if -step < floor && (mixed || !restarts) {
                // See [`whole`]: worth a second read only where it could be an
                // overlap the tables witness -- once the read is over, where
                // the time and offset tables go back with the clock here.
                let seen = -step >= CAT_APART_SEEN || (repeats && -step >= CAT_APART_REPEAT);
                if !mixed && seen && -step < cat_apart && !tots.is_empty() && near_at.len() < 64 {
                    near_at.push((begin, o.at));
                }
                for &h in &o.heard {
                    hear(&mut heard, &mut owed, h);
                }
                // Too little to tell the two sides apart by. Read as it
                // always was, one clock: two recordings of one channel that
                // overlap by a second or two -- the margins of two
                // reservations, joined -- lose exactly the overlap there,
                // which is the right answer for them, and refusing them
                // took a cut 0.9.1 made away.
                //
                // **For this stretch only.** Answered for the whole file,
                // a part of two seconds between two others threw away the
                // joins already found before it and every one after: the
                // cut kept the first recording alone. The stretch carries on
                // across the step on the clock it steps back to; a file with
                // no other step is still one recording.
                with(&mut met);
                let c = settle(stretches.last_mut().unwrap(), now, &mut met);
                clock = Some((o.last, c.1 + apart(o.last, c.0)));
                continue;
            }
            if mixed {
                return Cat::Tangled(format!(
                    "the clock of the pictures goes back by {:.3}s at byte {}, and packets of \
                     the two clocks are mixed there",
                    -step as f64 / TICK,
                    begin
                ));
            }
            // What the next recording sent before its first reference was
            // judged by the clock it leaves, and is judged again by its own.
            // Each PES of the recording before that is still open ends
            // here: the next recording's first unit on its PID begins one
            // of its own.
            met.extend(
                open.iter()
                    .filter(|o| o.1 < begin)
                    .map(|&(pid, began, bytes)| Met::Size(began, pid, bytes)),
            );
            open.retain(|o| o.1 >= begin);
            let mut after: Vec<Met> = met
                .iter()
                .filter(|m| m.at() >= begin)
                .map(|m| match *m {
                    Met::Stamp(at, pid, t, d, kind, _) if at < o.at => Met::Stamp(
                        at,
                        pid,
                        t,
                        d,
                        kind,
                        (CAT_SANE.0..=CAT_SANE.1).contains(&apart(d, o.first)),
                    ),
                    other => other,
                })
                .collect();
            met.retain(|m| m.at() < begin);
            settle(stretches.last_mut().unwrap(), now, &mut met);
            with(&mut after);
            // The stretch ending here repeats the one before it only where it
            // sent one of that one's last references again.
            let last = stretches.last_mut().unwrap();
            last.repeats &= owed.is_empty();
            owed = if repeats { heard.iter().rev().take(CAT_TAIL).copied().collect() } else { Vec::new() };
            stretches.push(Stretch {
                at: begin,
                origin: o.first,
                clocked: o.at,
                ends: Ends::default(),
                repeats,
            });
            heard.clear();
            for &h in &o.heard {
                hear(&mut heard, &mut owed, h);
            }
            clock = Some(settle(stretches.last_mut().unwrap(), (o.first, 0), &mut after));
        }
        pos += (buf.len() as u64 / s.packet) * s.packet;
    }
    met.extend(open.iter().map(|&(pid, began, bytes)| Met::Size(began, pid, bytes)));
    if let (Some(stretch), Some(c)) = (stretches.last_mut(), clock) {
        settle(stretch, c, &mut met);
    }
    if let Some(last) = stretches.last_mut() {
        last.repeats &= owed.is_empty();
    }
    // **Only where the time and offset tables go back with the clock**, as
    // they do where a second recording of the channel begins: the last one
    // before the step and the first one sent after it are as far apart as the
    // clock references sent with them ([`overlap_at`]'s test). A broadcast's
    // own clock stepping back leaves the tables running on, and a second read
    // of the whole file for it was thrown away at every open.
    *near_step = near_at.iter().any(|&(begin, clocked)| {
        let a = tots.iter().rev().find(|t| t.0 < begin);
        let b = tots.iter().find(|t| t.0 >= clocked);
        a.zip(b).is_some_and(|(a, b)| ((b.1 - a.1) as f64 - apart(b.2, a.2) as f64 / TICK).abs() <= TOT_SLACK)
    });
    // **Unless what comes after the leap is on other streams**: `cat` of
    // two stations' recordings whose later one's clock happens to be ahead
    // of the earlier one's (half of all such pairs) read as one recording
    // paused, and every cut kept the first station's streams alone -- the
    // later recording left out without a word. Refused as the same files
    // the other way round are (below). A leap on the same streams is a
    // pause and is read as it always was; so is one where either side has
    // no pictures, or no sound, to compare.
    //
    // **Between this leap and the next one on either side** (or a step back,
    // where a stretch begins): `cat` of three recordings, the middle one on
    // other streams and each clock ahead of the one before, had the first
    // and the last on the same streams -- two stations that both send their
    // pictures on 0x0100, or one channel twice -- and the middle one seemed
    // to share them and was left out of every cut. Counted only where a PID
    // was met twice there, so one packet whose PID reception damage changed
    // is not a recording of its own; the whole file, as before, where there
    // were too many runs to keep.
    let bounds: Vec<u64> = leaps.iter().copied().chain(stretches.iter().skip(1).map(|st| st.at)).collect();
    for &at in &leaps {
        let from = bounds.iter().copied().filter(|&b| b < at).max().unwrap_or(0);
        let to = bounds.iter().copied().filter(|&b| b > at).min().unwrap_or(u64::MAX);
        for (what, kind) in [("pictures", Kind::Picture), ("sound", Kind::Sound)] {
            let side = |after: bool| {
                let mut pids: Vec<u16> = if marks_full {
                    stamped
                        .iter()
                        .filter(|k| k.1 == kind && if after { k.3 >= at } else { k.2 < at })
                        .map(|k| k.0)
                        .collect()
                } else {
                    let (lo, hi) = if after { (at, to) } else { (from, at) };
                    let mut seen: Vec<(u16, u32)> = Vec::new();
                    for m in marks.iter().filter(|m| m.1 == kind && (lo..hi).contains(&m.2)) {
                        match seen.iter().position(|c| c.0 == m.0) {
                            Some(i) => seen[i].1 = seen[i].1.saturating_add(m.3),
                            None => seen.push((m.0, m.3)),
                        }
                    }
                    seen.into_iter().filter(|c| c.1 >= 2).map(|c| c.0).collect()
                };
                pids.sort_unstable();
                pids
            };
            let (before, after) = (side(false), side(true));
            if !before.is_empty() && !after.is_empty() && !after.iter().any(|p| before.contains(p)) {
                let name = |p: &[u16]| p.iter().map(|p| format!("0x{p:04x}")).collect::<Vec<_>>().join(", ");
                return Cat::Tangled(format!(
                    "the clock of the pictures leaps forward at byte {at}, where a recording begins that \
                     carries its {what} on other streams ({}) than the one before it ({}), so a cut would \
                     keep only one of them",
                    name(&after),
                    name(&before),
                ));
            }
        }
    }
    // **Or where the pictures, or the sound, move to other streams with no
    // leap of the clock to say so**: two channels a broadcaster sends on one
    // clock (two of its channels' references within a few hundredths of a
    // second of each other all week), recorded back to back on other PIDs
    // and joined, step by no more than the margins of the two reservations
    // -- a second or two back, or less than one on -- which is read as one
    // clock, above, and every cut kept the first channel's streams alone:
    // the later recording left out without a word. Where every PID of a
    // kind that sent a run of units ([`CAT_MOVE_UNITS`]) ends before the
    // first of another begins, the file holds two recordings one after the
    // other, whatever the clock did between them. A track that comes and
    // goes while the main one runs on (a second audio, a described-video
    // track) lies inside the main one's span; a packet whose PID reception
    // damage changed sends no run.
    let moves = || -> Option<Cat> {
        for (what, kind) in [("pictures", Kind::Picture), ("sound", Kind::Sound)] {
            let mut runs: Vec<(u64, u64, u16)> =
                spans.iter().filter(|k| k.1 == kind && k.4 >= CAT_MOVE_UNITS).map(|k| (k.2, k.3, k.0)).collect();
            runs.sort_unstable();
            let mut reach = 0u64;
            for (i, &(first, last, _)) in runs.iter().enumerate() {
                if i > 0 && first > reach {
                    let name = |mut p: Vec<u16>| {
                        p.sort_unstable();
                        p.iter().map(|p| format!("0x{p:04x}")).collect::<Vec<_>>().join(", ")
                    };
                    return Some(Cat::Tangled(format!(
                        "the clock of the pictures goes back, or leaps forward, by too little to tell at \
                         byte {first}, where a recording begins that carries its {what} on other streams \
                         ({}) than the one before it ({}), so a cut would keep only one of them",
                        name(runs[i..].iter().map(|r| r.2).collect()),
                        name(runs[..i].iter().map(|r| r.2).collect()),
                    )));
                }
                reach = reach.max(last);
            }
        }
        None
    };
    // **Or where they move to other streams and back**: three such channels'
    // recordings joined, the first and the last of one channel and the
    // middle one of another -- 20:00 on one, 21:00 on the other, 22:00 on
    // the first again -- had the first channel's streams run from the head
    // to the end, so every stretch of other streams lay inside theirs
    // (`moves`), and the middle recording was left out of every cut: a hole
    // of its length in the pictures and the sound, without a word. Told by
    // the program association table, which names another service from where
    // the middle one begins: between two changes of it, where the pictures
    // (or the sound) that sent a run of units share no stream with those of
    // the service before it. One recording names one service from its head
    // to its end, and a service added beside it (a channel split in two for
    // a while) leaves the recorded one on its own streams.
    let serviced = || -> Option<Cat> {
        for (what, kind) in [("pictures", Kind::Picture), ("sound", Kind::Sound)] {
            let mut before: Option<Vec<u16>> = None;
            for (at, _, pids) in &served {
                let mut now: Vec<u16> =
                    pids.iter().filter(|k| k.1 == kind && k.2 >= CAT_MOVE_UNITS).map(|k| k.0).collect();
                if now.is_empty() {
                    continue;
                }
                now.sort_unstable();
                if let Some(was) = before.as_ref().filter(|was| !now.iter().any(|p| was.contains(p))) {
                    let name = |p: &[u16]| p.iter().map(|p| format!("0x{p:04x}")).collect::<Vec<_>>().join(", ");
                    return Some(Cat::Tangled(format!(
                        "the clock of the pictures goes back, or leaps forward, by too little to tell at \
                         byte {at}, where a recording begins that carries its {what} on other streams \
                         ({}) than the one before it ({}), so a cut would keep only one of them",
                        name(&now),
                        name(was),
                    )));
                }
                before = Some(now);
            }
        }
        None
    };
    if stretches.len() < 2 {
        return moves().or_else(serviced).unwrap_or(Cat::One);
    }
    // **Each recording carries its own streams**, and a cut carries the ones
    // the first names: two stations' recordings joined, or a camera's with a
    // camcorder's, hold their pictures or their sound under other PIDs, and
    // the second recording would be left out of every cut without a word.
    let carried = |st: &Stretch, which: fn(&Track) -> bool| {
        let mut pids: Vec<u16> = st.ends.tracks.iter().filter(|k| which(k)).map(|k| k.pid).collect();
        pids.sort_unstable();
        pids
    };
    type Which = fn(&Track) -> bool;
    let kinds: [(&str, Which); 2] = [("pictures", |k| k.video), ("sound", |k| k.heard)];
    // **Only where they share none of them.** A recording that carries one
    // sound more or less than the one before it -- a second audio or a
    // described-video track (解説放送) on one programme of a channel and not
    // on the next -- keeps the main track under the same PID through both,
    // and the track one of them lacks is a track missing from part of the
    // recording, as a programme change makes it in any broadcast.
    for (what, which) in kinds {
        let first = carried(&stretches[0], which);
        let shares = |pids: &[u16]| pids.iter().any(|p| first.contains(p)) || (pids.is_empty() && first.is_empty());
        if let Some(st) = stretches.iter().find(|st| !shares(&carried(st, which))) {
            let name = |p: Vec<u16>| p.iter().map(|p| format!("0x{p:04x}")).collect::<Vec<_>>().join(", ");
            return Cat::Tangled(format!(
                "the clock of the pictures goes back at byte {}, where a recording begins that \
                 carries its {} on other streams ({}) than the one before it ({}), so a cut would \
                 keep only one of them",
                st.at,
                what,
                name(carried(st, which)),
                name(first),
            ));
        }
    }
    // A step too small to tell the two sides apart by, inside a stretch
    // (above), after the larger ones are answered.
    if let Some(moved) = moves().or_else(serviced) {
        return moved;
    }
    // **Or carries them coded another way under the same PID**: `cat` of an
    // H.264 file and an MPEG-2 one, both written with ffmpeg's PIDs. The
    // pictures after the join would be read with the first one's decoder
    // and the second recording left out of the cut without a word.
    for k in stretches[0].ends.tracks.iter().filter(|k| k.video || k.heard) {
        let mut named: Vec<u8> = types.iter().filter(|t| t.0 == k.pid).map(|t| t.1).collect();
        named.dedup();
        if named.len() > 1 {
            return Cat::Tangled(format!(
                "the clock of the pictures goes back where a recording begins whose program map \
                 names stream 0x{:04x} as another kind (stream types {}), so a cut would keep only \
                 one of them",
                k.pid,
                named.iter().map(|t| format!("0x{t:02x}")).collect::<Vec<_>>().join(", ")
            ));
        }
    }
    // **Or its sound at another sampling rate on the same PID**: `cat` of
    // two files made from different sources, AAC at 48 kHz and then at
    // 44.1 kHz. A container that states a track's rate once (.mp4, .mkv,
    // .m4a) would play the second recording's sound at the first one's rate,
    // 8.8 % fast. A recording's usual rate is the one most of its units
    // state, so a frame hit by damage does not decide it.
    let usual = |i: usize, pid: u16| {
        let (lo, hi) = (stretches[i].at, stretches.get(i + 1).map_or(u64::MAX, |s| s.at));
        let mut by: Vec<(u8, u64)> = Vec::new();
        for r in rates.iter().filter(|r| r.1 == pid && (lo..hi).contains(&r.0)) {
            match by.iter_mut().find(|b| b.0 == r.2) {
                Some(b) => b.1 += r.3 as u64,
                None => by.push((r.2, r.3 as u64)),
            }
        }
        // A run that carries on from the recording before counts there, so
        // where a recording's own rate does, its own runs here can be a
        // frame or two that damage gave another rate: no witness of a rate.
        by.into_iter().filter(|b| b.1 >= RATE_UNITS).max_by_key(|b| b.1).map(|b| b.0)
    };
    for k in stretches[0].ends.tracks.iter().filter(|k| k.heard) {
        let Some(first) = usual(0, k.pid) else { continue };
        for (i, st) in stretches.iter().enumerate().skip(1) {
            match usual(i, k.pid) {
                Some(then) if hertz(then) != hertz(first) => {
                    return Cat::Tangled(format!(
                        "the clock of the pictures goes back at byte {}, where a recording begins whose \
                         sound on stream 0x{:04x} is sampled at another rate ({} Hz, then {} Hz), so a \
                         cut would play one of them at the wrong speed",
                        st.at,
                        k.pid,
                        hertz(first),
                        hertz(then)
                    ));
                }
                _ => {}
            }
        }
    }
    let mut pieces: Vec<Piece> = Vec::with_capacity(stretches.len());
    let mut end = 0i64;
    for (i, st) in stretches.iter().enumerate() {
        let Some((lo, hi)) = st.ends.span() else {
            return Cat::Tangled(format!(
                "the clock of the pictures goes back at byte {}, and the recording after it holds \
                 no stamp to place it by",
                st.at
            ));
        };
        let (lo, hi) = (st.origin + lo, st.origin + hi);
        if i == 0 {
            pieces.push(Piece { at: 0, shift: 0, from: lo });
            end = hi;
        } else {
            pieces.push(Piece {
                at: st.at,
                shift: end - lo,
                from: end,
            });
            end += hi - lo;
        }
    }
    if crowded {
        // Joined as 0.9.2 joins them, every recording kept whole.
        pats.clear();
    }
    let witness = Witness { stretches: &stretches, pieces: &pieces, end, tots: &tots, pats: &pats };
    let overlaps: Vec<i64> = (0..pieces.len()).map(|k| overlap_at(&witness, k)).collect();
    let overlaps = if overlaps.iter().all(|&d| d == 0) { Vec::new() } else { overlaps };
    // **On the demuxer's clock.** libavformat takes 2^33 off every time of a
    // recording whose first stamp falls in the last minute before the wrap
    // (its AV_PTS_WRAP_SUB_OFFSET), and the seams are timed against what it
    // reports. Left on the unwrapped clock, a join after a recording that ran
    // across the wrap was planned 26.5 hours on, and a cut of the whole file
    // wrote the first recording's pictures and none of the second's.
    let first = pieces[0].from.rem_euclid(WRAP);
    let theirs = if first >= WRAP - 60 * 90_000 { first - WRAP } else { first };
    let by = theirs - pieces[0].from;
    for p in pieces.iter_mut() {
        p.from += by;
    }
    Cat::Joined(Restamp {
        pieces,
        packet: s.packet as usize,
        found: true,
        overlaps,
    })
}

/// What [`whole`] counts between two changes of the service the program
/// association table names: the byte the change came at, which of the
/// different tables it is, and how many units each picture and sound PID
/// began there.
type Served = (u64, Option<usize>, Vec<(u16, Kind, u32)>);

/// A time and offset table as the whole read met it: the byte it began at,
/// the time it states (seconds from the start of the Modified Julian Date
/// count, in the broadcast's own time zone) and the clock reference sent
/// last before it, as read.
type Tot = (u64, i64, i64);

/// How many different program association tables [`whole`] keeps apart:
/// a join is two or three, a recording one.
const CAT_SERVICES: usize = 64;

/// How many sound units a recording has to state a rate in, starting runs of
/// its own, before [`whole`] takes that as the recording's rate.
const RATE_UNITS: u64 = 4;

/// The PID a time and offset table is sent on.
const TOT_PID: u16 = 0x0014;

/// How far the times two time and offset tables state may be from the
/// distance between the clock references sent with them, in seconds, and
/// the two still be one broadcast's clock: the tables state whole seconds,
/// and each is sent up to a tenth of a second after the reference before
/// it.
const TOT_SLACK: f64 = 1.5;

/// What [`overlap_at`] is told about the whole read.
struct Witness<'a> {
    stretches: &'a [Stretch],
    pieces: &'a [Piece],
    /// Where the last piece ends on the joined clock.
    end: i64,
    tots: &'a [Tot],
    /// Every program association table met: its byte, and which of the
    /// different ones it is.
    pats: &'a [(u64, usize)],
}

/// How much of the time before piece `k` the recording that begins there
/// holds again, in ticks; zero where it is not known to hold any.
///
/// **Two recordings of one channel whose reservations overlapped**, joined
/// with `cat`, hold the same stretch of broadcast twice: the clock goes back
/// at the join by the overlap and the second recording is laid after the
/// first, so that stretch was cut twice. The broadcast's own clock says how
/// much: the clock reference is the station's, the same in both recordings,
/// and the join puts the recording after it that far on.
///
/// **Only where the broadcast says it is one clock**, so that no other join
/// loses a picture: the time and offset table the recording before the
/// join sent last, and the one the recording after it sent first, have to
/// be as far apart as the clock references sent with them are, and both
/// recordings have to open the same service of the same transport stream
/// (the program association table: the time and offset table carries no
/// service of its own). Two channels, a remux that left the tables out, a
/// recording of other days, are joined as they always were. And only where
/// the recording after runs on past the one before by more than a second,
/// and began after it: one held wholly inside the other, or the same file
/// twice, is joined as it always was, both kept.
fn overlap_at(met: &Witness, k: usize) -> i64 {
    if k == 0 || k >= met.pieces.len() || k >= met.stretches.len() {
        return 0;
    }
    let (before, after) = (&met.stretches[k - 1], &met.stretches[k]);
    let next = met.stretches.get(k + 1).map_or(u64::MAX, |s| s.at);
    // The table in force where the recording before ends, and the first the
    // recording after sends.
    let pat_before = met.pats.iter().rev().find(|p| p.0 >= before.at && p.0 < after.at);
    let pat_after = met.pats.iter().find(|p| p.0 >= after.at && p.0 < next);
    match (pat_before, pat_after) {
        (Some(a), Some(b)) if a.1 == b.1 => {}
        _ => return 0,
    }
    let tot_before = met.tots.iter().rev().find(|t| t.0 >= before.clocked && t.0 < after.at);
    let tot_after = met.tots.iter().find(|t| t.0 >= after.clocked && t.0 < next);
    let (Some(a), Some(b)) = (tot_before, tot_after) else { return 0 };
    let said = (b.1 - a.1) as f64;
    let clock = apart(b.2, a.2) as f64 / TICK;
    if (said - clock).abs() > TOT_SLACK {
        return 0;
    }
    let (here, there) = (&met.pieces[k - 1], &met.pieces[k]);
    let overlap = apart(there.shift, here.shift);
    let len_before = there.from - here.from;
    let len_after = met.pieces.get(k + 1).map_or(met.end, |p| p.from) - there.from;
    // Under four seconds only where the recording after sends again the
    // references the one before sent ([`CAT_APART_REPEAT`]).
    let held = overlap >= CAT_APART || (after.repeats && overlap >= CAT_APART_REPEAT);
    if !held || overlap + 90_000 > len_before || overlap + 90_000 > len_after {
        return 0;
    }
    overlap
}

/// The time a time and offset table beginning in this packet states, in
/// seconds (see [`Tot`]), where its CRC holds.
fn tot_in(ts: &[u8]) -> Option<i64> {
    if ts[1] & 0x40 == 0 || (ts[3] >> 4) & 0x1 == 0 {
        return None;
    }
    let payload = if (ts[3] >> 4) & 0x2 != 0 { 5 + ts[4] as usize } else { 4 };
    let pointer = *ts.get(payload)? as usize;
    let sec = ts.get(payload + 1 + pointer..)?;
    if sec.len() < 3 || sec[0] != 0x73 {
        return None;
    }
    let len = (((sec[1] & 0x0F) as usize) << 8) | sec[2] as usize;
    let body = sec.get(..3 + len)?;
    if len < 11 {
        return None;
    }
    let (data, crc) = body.split_at(body.len() - 4);
    if crate::si::crc32(data) != u32::from_be_bytes(crc.try_into().ok()?) {
        return None;
    }
    let bcd = |b: u8| -> Option<i64> {
        let (hi, lo) = (b >> 4, b & 0x0F);
        (hi < 10 && lo < 10).then_some((hi * 10 + lo) as i64)
    };
    let mjd = ((body[3] as i64) << 8) | body[4] as i64;
    let (h, m, s) = (bcd(body[5])?, bcd(body[6])?, bcd(body[7])?);
    (h < 24 && m < 60 && s < 61).then_some(mjd * 86_400 + h * 3_600 + m * 60 + s)
}

/// Which transport stream and which services a program association table
/// beginning and ending in this packet names: its transport stream id and
/// its programs, in order. `None` for anything else.
fn pat_in(ts: &[u8]) -> Option<Vec<u8>> {
    if ts[1] & 0x40 == 0 || (ts[3] >> 4) & 0x1 == 0 {
        return None;
    }
    let payload = if (ts[3] >> 4) & 0x2 != 0 { 5 + ts[4] as usize } else { 4 };
    let pointer = *ts.get(payload)? as usize;
    let sec = ts.get(payload + 1 + pointer..)?;
    if sec.len() < 12 || sec[0] != 0x00 {
        return None;
    }
    let len = (((sec[1] & 0x0F) as usize) << 8) | sec[2] as usize;
    let body = sec.get(..3 + len)?;
    if len < 9 {
        return None;
    }
    let (data, crc) = body.split_at(body.len() - 4);
    if crate::si::crc32(data) != u32::from_be_bytes(crc.try_into().ok()?) {
        return None;
    }
    let mut programs: Vec<&[u8]> = data[8..].chunks(4).filter(|e| e.len() == 4).collect();
    programs.sort_unstable();
    let mut out = data[3..5].to_vec();
    for e in programs {
        out.extend_from_slice(e);
    }
    Some(out)
}

/// The sampling rate the sound frame at the start of a PES in this packet
/// states, as a code [`hertz`] reads: an ADTS header (AAC) or an MPEG audio
/// one, where the PES payload begins with one. `None` for anything else
/// (LATM, AC-3, a PES that begins part-way through a frame).
fn rate_of(ts: &[u8]) -> Option<u8> {
    if ts[1] & 0x40 == 0 || (ts[3] >> 4) & 0x1 == 0 {
        return None;
    }
    let payload = if (ts[3] >> 4) & 0x2 != 0 { 5 + ts[4] as usize } else { 4 };
    let pes = ts.get(payload..)?;
    if pes.len() < 9 || pes[..3] != [0, 0, 1] || !(0xC0..=0xDF).contains(&pes[3]) || pes[6] & 0xC0 != 0x80 {
        return None;
    }
    let es = pes.get(9 + pes[8] as usize..)?;
    if es.len() < 3 || es[0] != 0xFF {
        return None;
    }
    if es[1] & 0xF6 == 0xF0 {
        // ADTS: twelve bits of sync, the layer zero, then the rate's index.
        let index = (es[2] >> 2) & 0x0F;
        (index < 13).then_some(0x10 | index)
    } else if es[1] & 0xE0 == 0xE0 {
        // MPEG audio: the version, then two bits of rate.
        let (version, index) = ((es[1] >> 3) & 0x3, (es[2] >> 2) & 0x3);
        (version != 1 && index != 3).then_some(0x40 | (version << 2) | index)
    } else {
        None
    }
}

/// The samples a second a [`rate_of`] code stands for.
fn hertz(code: u8) -> u32 {
    const AAC: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];
    const MPEG: [u32; 3] = [44100, 48000, 32000];
    if code & 0x40 != 0 {
        let (version, index) = ((code >> 2) & 0x3, (code & 0x3) as usize);
        // Version 3 is MPEG-1, 2 is MPEG-2 (half), 0 is MPEG-2.5 (a quarter).
        MPEG[index] >> match version {
            3 => 0,
            2 => 1,
            _ => 2,
        }
    } else {
        AAC[(code & 0x0F) as usize]
    }
}

/// Read a program association or program map section that begins in this
/// packet and ends in it (every one a recording opens with does): the PIDs
/// of the maps into `maps`, and each (PID, stream type) a map names into
/// `types`, in the order first met. Anything longer or malformed is passed
/// over: this only ever adds a reason to refuse a file already found to be
/// recordings joined end to end.
fn tables(ts: &[u8], maps: &mut Vec<u16>, types: &mut Vec<(u16, u8)>) {
    if ts[1] & 0x40 == 0 || (ts[3] >> 4) & 0x1 == 0 {
        return;
    }
    let payload = if (ts[3] >> 4) & 0x2 != 0 { 5 + ts[4] as usize } else { 4 };
    let Some(&pointer) = ts.get(payload) else { return };
    let Some(sec) = ts.get(payload + 1 + pointer as usize..) else { return };
    if sec.len() < 12 {
        return;
    }
    let len = (((sec[1] & 0x0F) as usize) << 8) | sec[2] as usize;
    let Some(body) = sec.get(..3 + len) else { return };
    if body.len() < 16 {
        return;
    }
    let entries = &body[..body.len() - 4];
    match body[0] {
        0x00 => {
            for e in entries[8..].as_chunks::<4>().0 {
                let program = ((e[0] as u16) << 8) | e[1] as u16;
                let pid = (((e[2] & 0x1F) as u16) << 8) | e[3] as u16;
                if program != 0 && !maps.contains(&pid) && maps.len() < 64 {
                    maps.push(pid);
                }
            }
        }
        0x02 => {
            let info = (((body[10] & 0x0F) as usize) << 8) | body[11] as usize;
            let mut i = 12 + info;
            while i + 5 <= entries.len() {
                let kind = entries[i];
                let pid = (((entries[i + 1] & 0x1F) as u16) << 8) | entries[i + 2] as u16;
                if !types.contains(&(pid, kind)) && types.len() < 256 {
                    types.push((pid, kind));
                }
                i += 5 + ((((entries[i + 3] & 0x0F) as usize) << 8) | entries[i + 4] as usize);
            }
        }
        _ => {}
    }
}

/// Whether the transport stream in `path` holds recordings joined end to
/// end, and if it does, how to read them on one clock.
///
/// **Paid by every transport stream, so it costs next to nothing**: a large
/// file is looked at in its head and at its end, which the demuxer reads
/// anyway as it opens the recording. A clock that goes back between them
/// means the file is read whole for where it does. Recordings of one length
/// joined end to end, each from the same clock, end on a clock far short of
/// where the head's pace says the bytes end ([`CAT_SHORT`]); such a file is
/// looked at in [`CAT_SAMPLES`] places more, several at a time, and read
/// whole if one is behind the place before it. A file of [`CAT_WHOLE`] or
/// less is read whole straight away. What none of this catches the walk
/// does, as a picture's clock going back, and asks [`confirm`] about it:
/// then the recording is read again on one clock (see
/// [`crate::scan_stoppable`]).
///
/// What is found is kept for the life of the process, against the file's
/// size and time.
pub fn cat_of(path: &std::path::Path) -> Cat {
    let Ok(meta) = std::fs::metadata(path) else { return Cat::One };
    if !meta.is_file() {
        return Cat::One;
    }
    let stamp = (meta.len(), meta.modified().ok());
    let kept_now = || {
        let kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        kept.iter().find(|k| k.0 == path && (k.1, k.2) == stamp).map(|k| k.3.clone())
    };
    if let Some(found) = kept_now() {
        return found;
    }
    // **Once, where two ask at the same moment**: the list window opens a
    // row's outline and its index on two threads at once, and each paid the
    // places of a large file -- on a share, seconds of the open twice. The
    // second waits for the first's answer.
    let key: Stamp = (path.to_path_buf(), stamp.0, stamp.1);
    {
        let mut busy = LOOKING.lock().unwrap_or_else(|e| e.into_inner());
        while busy.contains(&key) {
            busy = LOOKED_AT.wait(busy).unwrap_or_else(|e| e.into_inner());
        }
        if let Some(found) = kept_now() {
            return found;
        }
        busy.push(key.clone());
    }
    /// Takes the file off [`LOOKING`] however the look ends.
    struct Done(Stamp);
    impl Drop for Done {
        fn drop(&mut self) {
            LOOKING.lock().unwrap_or_else(|e| e.into_inner()).retain(|k| *k != self.0);
            LOOKED_AT.notify_all();
        }
    }
    let _done = Done(key.clone());
    // **Or where an index of it kept from before says a look found one
    // recording** in it as it is now, by the rules this version looks by
    // ([`vouched`]): the same look would say the same, and on a share it
    // was a second or so of every first open in a process.
    if vouched(path, &meta) {
        sure(&key);
        keep(path, &meta, Cat::One);
        return Cat::One;
    }
    #[cfg(test)]
    LOOKS.lock().unwrap().push(path.to_path_buf());
    let mut looked = false;
    let found = read_for_joins_looked(path, meta.len(), &mut looked);
    keep(path, &meta, found.clone());
    if looked && found == Cat::One {
        sure(&key);
        // An index kept from before that does not say so yet -- one written
        // by 0.9.7 or earlier -- is told, so that the next process need not
        // look again.
        crate::seek_index::mark_looked(path, &meta);
    }
    found
}

/// The rules [`cat_of`]'s look follows, as a held index records them
/// ([`crate::seek_index`]): raised whenever the look comes to find more
/// than it did, so that an index written under fewer rules vouches for
/// nothing and the file is looked at again.
pub(crate) const CAT_RULES: u8 = 1;

/// The files whose look this process made, or took from a held index, and
/// found one recording: what an index written now may vouch for.
static SURE: std::sync::Mutex<Vec<Stamp>> = std::sync::Mutex::new(Vec::new());

fn sure(stamp: &Stamp) {
    let mut sure = SURE.lock().unwrap_or_else(|e| e.into_inner());
    if !sure.contains(stamp) {
        if sure.len() >= 1024 {
            sure.remove(0);
        }
        sure.push(stamp.clone());
    }
}

/// Whether `path`, as it is now, was found to be one recording by a whole
/// look in this process and is still read as one: what an index written of
/// it now may say ([`crate::seek_index`]). Never with the look switched off.
pub(crate) fn looked_one(path: &std::path::Path) -> Option<(u64, std::time::SystemTime)> {
    if crate::index::off("SMARTCUT_CAT_JOIN") {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta.modified().ok()?;
    let stamp: Stamp = (path.to_path_buf(), meta.len(), Some(mtime));
    let one = KEPT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|k| k.0 == path && (k.1, k.2) == (stamp.1, stamp.2) && k.3 == Cat::One);
    (one && SURE.lock().unwrap_or_else(|e| e.into_inner()).contains(&stamp)).then_some((meta.len(), mtime))
}

/// Whether a held index of `path` says a look by these rules found it one
/// recording at its present size and time. Never with the look switched off.
fn vouched(path: &std::path::Path, meta: &std::fs::Metadata) -> bool {
    if crate::index::off("SMARTCUT_CAT_JOIN") || meta.len() <= CAT_WHOLE {
        return false;
    }
    let Ok(mtime) = meta.modified() else { return false };
    crate::seek_index::vouches(path, meta.len(), mtime)
}

/// The files [`cat_of`] is looking at now, and the signal that one is done.
static LOOKING: std::sync::Mutex<Vec<Stamp>> = std::sync::Mutex::new(Vec::new());
static LOOKED_AT: std::sync::Condvar = std::sync::Condvar::new();
#[cfg(test)]
static LOOKS: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

/// What [`cat_of`] keeps: what was found for a file, against its size and
/// time.
type Kept = (std::path::PathBuf, u64, Option<std::time::SystemTime>, Cat);
static KEPT: std::sync::Mutex<Vec<Kept>> = std::sync::Mutex::new(Vec::new());

fn keep(path: &std::path::Path, meta: &std::fs::Metadata, found: Cat) {
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    kept.retain(|k| k.0 != path);
    // Room for a long list of recordings: every one of them is looked at in
    // its places once a process, and a list of more than this many was looked
    // at again at every open of a row forgotten since.
    if kept.len() >= 1024 {
        // A join found by the walk ([`confirm`]) or taken from an index
        // ([`adopt`]) is not found again by [`cat_of`]'s look: forgotten, a
        // later parse of the file read it on another clock than the open it
        // belongs to. Ordinary files go first; they cost a look to find again.
        let i = kept.iter().position(|k| k.3 == Cat::One).unwrap_or(0);
        kept.remove(i);
    }
    kept.push((path.to_path_buf(), meta.len(), meta.modified().ok(), found));
}

/// Open `path` as a transport stream, settling how its packets are laid out.
fn stream(path: &std::path::Path, len: u64) -> Option<Stream> {
    let file = std::fs::File::open(path).ok()?;
    let mut s = Stream { file, len, packet: 188 };
    let head = s.read(0, 4 * 192).ok()?;
    let on = |lead: usize, size: usize| (0..4).all(|k| head.get(lead + k * size) == Some(&0x47));
    s.packet = if on(0, 188) {
        188
    } else if on(4, 192) {
        192
    } else {
        return None;
    };
    (len >= 64 * s.packet).then_some(s)
}

/// How much of the head is read for its clock and its pace: no more than the
/// demuxer reads of it anyway when it opens the recording.
const CAT_HEAD: usize = 2 << 20;

/// A clock that covers less than this share of what the bytes would take at
/// the head's pace is looked at more closely ([`CAT_SAMPLES`] places): `cat`
/// of N recordings of one length, each from the same clock, covers 1/N.
const CAT_SHORT: f64 = 0.6;

/// The clock references of the first program in `buf`, with the byte each
/// was met at. `None` for a whole multiplex, or bytes off the grid.
fn clocks(s: &Stream, at: u64, buf: &[u8]) -> Option<Vec<(u64, i64)>> {
    let mut all: Vec<(u64, u16, i64)> = Vec::new();
    for p in s.packets(at, buf) {
        let (at, ts) = p?;
        if let Some(pcr) = pcr_in(ts) {
            all.push((at, (((ts[1] & 0x1F) as u16) << 8) | ts[2] as u16, pcr));
        }
    }
    if all.windows(2).filter(|w| w[0].1 != w[1].1).count() > 1 {
        return None;
    }
    let first = all.first().map(|c| c.1);
    Some(all.into_iter().filter(|c| Some(c.1) == first).map(|c| (c.0, c.2)).collect())
}

/// Whether a run of clock references goes back anywhere, by the rule the
/// whole read uses: a reference behind the one before, that the next
/// [`CAT_HOLD`] - 1 agree with.
fn goes_back(clocks: &[(u64, i64)]) -> bool {
    clocks.windows(CAT_HOLD + 1).any(|w| {
        apart(w[1].1, w[0].1) < -CAT_BACK
            && w[1..].windows(2).all(|v| (0..=45_000).contains(&apart(v[1].1, v[0].1)))
    })
}

/// The references of `clocks` that a neighbour agrees with (the next one
/// sent within half a second after it, or the one before within half a
/// second ahead of it). A lone reference off by a power of two -- reception
/// damage -- is left out, and a real step back keeps both its sides.
fn steady(clocks: &[(u64, i64)]) -> Vec<(u64, i64)> {
    let agree = |a: i64, b: i64| (0..=45_000).contains(&apart(b, a));
    (0..clocks.len())
        .filter(|&i| {
            (i > 0 && agree(clocks[i - 1].1, clocks[i].1))
                || (i + 1 < clocks.len() && agree(clocks[i].1, clocks[i + 1].1))
        })
        .map(|i| clocks[i])
        .collect()
}

/// Whether `there` begins pictures, or sound, only on streams `head` does
/// not ([`carriers`] of each).
fn moved_from(head: &[(u16, Kind)], there: &[(u16, Kind)]) -> bool {
    [Kind::Picture, Kind::Sound].into_iter().any(|kind| {
        let of = |c: &[(u16, Kind)]| c.iter().filter(|c| c.1 == kind).map(|c| c.0).collect::<Vec<u16>>();
        let (h, e) = (of(head), of(there));
        !h.is_empty() && !e.is_empty() && !e.iter().any(|p| h.contains(p))
    })
}

/// The PID the first clock reference in `buf` (read from `at`) comes on.
fn first_clock_pid(s: &Stream, at: u64, buf: &[u8]) -> Option<u16> {
    s.packets(at, buf)
        .map_while(|p| p)
        .find(|(_, ts)| pcr_in(ts).is_some())
        .map(|(_, ts)| (((ts[1] & 0x1F) as u16) << 8) | ts[2] as u16)
}

#[cfg(test)]
fn read_for_joins(path: &std::path::Path, len: u64) -> Cat {
    read_for_joins_looked(path, len, &mut false)
}

/// [`read_for_joins`], setting `looked` where it found one recording by
/// looking at every one of its places -- every one read -- rather than by
/// giving up on a read: the answer a held index may vouch for
/// ([`vouched`]).
fn read_for_joins_looked(path: &std::path::Path, len: u64, looked: &mut bool) -> Cat {
    if crate::index::off("SMARTCUT_CAT_JOIN") {
        return Cat::One;
    }
    let Some(mut s) = stream(path, len) else { return Cat::One };
    if len <= CAT_WHOLE {
        return whole_noted(path, &mut s);
    }
    // The head: its clock, whether it goes back inside it, and its pace.
    let Ok(head) = s.read(0, CAT_HEAD) else { return Cat::One };
    let Some(first) = clocks(&s, 0, &head) else { return Cat::One };
    let head_pid = first_clock_pid(&s, 0, &head);
    let head_carries = carriers(&s, 0, &head);
    let moved = |there: &[(u16, Kind)]| moved_from(&head_carries, there);
    // Without a reference a neighbour disagrees with: one hit by reception
    // damage made every parse read the whole file.
    let first = steady(&first);
    if goes_back(&first) {
        return whole_noted(path, &mut s);
    }
    let Some(&(at0, p0)) = first.first() else { return Cat::One };
    let pace = first.last().and_then(|&(at1, p1)| {
        let secs = apart(p1, p0) as f64 / TICK;
        (secs >= 0.5 && at1 > at0).then(|| (at1 - at0) as f64 / secs)
    });
    // The end, which the demuxer reads too, to say how long the recording is.
    // From as far back as [`sample_on`] may have to read for a pair of clock
    // references: a window that starts closer to the end cannot grow, and a
    // broadcast whose references are further apart than the first window
    // (a third of the recordings measured) had no clock at its end at all.
    let tail = s.grid(len.saturating_sub(CAT_WINDOW_MAX as u64));
    // **Unless the bytes run on for more than half a turn of the clock.** The
    // 33-bit clock only says how far apart two times are the short way
    // round, so the end of one recording of fourteen hours reads twelve and
    // a half hours *behind* its head, and every open of it read the whole
    // file for a join that is not there. Where the head's pace puts the end
    // nearer the long way round, the end is no witness either way, and the
    // file is looked at in its places, a few minutes apart, instead.
    let mut far = false;
    let (at_end, end_pid, end_carries) = sample_on(&mut s, tail);
    let end = match at_end {
        Sample::Unreadable => return Cat::One,
        Sample::Nothing => None,
        Sample::Clock(v) => {
            if let Some(&(at1, p1)) = first.last() {
                let back = apart(v, p1);
                let ahead = pace.is_some_and(|pace| {
                    tail > at1 && (tail - at1) as f64 / pace * TICK > (back + WRAP / 2) as f64
                });
                if back < -CAT_BACK && !ahead {
                    return whole_noted(path, &mut s);
                }
                // **Or where the end's clock comes on another PID than the
                // head's**: two stations' recordings joined, the later one's
                // clock ahead of the earlier one's, read as one recording
                // paused and the later one left out of every cut. Read whole
                // for what [`whole`] makes of the leap.
                //
                // **Or its pictures or its sound do.** Two stations can send
                // their clocks on the same PID and their pictures on others
                // (0x0100 for both, pictures on 0x0111 and 0x0140). No
                // recording measured changes either within itself, so an
                // ordinary one is not read whole for it.
                if head_pid.is_some_and(|h| end_pid.is_some_and(|e| e != h)) || moved(&end_carries) {
                    return whole_noted(path, &mut s);
                }
                far = ahead;
            }
            Some((tail, v))
        }
    };
    // A clock that ends far short of where the bytes say it should is
    // several clocks over the same stretch of time: looked at in many more
    // places for where one goes back.
    let short = far
        || match (pace, end) {
            (Some(pace), Some((at, v))) if at > at0 => {
                apart(v, p0) as f64 / TICK < CAT_SHORT * (at - at0) as f64 / pace
            }
            _ => false,
        };
    // **And every file in the same places, for pictures or sound begun only
    // on streams the head does not carry**, read whole where there are.
    // `cat` of three recordings, each clock ahead of the one before and the
    // first and the last on the same streams, had its end and its head
    // agree, and the middle one was left out of every cut. Looked for only
    // where the clock ended more than three times as far on as the bytes
    // take, the middle one was still lost wherever the leaps were short of
    // twice the bytes' length (a cut of three hour-long recordings whose
    // clocks lie up to six hours apart), and wherever the end came round
    // past half a turn of the clock (`far`, which looked at the clock
    // alone). The pace says nothing either way: a broadcast's head runs at
    // from a quarter of its average rate to twice it. A small read at each
    // place, made once a file in a process.
    let mut last: Option<i64> = None;
    let places: Vec<u64> = (0..CAT_SAMPLES)
        .map(|i| {
            let jitter = ((i as f64 * 0.618_034).fract() - 0.5) * 0.5;
            s.grid(((i as f64 + jitter).max(0.0) / CAT_SAMPLES as f64 * len as f64) as u64)
        })
        .collect();
    let mut every = true;
    for (seen, carries) in samples(path, &s, &places, short) {
        if moved(&carries) {
            return whole_noted(path, &mut s);
        }
        if !short {
            every &= !matches!(seen, Sample::Unreadable);
            continue;
        }
        match seen {
            Sample::Unreadable => return Cat::One,
            Sample::Nothing => {}
            Sample::Clock(v) => {
                if last.is_some_and(|l| apart(v, l) < -CAT_BACK) {
                    return whole_noted(path, &mut s);
                }
                last = Some(v);
            }
        }
    }
    *looked = every;
    Cat::One
}

/// [`whole`], from [`cat_of`]'s look, noting a file it finds one recording
/// in as [`confirm`] does: the walk of the same open can ask again
/// ([`confirm`], [`confirm_between`]), and read the whole file a second time
/// for the same answer.
fn whole_noted(path: &std::path::Path, s: &mut Stream) -> Cat {
    // **As the file was when the read began**, and only where that is all
    // the read covers: a recording still being written is longer once the
    // read is over, and noted then, a look of [`confirm_between`] at bytes
    // this read never reached was passed over as read.
    let before = std::fs::metadata(path).ok().filter(|m| m.len() == s.len);
    let found = whole(s);
    if found == Cat::One {
        if let Some(meta) = before {
            let stamp = (path.to_path_buf(), meta.len(), meta.modified().ok());
            let mut read = READ_WHOLE.lock().unwrap_or_else(|e| e.into_inner());
            if !read.contains(&stamp) {
                if read.len() >= 64 {
                    read.remove(0);
                }
                read.push(stamp);
            }
        }
    }
    found
}

/// Take the table an index made of `path` was read through, where this
/// process has not found the join itself (see
/// [`crate::seek_index::SeekIndex`]): every open of it after this one reads
/// through the table. False where `path` is not a file, or the text is not a
/// table found by reading a stream.
pub fn adopt(path: &std::path::Path, table: &str) -> bool {
    let (Ok(meta), Some(table)) = (std::fs::metadata(path), Restamp::decode(table)) else {
        return false;
    };
    // Not with the detection switched off: the index is then made again on
    // the clock the file states (`Unfit::Clock`), as every open reads it.
    if !table.found() || !table.wanted() || !meta.is_file() || crate::index::off("SMARTCUT_CAT_JOIN") {
        return false;
    }
    keep(path, &meta, Cat::Joined(table));
    true
}

/// What [`samples`] finds at a place: its clock, and the PIDs that begin
/// units there.
type Seen = (Sample, Vec<(u16, Kind)>);

/// [`sample_on`] at each of `places`, with the PIDs that begin units there,
/// several at once: on a share each one is a
/// round trip, and they do not wait on one another. Without `clock`, only
/// the PIDs, from one [`CAT_WINDOW`] at each place.
fn samples(path: &std::path::Path, s: &Stream, places: &[u64], clock: bool) -> Vec<Seen> {
    const AT_ONCE: usize = 8;
    let mut out: Vec<Option<Seen>> = places.iter().map(|_| None).collect();
    let each = places.len().div_ceil(AT_ONCE).max(1);
    std::thread::scope(|scope| {
        for (chunk, slots) in places.chunks(each).zip(out.chunks_mut(each)) {
            scope.spawn(move || {
                let Ok(file) = std::fs::File::open(path) else { return };
                let mut own = Stream {
                    file,
                    len: s.len,
                    packet: s.packet,
                };
                for (at, slot) in chunk.iter().zip(slots.iter_mut()) {
                    *slot = Some(if clock {
                        let (seen, _, carries) = sample_on(&mut own, *at);
                        (seen, carries)
                    } else {
                        match own.read(*at, CAT_WINDOW) {
                            Ok(buf) => (Sample::Nothing, carriers(&own, *at, &buf)),
                            // Nothing seen, as before; said, so that the
                            // answer is not kept as a look ([`vouched`]).
                            Err(_) => (Sample::Unreadable, Vec::new()),
                        }
                    });
                }
            });
        }
    });
    out.into_iter().map(|o| o.unwrap_or((Sample::Unreadable, Vec::new()))).collect()
}

/// Read `path` whole for its joins after all, where reading it found a
/// picture's clock going back at byte `at` that the looks [`cat_of`] takes
/// missed, and keep what it finds for every open after this one. Answers
/// what was found when it is not [`Cat::One`].
///
/// Only where the clock references go back there too: a picture's time put
/// back by reception damage leaves them alone, and a recording with one is
/// read as it always was.
pub fn confirm(path: &std::path::Path, at: u64) -> Option<Cat> {
    if crate::index::off("SMARTCUT_CAT_JOIN") {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    let stamp = (path.to_path_buf(), meta.len(), meta.modified().ok());
    // Read whole once per process: a file whose clock goes back too little
    // to be split comes here again at every open.
    if READ_WHOLE.lock().unwrap_or_else(|e| e.into_inner()).contains(&stamp) {
        return None;
    }
    let mut s = stream(path, meta.len())?;
    let after = s.grid(at);
    let (Sample::Clock(b), _, here) = sample_on(&mut s, after) else { return None };
    // **Looked for further back where the nearest place is on the same
    // clock.** `at` is the first entry point of the recording after the
    // join, and one that begins part-way through a GOP has its first one a
    // GOP in: ten seconds of x264's default, several megabytes, so a look two
    // megabytes back landed in the same recording and the join was missed
    // (one recording lost from every cut, as in 0.9.1). Within one recording
    // the clock behind a place is never ahead of it, so this reads a few
    // more small places and nothing else for every other file.
    //
    // **And every reference in the few megabytes just before it**: two
    // recordings of one channel that overlap by a second or two step back by
    // no more than that, and the earlier one's references that are ahead of
    // the later one's lie in that second or two of bytes before the join --
    // two megabytes back is already before them at a broadcast's rate, and a
    // look that lands exactly the overlap back meets the very reference the
    // later one sends again. Such a cat was read as one clock however large
    // the file. Within one recording none of them is ahead either.
    //
    // **Where the later one sends again a reference the earlier one sent**
    // ([`sent_again`]), which is what makes such a short overlap one to drop
    // ([`Stretch::repeats`]). A broadcast whose own clock steps back a second
    // or two -- an encoder switched at a programme change -- has references
    // ahead of the place too, and without this its whole file was read again
    // at every open, for nothing: the step is read as one clock all the same.
    // A larger step back is found by the looks below, as before.
    let near = s.grid(at.saturating_sub(CAT_NEAR));
    let till = s.grid(after.saturating_add(CAT_NEAR).min(s.len));
    let mut back = s.read(near, (till - near) as usize).ok().is_some_and(|buf| sent_again(&s, near, after, &buf, b));
    for far in [2u64 << 20, 8 << 20, 32 << 20, 128 << 20] {
        if back {
            break;
        }
        let before = s.grid(at.saturating_sub(far));
        // **Or where it begins pictures or sound only on streams the place
        // does not**: another recording lies between, and its clock is no
        // witness of the one the place goes back from. A recording of
        // another channel longer than the furthest look, between two of one
        // channel, had every look land in it, and the step back from the
        // first to the third was read as damage: the third laid over the
        // first, half an hour of pictures "could not be placed".
        let (seen, _, there) = sample_on(&mut s, before);
        if matches!(seen, Sample::Clock(a) if apart(b, a) < -CAT_BACK) || moved_from(&here, &there) {
            back = true;
        }
        if before == 0 {
            break;
        }
    }
    if !back {
        return None;
    }
    let found = whole(&mut s);
    if found == Cat::One {
        let mut read = READ_WHOLE.lock().unwrap_or_else(|e| e.into_inner());
        if read.len() >= 64 {
            read.remove(0);
        }
        read.push(stamp);
        return None;
    }
    keep(path, &meta, found.clone());
    Some(found)
}

/// Read `path` whole for its joins after all, where a walk found its
/// pictures' entry points far apart in bytes, and one of `places` (each in
/// the middle of such a stretch) begins pictures or sound only on streams
/// the head does not carry. Answers what was found when it is not
/// [`Cat::One`].
///
/// **A recording on other streams too short for [`cat_of`]'s places**:
/// `cat` of three recordings, the middle one a few minutes of another
/// channel, falls between two of the [`CAT_SAMPLES`] places wherever it is
/// shorter than their spacing -- a two-minute programme between two
/// recordings of three hours -- and its clock, ahead or behind, was never
/// looked at: the head and the end are the same channel, and the walk follows
/// that channel's pictures, which only pause there. It was left out of every
/// cut without a word. The walk sees the bytes it holds as a stretch with no
/// entry point many times as long as the usual one, which an ordinary
/// recording shows only where reception damage took its entry pictures; one
/// small read at each such place, and the head, settle it. Once a file in a
/// process.
pub fn confirm_between(path: &std::path::Path, places: &[u64]) -> Option<Cat> {
    if places.is_empty() || crate::index::off("SMARTCUT_CAT_JOIN") {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    let stamp = (path.to_path_buf(), meta.len(), meta.modified().ok());
    {
        let mut looked = LOOKED_BETWEEN.lock().unwrap_or_else(|e| e.into_inner());
        if looked.iter().any(|k| k.0 == stamp) {
            // **Asked again, maybe while the first look is still reading**:
            // the list's walk of a row and the editor's open of it can reach
            // here at the same moment, and the second, answered `None`
            // while the first read the file whole, opened the recording as
            // one -- its middle left out -- where the first refused it.
            // The first one's answer, once it has one.
            while looked.iter().any(|k| k.0 == stamp && k.1) {
                looked = BETWEEN_DONE.wait(looked).unwrap_or_else(|e| e.into_inner());
            }
            drop(looked);
            let kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
            return kept
                .iter()
                .find(|k| k.0 == stamp.0 && (k.1, k.2) == (stamp.1, stamp.2) && k.3 != Cat::One)
                .map(|k| k.3.clone());
        }
        if looked.len() >= 1024 {
            looked.remove(0);
        }
        looked.push((stamp.clone(), true));
    }
    /// Says the look is over however it ends.
    struct Over(Stamp);
    impl Drop for Over {
        fn drop(&mut self) {
            let mut looked = LOOKED_BETWEEN.lock().unwrap_or_else(|e| e.into_inner());
            for k in looked.iter_mut().filter(|k| k.0 == self.0) {
                k.1 = false;
            }
            BETWEEN_DONE.notify_all();
        }
    }
    let _over = Over(stamp.clone());
    // Nor where [`confirm`] has read it whole already and found one
    // recording: the same read would say the same.
    if READ_WHOLE.lock().unwrap_or_else(|e| e.into_inner()).contains(&stamp) {
        return None;
    }
    // A file this small was read whole at the open.
    if meta.len() <= CAT_WHOLE {
        return None;
    }
    let mut s = stream(path, meta.len())?;
    let head = s.read(0, CAT_HEAD).ok()?;
    let head_carries = carriers(&s, 0, &head);
    let moved = places.iter().take(CAT_SAMPLES as usize).any(|&at| {
        let at = s.grid(at);
        let buf = s.read(at, CAT_WINDOW).unwrap_or_default();
        moved_from(&head_carries, &carriers(&s, at, &buf))
    });
    if !moved {
        return None;
    }
    let found = whole(&mut s);
    if found == Cat::One {
        let mut read = READ_WHOLE.lock().unwrap_or_else(|e| e.into_inner());
        if read.len() >= 64 {
            read.remove(0);
        }
        read.push(stamp);
        return None;
    }
    keep(path, &meta, found.clone());
    Some(found)
}

/// The files [`confirm_between`] has looked at in this process, each with
/// whether it is looking at it still, and the signal that a look is over.
static LOOKED_BETWEEN: std::sync::Mutex<Vec<(Stamp, bool)>> = std::sync::Mutex::new(Vec::new());
static BETWEEN_DONE: std::sync::Condvar = std::sync::Condvar::new();

/// How much of what comes before the place [`confirm`] is handed it reads
/// whole for a reference ahead of the clock there, and how much after it for
/// one sent again.
const CAT_NEAR: u64 = 4 << 20;

/// Whether the clock references in `buf` (read from byte `from`) hold one
/// ahead of the clock `b` met at `after`, before `after`, and one sent again
/// -- the same packet, to the 27 MHz tick on the same PID ([`Heard`]) -- after
/// a reference ahead of it: the clock went on and came back to where it had
/// been, with the very references sent there the first time. A later
/// recording of the channel overlapping the earlier one does that; a clock
/// that steps back sends references never sent before, and a packet sent
/// twice in a row has nothing between.
///
/// The later recording's first references repeat the earlier one's from as
/// far back as the overlap, so with [`CAT_NEAR`] read on each side of the
/// place an overlap of up to twice that many bytes is seen. A larger one is
/// already found by [`confirm`]'s looks further back.
fn sent_again(s: &Stream, from: u64, after: u64, buf: &[u8], b: i64) -> bool {
    let mut all: Vec<(u64, Heard)> = Vec::new();
    for p in s.packets(from, buf) {
        let Some((at, ts)) = p else { return false };
        if let Some(pcr) = pcr_in(ts) {
            all.push((at, heard_in(ts, pcr)));
        }
    }
    // As [`clocks`]: one program's references, or nothing to say.
    if all.windows(2).filter(|w| w[0].1 .0 != w[1].1 .0).count() > 1 {
        return false;
    }
    let first = all.first().map(|c| c.1 .0);
    all.retain(|c| Some(c.1 .0) == first);
    let times: Vec<(u64, i64)> = all.iter().map(|c| (c.0, c.1 .1)).collect();
    if !steady(&times).iter().any(|&(at, a)| at < after && apart(b, a) < -CAT_BACK) {
        return false;
    }
    let mut seen: std::collections::HashMap<Heard, usize> = std::collections::HashMap::new();
    for (j, c) in all.iter().enumerate() {
        if let Some(&i) = seen.get(&c.1) {
            if all[i + 1..j].iter().any(|m| apart(m.1 .1, c.1 .1) > CAT_BACK) {
                return true;
            }
        }
        seen.insert(c.1, j);
    }
    false
}

// --- what a recording joined on begins in the middle of --------------------

/// How far into a recording joined on [`Leads::read`] looks for each PID's
/// first unit at most: past every picture a broadcast sends, however large.
pub const LEAD_SCAN: usize = 4 << 20;

/// How much of it settles the question, where every PID met by then has
/// begun a unit of its own -- which is nearly always: the sound and the
/// tables begin one every few tens of milliseconds, and a picture within a
/// second. Read first, and more only where it does not ([`Leads::waiting`]),
/// so that a `cat` of many short parts is not read several times over.
pub const LEAD_SETTLED: usize = 256 << 10;

/// How far in front of a join [`Leads::read`] looks for the start of the
/// last sound unit the recording before it began: one is sent every quarter
/// of a second at most (a broadcast's 4 KB units), which is under half of
/// this at 40 Mbit/s.
pub const TAIL_SCAN: usize = 512 << 10;

/// The packets on either side of a join of two recordings that hold half a
/// unit: at the head of the one joined on, the tail of a picture or a sound
/// unit whose start it never had; at the end of the one before, a sound frame
/// whose end it never had.
///
/// **They are not one unit.** The recording before the join stops where its
/// file stopped, part way through the last unit of every PID, and
/// libavformat, reading on, finishes that unit with the first packets of the
/// same PID it meets -- the tail of another one. At a join where two
/// recordings of one channel overlapped and the one before stops inside the
/// picture the one after begins with, the sound kept up to that picture
/// ended with a frame of sound from a second before and two that could not
/// be decoded. So the head's half units are left out. And so is the ADTS
/// frame the recording before cut short -- the packets that hold only it,
/// and its bytes in the one it begins in: kept, the sound parser made one
/// frame of it and the first frame after the join, which no decoder takes.
/// The whole frames in front of it in the same unit are kept. A picture cut short is left as it is: it is where
/// an entry point can stand ([`crate::assemble`]'s "again"), and the cut
/// keeps none of it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Leads {
    /// Per PID, a stretch of its packets to leave out: from the join (or
    /// from the packets holding only an ADTS frame the recording before cut
    /// short) to the first packet after the join that begins a unit of its
    /// own (or the end of what was read).
    out: Vec<(u16, u64, u64)>,
    /// The packet each ADTS frame the recording before cut short begins in,
    /// and how much of its payload is in front of that frame: all it is to
    /// carry. See [`trim`].
    trims: Vec<(u64, usize)>,
    /// Whether the head read was too short to say: a PID still waiting for
    /// its first unit, or less than [`LEAD_SETTLED`] of it.
    pub waiting: bool,
}

impl Leads {
    /// Read the bytes on either side of the join at `at`: `back`, the end of
    /// the recording before (up to [`TAIL_SCAN`]), and `head`, the start of
    /// the one after (up to [`LEAD_SCAN`]).
    pub fn read(at: u64, back: &[u8], head: &[u8], packet: usize) -> Leads {
        let mut out: Vec<(u16, u64, u64)> = Vec::new();
        let pid_of = |ts: &[u8]| (((ts[1] & 0x1F) as u16) << 8) | ts[2] as u16;
        let mut through = at;
        for (i, p) in head.chunks_exact(packet).enumerate() {
            let ts = &p[packet - 188..];
            let here = at + (i * packet) as u64;
            through = here + packet as u64;
            // A packet with no payload is no part of a unit, and a PID that
            // sends nothing else -- the clock reference of most broadcasts,
            // on a PID of its own -- would otherwise be waited on to the
            // end of LEAD_SCAN at every join.
            if ts[0] != 0x47 || pid_of(ts) == 0x1FFF || ts[3] & 0x10 == 0 {
                continue;
            }
            let pid = pid_of(ts);
            let begins = ts[1] & 0x40 != 0;
            match out.iter_mut().find(|m| m.0 == pid) {
                // u64::MAX: met, and still waiting for a unit to begin.
                Some(m) if begins && m.2 == u64::MAX => m.2 = here,
                Some(_) => {}
                None => out.push((pid, at, if begins { here } else { u64::MAX })),
            }
            if (i + 1) * packet >= LEAD_SETTLED && out.iter().all(|m| m.2 != u64::MAX) {
                break;
            }
        }
        let waiting = head.len() < LEAD_SETTLED || out.iter().any(|m| m.2 == u64::MAX);
        for m in out.iter_mut().filter(|m| m.2 == u64::MAX) {
            m.2 = through;
        }
        out.retain(|m| m.1 < m.2);

        // The recording before, from the join back: each PID's last unit
        // start, and how much of that unit is there.
        let whole = back.len() / packet * packet;
        let back = &back[back.len() - whole..];
        let from = at - whole as u64;
        let mut seen: Vec<u16> = Vec::new();
        let mut trims: Vec<(u64, usize)> = Vec::new();
        let mut carried: Vec<(u16, usize)> = Vec::new();
        for (i, p) in back.chunks_exact(packet).enumerate().rev() {
            let ts = &p[packet - 188..];
            if ts[0] != 0x47 || pid_of(ts) == 0x1FFF {
                continue;
            }
            let pid = pid_of(ts);
            if seen.contains(&pid) {
                continue;
            }
            let control = (ts[3] >> 4) & 0x3;
            let payload = if control & 0x2 != 0 { 5 + ts[4] as usize } else { 4 };
            let size = if control & 0x1 != 0 && payload < 188 { 188 - payload } else { 0 };
            let sofar = carried.iter().find(|c| c.0 == pid).map_or(0, |c| c.1) + size;
            if ts[1] & 0x40 == 0 {
                match carried.iter_mut().find(|c| c.0 == pid) {
                    Some(c) => c.1 = sofar,
                    None => carried.push((pid, sofar)),
                }
                continue;
            }
            seen.push(pid);
            let pes = &ts[payload.min(188)..];
            // A sound unit (MPEG audio, AAC) that states its length.
            if pes.len() < 6 || pes[..3] != [0, 0, 1] || !(0xC0..=0xDF).contains(&pes[3]) {
                continue;
            }
            let stated = ((pes[4] as usize) << 8 | pes[5] as usize) + 6;
            // Where each byte of the unit that is there lies in the file:
            // its own packets, each one on from the one before by its
            // continuity counter. **Not what comes after a packet that is
            // not.** The join is where the recording after sends its first
            // stamp, and what it sent before that -- the tail of a sound unit
            // it never began, on the same PID -- lies in front of the join
            // and reads as more of this unit: counted, a unit cut short was
            // taken for a whole one and its last frame kept, run on into the
            // other recording's bytes (a CS channel sending six frames a unit:
            // half a second of the later recording's sound before its first
            // picture laid at the end of the earlier one). Those packets are
            // left out with the head's.
            let mut bytes: Vec<u64> = Vec::new();
            let mut counter: Option<u8> = None;
            let mut foreign: Option<u64> = None;
            for (j, q) in back.chunks_exact(packet).enumerate().skip(i) {
                let ts = &q[packet - 188..];
                if ts[0] != 0x47 || pid_of(ts) != pid {
                    continue;
                }
                let control = (ts[3] >> 4) & 0x3;
                let cc = ts[3] & 0x0F;
                if let Some(was) = counter {
                    let next = if control & 0x1 != 0 { (was + 1) & 0x0F } else { was };
                    if cc != next {
                        foreign = Some(from + (j * packet) as u64);
                        break;
                    }
                }
                counter = Some(cc);
                let payload = if control & 0x2 != 0 { 5 + ts[4] as usize } else { 4 };
                if control & 0x1 == 0 || payload >= 188 {
                    continue;
                }
                let base = from + (j * packet + packet - 188) as u64;
                bytes.extend((payload as u64..188).map(|k| base + k));
            }
            if let Some(f) = foreign {
                match out.iter_mut().find(|m| m.0 == pid && m.1 <= at && at <= m.2) {
                    Some(m) => m.1 = m.1.min(f),
                    None => out.push((pid, f, at)),
                }
            }
            let sofar = if foreign.is_some() { bytes.len() } else { sofar };
            if stated > 6 && sofar < stated {
                let local = |b: u64| -> u8 {
                    let k = (b - from) as usize;
                    back[k]
                };
                if bytes.len() < 9 {
                    continue;
                }
                let first = 9 + local(bytes[8]) as usize;
                let mut o = first;
                // ADTS frames, one after another from the header on: the
                // first that runs past what is there is the one cut short.
                // A frame whose header itself is cut short (a few bytes of it
                // after the last whole frame) is one too: kept, the parser
                // read its length out of the other recording's bytes.
                while o < bytes.len() {
                    let length = if o + 6 <= bytes.len() {
                        let h: Vec<u8> = (0..6).map(|k| local(bytes[o + k])).collect();
                        if h[0] != 0xFF || h[1] & 0xF6 != 0xF0 {
                            break;
                        }
                        let length = ((h[3] as usize & 0x3) << 11) | (h[4] as usize) << 3 | (h[5] as usize) >> 5;
                        if length < 7 {
                            break;
                        }
                        length
                    } else if local(bytes[o]) == 0xFF
                        && (o + 1 == bytes.len() || local(bytes[o + 1]) & 0xF6 == 0xF0)
                    {
                        usize::MAX
                    } else {
                        break;
                    };
                    if length > bytes.len() - o {
                        // The packets holding nothing but it are left out
                        // (all of the unit, where it is the unit's first
                        // frame); in the one it begins in, whole frames in
                        // front of it, the packet is cut down to those.
                        let unit = from + (i * packet) as u64;
                        let begins = from + (bytes[o] - from) / packet as u64 * packet as u64;
                        // How much of that packet's payload is in front of it.
                        let ahead = o - bytes.iter().position(|&b| b >= begins).unwrap_or(o);
                        let gone = if o == first {
                            unit
                        } else if ahead == 0 {
                            begins
                        } else {
                            trims.push((begins, ahead));
                            begins + packet as u64
                        };
                        match out.iter_mut().find(|m| m.0 == pid && m.1 <= at && at <= m.2) {
                            Some(m) => m.1 = m.1.min(gone),
                            None => out.push((pid, gone, at)),
                        }
                        break;
                    }
                    o += length;
                }
            }
        }
        Leads { out, trims, waiting }
    }

    /// Take out of the packets in `buf`, which begins at `at` bytes, the
    /// half units [`Leads::read`] found. A packet keeps its place, its PID
    /// and the clock reference it may carry: only its payload goes, as an
    /// adaptation field that runs to its end.
    pub fn cut(&self, at: u64, buf: &mut [u8], packet: usize) {
        for (i, p) in buf.chunks_exact_mut(packet).enumerate() {
            let here = at + (i * packet) as u64;
            let ts = &mut p[packet - 188..];
            if ts[0] != 0x47 {
                continue;
            }
            let pid = (((ts[1] & 0x1F) as u16) << 8) | ts[2] as u16;
            if self.out.iter().any(|&(p, from, to)| p == pid && (from..to).contains(&here)) {
                unload(ts);
            }
        }
        for &(b, keep) in &self.trims {
            if let Some(k) = b.checked_sub(at).filter(|&k| k + packet as u64 <= buf.len() as u64) {
                let k = k as usize;
                trim(&mut buf[k + packet - 188..k + packet], keep);
            }
        }
    }
}

/// Make a transport packet carry only the first `keep` bytes of its payload:
/// they move to its end, and its adaptation field (kept, where it has one,
/// with the clock reference it may carry) is stuffed out in front of them.
fn trim(ts: &mut [u8], keep: usize) {
    let control = (ts[3] >> 4) & 0x3;
    let field = if control & 0x2 != 0 { 1 + ts[4] as usize } else { 0 };
    let payload = 4 + field;
    if control & 0x1 == 0 || payload + keep >= 188 || keep == 0 {
        return;
    }
    let kept = ts[payload..payload + keep].to_vec();
    let start = 188 - keep;
    ts[payload.max(5)..start].fill(0xFF);
    // An adaptation field that says nothing, where there was none or one of
    // no length (a single stuffing byte, with no flags to keep): the byte
    // that becomes its flags was payload, now 0xFF.
    if field <= 1 && start > 5 {
        ts[5] = 0;
    }
    ts[4] = (start - 5) as u8;
    ts[3] |= 0x30;
    ts[start..].copy_from_slice(&kept);
}

/// Make a transport packet carry no payload, keeping its adaptation field
/// (and so its clock reference) where it has one.
fn unload(ts: &mut [u8]) {
    let control = (ts[3] >> 4) & 0x3;
    if control & 0x1 == 0 {
        return;
    }
    // The start of a unit no longer starts one.
    ts[1] &= !0x40;
    // An adaptation field that says nothing, where there was none or one of
    // no length: the byte that becomes its flags was payload.
    if control & 0x2 == 0 || ts[4] == 0 {
        ts[5] = 0;
    } else if ts[4] as usize > 183 {
        return; // not a packet to reason about
    }
    ts[3] = (ts[3] & 0xCF) | 0x20;
    ts[4] = 183;
}

/// The files [`confirm`] read whole and found to be one recording after all.
type Stamp = (std::path::PathBuf, u64, Option<std::time::SystemTime>);
static READ_WHOLE: std::sync::Mutex<Vec<Stamp>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
mod tests {
    use super::*;

    /// A transport stream of `pictures` at 30 a second from `from` (90 kHz
    /// ticks): each picture one packet on PID 0x100 with a clock reference,
    /// and a sound frame on PID 0x101 every 1920 ticks, each its own PES.
    fn recording(from: i64, pictures: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let mut sound = from;
        for n in 0..pictures {
            let t = from + n as i64 * 3_000;
            let mut ts = pes_packet(t + 9_000, t + 6_000);
            ts[1] = 0x41; // unit starts here, pid 0x0100
            // An adaptation field with the clock reference, in front of the PES.
            let pes = ts[4..4 + 19].to_vec();
            let mut p = vec![0xFFu8; 188];
            p[0] = 0x47;
            p[1] = 0x41;
            p[2] = 0x00;
            p[3] = 0x30;
            p[4] = 7;
            p[5] = 0x10;
            let base = t;
            p[6] = (base >> 25) as u8;
            p[7] = (base >> 17) as u8;
            p[8] = (base >> 9) as u8;
            p[9] = (base >> 1) as u8;
            p[10] = ((base as u8) << 7) | 0x7E;
            p[11] = 0;
            p[12..12 + pes.len()].copy_from_slice(&pes);
            out.extend_from_slice(&p);
            while sound < t + 3_000 {
                let mut a = pes_packet(sound, sound);
                a[1] = 0x41;
                a[2] = 0x01;
                a[4 + 3] = 0xC0;
                a[4 + 7] = 0x80; // a presentation time only
                a[4 + 8] = 5;
                out.extend_from_slice(&a);
                sound += 1_920;
            }
        }
        out
    }

    /// One 188-byte packet on `pid`: a unit start with a PES header of
    /// `stream` stating `length`, or a continuation; `pcr` in an adaptation
    /// field in front where asked.
    fn unit_packet(pid: u16, start: Option<(u8, u16)>, pcr: bool) -> Vec<u8> {
        let mut p = vec![0xAAu8; 188];
        p[0] = 0x47;
        p[1] = (pid >> 8) as u8 | if start.is_some() { 0x40 } else { 0 };
        p[2] = pid as u8;
        let mut at = 4;
        if pcr {
            p[3] = 0x30;
            p[4] = 7;
            p[5] = 0x10;
            p[6..12].copy_from_slice(&[1, 2, 3, 4, 0x7E, 0]);
            at = 12;
        } else {
            p[3] = 0x10;
        }
        if let Some((stream, length)) = start {
            p[at..at + 6].copy_from_slice(&[0, 0, 1, stream, (length >> 8) as u8, length as u8]);
        }
        p
    }

    /// The half units on either side of a join are left out, and nothing
    /// else: the head's continuations of every PID up to its first unit
    /// start, and the sound unit the recording before could not finish --
    /// not a whole one, not a picture cut short.
    #[test]
    fn half_units_at_a_join_are_left_out() {
        let mut back = Vec::new();
        back.extend(unit_packet(0x101, Some((0xC0, 170)), false)); // whole: 176 bytes
        back.extend(unit_packet(0x100, Some((0xE0, 0)), true));
        back.extend(unit_packet(0x101, Some((0xC0, 400)), false)); // cut short
        back.extend(unit_packet(0x100, None, false));
        back.extend(unit_packet(0x102, Some((0xE0, 4000)), false)); // a picture cut short
        let at = 10 * 188;
        let mut head = Vec::new();
        head.extend(unit_packet(0x101, None, false));
        head.extend(unit_packet(0x100, None, true));
        head.extend(unit_packet(0x101, None, false));
        head.extend(unit_packet(0x101, Some((0xC0, 170)), false));
        head.extend(unit_packet(0x100, Some((0xE0, 0)), false));
        head.extend(unit_packet(0x101, None, false));
        let leads = Leads::read(at as u64, &back, &head, 188);
        assert!(leads.waiting, "a head this short does not settle it");

        let mut all = back.clone();
        all.extend(&head);
        let before = all.clone();
        let from = (at - back.len()) as u64;
        leads.cut(from, &mut all, 188);
        let cut: Vec<bool> = all.chunks(188).zip(before.chunks(188)).map(|(a, b)| a != b).collect();
        assert_eq!(cut, [false, false, false, false, false, true, true, true, false, false, false]);
        for p in all.chunks(188).zip(&cut).filter(|c| *c.1).map(|c| c.0) {
            assert_eq!(p[1] & 0x40, 0);
            assert_eq!(p[3] & 0x30, 0x20, "an adaptation field only");
            assert_eq!(p[4], 183);
        }
        // The clock reference stays.
        assert_eq!(all[6 * 188 + 5], 0x10);
        assert_eq!(&all[6 * 188 + 6..6 * 188 + 12], &[1, 2, 3, 4, 0x7E, 0]);

        // A sound unit of ADTS frames cut short: the whole frame in front
        // is kept, the one cut short goes.
        let mut sound = unit_packet(0x101, Some((0xC0, 400)), false);
        sound[10..18].copy_from_slice(&[0x80, 0x80, 5, 0x21, 0, 1, 0, 1]);
        let frame = |at: usize, p: &mut Vec<u8>, len: usize| {
            p[at..at + 6].copy_from_slice(&[0xFF, 0xF1, 0x50, 0x80 | (len >> 11) as u8, (len >> 3) as u8, (len << 5) as u8 | 0x1F]);
        };
        frame(18, &mut sound, 100); // 18..118, whole
        frame(118, &mut sound, 300); // 118..418, cut short at 188
        let mut all = sound.clone();
        let leads = Leads::read(188, &sound, &unit_packet(0x101, Some((0xC0, 0)), false), 188);
        leads.cut(0, &mut all, 188);
        // The unit's header and the whole frame, 4..118, now end the packet.
        assert_eq!(all[3] & 0x30, 0x30);
        assert_eq!(all[4] as usize, 188 - 114 - 5);
        assert_eq!(&all[188 - 114..], &sound[4..118]);

        // The tail of a sound unit the recording after sent before its first
        // stamp lies in front of the join: its continuity counter does not
        // follow the unit's own packets, and it goes with the head's.
        let with_cc = |mut p: Vec<u8>, cc: u8| {
            p[3] = (p[3] & 0xF0) | cc;
            p
        };
        let mut back = Vec::new();
        back.extend(with_cc(unit_packet(0x101, Some((0xC0, 300)), false), 4));
        back.extend(with_cc(unit_packet(0x101, None, false), 5));
        back.extend(with_cc(unit_packet(0x101, None, false), 11)); // the later one's
        back.extend(with_cc(unit_packet(0x100, Some((0xE0, 0)), false), 0));
        let head = unit_packet(0x101, Some((0xC0, 170)), false);
        let leads = Leads::read(back.len() as u64, &back, &head, 188);
        let mut all = back.clone();
        all.extend(&head);
        let before = all.clone();
        leads.cut(0, &mut all, 188);
        let cut: Vec<bool> = all.chunks(188).zip(before.chunks(188)).map(|(a, b)| a != b).collect();
        assert_eq!(cut, [false, false, true, false, false]);
        // Without the break, the same unit is whole (2 x 184 bytes over a
        // stated 306 is not cut short) and nothing goes.
        let mut back2 = back.clone();
        back2[2 * 188 + 3] = (back2[2 * 188 + 3] & 0xF0) | 6;
        let leads = Leads::read(back2.len() as u64, &back2, &head, 188);
        let mut all = back2.clone();
        all.extend(&head);
        let before = all.clone();
        leads.cut(0, &mut all, 188);
        assert_eq!(all, before);

        // A frame cut short inside its own header goes as well.
        let mut sound = unit_packet(0x101, Some((0xC0, 400)), false);
        sound[10..18].copy_from_slice(&[0x80, 0x80, 5, 0x21, 0, 1, 0, 1]);
        frame(18, &mut sound, 166); // 18..184, whole
        sound[184..188].copy_from_slice(&[0xFF, 0xF1, 0x50, 0x80]); // 4 bytes of a header
        let mut all = sound.clone();
        let leads = Leads::read(188, &sound, &unit_packet(0x101, Some((0xC0, 0)), false), 188);
        leads.cut(0, &mut all, 188);
        assert_eq!(all[4] as usize, 188 - 180 - 5);
        assert_eq!(&all[188 - 180..], &sound[4..184]);

        // A PID that carries only a clock reference (no payload, never a
        // unit start) is not waited on.
        let mut pcr_only = unit_packet(0x1FF, None, true);
        pcr_only[3] = 0x20;
        pcr_only[4] = 183;
        let mut settled = Vec::new();
        for _ in 0..(LEAD_SETTLED / 188 + 2) {
            settled.extend(&pcr_only);
            settled.extend(unit_packet(0x100, Some((0xE0, 0)), false));
        }
        assert!(!Leads::read(0, &[], &settled, 188).waiting);

        // A packet with an adaptation field of no length is trimmed and
        // unloaded with flags that say nothing.
        let mut one = unit_packet(0x101, None, false);
        one[3] = 0x30;
        one[4] = 0;
        let mut t = one.clone();
        trim(&mut t, 50);
        assert_eq!((t[4] as usize, t[5]), (188 - 50 - 5, 0));
        assert_eq!(&t[188 - 50..], &one[5..55]);
        let mut u = one.clone();
        unload(&mut u);
        assert_eq!((u[3] & 0x30, u[4], u[5]), (0x20, 183, 0));

        // A head where every PID begins a unit at once leaves nothing out.
        let mut clean = Vec::new();
        clean.extend(unit_packet(0x100, Some((0xE0, 0)), true));
        clean.extend(unit_packet(0x101, Some((0xC0, 170)), false));
        let leads = Leads::read(0, &[], &clean, 188);
        let mut again = clean.clone();
        leads.cut(0, &mut again, 188);
        assert_eq!(again, clean);
    }

    fn cat_of_bytes(name: &str, bytes: &[u8]) -> Cat {
        let at = std::env::temp_dir().join(format!("smartcut-cat-{name}-{}.ts", std::process::id()));
        std::fs::write(&at, bytes).unwrap();
        let found = read_for_joins(&at, bytes.len() as u64);
        let _ = std::fs::remove_file(&at);
        found
    }

    /// One recording, however its clock runs, is read as it always was.
    #[test]
    fn one_clock_is_one_recording() {
        assert_eq!(cat_of_bytes("one", &recording(126_000, 600)), Cat::One);
        // Across the 33-bit wrap.
        assert_eq!(cat_of_bytes("wrap", &recording(WRAP - 90_000, 600)), Cat::One);
        // A clock that leaps forward and stays there: a pause.
        let mut paused = recording(126_000, 300);
        paused.extend(recording(126_000 + 300 * 3_000 + 40 * 90_000, 300));
        assert_eq!(cat_of_bytes("pause", &paused), Cat::One);
    }

    /// Two recordings joined end to end, each from the same clock: the second
    /// is placed where the first ends, its sound and pictures together.
    #[test]
    fn recordings_joined_end_to_end_are_put_on_one_clock() {
        let a = recording(126_000, 300);
        let mut both = a.clone();
        both.extend(recording(126_000, 200));
        let Cat::Joined(table) = cat_of_bytes("two", &both) else { panic!("not found") };
        assert_eq!(table.packet(), 188);
        assert!(table.found());
        let p = table.pieces();
        assert_eq!(p.len(), 2);
        assert_eq!(p[1].at, a.len() as u64);
        // The first's last picture is shown at 126000 + 299 * 3000 + 9000
        // and lasts a picture. The second's sound begins three pictures
        // before its first picture, at 126000, so that is where it is laid.
        assert_eq!(p[0].from, 126_000);
        assert_eq!(p[1].from, 126_000 + 299 * 3_000 + 9_000 + 3_000);
        assert_eq!(p[1].shift, p[1].from - 126_000);
        // And the table goes through a name and back.
        assert_eq!(Restamp::decode(&table.encode()), Some(table.clone()));
        // Three of them.
        let mut three = both.clone();
        three.extend(recording(126_000, 100));
        let Cat::Joined(table) = cat_of_bytes("three", &three) else { panic!("not found") };
        assert_eq!(table.pieces().len(), 3);
    }

    /// A step back too small to tell the two sides apart is read as one
    /// clock, as before: two overlapping recordings of one channel lose the
    /// overlap and nothing else.
    #[test]
    fn a_small_step_back_is_one_recording() {
        let mut both = recording(126_000, 300);
        both.extend(recording(126_000 + 200 * 3_000, 200));
        assert_eq!(cat_of_bytes("small", &both), Cat::One);
    }

    /// A small step back between two real joins does not undo them: the
    /// stretch it falls in carries on across it.
    #[test]
    fn a_small_step_back_keeps_the_other_joins() {
        let mut all = recording(126_000, 300);
        all.extend(recording(126_000 + 300 * 3_000 - 2 * 90_000, 100));
        all.extend(recording(126_000, 200));
        let Cat::Joined(table) = cat_of_bytes("smallmid", &all) else { panic!("not found") };
        assert_eq!(table.pieces().len(), 2);
    }

    /// Parts of two seconds, each starting over from the same clock -- the
    /// segments a camera or ffmpeg writes, joined -- are each a recording,
    /// whether the short one comes first, in the middle or last.
    #[test]
    fn a_short_part_starting_over_is_a_recording() {
        let parts = |lens: &[usize]| lens.iter().flat_map(|&n| recording(126_000, n)).collect::<Vec<u8>>();
        for lens in [[300, 60, 150], [60, 300, 150], [300, 150, 60], [60, 60, 60]] {
            let Cat::Joined(table) = cat_of_bytes("short", &parts(&lens)) else { panic!("{lens:?}") };
            assert_eq!(table.pieces().len(), 3, "{lens:?}");
        }
    }

    /// One clock reference knocked forward by damage in the head of a large
    /// file is not a clock going back: no whole read.
    #[test]
    fn a_damaged_reference_in_the_head_is_steady() {
        let c: Vec<(u64, i64)> = (0..20).map(|k| (k * 1000, 126_000 + k as i64 * 3_000)).collect();
        assert!(!goes_back(&steady(&c)));
        let mut hit = c.clone();
        hit[5].1 += 1 << 31;
        assert!(goes_back(&hit));
        assert!(!goes_back(&steady(&hit)));
        // A real step back stays one.
        let mut back = c.clone();
        for p in back.iter_mut().skip(10) {
            p.1 -= 20 * 90_000;
        }
        assert!(goes_back(&steady(&back)));
    }

    /// Seams are timed on the clock libavformat reports, which takes 2^33
    /// off a recording that starts within its last minute before the wrap.
    #[test]
    fn seams_follow_the_demuxer_across_the_wrap() {
        let a = recording(WRAP - 5 * 90_000, 360);
        let mut both = a.clone();
        both.extend(recording(126_000, 200));
        let Cat::Joined(table) = cat_of_bytes("wrapjoin", &both) else { panic!("not found") };
        let p = table.pieces();
        assert_eq!(p[0].from, -5 * 90_000);
        assert_eq!(p[1].from, -5 * 90_000 + 359 * 3_000 + 9_000 + 3_000);
        assert_eq!(p[1].shift.rem_euclid(WRAP), (p[1].from - 126_000).rem_euclid(WRAP));
    }

    /// A clock reference hit by reception damage, alone, is damage.
    #[test]
    fn one_damaged_clock_reference_is_not_a_join() {
        let mut r = recording(1_260_000, 600);
        // Picture 300's clock reference, its 2^25 bit (373 s) knocked over.
        let at = (0..r.len() / 188)
            .map(|k| k * 188)
            .filter(|k| r[*k + 1] == 0x41 && r[*k + 2] == 0x00)
            .nth(300)
            .unwrap();
        r[at + 6] ^= 0x01;
        assert_eq!(cat_of_bytes("damaged", &r), Cat::One);
    }

    /// A recording with one sound more than the one before it -- a second
    /// audio on one programme only -- shares the main one, and is joined.
    #[test]
    fn a_recording_with_one_more_sound_is_joined() {
        let mut both = recording(126_000, 300);
        // Each sound packet sent twice, the second time on PID 0x102.
        for p in recording(126_000, 200).chunks(188) {
            both.extend_from_slice(p);
            if p[2] == 0x01 {
                let mut q = p.to_vec();
                q[2] = 0x02;
                both.extend(q);
            }
        }
        assert!(matches!(cat_of_bytes("more", &both), Cat::Joined(_)));
    }

    /// A recording whose sound is sampled at another rate on the same PID is
    /// refused: a container stating the rate once would play it too fast.
    #[test]
    fn sound_at_another_rate_is_refused() {
        // An ADTS header right after each sound PES header: 48 kHz (index 3)
        // in the first recording, 44.1 kHz (index 4) in the second.
        let adts = |r: Vec<u8>, index: u8| {
            let mut r = r;
            for p in r.chunks_mut(188) {
                if p[2] == 0x01 && p[1] & 0x40 != 0 {
                    let at = 4 + 9 + p[4 + 8] as usize;
                    p[at..at + 3].copy_from_slice(&[0xFF, 0xF1, 0x40 | (index << 2)]);
                }
            }
            r
        };
        let mut same = adts(recording(126_000, 300), 3);
        same.extend(adts(recording(126_000, 200), 3));
        assert!(matches!(cat_of_bytes("rate48", &same), Cat::Joined(_)));
        let mut other = adts(recording(126_000, 300), 3);
        other.extend(adts(recording(126_000, 200), 4));
        assert!(matches!(cat_of_bytes("rate44", &other), Cat::Tangled(w) if w.contains("48000 Hz, then 44100 Hz")));
        // One frame of the later recording that damage gave another rate,
        // its last: the rest of its frames carry on the run from before.
        let mut hit = adts(recording(126_000, 300), 3);
        let mut later = adts(recording(126_000, 200), 3);
        let last = later.chunks(188).rposition(|p| p[2] == 0x01 && p[1] & 0x40 != 0).unwrap() * 188;
        let at = last + 4 + 9 + later[last + 4 + 8] as usize;
        later[at + 2] = 0x40 | (6 << 2);
        hit.extend(later);
        assert!(matches!(cat_of_bytes("rate48hit", &hit), Cat::Joined(_)));
    }

    /// A section in one packet on `pid`, its CRC after it.
    fn section(pid: u16, body: &[u8]) -> Vec<u8> {
        let mut sec = body.to_vec();
        let crc = crate::si::crc32(&sec);
        sec.extend(crc.to_be_bytes());
        let mut p = vec![0xFFu8; 188];
        p[..5].copy_from_slice(&[0x47, 0x40 | (pid >> 8) as u8, pid as u8, 0x10, 0]);
        p[5..5 + sec.len()].copy_from_slice(&sec);
        p
    }

    /// `recording`, as a broadcast sends it: a program association table
    /// naming transport stream `tsid`, and a time and offset table every
    /// second, stating `real` seconds (a Modified Julian Date count) at clock
    /// `from` and on from there.
    fn broadcast(from: i64, pictures: usize, tsid: u16, real: i64) -> Vec<u8> {
        let pat = section(0, &[0x00, 0xB0, 13, (tsid >> 8) as u8, tsid as u8, 0xC1, 0, 0, 0, 1, 0xF0, 0x00]);
        let mut out = Vec::new();
        for (n, p) in recording(from, pictures).chunks(188).enumerate() {
            out.extend_from_slice(p);
            if p[2] == 0x00 && n % 60 == 0 {
                // The clock this picture's reference is at.
                let t = (((p[6] as i64) << 25) | ((p[7] as i64) << 17) | ((p[8] as i64) << 9)
                    | ((p[9] as i64) << 1) | ((p[10] as i64) >> 7)) - from;
                let now = real + t / 90_000;
                let (day, sec) = (now / 86_400, now % 86_400);
                let bcd = |v: i64| (((v / 10) << 4) | (v % 10)) as u8;
                out.extend(pat.clone());
                out.extend(section(
                    TOT_PID,
                    &[0x73, 0x70, 11, (day >> 8) as u8, day as u8, bcd(sec / 3600), bcd(sec / 60 % 60), bcd(sec % 60), 0xF0, 0x00],
                ));
            }
        }
        out
    }

    /// **Two recordings of one channel whose times overlap**, joined: the
    /// one before the join stops where the one after it begins, by the
    /// broadcast's clock, and nothing else changes. Not where the tables say
    /// they are two channels, or not one clock, or one is inside the other.
    #[test]
    fn an_overlap_of_one_channel_is_left_out_once() {
        const DAY: i64 = 60_000 * 86_400;
        // The second begins ten seconds after the first, which runs twenty.
        let mut both = broadcast(126_000, 600, 0x4010, DAY);
        both.extend(broadcast(126_000 + 300 * 3_000, 600, 0x4010, DAY + 10));
        let Cat::Joined(table) = cat_of_bytes("overlap", &both) else { panic!("not found") };
        let p = table.pieces();
        assert_eq!(p.len(), 2);
        let overlap = p[1].shift - p[0].shift;
        assert_eq!(table.overlap(1), overlap);
        let seam = table.seams()[0];
        assert_eq!(seam.time, p[1].from as f64 / TICK);
        assert_eq!(seam.ends, (p[1].from - overlap) as f64 / TICK);
        // By the clock: a picture of the second is its own picture of the
        // first that far on.
        assert!((overlap as f64 / TICK - 10.1).abs() < 1e-9);
        assert_eq!(Restamp::decode(&table.encode()), Some(table.clone()));
        assert!(table.encode().ends_with(&format!(":{overlap}")));
        let joined = |name: &str, b: Vec<u8>| match cat_of_bytes(name, &b) {
            Cat::Joined(t) => t,
            other => panic!("{name}: {other:?}"),
        };
        // Another transport stream: two channels.
        let mut two = broadcast(126_000, 600, 0x4010, DAY);
        two.extend(broadcast(126_000 + 300 * 3_000, 600, 0x4011, DAY + 10));
        let t = joined("twochannels", two);
        assert_eq!((t.overlaps.len(), t.seams()[0].ends), (0, t.seams()[0].time));
        // The tables' times say another clock: the next day's recording.
        let mut later = broadcast(126_000, 600, 0x4010, DAY);
        later.extend(broadcast(126_000 + 300 * 3_000, 600, 0x4010, DAY + 86_410));
        assert!(joined("later", later).overlaps.is_empty());
        // No tables at all: an ffmpeg remux.
        let mut bare = recording(126_000, 600);
        bare.extend(recording(126_000 + 300 * 3_000, 600));
        assert!(joined("bare", bare).overlaps.is_empty());
        // The second held inside the first, and the same recording twice.
        let mut inside = broadcast(126_000, 600, 0x4010, DAY);
        inside.extend(broadcast(126_000 + 100 * 3_000, 300, 0x4010, DAY + 3));
        assert!(joined("inside", inside).overlaps.is_empty());
        let mut twice = broadcast(126_000, 600, 0x4010, DAY);
        twice.extend(broadcast(126_000, 600, 0x4010, DAY));
        assert!(joined("twice", twice).overlaps.is_empty());
        // A table read back without one, as 0.9.2 wrote it, has none.
        let plain = table.encode().rsplit_once(':').unwrap().0.to_string();
        assert!(Restamp::decode(&plain).unwrap().overlaps.is_empty());
        // And an overlap on a disc's table, or on the first piece, is no table.
        assert_eq!(Restamp::decode("0:0:5,100:7:9:3"), None);
        assert_eq!(Restamp::decode("cat188;0:0:5:3,100:7:9"), None);
    }

    /// **An overlap of a little over four seconds whose clock steps back by a
    /// little under**: the pictures are sent ahead of their clock, so the
    /// step between the references is shorter than what the two both hold.
    /// Dropped as any other overlap of one channel; a step of that size with
    /// no such witness, or one holding less than four seconds twice, is one
    /// clock as before.
    #[test]
    fn an_overlap_just_over_the_step_is_left_out_once() {
        const DAY: i64 = 60_000 * 86_400;
        let last = 126_000 + 599 * 3_000;
        let cat = |back: i64, tsid: u16| {
            let from = last - back;
            let mut both = broadcast(126_000, 600, 0x4010, DAY);
            both.extend(broadcast(from, 600, tsid, DAY + (from - 126_000) / 90_000));
            cat_of_bytes("justover", &both)
        };
        // A step of 3.9 s; the two hold 4.033 s twice.
        let Cat::Joined(table) = cat(351_000, 0x4010) else { panic!("not found") };
        assert_eq!(table.pieces().len(), 2);
        assert!((table.overlap(1) as f64 / TICK - (3.9 + 12_000.0 / TICK)).abs() < 1e-9);
        // Two channels: one clock, as before.
        assert_eq!(cat(351_000, 0x4011), Cat::One);
        // Under four seconds held twice, the same references sent again: left
        // out as well, down to a second.
        for back in [315_000, 180_000, 99_000] {
            let Cat::Joined(table) = cat(back, 0x4010) else { panic!("{back}: not found") };
            assert!((table.overlap(1) as f64 / TICK - (back as f64 + 12_000.0) / TICK).abs() < 1e-9, "{back}");
            assert_eq!(cat(back, 0x4011), Cat::One, "{back}");
        }
        // A step under four seconds whose references are not the ones sent
        // before (a broadcast's own clock stepping back, here off the grid
        // by a sixtieth of a second): one clock, as before, whatever the
        // tables say.
        for back in [315_000, 180_000, 99_000] {
            assert_eq!(cat(back + 1_500, 0x4010), Cat::One, "{back}");
        }
        // Under a second: one clock, as before.
        assert_eq!(cat(60_000, 0x4010), Cat::One);
    }

    /// **A few references sent again from seconds back, then on from where
    /// the recording was**: packets a receiver repeated, not a second
    /// recording. Nothing of the seconds between is held twice, so nothing
    /// is left out; the same stretch sent again in full is an overlap.
    #[test]
    fn a_short_repeat_is_not_an_overlap() {
        const DAY: i64 = 60_000 * 86_400;
        let whole = broadcast(126_000, 900, 0x4010, DAY);
        // The packet each picture's reference is in, by picture.
        let at: Vec<usize> = whole.chunks(188).enumerate().filter(|(_, p)| p[2] == 0x00 && p[3] & 0x20 != 0).map(|(i, _)| i * 188).collect();
        let (join, back) = (600, 60);
        // Twenty pictures' packets from two seconds back, then on.
        let mut short = whole[..at[join]].to_vec();
        short.extend_from_slice(&whole[at[join - back]..at[join - back + 20]]);
        short.extend_from_slice(&whole[at[join]..]);
        assert_eq!(cat_of_bytes("shortrepeat", &short), Cat::One);
        // The same two seconds sent again whole: an overlap, left out once.
        let mut full = whole[..at[join]].to_vec();
        full.extend_from_slice(&whole[at[join - back]..]);
        let Cat::Joined(table) = cat_of_bytes("fullrepeat", &full) else { panic!("not found") };
        assert!(table.overlap(1) > 0);
    }

    /// **The earlier recording's last reference hit by damage** (one bit, eleven
    /// seconds back) is not the step: the overlap is read as it is without it.
    #[test]
    fn a_damaged_last_reference_does_not_move_the_join() {
        const DAY: i64 = 60_000 * 86_400;
        let whole = broadcast(126_000, 900, 0x4010, DAY);
        let at: Vec<usize> = whole.chunks(188).enumerate().filter(|(_, p)| p[2] == 0x00 && p[3] & 0x20 != 0).map(|(i, _)| i * 188).collect();
        let (join, back) = (600, 60);
        let mut clean = whole[..at[join]].to_vec();
        clean.extend_from_slice(&whole[at[join - back]..]);
        let mut hit = clean.clone();
        let p = at[join - 1];
        let base = pcr_in(&hit[p..p + 188]).unwrap() ^ (1 << 20);
        hit[p + 6] = (base >> 25) as u8;
        hit[p + 7] = (base >> 17) as u8;
        hit[p + 8] = (base >> 9) as u8;
        hit[p + 9] = (base >> 1) as u8;
        hit[p + 10] = ((base & 1) << 7) as u8 | (hit[p + 10] & 0x7F);
        let Cat::Joined(want) = cat_of_bytes("cleanjoin", &clean) else { panic!("clean not found") };
        let Cat::Joined(got) = cat_of_bytes("hitjoin", &hit) else { panic!("damaged not found") };
        // The damaged packet here also carries the earlier recording's last
        // picture, whose stamp is judged by that reference: one picture less.
        assert!(want.overlap(1) > 0);
        assert_eq!(got.seams()[0].at, want.seams()[0].at);
        assert!((got.overlap(1) - want.overlap(1)).abs() <= 3_000, "{} {}", got.overlap(1), want.overlap(1));
    }

    /// **[`confirm`]'s near look reads a whole file again only for references
    /// sent again**: a later recording of the channel resends the earlier
    /// one's; a clock that steps back (a broadcast's encoder switched) sends
    /// new ones, and its file is not read again at every open for it.
    #[test]
    fn the_near_look_wants_references_sent_again() {
        let whole = recording(126_000, 900);
        let at: Vec<usize> = whole.chunks(188).enumerate().filter(|(_, p)| p[2] == 0x00 && p[3] & 0x20 != 0).map(|(i, _)| i * 188).collect();
        let near = |name: &str, bytes: &[u8], join: usize, b: i64| {
            let path = std::env::temp_dir().join(format!("smartcut-near-{name}-{}.ts", std::process::id()));
            std::fs::write(&path, bytes).unwrap();
            let s = stream(&path, bytes.len() as u64).unwrap();
            let found = sent_again(&s, 0, join as u64, bytes, b);
            let _ = std::fs::remove_file(&path);
            found
        };
        // Two seconds sent again: the earlier recording's last two seconds.
        let mut overlap = whole[..at[600]].to_vec();
        overlap.extend_from_slice(&whole[at[540]..]);
        assert!(near("overlap", &overlap, at[600], 126_000 + 540 * 3_000));
        // The clock put back two seconds, off the earlier references' grid.
        let mut step = whole[..at[600]].to_vec();
        step.extend(recording(126_000 + 540 * 3_000 + 1_500, 300));
        assert!(!near("step", &step, at[600], 126_000 + 540 * 3_000 + 1_500));
        // Every reference packet sent twice in a row, no step: nothing ahead.
        let mut twice = Vec::new();
        for p in whole.chunks(188) {
            twice.extend_from_slice(p);
            if p[2] == 0x00 && p[3] & 0x20 != 0 {
                twice.extend_from_slice(p);
            }
        }
        assert!(!near("twice", &twice, twice.len() / 2 / 188 * 188, 126_000 + 450 * 3_000));
    }

    /// Recordings whose pictures are on other PIDs cannot be carried as one.
    #[test]
    fn a_recording_on_other_streams_is_refused() {
        let mut both = recording(126_000, 300);
        let mut b = recording(126_000, 200);
        for k in (0..b.len()).step_by(188) {
            if b[k + 2] == 0x00 {
                b[k + 2] = 0x11;
            }
        }
        both.extend(b);
        assert!(matches!(cat_of_bytes("pids", &both), Cat::Tangled(w) if w.contains("pictures")));
    }

    /// **Two channels a broadcaster sends on one clock**, recorded back to
    /// back on other PIDs and joined: the step is no more than the margins,
    /// read as one clock -- and the later recording was left out of every
    /// cut. On the same streams it is still one recording.
    #[test]
    fn channels_on_one_clock_on_other_streams_are_refused() {
        let other = |mut b: Vec<u8>| {
            for k in (0..b.len()).step_by(188) {
                if b[k + 2] == 0x00 {
                    b[k + 2] = 0x11;
                }
            }
            b
        };
        let end = 126_000 + 300 * 3_000;
        for (step, name) in [(45_000i64, "on"), (-180_000, "back"), (0, "meet")] {
            let mut both = recording(126_000, 300);
            both.extend(other(recording(end + step, 200)));
            let found = cat_of_bytes(&format!("clock-{name}"), &both);
            assert!(matches!(&found, Cat::Tangled(w) if w.contains("too little") && w.contains("0x0111")), "{name}: {found:?}");
            let mut same = recording(126_000, 300);
            same.extend(recording(end + step, 200));
            assert!(!matches!(cat_of_bytes(&format!("same-{name}"), &same), Cat::Tangled(_)), "{name}");
        }
        // A second sound for a while, the main one running on: one recording.
        let mut one = recording(126_000, 300);
        let mut mid = recording(end, 100);
        for k in (0..mid.len()).step_by(188) {
            if mid[k + 2] == 0x01 {
                mid[k + 2] = 0x02;
            }
        }
        let mut with = Vec::new();
        for (a, b) in mid.chunks(188).zip(recording(end, 100).chunks(188)) {
            with.extend_from_slice(b);
            if a[2] == 0x02 {
                with.extend_from_slice(a);
            }
        }
        one.extend(with);
        one.extend(recording(end + 100 * 3_000, 100));
        assert_eq!(cat_of_bytes("second-sound", &one), Cat::One);
    }

    /// **Three recordings on one clock, the middle one on another channel**:
    /// the first channel's streams run from the head to the end, so the
    /// middle one lay inside their span and was left out of every cut. The
    /// program association table names another service where it begins.
    /// Not where they share their streams, nor where the streams move away
    /// and back under one service (one recording, read as before), nor where
    /// a service is added beside the recorded one.
    #[test]
    fn a_channel_between_two_of_another_on_one_clock_is_refused() {
        const DAY: i64 = 60_000 * 86_400;
        let other = |mut b: Vec<u8>| {
            for k in (0..b.len()).step_by(188) {
                if b[k + 1] & 0x1F == 0x01 && b[k + 2] <= 0x01 {
                    b[k + 2] += 0x11;
                }
            }
            b
        };
        for (step, name) in [(45_000i64, "on"), (-180_000, "back"), (0, "meet")] {
            let end = 126_000 + 300 * 3_000;
            let next = end + step + 200 * 3_000 + step;
            let three = |middle: Vec<u8>, last_tsid: u16| {
                let mut f = broadcast(126_000, 300, 0x4010, DAY);
                f.extend(middle);
                f.extend(broadcast(next, 300, last_tsid, DAY + 30));
                f
            };
            let found = cat_of_bytes(&format!("aba-{name}"), &three(other(broadcast(end + step, 200, 0x4011, DAY + 10)), 0x4010));
            assert!(
                matches!(&found, Cat::Tangled(w) if w.contains("too little") && w.contains("0x0111") && w.contains("0x0100")),
                "{name}: {found:?}"
            );
            // The same streams: one clock, everything kept.
            let same = cat_of_bytes(&format!("aba-same-{name}"), &three(broadcast(end + step, 200, 0x4011, DAY + 10), 0x4010));
            assert!(!matches!(same, Cat::Tangled(_)), "{name}: {same:?}");
            // Other streams for a while under the one service: as before.
            let one = cat_of_bytes(&format!("aba-one-{name}"), &three(other(broadcast(end + step, 200, 0x4010, DAY + 10)), 0x4010));
            assert!(!matches!(one, Cat::Tangled(_)), "{name}: {one:?}");
        }
        // A service added beside the recorded one, which runs on: one recording.
        let wider = section(0, &[0x00, 0xB0, 17, 0x40, 0x10, 0xC3, 0, 0, 0, 1, 0xF0, 0x00, 0, 2, 0xF1, 0x00]);
        let mut split = broadcast(126_000, 300, 0x4010, DAY);
        let mut beside = Vec::new();
        for (n, p) in broadcast(126_000 + 300 * 3_000, 300, 0x4010, DAY + 10).chunks(188).enumerate() {
            if p[1] & 0x1F == 0 && p[2] == 0 {
                beside.extend(wider.clone());
                continue;
            }
            beside.extend_from_slice(p);
            if p[2] == 0x01 && n % 2 == 0 {
                let mut q = p.to_vec();
                q[2] = 0x21;
                beside.extend(q);
            }
        }
        split.extend(beside);
        assert_eq!(cat_of_bytes("service-beside", &split), Cat::One);
    }

    /// And so can they where the later one's clock is ahead: read as one
    /// recording paused, the later one was left out of every cut. A leap on
    /// the same streams is still a pause.
    #[test]
    fn a_recording_on_other_streams_ahead_is_refused() {
        let mut both = recording(126_000, 300);
        let mut b = recording(126_000 + 600 * 90_000, 200);
        let paused = both.iter().chain(b.iter()).copied().collect::<Vec<u8>>();
        assert_eq!(cat_of_bytes("pause", &paused), Cat::One);
        for k in (0..b.len()).step_by(188) {
            b[k + 2] += 0x10;
        }
        let early = both.clone();
        both.extend(b.iter().copied());
        assert!(matches!(cat_of_bytes("ahead", &both), Cat::Tangled(w) if w.contains("leaps forward")));
        // A recording joined on at any byte, so that a picture and some sound
        // of it come before its first clock reference.
        let mut first = b[..188].to_vec();
        first[5] = 0x00; // the same picture, no clock reference
        let mut late = early;
        late.extend_from_slice(&first);
        late.extend_from_slice(&b[188..3 * 188]);
        late.extend(b.iter().copied());
        assert!(matches!(cat_of_bytes("late", &late), Cat::Tangled(w) if w.contains("leaps forward")));
        // Three, the middle one on other streams, the last on the first one's
        // streams again, each clock ahead of the one before.
        let mut three = paused[..paused.len() - b.len()].to_vec();
        three.extend(b.iter().copied());
        three.extend(recording(126_000 + 1_200 * 90_000, 200));
        assert!(matches!(cat_of_bytes("three", &three), Cat::Tangled(w) if w.contains("leaps forward")));
        // The same three on one set of streams: pauses.
        let mut again = paused.clone();
        again.extend(recording(126_000 + 1_200 * 90_000, 200));
        assert_eq!(cat_of_bytes("again", &again), Cat::One);
    }

    /// The same three, each too long to be read whole: the head and the end
    /// agree, and the places looked at say where to look further.
    #[test]
    fn a_middle_recording_on_other_streams_ahead_is_refused() {
        const N: usize = 20_000;
        let mut big = recording(126_000, N);
        let mut middle = recording(126_000 + 3_600 * 90_000, N);
        for k in (0..middle.len()).step_by(188) {
            middle[k + 2] += 0x10;
        }
        let end = recording(126_000 + 7_200 * 90_000, N);
        let at = big.len();
        big.extend(recording(126_000 + 3_600 * 90_000, N));
        big.extend(end.iter().copied());
        assert!(big.len() as u64 > CAT_WHOLE);
        assert_eq!(cat_of_bytes("paused-long", &big), Cat::One);
        big[at..at + middle.len()].copy_from_slice(&middle);
        assert!(matches!(cat_of_bytes("three-long", &big), Cat::Tangled(w) if w.contains("leaps forward")));
        // A minute between each, where the clock covers barely more than the
        // bytes take.
        let part = N as i64 * 3_000 + 60 * 90_000;
        let mut near = recording(126_000, N);
        let at = near.len();
        near.extend(recording(126_000 + part, N));
        near.extend(recording(126_000 + 2 * part, N));
        assert_eq!(cat_of_bytes("paused-near", &near), Cat::One);
        let mut middle = recording(126_000 + part, N);
        for k in (0..middle.len()).step_by(188) {
            middle[k + 2] += 0x10;
        }
        near[at..at + middle.len()].copy_from_slice(&middle);
        assert!(matches!(cat_of_bytes("three-near", &near), Cat::Tangled(w) if w.contains("leaps forward")));
    }

    /// The same three, the middle one too short for any of the places to
    /// land in: the walk's stretch with no entry point is looked at.
    #[test]
    fn a_short_middle_recording_on_other_streams_is_refused_after_the_walk() {
        const N: usize = 60_000;
        const M: usize = 600;
        let mut middle = recording(126_000 + 3_600 * 90_000, M);
        for k in (0..middle.len()).step_by(188) {
            middle[k + 2] += 0x10;
        }
        let end = recording(126_000 + 7_200 * 90_000, N);
        // The first one as long as puts the middle one between two places.
        let (big, at) = (0..40)
            .find_map(|k| {
                let mut big = recording(126_000, N + 50 * k);
                let at = big.len();
                big.extend(middle.iter().copied());
                big.extend(end.iter().copied());
                let len = big.len() as u64;
                let missed = (0..CAT_SAMPLES).all(|i| {
                    let jitter = ((i as f64 * 0.618_034).fract() - 0.5) * 0.5;
                    let p = ((i as f64 + jitter).max(0.0) / CAT_SAMPLES as f64 * len as f64) as u64 / 188 * 188;
                    p + CAT_WINDOW as u64 <= at as u64 || p >= (at + middle.len()) as u64
                });
                missed.then_some((big, at))
            })
            .unwrap();
        assert!(big.len() as u64 > CAT_WHOLE);
        assert_eq!(cat_of_bytes("short-middle", &big), Cat::One);
        let file = std::env::temp_dir().join(format!("smartcut-cat-between-{}.ts", std::process::id()));
        std::fs::write(&file, &big).unwrap();
        // Nowhere wide on the same streams: nothing read whole.
        let found = confirm_between(&file, &[(at / 2) as u64]);
        assert_eq!(found, None);
        // Asked once a file in a process.
        LOOKED_BETWEEN.lock().unwrap().retain(|k| k.0 .0 != file);
        let found = confirm_between(&file, &[(at + middle.len() / 2) as u64]);
        assert!(matches!(found, Some(Cat::Tangled(w)) if w.contains("leaps forward")));
        // Two opens asking at the same moment both have the answer: the
        // second waits for the first's look rather than reading on as one.
        LOOKED_BETWEEN.lock().unwrap().retain(|k| k.0 .0 != file);
        KEPT.lock().unwrap().retain(|k| k.0 != file);
        let go = std::sync::Barrier::new(2);
        let both: Vec<Option<Cat>> = std::thread::scope(|scope| {
            let all: Vec<_> = (0..2)
                .map(|_| {
                    scope.spawn(|| {
                        go.wait();
                        confirm_between(&file, &[(at + middle.len() / 2) as u64])
                    })
                })
                .collect();
            all.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let _ = std::fs::remove_file(&file);
        assert!(both.iter().all(|f| matches!(f, Some(Cat::Tangled(w)) if w.contains("leaps forward"))), "{both:?}");
    }

    /// A recording on other streams longer than the furthest look back
    /// [`confirm`] takes: every look lands in it, and its clock is no
    /// witness of the step back from the one before it to the one after.
    #[test]
    fn a_long_middle_recording_on_other_streams_is_no_witness() {
        let mut big = recording(126_000, 2_000);
        let mut middle = recording(WRAP + 126_000 - 3_600 * 90_000, 100_000);
        for k in (0..middle.len()).step_by(188) {
            middle[k + 2] += 0x10;
        }
        big.extend(middle.iter().copied());
        let at = big.len() as u64;
        // Back into the middle of the first one's clock.
        big.extend(recording(126_000 + 3 * 90_000, 2_000));
        assert!(at > (32 << 20) + (2 << 20));
        let file = std::env::temp_dir().join(format!("smartcut-cat-witness-{}.ts", std::process::id()));
        std::fs::write(&file, &big).unwrap();
        let found = confirm(&file, at);
        let _ = std::fs::remove_file(&file);
        assert!(matches!(found, Some(Cat::Tangled(_))), "{found:?}");
    }

    /// Two opens of one file at the same moment look at it once.
    #[test]
    fn a_file_asked_about_twice_at_once_is_looked_at_once() {
        let mut big = recording(126_000, 40_000);
        big.extend(recording(126_000 + 3_600 * 90_000, 40_000));
        let file = std::env::temp_dir().join(format!("smartcut-cat-once-{}.ts", std::process::id()));
        std::fs::write(&file, &big).unwrap();
        let go = std::sync::Barrier::new(4);
        let found: Vec<Cat> = std::thread::scope(|scope| {
            let all: Vec<_> = (0..4).map(|_| scope.spawn(|| {
                go.wait();
                cat_of(&file)
            })).collect();
            all.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let _ = std::fs::remove_file(&file);
        assert!(found.iter().all(|f| *f == Cat::One));
        assert_eq!(LOOKS.lock().unwrap().iter().filter(|p| **p == file).count(), 1);
    }

    /// **A look a held index vouches for is not taken again**, in a later
    /// process: once an index of 0.9.7 is told, from then on; never for a
    /// file written since.
    #[test]
    fn a_look_a_held_index_vouches_for_is_not_taken_again() {
        let dir = std::env::temp_dir().join(format!("smartcut-cat-held-{}", std::process::id()));
        let held = dir.join("index");
        std::fs::create_dir_all(&held).unwrap();
        let file = dir.join("rec.ts");
        let big = recording(126_000, 90_000);
        assert!(big.len() as u64 > CAT_WHOLE);
        std::fs::write(&file, &big).unwrap();
        let name = file.to_str().unwrap().to_string();
        let looks = || LOOKS.lock().unwrap().iter().filter(|p| **p == file).count();
        // A process starting afresh: nothing kept.
        let forget = || {
            KEPT.lock().unwrap().retain(|k| k.0 != file);
            SURE.lock().unwrap().retain(|k| k.0 != file);
        };
        // The folder is learnt where the index's name is asked for (the
        // window does that for every row it lists), and that parse looks.
        let at = crate::seek_index::cache_path(&held, &name).unwrap();
        assert_eq!(looks(), 1);
        assert!(looked_one(&file).is_some());
        // An index 0.9.7 wrote: looked at again, and told.
        crate::seek_index::saved_as_before(&at, big.len() as u64);
        // Saved a while ago: told, it keeps that time (the command line
        // makes one older than the recording again).
        let then = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options().write(true).open(&at).unwrap().set_modified(then).unwrap();
        forget();
        assert_eq!(cat_of(&file), Cat::One);
        assert_eq!(looks(), 2);
        assert_eq!(std::fs::metadata(&at).unwrap().modified().unwrap(), then);
        // Read as every version reads it: one recording, no overlap mark.
        assert_eq!(crate::seek_index::read_back(&at), (true, false, false));
        // From then on the index says it.
        forget();
        assert_eq!(cat_of(&file), Cat::One);
        assert_eq!(looks(), 2);
        assert!(looked_one(&file).is_some());
        // Not once the file is written again.
        let later = std::fs::metadata(&file).unwrap().modified().unwrap() + std::time::Duration::from_secs(10);
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(later).unwrap();
        forget();
        assert_eq!(cat_of(&file), Cat::One);
        assert_eq!(looks(), 3);
        forget();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A packet with a PES header in it: a payload unit starting, with a
    /// presentation time and a decode time.
    fn pes_packet(pts: i64, dts: i64) -> Vec<u8> {
        let mut ts = vec![0xFFu8; 188];
        ts[0] = 0x47;
        ts[1] = 0x40 | 0x01; // unit starts here, pid 0x0100
        ts[2] = 0x00;
        ts[3] = 0x10; // payload only
        let pes = &mut ts[4..];
        pes[0] = 0;
        pes[1] = 0;
        pes[2] = 1;
        pes[3] = 0xE0; // video
        pes[4] = 0;
        pes[5] = 0;
        pes[6] = 0x80;
        pes[7] = 0xC0; // both times present
        pes[8] = 10;
        // Zeroed and then moved, which exercises the encoder above on the
        // way in as well as on the way out.
        for b in pes[9..19].iter_mut() {
            *b = 0;
        }
        shift_time(&mut pes[9..14], pts);
        shift_time(&mut pes[14..19], dts);
        ts
    }

    fn read_time(at: &[u8]) -> i64 {
        (((at[0] & 0x0E) as i64) << 29)
            | ((at[1] as i64) << 22)
            | (((at[2] & 0xFE) as i64) << 14)
            | ((at[3] as i64) << 7)
            | ((at[4] & 0xFE) as i64 >> 1)
    }

    /// The times move and nothing else does.
    #[test]
    fn a_presentation_time_moves_by_the_shift() {
        let mut ts = pes_packet(90_000, 87_000);
        let before = ts.clone();
        stamp(&mut ts, 450_000);
        assert_eq!(read_time(&ts[13..18]), 540_000);
        assert_eq!(read_time(&ts[18..23]), 537_000);
        assert_eq!(ts.len(), before.len());
        // The header around them is untouched, marker bits and all.
        assert_eq!(ts[..13], before[..13]);
        assert_eq!(ts[23..], before[23..]);
    }

    /// A clock reference is on the same clock and moves with them.
    #[test]
    fn a_clock_reference_moves_too() {
        let mut ts = vec![0xFFu8; 188];
        ts[0] = 0x47;
        ts[1] = 0x01;
        ts[2] = 0x00;
        ts[3] = 0x20; // adaptation field only
        ts[4] = 183;
        ts[5] = 0x10; // a clock reference follows
        for b in ts[6..12].iter_mut() {
            *b = 0;
        }
        ts[10] = 0x7E; // reserved bits set, extension zero
        stamp(&mut ts, 90_000);
        let base = ((ts[6] as i64) << 25)
            | ((ts[7] as i64) << 17)
            | ((ts[8] as i64) << 9)
            | ((ts[9] as i64) << 1)
            | ((ts[10] as i64) >> 7);
        assert_eq!(base, 90_000);
        assert_eq!(ts[10] & 0x7F, 0x7E); // the extension and its padding
    }

    /// Which piece a byte falls in is decided by position and nothing else,
    /// which is what lets a demuxer seek.
    #[test]
    fn the_shift_is_read_off_the_position() {
        let table = Restamp::new(vec![
            Piece { at: 0, shift: 0, from: 0 },
            Piece {
                at: 1_000,
                shift: 500,
                from: 0,
            },
            Piece {
                at: 2_000,
                shift: -300,
                from: 0,
            },
        ]);
        assert_eq!(table.shift_at(0), 0);
        assert_eq!(table.shift_at(999), 0);
        assert_eq!(table.shift_at(1_000), 500);
        assert_eq!(table.shift_at(1_999), 500);
        assert_eq!(table.shift_at(2_000), -300);
        assert_eq!(table.shift_at(9_999_999), -300);
    }

    /// A whole buffer is corrected packet by packet, and a packet that
    /// straddles a boundary takes the correction of where it starts.
    #[test]
    fn a_buffer_is_corrected_a_packet_at_a_time() {
        let table = Restamp::new(vec![
            Piece { at: 0, shift: 0, from: 0 },
            Piece {
                at: SOURCE_PACKET as u64,
                shift: 90_000,
                from: 0,
            },
        ]);
        let mut buf = Vec::new();
        for _ in 0..2 {
            buf.extend_from_slice(&[0u8; 4]);
            buf.extend_from_slice(&pes_packet(45_000, 45_000));
        }
        table.apply(0, &mut buf);
        assert_eq!(read_time(&buf[17..22]), 45_000);
        assert_eq!(read_time(&buf[SOURCE_PACKET + 17..SOURCE_PACKET + 22]), 135_000);
    }

    /// The table survives the trip through a URL.
    #[test]
    fn a_table_is_written_down_and_read_back() {
        let table = Restamp::new(vec![
            Piece { at: 0, shift: 0, from: 0 },
            Piece {
                at: 1_720_320,
                shift: -1_234,
                from: 0,
            },
        ]);
        assert_eq!(Restamp::decode(&table.encode()), Some(table));
        assert_eq!(Restamp::decode("nonsense"), None);
        // Out of order is not a table.
        assert_eq!(Restamp::decode("100:0,50:0"), None);
    }

    /// A clip that already reads straight through is left alone, and one
    /// written in stretches is a table even where nothing has to move.
    #[test]
    fn one_piece_corrects_nothing() {
        assert!(!Restamp::new(vec![Piece { at: 0, shift: 0, from: 0 }]).wanted());
        assert!(Restamp::new(vec![
            Piece { at: 0, shift: 0, from: 0 },
            Piece { at: 100, shift: 0, from: 0 }
        ])
        .wanted());
        // And a correction of nothing leaves the packet exactly as it was.
        let mut buf = vec![0u8; 4];
        buf.extend_from_slice(&pes_packet(45_000, 45_000));
        let before = buf.clone();
        Restamp::new(vec![Piece { at: 0, shift: 0, from: 0 }]).apply(0, &mut buf);
        assert_eq!(buf, before);
    }

    /// A time pushed past the end of the clock starts again at the
    /// beginning, and one pulled back before it does the same.
    #[test]
    fn the_clock_wraps_rather_than_overflowing() {
        assert_eq!(wrap(WRAP + 7), 7);
        assert_eq!(wrap(-1), WRAP - 1);
        let mut ts = pes_packet(WRAP - 90_000, WRAP - 90_000);
        stamp(&mut ts, 180_000);
        assert_eq!(read_time(&ts[13..18]), 90_000);
    }
}
