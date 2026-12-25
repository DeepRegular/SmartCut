//! The arrival times of a `.m2ts` written on its own.
//!
//! A `.m2ts` is a transport stream with four bytes in front of every packet,
//! and the low thirty bits of those four are when the packet arrived, on the
//! same 27 MHz clock as the stream's clock references. Asked for one,
//! libavformat writes that field from a rate it was never told, and what
//! comes out steps *backwards* on most packets: cut from a broadcast, 776511
//! of 779470 packets, by up to 14 seconds. A player or an editor that
//! meters the stream by its arrival times is fed it out of order.
//!
//! A clip in a disc's folder never kept those times: [`crate::bdav::stamp`]
//! writes every one again at the rate a disc is recorded at, and moves the
//! clock references onto it. So this is for the other `.m2ts`, the one
//! written on its own, and it does less: the clock references and every
//! 188-byte packet stay as they were, and only the four bytes in front
//! change. A packet carrying a clock reference arrives at that reference;
//! the packets between two references are spread evenly across the time
//! between them; the packets before the first and after the last carry on
//! at the rate of the nearest pair. The two copy-permission bits above the
//! time are kept. Between two references far apart -- the pictures stopped
//! and the sound went on -- each packet goes by the time it is due instead:
//! see [`pace`].
//!
//! A stream with no clock reference, or whose references step backwards,
//! has nothing to stamp from. It is left as it was, with a note, rather than
//! failing a cut that is otherwise written.

use anyhow::{Context, Result};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

const SOURCE_PACKET: usize = 192;
const ATS_MASK: u32 = 0x3FFF_FFFF;
/// The clock reference's whole range in 27 MHz ticks: 33 bits of 90 kHz.
const PCR_WRAP: u64 = (1u64 << 33) * 300;

/// References further apart than this are not spread evenly between: see
/// [`pace`]. The widest an ordinary broadcast's cut has is under a fifth of a
/// second, round a large picture.
pub(crate) const FAR_APART: i64 = 27_000_000 / 4;

/// How long before it is due a unit paced by [`pace`] begins to arrive, and
/// the longest it is spread over: about what the muxer gives sound.
const AHEAD: i64 = 27_000_000 * 3 / 10;
const SPREAD: i64 = 27_000_000 / 10;

/// The step [`pace`] keeps to in a `.m2ts` on its own, where the stream
/// leaves room for it: the rate a disc is written at (`bdav::NOMINAL_STEP`).
const STEP: i64 = 1571;

/// Where the packets between two references far apart arrive, by when what
/// they carry is due.
///
/// Where a broadcast's pictures drop out and its sound goes on, or a picture
/// is held, there is no reference until the next picture: what lies between
/// is the last picture and then seconds of sound. Spread evenly, a picture of
/// a thousand packets took most of the gap for itself, and it and the sound
/// behind it arrived up to 1.2 s after they were to be shown. So each PES
/// packet (`units`: the packet it begins in, and when it is due) begins
/// [`AHEAD`] of its time (sooner where it is too large for that) and is
/// through within [`SPREAD`], or as soon after as a packet a `step` lets it.
///
/// `from` is the reference the gap opens on and `to` the one it ends on, as
/// `(packet, time)`, or `None` with the stream's last packet in `last` where
/// none does. The room between them is at least a step a packet. What comes
/// back is `(packet, time)` in order, each a whole number of steps before
/// `to`; the packets between two of them are the caller's to spread.
pub(crate) fn pace(
    from: (i64, i64),
    to: Option<(i64, i64)>,
    last: i64,
    units: &[(i64, i64)],
    step: i64,
) -> Vec<(i64, i64)> {
    let mut out: Vec<(i64, i64)> = Vec::with_capacity(units.len() * 2 + 1);
    let (mut p, mut t) = from;
    let end = to.map_or(last, |(packet, _)| packet - 1);
    let mut put = |q: i64, want: i64| {
        let mut at = want.max(t + (q - p) * step);
        if let Some((packet, when)) = to {
            at = at.min(when - (packet - q) * step);
            at = when - (when - at) / step * step;
        }
        out.push((q, at));
        (p, t) = (q, at);
        at
    };
    // What stands in front of a unit due sooner than itself -- the last
    // pictures of a stream, before the last sound the muxer let go -- makes
    // way for it, by no more than another `AHEAD`.
    let mut soonest = i64::MAX;
    let mut dues: Vec<i64> = units.iter().rev().map(|&(_, due)| {
        soonest = soonest.min(due);
        soonest.max(due - AHEAD)
    }).collect();
    dues.reverse();
    // A picture too large to be through in time from there begins sooner.
    let ahead = |k: usize| {
        let after = units.get(k + 1).map_or(end + 1, |u| u.0);
        AHEAD.max((after - units[k].0) * step + SPREAD)
    };
    let mut began = from;
    // Nor is one that could only begin late spread out any further.
    let mut hurry = i64::MAX;
    for k in 0..=units.len() {
        let next = units.get(k).zip(dues.get(k)).map(|(u, &due)| (u.0, due));
        let through = next.map_or(end, |(packet, _)| packet - 1);
        if through > began.0 {
            let by = next.map_or(i64::MAX, |(_, due)| due - ahead(k));
            put(through, by.min(began.1 + SPREAD).min(hurry));
        }
        if let Some((packet, due)) = next {
            began = (packet, put(packet, due - ahead(k)));
            hurry = due - SPREAD;
        }
    }
    // The field these go in turns over every 40 s: a still held for a minute
    // with nothing behind it would leave a silence a reader takes for a
    // shorter one. Spread evenly, as any other stretch, it does not.
    let mut at = from.1;
    let still = out.iter().map(|&(_, t)| t).chain(to.map(|(_, t)| t)).any(|t| {
        t - std::mem::replace(&mut at, t) > i64::from(ATS_MASK / 2)
    });
    if still { Vec::new() } else { out }
}

/// When a time stamp of a PES packet (90 kHz, 33 bits) falls on the clock
/// `near` is a reading of, wraps taken out: the turn of it nearest to that.
pub(crate) fn due(stamp: u64, near: i64) -> i64 {
    let wrap = PCR_WRAP as i64;
    let ahead = (stamp as i64 * 300 - near).rem_euclid(wrap);
    near + if ahead > wrap / 2 { ahead - wrap } else { ahead }
}

/// The time the PES packet a transport packet begins is due at: when it is
/// decoded, or shown where it says no more.
pub(crate) fn pes_due(p: &[u8]) -> Option<u64> {
    if p[1] & 0x40 == 0 {
        return None;
    }
    let payload = match (p[3] >> 4) & 0x03 {
        1 => p.get(4..)?,
        3 => p.get(5 + *p.get(4)? as usize..)?,
        _ => return None,
    };
    // The kinds with a header that can hold a time: not padding, nor the
    // private stream that has none.
    if payload.get(..3)? != [0, 0, 1] || !matches!(payload.get(3)?, 0xBD | 0xC0..=0xEF | 0xFD) {
        return None;
    }
    let b = match payload.get(7)? >> 6 {
        2 => payload.get(9..14)?,
        3 => payload.get(14..19)?,
        _ => return None,
    };
    Some(
        (u64::from(b[0] >> 1) & 0x07) << 30
            | u64::from(b[1]) << 22
            | u64::from(b[2] >> 1) << 15
            | u64::from(b[3]) << 7
            | u64::from(b[4] >> 1),
    )
}

/// Whether the file a run has just written to `path` is a `.m2ts` written on
/// its own, whose arrival times are this module's to write again.
///
/// `disc_clip` is the run's own answer: whether it is writing a clip into a
/// disc's folder (`--bdav`, or a disc made from the window), whose times
/// [`crate::bdav::stamp`] writes afterwards. Asked of the run and not of the
/// name: a `.m2ts` typed by hand as `-o x/BDAV/STREAM/00001.m2ts` is not a
/// disc's clip -- nothing stamps it, and nothing lists it in a disc's index
/// -- and it was left with the times that step backwards.
///
/// By the name's ending, as libavformat decides to write the four bytes at
/// all: a file called just `.m2ts` has no extension to `Path`, and was
/// written with them and left with the times that step backwards.
pub fn standalone(path: &str, disc_clip: bool) -> bool {
    !disc_clip
        && Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.to_ascii_lowercase().ends_with(".m2ts"))
}

/// Write the arrival times of a finished standalone `.m2ts` again, from its
/// own clock references. See the module's own account.
///
/// Where the stream has nothing to stamp from, leaves it alone and answers
/// why. An error is a file that could not be read or written.
pub fn restamp(path: &str) -> Result<Option<String>> {
    restamp_reporting(path, None)
}

/// [`restamp`], saying how far through it is as a share of the whole pass.
///
/// The pass reads the file twice and writes it once -- the clock references
/// first, then each packet's four bytes -- so on a large `.m2ts` it is a
/// stretch of the run as long as the tables' pass, and a bar that stood
/// still through it looked like a run that had stopped. The first read is
/// counted as a third of it and the read and write after as the rest.
pub fn restamp_reporting(path: &str, report: Option<&(dyn Fn(f64) + Sync)>) -> Result<Option<String>> {
    let say = |f: f64| {
        if let Some(report) = report {
            report(f.clamp(0.0, 1.0));
        }
    };
    say(0.0);
    let anchors = match plan(path, &|f| say(f / 3.0))? {
        Ok(anchors) => anchors,
        Err(why) => {
            say(1.0);
            return Ok(Some(why.to_string()));
        }
    };
    write(path, &anchors, &|f| say((1.0 + 2.0 * f) / 3.0))?;
    say(1.0);
    Ok(None)
}

/// [`restamp`] at the end of a run, where a file that could not be stamped
/// is a note and not a failure: the file is all written by then, and a pass
/// that fails part way leaves every packet as it was.
///
/// The note is said, and put in `notes` where the caller gave one (see
/// `CutOptions::notes`): said alone it reached the terminal and the run's
/// log, and the window's row said only that the run was done.
pub(crate) fn restamp_or_say(path: &str, notes: Option<&std::sync::Mutex<Vec<String>>>) {
    restamp_or_say_reporting(path, notes, None);
}

/// [`restamp_or_say`], saying how far through it is: see
/// [`restamp_reporting`].
pub(crate) fn restamp_or_say_reporting(
    path: &str,
    notes: Option<&std::sync::Mutex<Vec<String>>>,
    report: Option<&(dyn Fn(f64) + Sync)>,
) {
    let why = match restamp_reporting(path, report) {
        Ok(None) => return,
        Ok(Some(why)) => why,
        Err(e) => format!("{e:#}"),
    };
    let line = format!("note: the arrival times in {path} were left as written: {why}");
    crate::say!("{line}");
    if let Some(notes) = notes {
        if let Ok(mut notes) = notes.lock() {
            notes.push(line);
        }
    }
}

/// Every clock reference on the stream's clock PID, as (packet, 27 MHz
/// time) with the wrap taken out, or why there is nothing to stamp from.
/// Between two far apart, and after the last where what follows it would
/// trail, with the places [`pace`] gives.
fn plan(path: &str, report: &dyn Fn(f64)) -> Result<std::result::Result<Vec<(u64, u64)>, String>> {
    let size = std::fs::metadata(path)
        .with_context(|| format!("reading {path}"))?
        .len();
    if size % SOURCE_PACKET as u64 != 0 {
        return Ok(Err("it is not a whole number of 192-byte packets".into()));
    }
    let mut src = BufReader::with_capacity(1 << 20, std::fs::File::open(path)?);
    let mut frame = [0u8; SOURCE_PACKET];
    let mut anchors: Vec<(u64, u64)> = Vec::new();
    let mut clock_pid: Option<u16> = None;
    let (mut base, mut was) = (0u64, None::<u64>);
    let packets = size / SOURCE_PACKET as u64;
    // The units begun since the last reference, and when each is due.
    let mut units: Vec<(i64, u64)> = Vec::new();
    // Whether the first and the latest stretch between references went by
    // [`pace`], and so have no even rate to carry on at.
    let (mut opens_paced, mut closes_paced) = (false, false);
    for i in 0..packets {
        // Every 4096 packets, the size of one of `write`'s blocks.
        if i % 4096 == 0 {
            report(i as f64 / packets as f64);
        }
        src.read_exact(&mut frame)
            .with_context(|| format!("reading {path}"))?;
        let p = &frame[4..];
        if p[0] != 0x47 {
            return Ok(Err(format!("packet {i} is out of sync")));
        }
        let Some(pcr) = pcr_of(p) else {
            if was.is_some() {
                units.extend(pes_due(p).map(|due| (i as i64, due)));
            }
            continue;
        };
        let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
        // One programme, one clock: the first PID that carries a reference
        // is the one the map names, and a reference on any other belongs to
        // nothing a player is timing by.
        if *clock_pid.get_or_insert(pid) != pid {
            continue;
        }
        if let Some(before) = was {
            // Forward across the wrap is the clock going on; any other step
            // back is the clock going back, and no arrival time can follow it.
            if pcr < before {
                if before - pcr > PCR_WRAP / 2 {
                    base += PCR_WRAP;
                } else {
                    return Ok(Err(format!(
                        "its clock steps back {:.3} s at packet {i}",
                        (before - pcr) as f64 / 27e6
                    )));
                }
            }
        }
        was = Some(pcr);
        let to = (i as i64, (base + pcr) as i64);
        closes_paced = false;
        if let Some(&(p, t)) = anchors.last() {
            let from = (p as i64, t as i64);
            let (room, count) = (to.1 - from.1, to.0 - from.0);
            if room > FAR_APART && count > 1 && room >= count {
                let units: Vec<_> = units.iter().map(|&(q, d)| (q, due(d, from.1))).collect();
                let step = (room / count).min(STEP);
                closes_paced = true;
                opens_paced |= anchors.len() == 1;
                anchors.extend(pace(from, Some(to), 0, &units, step).iter().map(|&(q, t)| (q as u64, t as u64)));
            }
        }
        units.clear();
        anchors.push((i, base + pcr));
    }
    // After the last reference, at the rate of the pair before it, the last
    // picture and the sound still to come took as long as that rate made
    // them: over a second, where the pair was a small picture apart.
    if let [.., (p0, t0), (p1, t1)] = anchors[..] {
        let (from, last) = ((p1 as i64, t1 as i64), packets as i64 - 1);
        let ticks = ((t1 - t0) / (p1 - p0)) as i64;
        let units: Vec<_> = units.iter().map(|&(q, d)| (q, due(d, from.1))).collect();
        // Only where one of them would be through after it is due: any other
        // end keeps the times it had.
        let late = units.iter().enumerate().any(|(k, u)| {
            let through = units.get(k + 1).map_or(last, |next| next.0 - 1);
            from.1 + (through - from.0) * ticks > u.1
        });
        // Behind a stretch that was itself paced there is no such rate: the
        // last two places in it can be a step apart, which sent a second of
        // sound at once, or the whole quiet end of it.
        if ticks > 0 && last > from.0 && (late || closes_paced) {
            let paced = pace(from, None, last, &units, ticks.min(STEP));
            anchors.extend(paced.iter().map(|&(q, t)| (q as u64, t as u64)));
        }
    }
    // Nor in front of the first reference: the tables there go a step apart,
    // as a disc's do, not as slowly as the first paced packets.
    if let (true, Some(&(packet, when))) = (opens_paced, anchors.first()) {
        if packet > 0 {
            anchors.insert(0, (0, when.wrapping_sub(packet * STEP as u64)));
        }
    }
    if anchors.is_empty() {
        return Ok(Err("it carries no clock reference".into()));
    }
    Ok(Ok(anchors))
}

/// The arrival time of packet `i`, given the anchor at or before it (`at`,
/// or the first where there is none).
fn arrival(anchors: &[(u64, u64)], at: usize, i: u64) -> u64 {
    // The pair whose rate applies: the one `i` sits between, or the nearest
    // at either end.
    let pair = match anchors.len() {
        1 => None,
        n => Some(at.min(n - 2)),
    };
    let Some(k) = pair else {
        return anchors[0].1;
    };
    let (p0, t0) = anchors[k];
    let (p1, t1) = anchors[k + 1];
    let span = p1 - p0;
    if span == 0 {
        return t0;
    }
    let ticks = i128::from(t1 as i64 - t0 as i64);
    let off = i128::from(i as i64 - p0 as i64) * ticks / i128::from(span);
    // Before the first reference this can come out below zero; the field is
    // the clock modulo 2^30, so wrapping it is the right answer there too.
    (i128::from(t0) + off).rem_euclid(1i128 << 62) as u64
}

/// Write each packet's four leading bytes again, in place.
#[allow(clippy::chunks_exact_to_as_chunks)] // `as_chunks_mut` needs Rust 1.88.
fn write(path: &str, anchors: &[(u64, u64)], report: &dyn Fn(f64)) -> Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .with_context(|| format!("opening {path} to stamp its arrival times"))?;
    let size = file.metadata()?.len();
    let mut block = vec![0u8; SOURCE_PACKET * 4096];
    let (mut offset, mut next) = (0u64, 0usize);
    while offset < size {
        report(offset as f64 / size as f64);
        let take = (size - offset).min(block.len() as u64) as usize;
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut block[..take])
            .with_context(|| format!("reading {path}"))?;
        let first = offset / SOURCE_PACKET as u64;
        for (n, frame) in block[..take].chunks_exact_mut(SOURCE_PACKET).enumerate() {
            let i = first + n as u64;
            while anchors.get(next + 1).is_some_and(|&(p, _)| p <= i) {
                next += 1;
            }
            let at = arrival(anchors, next, i) as u32 & ATS_MASK;
            let held = u32::from_be_bytes([frame[0], frame[1], frame[2], frame[3]]) & !ATS_MASK;
            frame[..4].copy_from_slice(&(held | at).to_be_bytes());
        }
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(&block[..take])
            .with_context(|| format!("writing the arrival times of {path}"))?;
        offset += take as u64;
    }
    file.flush()?;
    Ok(())
}

/// The clock reference a transport stream packet carries, in 27 MHz ticks.
fn pcr_of(p: &[u8]) -> Option<u64> {
    if (p[3] >> 4) & 0x02 == 0 || p[4] < 7 || p[5] & 0x10 == 0 {
        return None;
    }
    let base = (u64::from(p[6]) << 25)
        | (u64::from(p[7]) << 17)
        | (u64::from(p[8]) << 9)
        | (u64::from(p[9]) << 1)
        | (u64::from(p[10]) >> 7);
    let ext = (u64::from(p[10] & 0x01) << 8) | u64::from(p[11]);
    // An extension out of its range is not a clock reference.
    (ext < 300).then_some(base * 300 + ext)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(pid: u16, pcr: Option<u64>, ats: u32) -> [u8; SOURCE_PACKET] {
        let mut f = [0xFFu8; SOURCE_PACKET];
        f[..4].copy_from_slice(&ats.to_be_bytes());
        f[4..8].copy_from_slice(&[0x47, (pid >> 8) as u8 & 0x1F, pid as u8, 0x30]);
        f[8] = 183;
        f[9] = if pcr.is_some() { 0x10 } else { 0x00 };
        if let Some(t) = pcr {
            let (b, e) = (t / 300, t % 300);
            f[10..16].copy_from_slice(&[
                (b >> 25) as u8,
                (b >> 17) as u8,
                (b >> 9) as u8,
                (b >> 1) as u8,
                ((b & 1) << 7) as u8 | 0x7E | (e >> 8) as u8,
                e as u8,
            ]);
        }
        f
    }

    fn run(name: &str, frames: &[[u8; SOURCE_PACKET]]) -> Vec<u8> {
        let dir = std::env::temp_dir().join(format!("smartcut-m2ts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, frames.concat()).unwrap();
        restamp(path.to_str().unwrap()).unwrap();
        let out = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        out
    }

    fn times(out: &[u8]) -> Vec<u32> {
        out.chunks_exact(SOURCE_PACKET)
            .map(|f| u32::from_be_bytes([f[0], f[1], f[2], f[3]]) & ATS_MASK)
            .collect()
    }

    #[test]
    fn spread_between_references_and_carried_on_at_the_ends() {
        // libavformat's backward counter, with copy-permission bits set.
        let frames: Vec<_> = [None, Some(27_000), None, None, Some(30_000), None]
            .iter()
            .enumerate()
            .map(|(k, &pcr)| packet(0x100, pcr, 0xC000_0000 | (1_000_000 - k as u32 * 7)))
            .collect();
        let out = run("a.m2ts", &frames);
        assert_eq!(
            times(&out),
            vec![26_000, 27_000, 28_000, 29_000, 30_000, 31_000]
        );
        for (a, b) in frames.concat().chunks_exact(192).zip(out.chunks_exact(192)) {
            assert_eq!(a[4..], b[4..], "a transport packet changed");
            assert_eq!(a[0] & 0xC0, b[0] & 0xC0, "the copy bits changed");
        }
    }

    #[test]
    fn across_the_wraps() {
        // The clock reference wraps at 33 bits and the field at 30.
        let near = PCR_WRAP - 600;
        let frames = [
            packet(0x100, Some(near), 0),
            packet(0x100, None, 0),
            packet(0x100, Some(600), 0),
        ];
        let t = times(&run("b.m2ts", &frames));
        assert_eq!(t[0], (near as u32) & ATS_MASK);
        assert_eq!(t[1], ((near + 600) as u32) & ATS_MASK);
        assert_eq!(t[2], 600);
    }

    /// Around a stretch paced by what is due there is no even rate to carry
    /// on at: the tables in front of the first reference go a step apart, and
    /// the sound behind the last one goes by its own times too.
    #[test]
    fn the_ends_beside_a_paced_gap() {
        let pes = |ms: u64| {
            let mut f = packet(0x1100, None, 0);
            let t = ms * 90;
            f[5] |= 0x40;
            f[7] = 0x10;
            f[8..17].copy_from_slice(&[0, 0, 1, 0xBD, 0, 0, 0x80, 0x80, 5]);
            f[17..22].copy_from_slice(&[
                0x21 | (t >> 29) as u8 & 0x0E,
                (t >> 22) as u8,
                (t >> 14) as u8 | 1,
                (t >> 7) as u8,
                (t << 1) as u8 | 1,
            ]);
            f
        };
        let mut frames = vec![packet(0, None, 0), packet(0x100, None, 0)];
        frames.push(packet(0x1011, Some(27_000_000), 0));
        // Sound every 50 ms: twenty up to the next reference, twenty behind it.
        frames.extend((0..20).map(|k| pes(1400 + k * 50)));
        frames.push(packet(0x1011, Some(54_000_000), 0));
        frames.extend((20..40).map(|k| pes(1400 + k * 50)));
        let t = times(&run("e.m2ts", &frames));
        let at = |i: usize| i64::from(t[i]);
        assert_eq!((at(0), at(1)), (27_000_000 - 2 * STEP, 27_000_000 - STEP));
        assert_eq!((at(2), at(23)), (27_000_000, 54_000_000));
        for k in 0..40 {
            let ahead = (1400 + k as i64 * 50) * 27_000 - at(if k < 20 { 3 + k } else { 4 + k });
            // The twentieth is on its way by the reference it stands in front of.
            assert!((1..=360 * 27_000).contains(&ahead), "{k}: {} ms", ahead / 27_000);
        }
    }

    /// Between two references a second apart, a picture of 600 packets and
    /// the sound behind it: each is through before it is due, no packet
    /// sooner than a step after the one in front, and the ends stay put.
    #[test]
    fn a_gap_in_the_pictures_goes_by_what_is_due() {
        let sec = 27_000_000i64;
        let (from, to) = ((10i64, 0i64), (900i64, 2 * sec));
        let units: Vec<(i64, i64)> = (0..20).map(|k| (610 + k * 10, sec * 3 / 10 + k * sec / 12)).collect();
        let mut at = vec![from];
        at.extend(pace(from, Some(to), 0, &units, STEP));
        at.push(to);
        for w in at.windows(2) {
            assert!(w[1].0 > w[0].0 && w[1].1 - w[0].1 >= (w[1].0 - w[0].0) * STEP, "{w:?}");
        }
        for (k, &(packet, due)) in units.iter().enumerate() {
            let through = units.get(k + 1).map_or(to.0, |u| u.0) - 1;
            assert!(at.contains(&(packet, at.iter().find(|a| a.0 == packet).unwrap().1)));
            assert!(at.iter().find(|a| a.0 == through).unwrap().1 < due, "unit {k} is late");
        }
        // A picture of 0.4 s at the rate is through in time all the same, and
        // a silence longer than the field can count is not made.
        let big = (from.0 + 1, from.1 + sec * 6 / 10);
        let large = pace(from, Some((7000, 2 * sec)), 0, &[big, (6900, sec)], STEP);
        assert!(large.iter().find(|a| a.0 == 6899).unwrap().1 < big.1, "{large:?}");
        assert!(pace(from, Some((900, 60 * sec)), 0, &units[..1], STEP).is_empty());
        // The last sound, due before the picture it stands behind: no later
        // than the picture could make way for it.
        let end = pace(from, None, 420, &[(20, sec / 2), (400, sec * 3 / 10)], STEP);
        assert_eq!(end, [(19, 9 * STEP), (20, 10 * STEP), (399, 389 * STEP), (400, 390 * STEP), (420, 390 * STEP + SPREAD)]);
        // No room but a step a packet: a run at the rate.
        let full = pace((0, 0), Some((100, 100 * STEP)), 0, &[(40, 0), (70, sec)], STEP);
        assert!(full.iter().all(|&(p, t)| t == p * STEP), "{full:?}");
        // A stamp past the clock's wrap is ahead, not a day behind.
        let near = PCR_WRAP as i64 - 300;
        assert_eq!(due(1, near), near + 600);
        assert_eq!(due((1 << 33) - 2, near), near - 300);
    }

    #[test]
    fn one_reference_is_a_burst_and_another_pid_is_ignored() {
        let frames = [
            packet(0x100, None, 5),
            packet(0x100, Some(90_000), 5),
            packet(0x101, Some(1), 5),
            packet(0x100, None, 5),
        ];
        assert_eq!(times(&run("c.m2ts", &frames)), vec![90_000; 4]);
    }

    #[test]
    fn nothing_to_stamp_from_is_left_alone() {
        let none = [packet(0x100, None, 9), packet(0x100, None, 3)];
        assert_eq!(run("d.m2ts", &none), none.concat());
        let back = [
            packet(0x100, Some(90_000), 9),
            packet(0x100, Some(80_000), 3),
        ];
        assert_eq!(run("e.m2ts", &back), back.concat());
    }

    #[test]
    fn the_pass_says_how_far_it_has_got() {
        // Enough packets for several of `write`'s blocks.
        let frames: Vec<_> = (0..10_000u64)
            .map(|i| packet(0x100, (i % 50 == 0).then_some(i * 1000), 0))
            .collect();
        let dir = std::env::temp_dir().join(format!("smartcut-m2ts-p-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p.m2ts");
        std::fs::write(&path, frames.concat()).unwrap();
        let said = std::sync::Mutex::new(Vec::new());
        let report = |f: f64| said.lock().unwrap().push(f);
        restamp_reporting(path.to_str().unwrap(), Some(&report)).unwrap();
        let quiet = std::fs::read(&path).unwrap();
        std::fs::write(&path, frames.concat()).unwrap();
        restamp(path.to_str().unwrap()).unwrap();
        // The same file either way.
        assert_eq!(std::fs::read(&path).unwrap(), quiet);
        std::fs::remove_file(&path).unwrap();
        let said = said.into_inner().unwrap();
        assert!(said.len() > 4, "{said:?}");
        assert_eq!(said.first(), Some(&0.0));
        assert_eq!(said.last(), Some(&1.0));
        assert!(said.windows(2).all(|w| w[0] <= w[1]), "{said:?}");
        // Through the first read and on into the write.
        assert!(said.iter().any(|&f| f > 0.0 && f < 1.0 / 3.0));
        assert!(said.iter().any(|&f| f > 1.0 / 3.0 && f < 1.0));
    }

    #[test]
    fn only_standalone_m2ts() {
        assert!(standalone("/out/cut.m2ts", false));
        assert!(standalone("cut.M2TS", false));
        assert!(!standalone("/out/cut.ts", false));
        assert!(standalone("/out/.m2ts", false));
        assert!(!standalone("/out/m2ts", false));
        // As libavformat matches the ending: the last dot of the name.
        assert!(standalone("/out/a.b.m2ts", false));
        assert!(!standalone("/out/cut.m2ts ", false));
        assert!(!standalone("/out/foo.m2ts/bar", false));
        assert!(!standalone("/out/cut.m2ts.ts", false));
        // Decided by the run, not by the folder it is named into.
        assert!(standalone("/out/BDAV/STREAM/00001.m2ts", false));
        assert!(standalone(r"C:\out\bdmv\stream\00001.m2ts", false));
        assert!(!standalone("/out/BDAV/STREAM/00001.m2ts", true));
    }
}
