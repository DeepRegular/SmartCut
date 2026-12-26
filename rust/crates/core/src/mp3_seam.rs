//! What an MP3 frame copied after a seam reads from in front of it.
//!
//! An MP3 frame keeps the beginning of its sound in the frames before it, up
//! to 511 bytes back (255 at the lower rates): `main_data_begin`, the "bit
//! reservoir". The first frames copied after a seam point back into frames
//! the cut took away, and what stands there is another frame's. A decoder
//! has no way to tell: it played those bytes as sound, up to several times
//! full scale at low rates, or left the frame silent.
//!
//! So the recording's own bytes go there. [`Seams`] keeps the last frame
//! written back until the next one is known, and where that one points at
//! bytes the file does not hold, they are laid at the end of the frame kept
//! back, behind its own sound. The copied frame is then what it was in the
//! recording, and so is every one after it.

use ffmpeg_next as ff;

/// How far back a frame can point.
const REACH: usize = 511;

/// The rates a header can state, in kb/s, from its rate field's 1 up; and
/// those of the lower sample rates.
const RATES: [usize; 14] = [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
const LOW_RATES: [usize; 14] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];

/// Where the parts of an MP3 (layer III) frame are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Layout {
    mpeg1: bool,
    /// Where the side information begins, after the header and its checksum.
    side: usize,
    /// Where the bytes that hold sound begin.
    pub(crate) main: usize,
    /// How far in front of `main` its own sound begins, those bytes counted
    /// without the headers between.
    pub(crate) back: usize,
    /// How many bytes its own sound takes.
    pub(crate) used: usize,
}

impl Layout {
    pub(crate) fn of(d: &[u8]) -> Option<Self> {
        let &[sync, version, rate, mode] = d.first_chunk::<4>()?;
        // Eleven ones, a version there is, and layer III.
        if sync != 0xFF || version & 0xE0 != 0xE0 || version & 0x18 == 0x08 || version & 0x06 != 0x02 {
            return None;
        }
        if rate >> 2 & 3 == 3 {
            return None;
        }
        let (mpeg1, mono) = (version & 0x18 == 0x18, mode >> 6 == 3);
        let side = if version & 1 == 0 { 6 } else { 4 };
        let channels = if mono { 1 } else { 2 };
        // Bits before the first granule's, bits a granule and channel takes,
        // how many of those there are, and the bytes of it all.
        let (first, each, parts, size) = match (mpeg1, mono) {
            (true, false) => (20, 59, 4, 32),
            (true, true) => (18, 59, 2, 17),
            (false, _) => (8 + channels, 63, channels, 8 * channels + 1),
        };
        let info = d.get(side..side + size)?;
        let bits = |at: usize, n: usize| {
            (at..at + n).fold(0usize, |v, i| (v << 1) | usize::from(info[i / 8] >> (7 - i % 8) & 1))
        };
        let used: usize = (0..parts).map(|n| bits(first + n * each, 12)).sum();
        Some(Layout {
            mpeg1,
            side,
            main: side + size,
            back: bits(0, if mpeg1 { 9 } else { 8 }),
            used: used.div_ceil(8),
        })
    }

    /// Where its own sound ends in the frame: `main` where all of it is in
    /// front.
    pub(crate) fn ends(&self) -> usize {
        self.main + self.used.saturating_sub(self.back)
    }
}

/// A frame's checksum put right, where it has one: it covers the header's
/// last two bytes and the side information.
fn sum_again(d: &mut [u8], at: &Layout) {
    if d[1] & 1 == 1 {
        return;
    }
    let sum = d[2..4].iter().chain(&d[at.side..at.main]).fold(0xFFFFu16, |sum, &b| {
        (0..8).rev().fold(sum, |s, i| {
            let one = (s >> 15) as u8 ^ (b >> i & 1) == 1;
            s << 1 ^ if one { 0x8005 } else { 0 }
        })
    });
    d[4..6].copy_from_slice(&sum.to_be_bytes());
}

/// How long a frame of `d`'s kind is at each rate its header can state, as
/// far as an .avi counts it as one frame (its block of sound is a byte a
/// sample).
fn lengths(d: &[u8], at: &Layout) -> Vec<usize> {
    let rates = if at.mpeg1 { RATES } else { LOW_RATES };
    let full = [44_100, 48_000, 32_000][usize::from(d[2] >> 2 & 3).min(2)];
    let rate = match d[1] & 0x18 {
        0x18 => full,
        0x10 => full / 2,
        _ => full / 4,
    };
    let (samples, most) = if at.mpeg1 { (144, 1152) } else { (72, 576) };
    rates.iter().map(|kbps| samples * kbps * 1000 / rate).take_while(|&n| n <= most).collect()
}

/// The highest rate, in bits a second, at which a frame like `d` is full and
/// still has room behind it for all that the next can point back at. `None`
/// where its own is no higher.
pub(crate) fn lean_rate(d: &[u8]) -> Option<usize> {
    let at = Layout::of(d)?;
    let lengths = lengths(d, &at);
    let (reach, table) = if at.mpeg1 { (REACH, RATES) } else { (255, LOW_RATES) };
    let n = lengths.iter().rposition(|&n| n + reach <= *lengths.last().unwrap_or(&0))?;
    (lengths[n] + 1 < d.len()).then_some(table[n] * 1000)
}

/// `d` with `owed` as its last bytes, behind its own sound; what is between
/// is all ones, the codes for nothing in nearly every table. Longer where it
/// has no room: a frame states its own rate, which says how long it is and
/// nothing of how it is coded. `None` where no rate has the room.
fn with_owed(d: &[u8], owed: &[u8]) -> Option<Vec<u8>> {
    let at = Layout::of(d)?;
    let end = at.ends();
    let mut out = d.get(..end)?.to_vec();
    let want = end + owed.len();
    let len = if want <= d.len() {
        d.len()
    } else {
        let lengths = lengths(d, &at);
        let n = lengths.iter().position(|&n| n >= want)?;
        // Its rate, and no padding byte.
        out[2] = (n as u8 + 1) << 4 | (out[2] & 0x0D);
        sum_again(&mut out, &at);
        lengths[n]
    };
    out.resize(len - owed.len(), 0xFF);
    out.extend_from_slice(owed);
    Some(out)
}

/// `d` holding no sound of its own and pointing nowhere: its place, silent.
/// The bytes the frames after it point at stay where they are.
fn silenced(d: &[u8]) -> Option<Vec<u8>> {
    let at = Layout::of(d)?;
    let mut out = d.to_vec();
    out[at.side..at.main].fill(0);
    sum_again(&mut out, &at);
    Some(out)
}

/// The last [`REACH`] bytes of sound in the frames gone by.
#[derive(Default)]
pub(crate) struct Tail(Vec<u8>);

impl Tail {
    /// What `d` points at in the frames gone by; bytes in front of the first
    /// of them as ones. `None` where it points at nothing.
    pub(crate) fn owed(&self, d: &[u8]) -> Option<Vec<u8>> {
        let back = Layout::of(d)?.back;
        let had = back.min(self.0.len());
        let mut owed = vec![0xFF; back - had];
        owed.extend_from_slice(&self.0[self.0.len() - had..]);
        (back > 0).then_some(owed)
    }

    /// `d` goes by. One that is no frame leaves nothing to point at.
    pub(crate) fn take(&mut self, d: &[u8]) {
        let Some(at) = Layout::of(d) else { return self.0.clear() };
        self.0.extend_from_slice(d.get(at.main..).unwrap_or(&[]));
        self.0.drain(..self.0.len().saturating_sub(REACH));
    }
}

/// An MP3 track being written, the last frame of it kept back.
#[derive(Default)]
pub(crate) struct Seams {
    /// What is written, `held` included.
    tail: Tail,
    /// What was written before `held`.
    before: Tail,
    held: Option<ff::Packet>,
    /// What the next frame points at in the recording it is copied from.
    owed: Option<Vec<u8>>,
    /// `held` at a lower rate, and the next frame's.
    lean: Option<Vec<u8>>,
    next_lean: Option<Vec<u8>>,
}

impl Seams {
    /// What is known of the next frame to be written. One copied: the bytes
    /// it points at in its recording. One written here: the same frame at a
    /// lower rate, which has room behind it for those of the one after.
    pub(crate) fn next_is(&mut self, owed: Option<&Vec<u8>>, lean: Option<&Vec<u8>>) {
        self.owed = owed.cloned();
        self.next_lean = lean.cloned();
    }

    /// `packet` is to be written: the frame before it, to be written now.
    pub(crate) fn pass(&mut self, mut packet: ff::Packet) -> Option<ff::Packet> {
        if let Some(owed) = self.owed.take().filter(|owed| !self.tail.0.ends_with(owed)) {
            if let Some(held) = self.held.take() {
                let lean = self.lean.take();
                let with = held.data().and_then(|d| with_owed(d, &owed));
                match with.or_else(|| with_owed(&lean?, &owed)) {
                    Some(with) => {
                        self.tail = Tail(self.before.0.clone());
                        self.tail.take(&with);
                        self.held = Some(like(&held, &with));
                    }
                    // No room at the highest rate there is: the frame that
                    // points there would play whatever it found.
                    None => {
                        if let Some(quiet) = packet.data().and_then(silenced) {
                            packet = like(&packet, &quiet);
                        }
                        self.held = Some(held);
                    }
                }
            }
        }
        self.lean = self.next_lean.take();
        self.before = Tail(self.tail.0.clone());
        self.tail.take(packet.data().unwrap_or(&[]));
        self.held.replace(packet)
    }

    /// The last frame, nothing coming after it.
    pub(crate) fn last(&mut self) -> Option<ff::Packet> {
        self.held.take()
    }
}

/// `data` in `packet`'s place.
fn like(packet: &ff::Packet, data: &[u8]) -> ff::Packet {
    let mut out = ff::Packet::copy(data);
    out.set_flags(packet.flags());
    out.set_stream(packet.stream());
    out.set_pts(packet.pts());
    out.set_dts(packet.dts());
    out.set_duration(packet.duration());
    out.set_position(packet.position());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 48 kHz stereo frame at 64 kb/s (192 bytes, 156 of them for sound)
    /// pointing `back` bytes back and holding `used` bytes of sound.
    fn frame(back: usize, used: usize, fill: u8) -> Vec<u8> {
        let mut d = vec![fill; 192];
        d[..36].fill(0);
        d[..4].copy_from_slice(&[0xFF, 0xFB, 0x54, 0x44]);
        let mut put = |at: usize, n: usize, v: usize| {
            for i in 0..n {
                d[4 + (at + i) / 8] |= ((v >> (n - 1 - i) & 1) as u8) << (7 - (at + i) % 8);
            }
        };
        put(0, 9, back);
        let mut left = used * 8;
        for part in 0..4 {
            let n = left.min(4095);
            put(20 + part * 59, 12, n);
            left -= n;
        }
        d
    }

    fn through(seams: &mut Seams, d: &[u8], owed: Option<Vec<u8>>) -> Option<Vec<u8>> {
        seams.next_is(owed.as_ref(), None);
        seams.pass(ff::Packet::copy(d)).map(|p| p.data().unwrap().to_vec())
    }

    #[test]
    fn a_copied_frame_finds_its_own_bytes() {
        let source: Vec<Vec<u8>> = (1..8).map(|n| frame(if n < 4 { 0 } else { 400 }, 150, n)).collect();
        let mut gone = Tail::default();
        source[..5].iter().for_each(|f| gone.take(f));
        let owed = gone.owed(&source[5]).unwrap();
        assert_eq!(owed.len(), 400);
        let ours = frame(0, 100, 0x77);
        let mut seams = Seams::default();
        assert_eq!(through(&mut seams, &ours, None), None);
        let laid = through(&mut seams, &source[5], Some(owed.clone())).unwrap();
        assert!(laid.ends_with(&owed));
        assert_eq!(laid[4..136], ours[4..136], "our own sound is as it was");
        assert!(laid[136..laid.len() - 400].iter().all(|&b| b == 0xFF));
        // 36 + 100 + 400 bytes: 192 kb/s, whose frames are 576.
        assert_eq!((laid.len(), laid[2] >> 4), (576, 11));
        assert_eq!(Layout::of(&laid).unwrap().ends(), 136);
        // The next is the recording's own, after its own: nothing to lay.
        gone.take(&source[5]);
        let next = gone.owed(&source[6]);
        assert_eq!(through(&mut seams, &source[6], next).unwrap(), source[5]);
        assert_eq!(seams.last().unwrap().data().unwrap(), source[6]);
    }

    #[test]
    fn frames_that_follow_each_other_go_as_they_came() {
        let (mut gone, mut seams, mut out) = (Tail::default(), Seams::default(), Vec::new());
        let source: Vec<Vec<u8>> = (0..9u8).map(|n| frame(usize::from(n) * 50, 150, n)).collect();
        for f in &source {
            let owed = gone.owed(f);
            gone.take(f);
            out.extend(through(&mut seams, f, owed));
        }
        out.extend(seams.last().map(|p| p.data().unwrap().to_vec()));
        assert_eq!(out, source);
    }

    #[test]
    fn a_frame_with_no_room_before_it_is_silent() {
        let full = frame(0, 156, 0x77);
        let mut huge = full.clone();
        huge.resize(960, 0x77);
        huge[2] = 0xE4;
        // 36 bytes and 1500 of sound cannot take 511 more at any rate.
        let d = frame(0, 1500, 0x77);
        huge[4..36].copy_from_slice(&d[4..36]);
        let mut seams = Seams::default();
        through(&mut seams, &huge, None);
        let copied = frame(511, 150, 3);
        assert_eq!(through(&mut seams, &copied, Some(vec![9; 511])).unwrap(), huge);
        let quiet = seams.last().unwrap().data().unwrap().to_vec();
        assert_eq!(Layout::of(&quiet).unwrap().used, 0);
        assert_eq!((&quiet[..4], &quiet[36..]), (&copied[..4], &copied[36..]));
        // Unless the frame before it was written here, and at a rate that
        // leaves the room too.
        assert_eq!((lean_rate(&huge), lean_rate(&full)), (Some(128_000), None));
        let mut seams = Seams::default();
        seams.next_is(None, Some(&full));
        assert!(seams.pass(ff::Packet::copy(&huge)).is_none());
        let laid = through(&mut seams, &copied, Some(vec![9; 511])).unwrap();
        assert_eq!(laid[4..192], full[4..192]);
        assert!(laid.ends_with(&[9; 511]));
        assert_eq!(seams.last().unwrap().data().unwrap(), copied);
    }

    #[test]
    fn a_checksum_is_put_right() {
        let mut d = frame(0, 100, 0x77);
        d[1] = 0xFA;
        d.splice(4..4, [0, 0]);
        d.truncate(192);
        let at = Layout::of(&d).unwrap();
        assert_eq!((at.side, at.main), (6, 38));
        let with = with_owed(&d, &[5; 300]).unwrap();
        let mut again = with.clone();
        sum_again(&mut again, &at);
        assert_eq!(with, again);
        assert_ne!(with[4..6], [0, 0]);
    }
}
