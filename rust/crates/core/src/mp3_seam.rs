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

/// How much sound in front of a range its decoder has to be given so that the
/// range's first frames find what they point back at, in seconds: nothing for
/// a codec that keeps nothing there. On top of the one frame every codec's
/// overlap needs.
///
/// [`REACH`] bytes of the smallest frames there are. At 32 kb/s and 48 kHz,
/// stereo, 60 of a frame's 96 bytes hold sound: 9 frames, 0.21 s. At 8 kb/s
/// and 24 kHz it is 3 of 24, and 255 bytes are 85 frames: a VBR track's pause.
pub(crate) fn run_in(codec: &str, rate: u32) -> f64 {
    match (codec, rate) {
        ("mp3", 32_000..) => 0.22,
        ("mp3", _) => 2.05,
        _ => 0.0,
    }
}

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

/// `d`, a frame written here, saying of itself what the recording's frame with
/// `theirs` for its fourth byte says: copyright, original, emphasis, and how
/// its two channels are coded.
///
/// **FFmpeg drops a bare .mp3's first frame where those bits are not the
/// second's**, and the ones after it then miss their bytes: up to 78 ms gone
/// from the head of a file. Our encoder says "original" and joint stereo.
///
/// The coding only where it is as true of the frame: one of two plain
/// channels is, as joint stereo that joins nothing and as dual channel alike.
pub(crate) fn says_as(d: &mut [u8], theirs: u8) {
    let Some(at) = Layout::of(d) else { return };
    let mode = if d[3] >> 6 == 0 && theirs >> 6 != 3 { theirs & 0xC0 } else { d[3] & 0xF0 };
    d[3] = mode | theirs & 0x0F;
    sum_again(d, &at);
}

/// Whether `theirs`, the fourth byte of a frame, says joint stereo.
pub(crate) fn joint(theirs: u8) -> bool {
    theirs >> 6 == 1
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

    /// How many of the bytes `d` points at are from before the first here.
    pub(crate) fn lacks(&self, d: &[u8]) -> usize {
        Layout::of(d).map_or(0, |at| at.back.saturating_sub(self.0.len()))
    }

    /// Whether a frame that is owed `owed` finds it here. **Or as much of it
    /// as there ever was**: a recording split off another without
    /// re-encoding opens on frames that point in front of its first one, and
    /// a cut from its head has all the recording has. The ones standing for
    /// the rest were laid in that first frame, which is no seam's.
    fn has(&self, owed: &[u8]) -> bool {
        match owed.len().checked_sub(self.0.len()) {
            Some(more) if more > 0 => owed.ends_with(&self.0) && owed[..more].iter().all(|&b| b == 0xFF),
            _ => self.0.ends_with(owed),
        }
    }

    /// `d` goes by. One that is no frame leaves nothing to point at.
    pub(crate) fn take(&mut self, d: &[u8]) {
        let Some(at) = Layout::of(d) else { return self.0.clear() };
        self.0.extend_from_slice(d.get(at.main..).unwrap_or(&[]));
        self.0.drain(..self.0.len().saturating_sub(REACH));
    }
}

/// What a frame copied from the recording points back at there.
#[derive(Clone)]
struct Owed {
    /// The frame's own bytes, summed.
    of: u64,
    /// `None` where it points at nothing.
    bytes: Option<std::sync::Arc<Vec<u8>>>,
    /// How many of them, the first ones, were not found.
    lost: usize,
    /// Whether that is all there is: read from the recording's first frame.
    all: bool,
    /// The frame written again, which points at nothing: for where those
    /// bytes have nowhere to go. See [`Owing::instead`].
    instead: Option<std::sync::Arc<Afresh>>,
}

/// A frame written here: its bytes, and the same at a lower rate, which has
/// room behind it for those of the one after.
type Afresh = (Vec<u8>, Option<Vec<u8>>);

/// What the frames around a track's seams point back at, by the source
/// packet's `pts` -- **and by the frame itself**: two reads of an MPEG program
/// stream begun at different places can stamp one frame a frame apart, and
/// by the stamp alone six frames in a row were given what the frame beside
/// each of them points at.
#[derive(Default)]
pub struct Owing {
    at: std::collections::BTreeMap<i64, Vec<Owed>>,
    /// How far apart the two stamps can be, in ticks.
    slack: i64,
}

/// What [`Owing`] has about one stamp, the nearest first.
pub(crate) struct Near(Vec<Owed>);

pub(crate) fn summed(d: &[u8]) -> u64 {
    use std::hash::Hasher;
    let mut sum = std::collections::hash_map::DefaultHasher::new();
    sum.write(d);
    sum.finish()
}

impl Owing {
    /// The frame `d` stamped `pts`, after `gone`, which is `all` there is in
    /// front of it or the end of that; a frame is `step` ticks.
    pub(crate) fn add(&mut self, pts: i64, d: &[u8], gone: &Tail, all: bool, step: f64) {
        self.slack = self.slack.max((step * 2.5) as i64);
        self.at.entry(pts).or_default().push(Owed {
            of: summed(d),
            bytes: gone.owed(d).map(std::sync::Arc::new),
            lost: gone.lacks(d),
            all,
            instead: None,
        });
    }

    /// The frame summed `of`, stamped about `pts`, written again as `afresh`.
    ///
    /// **At 160 kb/s and up a copied frame can leave no room behind its
    /// sound at any rate**, and a range that opens right on a sound frame has
    /// nothing written again at its head: where the range before ended on one
    /// too (25 pictures a second and 48 kHz: one seam in nine), its first
    /// frame was silent, 24 ms of it, in the middle of the sound.
    pub(crate) fn instead(&mut self, pts: i64, of: u64, afresh: (Vec<u8>, Option<Vec<u8>>)) {
        let afresh = std::sync::Arc::new(afresh);
        let near = self.at.range_mut(pts.saturating_sub(self.slack)..=pts.saturating_add(self.slack));
        for one in near.flat_map(|(_, all)| all.iter_mut()).filter(|one| one.of == of) {
            one.instead = Some(afresh.clone());
        }
    }

    fn around(&self, pts: i64) -> Vec<(i64, &Owed)> {
        let mut near: Vec<_> = self
            .at
            .range(pts.saturating_sub(self.slack)..=pts.saturating_add(self.slack))
            .flat_map(|(&at, all)| all.iter().map(move |one| (at.abs_diff(pts) as i64, one)))
            .collect();
        near.sort_by_key(|&(off, _)| off);
        near
    }

    pub(crate) fn get(&self, pts: &i64) -> Option<Near> {
        let near = self.around(*pts);
        (!near.is_empty()).then(|| Near(near.into_iter().map(|(_, one)| one.clone()).collect()))
    }

    /// Whether the frame stamped `pts` points at bytes the recording has.
    pub(crate) fn points_back(&self, pts: i64) -> bool {
        self.around(pts).first().is_some_and(|(_, one)| one.lost == 0 && one.bytes.is_some())
    }
}

impl Near {
    /// What `d` itself points at.
    fn of(&self, d: &[u8]) -> Option<&Owed> {
        let sum = summed(d);
        self.0.iter().find(|one| one.of == sum)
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
    owed: Option<Near>,
    /// `held` at a lower rate, and the next frame's.
    lean: Option<Vec<u8>>,
    next_lean: Option<Vec<u8>>,
    /// Where the last frame written can be one of ours: how many bytes it has
    /// behind its sound.
    room: Option<usize>,
    /// Past a seam nobody told of, how many bytes of the recording's sound
    /// have been written since. See [`Seams::untold`].
    since: Option<usize>,
}

impl Seams {
    /// What is known of the next frame to be written. One copied: the bytes
    /// it points at in its recording. One written here: the same frame at a
    /// lower rate, which has room behind it for those of the one after.
    pub(crate) fn next_is(&mut self, owed: Option<Near>, lean: Option<&Vec<u8>>) {
        self.owed = owed;
        self.next_lean = lean.cloned();
    }

    /// `packet` is to be written: the frame before it, to be written now.
    pub(crate) fn pass(&mut self, mut packet: ff::Packet) -> Option<ff::Packet> {
        let owed = self.owed.take().and_then(|near| near.of(packet.data()?).cloned());
        if owed.is_some() {
            self.since = None;
        } else if self.untold(packet.data().unwrap_or(&[])) {
            packet = quieted(packet);
        }
        let lost = owed.as_ref().filter(|o| !o.all).map_or(0, |o| o.lost);
        let instead = owed.as_ref().and_then(|o| o.instead.clone());
        let owed = owed.and_then(|o| o.bytes).filter(|owed| !self.tail.has(owed));
        // **Not all of it found**, the first frame after a long dropout: left
        // where the frames it did follow stand in front of it here too, and
        // silent anywhere else.
        if let Some(owed) = owed.as_ref().filter(|_| lost > 0) {
            if lost >= owed.len() || !self.tail.0.ends_with(&owed[lost..]) {
                packet = quieted(packet);
            }
        } else if let Some(owed) = owed {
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
                        packet = self.standing_in(packet, instead);
                        self.held = Some(held);
                    }
                }
            } else if !self.tail.0.is_empty() || instead.is_some() {
                // Nor where the frame before it is written already, let go
                // at a pause in the sound (see [`Seams::last`]), or where the
                // file opens on it.
                packet = self.standing_in(packet, instead);
            }
        }
        self.lean = self.next_lean.take();
        self.before = Tail(self.tail.0.clone());
        self.tail.take(packet.data().unwrap_or(&[]));
        self.room = packet.data().and_then(room_of_ours);
        self.held.replace(packet)
    }

    /// Whether `d`, a frame of which nothing is known, reads what is no
    /// recording's.
    ///
    /// **Frames are copied after one of ours elsewhere than where a range
    /// opens**: the sound of a slide show in an `.avi` can run on past where
    /// its range was thought to end, and the frame written again there stands
    /// in the middle of it. The next one played the sound in that as its own,
    /// at six times full scale. No frame points into the sound of the one in
    /// front of it, so one that would is behind such a seam; and so is each
    /// after it that points back past what was written since.
    fn untold(&mut self, d: &[u8]) -> bool {
        let Some(at) = Layout::of(d) else { return false };
        if self.room.is_some_and(|room| at.back > room) {
            self.since = Some(0);
        }
        let Some(since) = self.since else { return false };
        let now = since + (d.len() - at.main);
        self.since = (now < REACH).then_some(now);
        at.back > since
    }

    /// What goes in the place of `packet`, whose bytes have nowhere to go: the
    /// frame written again, or silence where there is none.
    fn standing_in(&mut self, packet: ff::Packet, instead: Option<std::sync::Arc<Afresh>>) -> ff::Packet {
        let Some(afresh) = instead else { return quieted(packet) };
        self.next_lean = afresh.1.clone();
        like(&packet, &afresh.0)
    }

    /// The last frame, nothing coming after it, or not for a while.
    pub(crate) fn last(&mut self) -> Option<ff::Packet> {
        self.held.take()
    }
}

/// How many bytes a frame has behind its sound, where it can be one of ours:
/// it points at nothing, and there is nothing in them.
fn room_of_ours(d: &[u8]) -> Option<usize> {
    let at = Layout::of(d).filter(|at| at.back == 0)?;
    d.get(at.ends()..).filter(|rest| rest.iter().all(|&b| b == 0xFF)).map(<[u8]>::len)
}

/// `packet` [`silenced`], where it is a frame.
fn quieted(packet: ff::Packet) -> ff::Packet {
    match packet.data().and_then(silenced) {
        Some(quiet) => like(&packet, &quiet),
        None => packet,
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
        let bytes = owed.map(std::sync::Arc::new);
        seams.next_is(Some(Near(vec![Owed { of: summed(d), bytes, lost: 0, all: true, instead: None }])), None);
        seams.pass(ff::Packet::copy(d)).map(|p| p.data().unwrap().to_vec())
    }

    /// The range's own run-in holds all a frame can point back over, at every
    /// rate a header states, of the smallest frames there are.
    #[test]
    fn a_range_is_run_into_from_as_far_as_a_frame_points_back() {
        for (rates, reach, samples, per_kbit, least) in [
            ([48_000, 44_100, 32_000], 511, 1152, 144_000, 32),
            ([24_000, 22_050, 16_000], 255, 576, 72_000, 8),
            ([12_000, 11_025, 8_000], 255, 576, 72_000, 8),
        ] {
            for rate in rates {
                for side in if reach == 511 { [17, 32] } else { [9, 17] } {
                    let holds = per_kbit * least / rate - 4 - side;
                    let frames = f64::from((reach + holds - 1) / holds);
                    let back = frames * f64::from(samples) / f64::from(rate);
                    assert!(back <= super::run_in("mp3", rate as u32), "{rate} Hz, {side}: {back} s");
                }
            }
        }
        for other in ["mp2", "mp1", "aac", "ac3", "opus", "vorbis", "flac"] {
            assert_eq!(super::run_in(other, 48_000), 0.0);
        }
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

    /// A recording split off another opens on frames pointing in front of its
    /// first: cut from its head they go as they came, and after a seam what
    /// it never had is ones.
    #[test]
    fn a_recording_that_opens_mid_way_goes_as_it_came() {
        let source: Vec<Vec<u8>> = (1..8).map(|n| frame(450, 150, n)).collect();
        for joined in [false, true] {
            let (mut gone, mut seams, mut out) = (Tail::default(), Seams::default(), Vec::new());
            if joined {
                through(&mut seams, &frame(0, 100, 0x77), None);
            }
            for f in &source {
                let owed = gone.owed(f);
                gone.take(f);
                out.extend(through(&mut seams, f, owed));
            }
            out.extend(seams.last().map(|p| p.data().unwrap().to_vec()));
            assert_eq!(out[usize::from(joined)..], source);
            assert!(!joined || out[0].ends_with(&[0xFF; 450]));
        }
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
        // Or itself written again, where it has been: with room behind it for
        // what the one after points at.
        let (afresh, next) = (frame(0, 156, 5), frame(400, 150, 4));
        let mut owing = Owing::default();
        let mut gone = Tail::default();
        [frame(0, 156, 8), frame(0, 156, 9), frame(0, 156, 8), frame(0, 156, 9)].iter().for_each(|f| gone.take(f));
        owing.add(0, &copied, &gone, false, 24.0);
        owing.instead(3, summed(&next), (vec![], None));
        owing.instead(3, summed(&copied), (huge.clone(), Some(afresh.clone())));
        let mut seams = Seams::default();
        through(&mut seams, &huge, None);
        seams.next_is(owing.get(&0), None);
        assert_eq!(seams.pass(ff::Packet::copy(&copied)).unwrap().data().unwrap(), huge);
        let laid = through(&mut seams, &next, Some(vec![9; 400])).unwrap();
        assert_eq!(laid[4..192], afresh[4..192]);
        assert!(laid.ends_with(&[9; 400]));
        assert_eq!(seams.last().unwrap().data().unwrap(), next);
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
    fn a_frame_after_a_pause_does_not_play_what_was_before_it() {
        let mut seams = Seams::default();
        // The file's first frame points at nothing there is.
        assert!(through(&mut seams, &frame(300, 100, 1), Some(vec![9; 300])).is_none());
        assert_eq!(seams.last().unwrap().data().unwrap(), frame(300, 100, 1));
        let (copied, next) = (frame(400, 150, 3), frame(406, 150, 4));
        let owed: Vec<u8> = (0..400).map(|n| (n % 251) as u8).collect();
        assert!(through(&mut seams, &copied, Some(owed.clone())).is_none());
        // Silent, and the one after it finds its own bytes behind it.
        let after = [&owed[..], &copied[36..]].concat();
        let after = after[after.len() - 406..].to_vec();
        let quiet = through(&mut seams, &next, Some(after.clone())).unwrap();
        assert_eq!(Layout::of(&quiet).unwrap().used, 0);
        assert!(quiet.ends_with(&after));
        assert_eq!(seams.last().unwrap().data().unwrap(), next);
    }

    /// Where no range opens: what reaches into the sound of ours is silent, and
    /// no more than that.
    #[test]
    fn a_frame_after_an_untold_seam_does_not_play_ours() {
        let mut ours = frame(0, 100, 0x77);
        ours[136..].fill(0xFF);
        let mut silence = frame(0, 0, 0xFF);
        silence.resize(576, 0xFF);
        silence[2] = 0xB4;
        for (before, quiet) in [(&ours, [true, true, false]), (&silence, [false; 3]), (&frame(0, 156, 9), [true, true, false])] {
            let mut seams = Seams::default();
            seams.next_is(None, None);
            assert!(seams.pass(ff::Packet::copy(before)).is_none());
            let copied = [frame(300, 156, 1), frame(300, 156, 2), frame(300, 156, 3)];
            let mut out = Vec::new();
            for f in &copied {
                seams.next_is(None, None);
                out.extend(seams.pass(ff::Packet::copy(f)).map(|p| p.data().unwrap().to_vec()));
            }
            out.extend(seams.last().map(|p| p.data().unwrap().to_vec()));
            assert_eq!(&out[0], before);
            for ((got, came), quiet) in out[1..].iter().zip(&copied).zip(quiet) {
                assert_eq!(got == came, !quiet);
                assert_eq!(Layout::of(got).unwrap().used == 0, quiet);
            }
        }
    }

    /// A program stream's frame read again with the stamp of the one beside it.
    #[test]
    fn a_frame_is_known_by_its_bytes() {
        let source: Vec<Vec<u8>> = (0..9u8).map(|n| frame(usize::from(n) * 20, 150, n)).collect();
        let (mut owing, mut gone) = (Owing::default(), Tail::default());
        let mut right = Vec::new();
        for (n, f) in (0i64..).zip(&source) {
            owing.add(1000 + n * 24, f, &gone, true, 24.0);
            right.push(gone.owed(f));
            gone.take(f);
        }
        for off in [-24, 0, 25] {
            for n in 2..7 {
                let near = owing.get(&(1000 + n * 24 + off)).unwrap();
                let found = near.of(&source[n as usize]).unwrap().bytes.as_deref();
                assert_eq!(found, right[n as usize].as_ref());
            }
        }
        assert!(owing.get(&1000).unwrap().of(&source[8]).is_none(), "too far off to be the same");
        assert!(owing.get(&2000).is_none());
        assert!(owing.points_back(1024) && !owing.points_back(1000));
    }

    /// The first frame after a dropout longer than was read back over.
    #[test]
    fn a_frame_whose_bytes_were_not_found_is_silent() {
        let (before, after) = (frame(0, 156, 1), frame(400, 150, 3));
        let mut gone = Tail::default();
        gone.take(&before);
        assert_eq!(gone.lacks(&after), 400 - 156);
        let cut = |last: &[u8], all: bool| {
            let mut owing = Owing::default();
            owing.add(0, &after, &gone, all, 24.0);
            assert!(!owing.points_back(0));
            let mut seams = Seams::default();
            through(&mut seams, last, None);
            seams.next_is(owing.get(&0), None);
            let held = seams.pass(ff::Packet::copy(&after)).unwrap().data().unwrap().to_vec();
            (held, seams.last().unwrap().data().unwrap().to_vec())
        };
        let other = frame(0, 100, 0x77);
        let (held, quiet) = cut(&other, false);
        assert_eq!((held, Layout::of(&quiet).unwrap().used), (other.clone(), 0));
        // As it came where the frames before it are those of the recording.
        assert_eq!(cut(&before, false), (before.clone(), after.clone()));
        // And the head of a recording, which has no more.
        assert_eq!(cut(&other, true).1, after);
    }

    #[test]
    fn a_frame_of_ours_says_what_the_recordings_do() {
        let said = |mode: u8, theirs: u8| {
            let mut d = frame(0, 100, 0x77);
            d[1] = 0xFA;
            d.splice(4..4, [0, 0]);
            d.truncate(192);
            d[3] = mode;
            let sound = d[6..].to_vec();
            says_as(&mut d, theirs);
            assert_eq!(d[6..], sound);
            let mut again = d.clone();
            let at = Layout::of(&d).unwrap();
            sum_again(&mut again, &at);
            assert_eq!(d, again);
            d[3]
        };
        // Ours plain, as a plain, a joint and a dual channel recording's.
        assert_eq!((said(0x04, 0x00), said(0x04, 0x68), said(0x04, 0x8D)), (0x00, 0x48, 0x8D));
        // Ours joined is that whatever theirs is, and mono is mono.
        assert_eq!((said(0x64, 0x00), said(0xC4, 0xC8), said(0x04, 0xC8)), (0x60, 0xC8, 0x08));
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
