//! The data broadcast, carried across a cut.
//!
//! A Japanese broadcast sends more than pictures, sound and captions. Behind
//! the d button there is a small application -- the local forecast, the
//! programme's own pages, the traffic on the roads -- sent as a *carousel*:
//! a set of modules repeated end to end for as long as the programme runs,
//! so that a receiver switching on at any moment has the whole of it within
//! a few seconds. Of forty recordings sampled at random from the corpus,
//! **thirty carry one**, and every one of those is stream type 0x0D with a
//! component tag from 0x40 up. What it costs is real: 0.9% of the packets on
//! a channel that sends a title card, and 22% on one that sends a full set
//! of pages.
//!
//! **None of it can travel through the muxer.** A carousel is sent as
//! sections rather than as a stream of PES packets, and libavformat's
//! demuxer delivers sections only for the tables it reads itself. The stream
//! is listed -- `Unknown: none ([13][0][0][0] / 0x000D)` -- and nothing ever
//! comes out of it: asked to copy one with `-copy_unknown`, ffmpeg writes an
//! entry into its map and **not one packet** behind it. So there is no
//! arrangement of the cut that carries this. The packets have to be taken
//! out of the recording as bytes and put into the finished file as bytes,
//! which is what this module does, and why it hangs off the pass that puts
//! the tables back ([`crate::si::graft`]).
//!
//! That pass is already reading the cut packet by packet and already knows
//! what time each one is at, so carrying the data broadcast is a matter of
//! reading the recording alongside it and dealing the packets back in at the
//! moment they were sent. Nothing in them is timed -- a section carries no
//! stamp, and a carousel means nothing but itself -- so nothing has to be
//! spliced. They are placed, renumbered, and otherwise left exactly as they
//! arrived.
//!
//! **A cut of a carousel is not a broken carousel; it is a shorter one.** The
//! modules go round every 3 to 6.5 seconds -- measured over the 22 modules of
//! one satellite service -- so any kept range longer than about seven seconds
//! holds a whole turn of it and a receiver has everything it needs. What a
//! cut point does is interrupt a module part way through, and a receiver that
//! misses a block waits for the next time round, which is what it does off
//! the air whenever reception drops.

use anyhow::{anyhow, Context, Result};
use std::io::{Seek, SeekFrom};

use crate::si::{
    boundary, boundary_in, flipped, framing, pcr_of, pid_of, read_fully, sound_clock, sync_at,
    sync_on, within_a_leap, PACKET,
};

/// The stream type a data carousel is sent under: DSM-CC sections.
///
/// ARIB uses this one and nothing else for the data broadcast -- checked
/// across the sample, where every data stream of every station was 0x0D. The
/// neighbouring types exist (0x0B carries DSM-CC messages, 0x0C a stream of
/// descriptors) and nothing in the corpus uses either, so what is carried is
/// what is actually sent rather than everything the standard allows.
pub const DSMCC_SECTIONS: u8 = 0x0D;

/// Where one kept range sits in the recording it came from.
///
/// The cut is planned in seconds and the recording is read in bytes, and this
/// is the join between them: `pos` is the byte the range's opening picture
/// arrives at -- which the access-point index knows, and which is what makes
/// this cheap on a file of several gigabytes -- `skip` is how far past that
/// picture the range actually begins, and `length` is how long it runs.
///
/// The two times are what keep the reading honest without either clock having
/// to agree with the other. The recording's clock is read from its own
/// packets and the cut's from the file being written; only the *difference*
/// from the start of the range is ever used, so a recording whose clock
/// started at four in the afternoon and a cut whose clock starts at zero
/// describe the same moments.
#[derive(Debug, Clone, Copy)]
pub struct Span {
    /// Byte offset of the packet the range's opening picture arrives in.
    pub pos: i64,
    /// Seconds from that picture to where the range actually begins. Up to
    /// one group of pictures: a range begins where the editor put it, and the
    /// picture it opens on is the access point at or before that.
    pub skip: f64,
    /// How long the range runs, in seconds.
    pub length: f64,
}

/// How far into a recording to look for the packet boundary before giving up.
///
/// Two packets of either size settle it. This is generous because the seek
/// lands on a byte an index recorded, and an index can have been written by
/// an older version of this program.
const SYNC_WINDOW: usize = 1 << 16;

/// The clock wraps every 2^33 ticks, which at 90 kHz is a little over 26
/// hours. A step backwards is that and not a recording read out of order.
const PCR_WRAP: i64 = 1 << 33;

/// How far back a clock may step and the range still be one: two recordings of
/// one channel joined end to end, the second starting a few seconds before the
/// first stops. Four seconds and more back, the recording is cut there into
/// two ([`crate::restamp`]) and no range reads across it. Read as a wrap, the
/// smaller step put the clock a day on and ended the data broadcast and the
/// guide for the rest of its range.
const STEPPED_BACK: i64 = 4 * 90_000;

/// How far a range is read for its first clock reference before it is given
/// up on. Many seconds of any broadcast, which sends one every tenth.
const NO_CLOCK: usize = 32 << 20;

/// How far a range is looked into for its first packet boundary, where the
/// first [`SYNC_WINDOW`] of it holds none.
const LONG_WINDOW: usize = 1 << 20;

/// How many clock references in a row have to come off damaged packets before
/// one of them is taken at all.
///
/// A reference off a packet the receiver marked damaged is not believed on
/// its own: its bytes are what the reception left of them. Passing over the
/// odd one costs nothing -- the next arrives a tenth of a second later. But
/// in a long spell of rain every packet of the clock's PID can come marked,
/// and passing over all of them held the clock where it stood: every carried
/// packet read meanwhile came due at once, and after [`NO_CLOCK`] the range
/// was given up on, the data broadcast and the guide with it, for the rest of
/// the range -- where the references themselves had come through intact. So
/// once this many have gone by without a sound one, a damaged reading is
/// taken where the one after it agrees with it ([`DAMAGED_AGREE`]) and it
/// does not put the clock back. Counted again from nought after each one
/// taken, so the clock steps on about every this many references and no
/// reading of the damaged spell is leant on for longer than that.
const DAMAGED_RUN: u32 = 8;

/// How far on from a damaged reading the next one may be and still be read as
/// agreeing with it: two of the intervals a broadcast sends its references
/// at, so one lost in between does not part them. Two readings the reception
/// garbled agree with each other by chance about once in a million pairs.
const DAMAGED_AGREE: i64 = 18_000;

/// How many damaged references in a row, none of them taken, before the clock
/// is held to be lost in the damage rather than merely between two readings:
/// twice [`DAMAGED_RUN`], the most a spell whose readings came through intact
/// goes without one taken. Past it, carried packets are passed over until a
/// reference is taken again, rather than dealt in at a clock that stood still.
const DAMAGED_LOST: u32 = 2 * DAMAGED_RUN;

/// How far the clock went on from reading `was` to reading `ticks`, across a
/// wrap as well: a step back reads as most of a day on, which no damaged
/// reading is allowed to be.
pub(crate) fn on_from(was: i64, ticks: i64) -> i64 {
    (ticks - was).rem_euclid(PCR_WRAP)
}

/// The recording's data-broadcast packets, in the order they were sent, each
/// with the moment in the finished file it belongs at.
///
/// One of these is opened per kept range, at the byte that range begins on.
/// It reads forward holding one packet at a time: the caller asks what is
/// due, takes it or does not, and the file behind it only moves when the held
/// packet is taken. A range that is finished with -- the clock has run past
/// its end, or the recording has -- answers nothing from then on.
pub struct Reader {
    file: std::io::BufReader<crate::input::Reader>,
    /// 188 or 192. See [`framing`].
    stride: usize,
    /// The PIDs being carried.
    pids: Vec<u16>,
    /// The PID the recording's clock is on, which is what the packets between
    /// references are timed by. Not always the pictures': a satellite service
    /// in the sample keeps its clock on a PID of its own.
    pcr_pid: u16,
    /// The recording's clock in seconds as of the last packet read, with any
    /// wrap unwound into it so that it only ever goes forwards.
    clock: Option<f64>,
    /// The last reading taken, to see a wrap coming.
    last: Option<i64>,
    /// How many wraps have gone by.
    wraps: i64,
    /// What the recording's clock said where this range begins. Not known
    /// until the first reference arrives; [`Span::skip`] is what is added to
    /// it then.
    origin: Option<f64>,
    skip: f64,
    /// What the cut's own clock says at that same moment.
    start: f64,
    /// How long the range runs. The reading stops there.
    length: f64,
    /// The last packet carried of each PID. One may be sent twice (ISO
    /// 13818-1, 2.4.3.3), and the output counts its packets anew: numbered as
    /// two, the pair spoiled the section it was in.
    sent: std::collections::HashMap<u16, [u8; PACKET]>,
    /// The packet read and not yet handed over, and when it is due.
    held: Option<(f64, [u8; PACKET])>,
    /// Set once there is nothing more to hand over.
    done: bool,
    /// Bytes read since the last clock reference. See [`NO_CLOCK`].
    unclocked: usize,
    /// The last reading off a damaged packet, and how many such readings
    /// have gone by since a reading was last taken. See [`DAMAGED_RUN`].
    doubted: Option<i64>,
    damaged_run: u32,
}

impl Reader {
    /// Open the recording at the byte one kept range begins on.
    ///
    /// `start` is where that range begins on the cut's own clock, which is
    /// what everything coming out of here is timed against.
    pub fn open(
        input: &crate::input::Input,
        pids: &[u16],
        pcr_pid: u16,
        span: Span,
        start: f64,
    ) -> Result<Self> {
        let mut file = input.open()?;
        let at = span.pos.max(0) as u64;
        file.seek(SeekFrom::Start(at))
            .with_context(|| format!("seeking to {at} for the data broadcast"))?;
        // Where the packets start and how far apart they are, read off the
        // recording at this point rather than assumed: a clip inside a disc
        // image is 192 bytes to the packet and a broadcast recording is 188.
        let mut head = vec![0u8; SYNC_WINDOW];
        let n = read_fully(&mut file, &mut head)?;
        head.truncate(n);
        // A bad read just behind the picture's first packet is gone past, as
        // one further on is (see `realign`): turned away for it, the whole
        // range went without.
        //
        // A longer one too, up to [`LONG_WINDOW`]. What follows it is timed
        // from the first clock reference behind it, so it is early by what
        // the hole took: a second or two at the most.
        let mut found = boundary(&head);
        if found.is_none() && head.len() == SYNC_WINDOW {
            file.seek(SeekFrom::Start(at))?;
            head.resize(LONG_WINDOW, 0);
            let n = read_fully(&mut file, &mut head)?;
            head.truncate(n);
            found = boundary_in(&head);
        }
        let (base, stride) = found.ok_or_else(|| anyhow!("no packet boundary at byte {at}"))?;
        file.seek(SeekFrom::Start(at + base as u64))?;
        Ok(Self {
            file: std::io::BufReader::with_capacity(1 << 20, file),
            stride,
            pids: pids.to_vec(),
            pcr_pid,
            clock: None,
            last: None,
            wraps: 0,
            origin: None,
            skip: span.skip,
            start,
            length: span.length,
            sent: Default::default(),
            held: None,
            done: false,
            unclocked: 0,
            doubted: None,
            damaged_run: 0,
        })
    }

    /// The next sound clock reading, looked at ahead of time, and the file put
    /// back. Asked only where one is over [`crate::si::LEAP`] off the last.
    fn next_reading(&mut self) -> Result<Option<i64>> {
        let (from, unclocked) = (self.file.stream_position()?, self.unclocked);
        let mut frame = [0u8; crate::si::M2TS_PACKET];
        let mut next = None;
        while next.is_none() && self.unclocked <= NO_CLOCK {
            self.unclocked += self.stride;
            let frame = &mut frame[..self.stride];
            if read_fully(&mut self.file, frame)? < frame.len() {
                break;
            }
            if frame[0] != 0x47 {
                if !self.realign()? {
                    break;
                }
            } else {
                next = sound_clock(&frame[..PACKET], self.pcr_pid);
            }
        }
        self.unclocked = unclocked;
        let to = self.file.stream_position()?;
        self.file.seek_relative(from as i64 - to as i64)?;
        Ok(next)
    }

    /// The next packet due by `now` on the cut's clock, if there is one.
    ///
    /// `None` means nothing is due *yet* as often as it means nothing is left;
    /// either way the caller carries on and asks again at the next packet it
    /// writes.
    pub fn due(&mut self, now: f64) -> Result<Option<[u8; PACKET]>> {
        loop {
            if let Some((at, packet)) = self.held.take() {
                if at > now {
                    self.held = Some((at, packet));
                    return Ok(None);
                }
                return Ok(Some(packet));
            }
            if self.done {
                return Ok(None);
            }
            self.fill()?;
        }
    }

    /// Go on to the next packet boundary, from a place that is not one. A
    /// whole packet has just been read there and is looked at again, since the
    /// boundary can be inside it. `false` where there is none before the
    /// recording ends or [`NO_CLOCK`] has gone by.
    fn realign(&mut self) -> Result<bool> {
        self.file.seek_relative(-(self.stride as i64))?;
        // The run [`framing`] asks for, and the four bytes it looks on by.
        let run = self.stride * 5 + 4;
        let mut buf = vec![0u8; SYNC_WINDOW];
        while self.unclocked <= NO_CLOCK {
            let n = read_fully(&mut self.file, &mut buf)?;
            let found = (0..n).step_by(self.stride).find_map(|from| {
                // The grid it was on, before any other: with one sync byte
                // lost and nothing moved, the PIDs of a stream numbered
                // 0x?47 are a run two bytes into the same packets.
                let grid = (0..8).map(|k| from + k * self.stride);
                if let Some(at) = grid.into_iter().find(|&at| sync_at(&buf[..n], at, self.stride)) {
                    return Some(at);
                }
                let (base, stride) = framing(&buf[from..n])?;
                (stride == self.stride).then_some(from + base)
            });
            if let Some(at) = found {
                self.unclocked += at;
                self.file.seek_relative(at as i64 - n as i64)?;
                return Ok(true);
            }
            if n < buf.len() {
                return Ok(false);
            }
            // The last of the window again, where a run may only begin.
            self.unclocked += n - run;
            self.file.seek_relative(-(run as i64))?;
        }
        Ok(false)
    }

    /// Read forward until a carried packet is in hand, or the range ends.
    fn fill(&mut self) -> Result<()> {
        let mut frame = [0u8; crate::si::M2TS_PACKET];
        loop {
            // How far this has read without the clock arriving. A reference
            // goes out ten times a second; a recording whose map names a
            // clock PID that carries none would otherwise be read to its end,
            // gigabytes, once for every kept range, before anything else is
            // written. And the same once the clock has been seen and then
            // stops: the clock held at its last reading, every carried packet
            // to the end of the recording would come due at once and be
            // dealt into the cut one per packet written.
            self.unclocked += self.stride;
            if self.unclocked > NO_CLOCK {
                self.done = true;
                return Ok(());
            }
            let frame = &mut frame[..self.stride];
            match read_fully(&mut self.file, frame)? {
                n if n == frame.len() => {}
                // The recording ran out mid packet, or ran out. Either way
                // there is no more of it to carry.
                _ => {
                    self.done = true;
                    return Ok(());
                }
            }
            // The seek landed on a sync byte, so the packet is at the front
            // of the frame and a disc's four bytes of arrival time are at
            // the back of it, in front of the next one.
            let packet = &frame[..PACKET];
            // A packet that does not begin with a sync byte is a bad read or
            // a piece the recorder lost: a sector of noughts ended the
            // carrying for the rest of the range, where the readers of the
            // tables ([`crate::si`]) and libavformat both go on past it.
            // Found again by a run of packets and never by the one byte,
            // which would deal random bytes into the output on a PID a
            // player reads.
            if packet[0] != 0x47 {
                if !self.realign()? {
                    self.done = true;
                    return Ok(());
                }
                continue;
            }
            let pid = pid_of(packet);
            // Not a reference off a packet the receiver marked damaged, as a
            // rule: its bytes are what the reception left of them, and one
            // such reading taken for the clock put it a wrap ahead (or
            // seconds on), which ended the carrying for the rest of the range
            // -- a whole programme's data broadcast and guide after one bad
            // packet. Except through a long spell of nothing else; see
            // [`DAMAGED_RUN`].
            let reading = (pid == self.pcr_pid).then(|| pcr_of(packet)).flatten();
            let damaged = packet[1] & 0x80 != 0;
            let reading = match reading {
                Some(ticks) if damaged => {
                    self.damaged_run = self.damaged_run.saturating_add(1);
                    // The clock's PID is still sending, damaged or not: this
                    // is not the recording whose map names a clock that is
                    // not there, and giving up after [`NO_CLOCK`] lost the
                    // rest of the range when sound references came back.
                    // What is read meanwhile is passed over instead; see
                    // [`DAMAGED_LOST`].
                    self.unclocked = 0;
                    // On from, across a wrap of the clock too: a spell of
                    // rain the clock wraps in is read on, as sound readings
                    // are, rather than passed over from the wrap to its end.
                    let agrees = self
                        .doubted
                        .is_some_and(|was| (1..=DAMAGED_AGREE).contains(&on_from(was, ticks)));
                    self.doubted = Some(ticks);
                    // Nor further on from the last reading taken than the
                    // references gone by since could have carried the clock:
                    // two garbled the same way agree with each other, and
                    // one wrong high byte is minutes or hours.
                    let since = i64::from(self.damaged_run) + 1;
                    (agrees
                        && self.damaged_run > DAMAGED_RUN
                        && self
                            .last
                            .is_none_or(|was| (0..=since * DAMAGED_AGREE).contains(&on_from(was, ticks))))
                    .then_some(ticks)
                }
                sound => {
                    if sound.is_some() {
                        self.doubted = None;
                    }
                    sound
                }
            };
            // Nor one with a bit flipped, in a packet nobody marked. A damaged
            // one has been weighed already.
            let mut reading = reading;
            if let (Some(ticks), Some(was), false) = (reading, self.last, damaged) {
                if !within_a_leap(was, ticks) && flipped(was, self.next_reading()?) {
                    reading = None;
                }
            }
            if let Some(ticks) = reading {
                self.damaged_run = 0;
                // **Nor a step back from a damaged reading for a wrap.** The
                // damaged one taken may have been garbled a little ahead and
                // still agreed with the one before it -- up to
                // [`DAMAGED_AGREE`] less an interval -- and where the spell
                // ends right after it, the first sound reading is behind it:
                // read as a wrap, the clock leapt a day on and the carrying
                // ended for the rest of the range, as one damaged reading
                // ended it before the readings were weighed at all. Nor from
                // a sound one a flipped bit had put a little ahead.
                // Behind it across a wrap too: the damaged one taken just past
                // the wrap and the sound one after it just short of it is the
                // same slip back, and the wrap counted for the damaged one is
                // taken back -- left counted, the clock stood a day on.
                //
                // And up to [`STEPPED_BACK`] of a sound one that really
                // steps: followed back, not read as a day gone by.
                let slipped = self.last.is_some_and(|was| on_from(ticks, was) <= STEPPED_BACK);
                if slipped {
                    if self.last.is_some_and(|was| ticks > was) {
                        self.wraps -= 1;
                    }
                } else if self.last.is_some_and(|was| ticks < was) {
                    self.wraps += 1;
                }
                self.last = Some(ticks);
                self.unclocked = 0;
                let seconds = (ticks + self.wraps * PCR_WRAP) as f64 / 90_000.0;
                self.clock = Some(seconds);
                // The first reference is what the range's own start is
                // measured from: the picture it opens on arrived about here,
                // and the range itself begins `skip` later.
                self.origin.get_or_insert(seconds + self.skip);
            }
            let (Some(clock), Some(origin)) = (self.clock, self.origin) else {
                continue;
            };
            // A packet sent at the far cut point belongs to what comes
            // after it, which for a cut of several ranges is the next range
            // and not this one.
            if clock - origin >= self.length {
                self.done = true;
                return Ok(());
            }
            if !self.pids.contains(&pid) {
                continue;
            }
            // Not at a clock the damage has left standing: dealt in at its
            // last reading, a whole spell of rain came out bunched at one
            // moment. What the reception sent in such a spell is the rain's.
            if self.damaged_run > DAMAGED_LOST {
                continue;
            }
            // Timed by the last reference seen rather than by anything in
            // the packet, because there is nothing in the packet: a section
            // carries no stamp. So a run of them between two references all
            // land on the earlier one, which is a tenth of a second's worth
            // of slack in where a packet nothing times is placed.
            let at = self.start + (clock - origin);
            // Everything between the opening picture and the cut point
            // itself belongs to what was cut away.
            if at < self.start {
                continue;
            }
            let mut held = [0u8; PACKET];
            held.copy_from_slice(packet);
            // The one repeat, and no third: a stream that numbers nothing is
            // not thinned to its first packet.
            if self.sent.get(&pid) == Some(&held) {
                self.sent.remove(&pid);
                continue;
            }
            self.sent.insert(pid, held);
            self.held = Some((at, held));
            return Ok(());
        }
    }
}

/// What the carried PIDs occupy, in bits per second.
///
/// Read off the recording rather than reasoned about, because the answer
/// ranges over a factor of twenty between stations. The one thing that wants
/// it is the partial stream descriptor a `.ts` written in a recorder's shape
/// carries, which states the peak rate of the whole stream: the cut is
/// measured after the muxer wrote it, and what this pass is about to add to
/// it has to be measured before it is added.
///
/// A window rather than the whole file, for the reason every other window
/// here is one. Zero where the recording has no clock to measure against,
/// which is the honest answer to "how fast" when nothing says how long.
pub fn rate(input: &crate::input::Input, pids: &[u16], pcr_pid: u16, pos: i64) -> f64 {
    const WINDOW: usize = 8 << 20;
    let Ok(mut file) = input.open() else {
        return 0.0;
    };
    if file.seek(SeekFrom::Start(pos.max(0) as u64)).is_err() {
        return 0.0;
    }
    // Not past the end of the recording `pos` is in, where the file is
    // several joined end to end: the clock after the seam is another
    // recording's, and read as this one's it went back (or on) by however far
    // apart the two were -- a day's worth of seconds, and a rate of nothing.
    // See [`crate::si::next_seam`], which the snapshot stops at as well.
    let window = crate::si::next_seam(input, pos).map_or(WINDOW, |at| {
        usize::try_from(at - pos.max(0) as u64).map_or(WINDOW, |len| len.min(WINDOW))
    });
    let mut buf = vec![0u8; window];
    let Ok(n) = read_fully(&mut file, &mut buf) else {
        return 0.0;
    };
    buf.truncate(n);
    let Some((base, stride)) = boundary_in(&buf) else {
        return 0.0;
    };
    let (mut first, mut last) = (None, None);
    // Off damaged packets, only where two in a row agree, and only for a
    // window that holds no sound reading at all: a spell of rain where the
    // range begins. See [`DAMAGED_RUN`].
    let (mut doubted, mut first_doubted, mut last_doubted) = (None::<i64>, None, None);
    let mut carried = 0usize;
    let mut at = base;
    while at + PACKET <= buf.len() {
        let p = &buf[at..at + PACKET];
        at += stride;
        if p[0] != 0x47 {
            // On past a bad read here too: ended at one just behind the
            // opening, the window held a clock interval or none, and the rate
            // came out as nothing or at twice what it is.
            match buf.get(at..).and_then(|rest| sync_on(rest, stride)) {
                Some(off) => at += off,
                None => break,
            }
            continue;
        }
        let pid = pid_of(p);
        if pid == pcr_pid {
            if let Some(ticks) = pcr_of(p) {
                if p[1] & 0x80 == 0 {
                    first.get_or_insert(ticks);
                    last = Some(ticks);
                } else {
                    if doubted.is_some_and(|was| (1..=DAMAGED_AGREE).contains(&on_from(was, ticks))) {
                        first_doubted.get_or_insert(ticks);
                        last_doubted = Some(ticks);
                    }
                    doubted = Some(ticks);
                }
            }
        }
        if pids.contains(&pid) {
            carried += 1;
        }
    }
    let (first, last) = match (first.zip(last), first_doubted.zip(last_doubted)) {
        (Some(sound), _) => sound,
        (None, Some(doubted)) => doubted,
        (None, None) => return 0.0,
    };
    // Across a wrap of the clock, too: read as a step backwards, the window
    // came out as no time at all and the rate as nothing.
    let seconds = (last - first).rem_euclid(PCR_WRAP) as f64 / 90_000.0;
    if seconds <= 0.0 {
        return 0.0;
    }
    (carried * PACKET * 8) as f64 / seconds
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The PID the sample recording's clock is on, and the one its carousel
    /// is on. Deliberately not the same PID and deliberately not the
    /// pictures': a satellite service in the corpus keeps its clock apart,
    /// and reading one that does is the case worth writing down.
    const CLOCK: u16 = 0x01FF;
    const DATA: u16 = 0x0140;

    /// Ten clock references a second, and twenty carousel packets between
    /// them, which is the shape of the thing at broadcast rates.
    const PER_SECOND: usize = 10;
    const BETWEEN: usize = 2;

    /// A packet carrying the clock and nothing else, as a recorder writes one
    /// on a PID of its own.
    fn clock_packet(ticks: i64) -> [u8; PACKET] {
        let mut p = [0xFFu8; PACKET];
        p[0] = 0x47;
        p[1] = ((CLOCK >> 8) as u8) & 0x1F;
        p[2] = CLOCK as u8;
        p[3] = 0x20;
        p[4] = (PACKET - 5) as u8;
        p[5] = 0x10;
        p[6] = (ticks >> 25) as u8;
        p[7] = (ticks >> 17) as u8;
        p[8] = (ticks >> 9) as u8;
        p[9] = (ticks >> 1) as u8;
        p[10] = ((ticks as u8) << 7) | 0x7E;
        p
    }

    /// One carousel packet, numbered in its payload so that which of them
    /// came out can be told from what came out.
    fn data_packet(n: u16) -> [u8; PACKET] {
        let mut p = [0u8; PACKET];
        p[0] = 0x47;
        p[1] = 0x40 | (((DATA >> 8) as u8) & 0x1F);
        p[2] = DATA as u8;
        p[3] = 0x10 | (n as u8 & 0x0F);
        p[4] = (n >> 8) as u8;
        p[5] = n as u8;
        p
    }

    fn numbered(p: &[u8; PACKET]) -> u16 {
        ((p[4] as u16) << 8) | p[5] as u16
    }

    /// A recording that runs for `seconds`, with a carousel all through it.
    fn a_recording(name: &str, seconds: usize) -> std::path::PathBuf {
        let mut out = Vec::new();
        let mut n = 0u16;
        for tick in 0..seconds * PER_SECOND {
            out.extend_from_slice(&clock_packet(tick as i64 * 90_000 / PER_SECOND as i64));
            for _ in 0..BETWEEN {
                out.extend_from_slice(&data_packet(n));
                n += 1;
            }
        }
        let at = std::env::temp_dir().join(name);
        std::fs::write(&at, &out).expect("write the sample");
        at
    }

    /// Everything the reader hands over, as the cut's clock runs past it.
    fn drain(reader: &mut Reader, from: f64, to: f64) -> Vec<[u8; PACKET]> {
        let mut out = Vec::new();
        let mut now = from;
        while now <= to {
            while let Some(one) = reader.due(now).expect("reading the sample") {
                out.push(one);
            }
            now += 0.01;
        }
        out
    }

    /// The range is a stretch of the recording, and only that stretch: what
    /// was sent before the cut point and after the one at the far end stays
    /// where it was.
    #[test]
    fn only_what_the_range_holds_is_carried() {
        let at = a_recording("smartcut-carousel-range.ts", 10);
        let input = crate::input::Input::plain(&at.to_string_lossy());
        let span = Span {
            pos: 0,
            skip: 2.0,
            length: 3.0,
        };
        // A cut whose own clock starts at a hundred seconds, which the
        // recording's never said: only the distance from the start of the
        // range is used, so the two never have to agree.
        let mut reader = Reader::open(&input, &[DATA], CLOCK, span, 100.0).expect("open");
        let got = drain(&mut reader, 100.0, 106.0);

        let per_second = (PER_SECOND * BETWEEN) as u16;
        assert_eq!(
            numbered(&got[0]),
            2 * per_second,
            "the first packet carried is the first one sent after the cut point"
        );
        assert_eq!(
            numbered(got.last().expect("something was carried")),
            5 * per_second - 1,
            "and the last is the one before the far cut point"
        );
        assert_eq!(got.len(), 3 * per_second as usize, "three seconds of it");
        let _ = std::fs::remove_file(&at);
    }

    /// A clock reference the receiver marked damaged is not the clock: read
    /// as one, its garbage ended the carrying for the rest of the range.
    #[test]
    fn a_damaged_clock_packet_does_not_end_the_range() {
        let mut out = Vec::new();
        let mut n = 0u16;
        for tick in 0..10 * PER_SECOND {
            let mut clock = clock_packet(tick as i64 * 90_000 / PER_SECOND as i64);
            if tick == 3 * PER_SECOND {
                clock[1] |= 0x80;
                clock[6] ^= 0x5A;
                clock[7] ^= 0xA5;
            }
            out.extend_from_slice(&clock);
            for _ in 0..BETWEEN {
                out.extend_from_slice(&data_packet(n));
                n += 1;
            }
        }
        let at = std::env::temp_dir().join("smartcut-carousel-damaged-clock.ts");
        std::fs::write(&at, &out).expect("write the sample");
        let input = crate::input::Input::plain(&at.to_string_lossy());
        let span = Span {
            pos: 0,
            skip: 1.0,
            length: 6.0,
        };
        let mut reader = Reader::open(&input, &[DATA], CLOCK, span, 0.0).expect("open");
        let got = drain(&mut reader, 0.0, 8.0);
        let _ = std::fs::remove_file(&at);
        let per_second = (PER_SECOND * BETWEEN) as usize;
        assert_eq!(got.len(), 6 * per_second, "six seconds of it, damage or not");
    }

    /// A sector of noughts on the packets' own grid, and a piece lost that
    /// moves the grid: the carrying goes on past either.
    #[test]
    fn a_bad_read_does_not_end_the_range() {
        for shift in [0usize, 77] {
            let at = a_recording(&format!("smartcut-carousel-bad-{shift}.ts"), 10);
            let mut bytes = std::fs::read(&at).expect("the sample");
            // Two seconds in.
            let from = 2 * PER_SECOND * (1 + BETWEEN) * PACKET;
            bytes[from..from + 512].fill(0);
            bytes.drain(from..from + shift);
            std::fs::write(&at, &bytes).expect("write the sample");
            let input = crate::input::Input::plain(&at.to_string_lossy());
            let span = Span {
                pos: 0,
                skip: 0.0,
                length: 8.0,
            };
            let mut reader = Reader::open(&input, &[DATA], CLOCK, span, 0.0).expect("open");
            let got = drain(&mut reader, 0.0, 9.0);
            let _ = std::fs::remove_file(&at);
            let whole = 8 * PER_SECOND * BETWEEN;
            assert_eq!(numbered(got.last().expect("carried")) as usize, whole - 1);
            assert!(got.len() >= whole - 4, "{} of {whole}", got.len());
            assert!(got.iter().all(|p| pid_of(p) == DATA && p[0] == 0x47));
        }
    }

    /// A bad read straight behind the packet a range opens on: the range is
    /// carried from behind it, where it was given up on whole.
    #[test]
    fn a_bad_read_at_the_opening_is_gone_past() {
        let at = a_recording("smartcut-carousel-bad-head.ts", 10);
        let whole = std::fs::read(&at).expect("the sample");
        let mut bytes = whole.clone();
        bytes[PACKET..PACKET + 4096].fill(0);
        std::fs::write(&at, &bytes).expect("write the sample");
        let input = crate::input::Input::plain(&at.to_string_lossy());
        let span = Span { pos: 0, skip: 0.0, length: 20.0 };
        let mut reader = Reader::open(&input, &[DATA], CLOCK, span, 0.0).expect("open");
        let got = drain(&mut reader, 0.0, 20.0);
        assert!(rate(&input, &[DATA], CLOCK, 0) > 0.0);
        assert_eq!(numbered(got.last().expect("carried")) as usize, 10 * PER_SECOND * BETWEEN - 1);
        // A few packets further on, behind a run that settles the grid: the
        // rate is still measured over what comes after it.
        let mut bytes = std::fs::read(&at).expect("the sample");
        bytes[..PACKET + 4096].copy_from_slice(&whole[..PACKET + 4096]);
        bytes[PACKET * 6..PACKET * 6 + 4096].fill(0);
        std::fs::write(&at, &bytes).expect("write the sample");
        let torn = rate(&input, &[DATA], CLOCK, 0);
        std::fs::write(&at, &whole).expect("write the sample");
        let sound = rate(&input, &[DATA], CLOCK, 0);
        let _ = std::fs::remove_file(&at);
        assert!(torn > sound * 0.8 && torn <= sound * 1.01, "{torn} for {sound}");
    }

    /// One flipped bit of one clock reading, in a packet nobody marked: the
    /// carrying goes on past it whichever bit it was, but not where it is the
    /// range's first reading, which nothing is there to judge by.
    #[test]
    fn a_flipped_bit_in_the_clock_does_not_end_the_range() {
        let at = a_recording("smartcut-carousel-flip.ts", 10);
        let whole = std::fs::read(&at).expect("the sample");
        let input = crate::input::Input::plain(&at.to_string_lossy());
        let span = Span { pos: 0, skip: 0.0, length: 8.0 };
        let all = 8 * PER_SECOND * BETWEEN;
        for tick in [1, 25] {
            for bit in 0..33 {
                let mut bytes = whole.clone();
                bytes[tick * (1 + BETWEEN) * PACKET + 6 + bit / 8] ^= 0x80 >> (bit % 8);
                std::fs::write(&at, &bytes).expect("write the sample");
                let mut reader = Reader::open(&input, &[DATA], CLOCK, span, 0.0).expect("open");
                let got = drain(&mut reader, 0.0, 9.0).len();
                assert!(got + 9 * BETWEEN >= all && got <= all + 9 * BETWEEN, "{tick} {bit}: {got} of {all}");
            }
        }
        let _ = std::fs::remove_file(&at);
    }

    /// A clock that really steps is followed from the first packet behind the
    /// step, a wrap in between or not: nothing behind a hole comes out ahead
    /// of it, and where the hole takes the clock past the range's end nothing
    /// behind it comes out at all. References over a second apart are read
    /// at once.
    #[test]
    fn a_real_step_of_the_clock_is_followed_at_once() {
        let at = std::env::temp_dir().join("smartcut-carousel-step.ts");
        let input = crate::input::Input::plain(&at.to_string_lossy());
        let span = Span { pos: 0, skip: 0.0, length: 8.0 };
        let run = |clock: &dyn Fn(i64) -> i64, tail: bool| {
            let mut out = Vec::new();
            for tick in 0..60i64 {
                out.extend_from_slice(&clock_packet(clock(tick).rem_euclid(PCR_WRAP)));
                out.extend_from_slice(&data_packet(tick as u16));
                if tail && tick == 30 {
                    break;
                }
            }
            std::fs::write(&at, &out).expect("write the sample");
            let mut reader = Reader::open(&input, &[DATA], CLOCK, span, 0.0).expect("open");
            let mut got = Vec::new();
            for step in 0..200 {
                while let Some(one) = reader.due(f64::from(step) * 0.05 + 0.001).expect("read") {
                    got.push((step, numbered(&one)));
                }
            }
            got
        };
        for from in [0, PCR_WRAP - 270_000, PCR_WRAP - 5] {
            for hole in [2i64, 4, 6, 3600] {
                let got = run(&|t| from + t * 9_000 + if t >= 30 { hole * 90_000 } else { 0 }, false);
                for &(step, n) in &got {
                    let due = i64::from(n) * 2 + if n >= 30 { hole * 20 } else { 0 };
                    assert_eq!(i64::from(step), due, "{from} {hole} {n}");
                }
                let behind = (80 - hole * 10 - 30).clamp(0, 30);
                assert_eq!(got.len() as i64, 30 + behind, "{from} {hole}");
            }
        }
        // The step on the last reading there is, and one right behind the
        // opening at the recording's head.
        assert_eq!(run(&|t| t * 9_000 + if t >= 30 { 180_000 } else { 0 }, true).last(), Some(&(100, 30)));
        // One a second and a half.
        let got = run(&|t| t * 135_000, false);
        assert_eq!(got, (0..6).map(|n| (n * 30, n as u16)).collect::<Vec<_>>());
        let _ = std::fs::remove_file(&at);
    }

    /// A clock set back by less than the four seconds that make two
    /// recordings of one is followed back, across a wrap in between or not,
    /// and what lies behind it is carried.
    #[test]
    fn a_step_back_of_a_few_seconds_does_not_end_the_range() {
        let at = std::env::temp_dir().join("smartcut-carousel-step-back.ts");
        let input = crate::input::Input::plain(&at.to_string_lossy());
        let span = Span { pos: 0, skip: 0.0, length: 8.0 };
        for back in [3_000i64, 45_000, 135_000, 350_000] {
            for from in [900_000, PCR_WRAP - 450_000, PCR_WRAP - 300_000] {
                let mut out = Vec::new();
                for tick in 0..60i64 {
                    let clock = from + tick * 9_000 - if tick >= 50 { back } else { 0 };
                    out.extend_from_slice(&clock_packet(clock.rem_euclid(PCR_WRAP)));
                    out.extend_from_slice(&data_packet(tick as u16));
                }
                std::fs::write(&at, &out).expect("write the sample");
                let mut reader = Reader::open(&input, &[DATA], CLOCK, span, 0.0).expect("open");
                let got: Vec<u16> = drain(&mut reader, 0.0, 9.0).iter().map(numbered).collect();
                assert_eq!(got, (0..60).collect::<Vec<u16>>(), "{back} {from}");
            }
        }
        let _ = std::fs::remove_file(&at);
    }

    /// The clock steps right behind the reading a range opens on: what lies
    /// behind the step is not the range's.
    #[test]
    fn a_step_right_behind_the_opening_is_not_a_flipped_bit() {
        let at = std::env::temp_dir().join("smartcut-carousel-step-head.ts");
        let mut out = Vec::new();
        for tick in 0..100i64 {
            out.extend_from_slice(&clock_packet(tick * 9_000 + if tick > 50 { 5_400_000 } else { 900_000 }));
            out.extend_from_slice(&data_packet(tick as u16));
        }
        std::fs::write(&at, &out).expect("write the sample");
        let input = crate::input::Input::plain(&at.to_string_lossy());
        let span = Span { pos: 50 * 2 * PACKET as i64, skip: 0.0, length: 3.0 };
        let mut reader = Reader::open(&input, &[DATA], CLOCK, span, 0.0).expect("open");
        let got: Vec<u16> = drain(&mut reader, 0.0, 4.0).iter().map(numbered).collect();
        assert_eq!(got, [50]);
        let _ = std::fs::remove_file(&at);
    }

    /// A bad read of up to a megabyte behind the packet a range opens on is
    /// gone past. What comes after it may be early by as long as it was.
    #[test]
    fn a_long_bad_read_at_the_opening_is_gone_past() {
        const EACH: usize = 40;
        let at = std::env::temp_dir().join("smartcut-carousel-long-head.ts");
        let mut whole = Vec::new();
        let mut n = 0u16;
        for tick in 0..100i64 {
            whole.extend_from_slice(&clock_packet(tick * 9_000));
            for _ in 0..EACH {
                whole.extend_from_slice(&data_packet(n));
                n += 1;
            }
        }
        let input = crate::input::Input::plain(&at.to_string_lossy());
        let open = 20 * (1 + EACH) * PACKET;
        let span = Span { pos: open as i64, skip: 0.0, length: 6.0 };
        for hole in [60_000, 66_000, 131_072, 400_000] {
            let mut bytes = whole.clone();
            bytes[open + PACKET..open + PACKET + hole].fill(0);
            std::fs::write(&at, &bytes).expect("write the sample");
            let mut reader = Reader::open(&input, &[DATA], CLOCK, span, 0.0).expect("open");
            let got = drain(&mut reader, 0.0, 7.0);
            let last = numbered(got.last().expect("carried")) as usize / EACH;
            let early = hole / ((1 + EACH) * PACKET) + 1;
            assert!((78..=80 + early).contains(&last), "{hole}: {last}");
        }
        let _ = std::fs::remove_file(&at);
    }

    /// A packet sent twice is carried once.
    #[test]
    fn a_packet_sent_twice_is_carried_once() {
        let at = a_recording("smartcut-carousel-twice.ts", 10);
        let whole = std::fs::read(&at).expect("the sample");
        let mut bytes = Vec::new();
        for (i, p) in whole.chunks(PACKET).enumerate() {
            bytes.extend_from_slice(p);
            if i % 7 == 1 {
                bytes.extend_from_slice(p);
            }
        }
        let input = crate::input::Input::plain(&at.to_string_lossy());
        let span = Span { pos: 0, skip: 0.0, length: 8.0 };
        let read = |bytes: &[u8]| {
            std::fs::write(&at, bytes).expect("write the sample");
            let mut reader = Reader::open(&input, &[DATA], CLOCK, span, 0.0).expect("open");
            drain(&mut reader, 0.0, 9.0)
        };
        assert_eq!(read(&bytes), read(&whole));
        let _ = std::fs::remove_file(&at);
    }

    /// A long spell of rain in which every clock reference comes off a packet
    /// marked damaged, the readings themselves intact. Passed over one and
    /// all, the clock stood still at the last sound one: everything read
    /// meanwhile came due at once, and on a real recording the range was given
    /// up on after [`NO_CLOCK`]. Readings that agree with each other through
    /// such a spell keep the clock going.
    #[test]
    fn a_long_spell_of_damaged_clock_packets_keeps_the_clock() {
        let mut out = Vec::new();
        let mut n = 0u16;
        for tick in 0..12 * PER_SECOND {
            let mut clock = clock_packet(tick as i64 * 90_000 / PER_SECOND as i64);
            if (3 * PER_SECOND..9 * PER_SECOND).contains(&tick) {
                clock[1] |= 0x80;
                // And now and then one the reception did garble.
                if tick % 7 == 0 {
                    clock[6] ^= 0x5A;
                }
            }
            out.extend_from_slice(&clock);
            for _ in 0..BETWEEN {
                out.extend_from_slice(&data_packet(n));
                n += 1;
            }
        }
        let at = std::env::temp_dir().join("smartcut-carousel-rain.ts");
        std::fs::write(&at, &out).expect("write the sample");
        let input = crate::input::Input::plain(&at.to_string_lossy());
        let span = Span {
            pos: 0,
            skip: 0.0,
            length: 10.0,
        };
        let mut reader = Reader::open(&input, &[DATA], CLOCK, span, 0.0).expect("open");
        let per_second = (PER_SECOND * BETWEEN) as i64;
        let by_six = drain(&mut reader, 0.0, 6.0);
        assert!(
            (by_six.len() as i64 - 6 * per_second).abs() <= 2 * per_second,
            "about six seconds' worth by six seconds in, got {}",
            by_six.len()
        );
        let rest = drain(&mut reader, 6.01, 12.0);
        let _ = std::fs::remove_file(&at);
        assert_eq!(
            by_six.len() + rest.len(),
            10 * per_second as usize,
            "the whole range, rain or not"
        );
    }

    /// The same spell with every reading garbled: nothing to keep the clock
    /// by. What was sent in it is passed over rather than bunched at the last
    /// sound reading, and the range carries on once sound readings return --
    /// however many bytes the spell ran to.
    #[test]
    fn a_garbled_spell_is_passed_over_and_the_range_goes_on() {
        let mut out = Vec::new();
        let mut n = 0u16;
        for tick in 0..12 * PER_SECOND {
            let mut clock = clock_packet(tick as i64 * 90_000 / PER_SECOND as i64);
            if (3 * PER_SECOND..7 * PER_SECOND).contains(&tick) {
                clock[1] |= 0x80;
                clock[6] ^= (tick as u8).wrapping_mul(37) | 1;
            }
            out.extend_from_slice(&clock);
            for _ in 0..BETWEEN {
                out.extend_from_slice(&data_packet(n));
                n += 1;
            }
        }
        let at = std::env::temp_dir().join("smartcut-carousel-garbled.ts");
        std::fs::write(&at, &out).expect("write the sample");
        let input = crate::input::Input::plain(&at.to_string_lossy());
        let span = Span {
            pos: 0,
            skip: 0.0,
            length: 10.0,
        };
        let mut reader = Reader::open(&input, &[DATA], CLOCK, span, 0.0).expect("open");
        let got = drain(&mut reader, 0.0, 12.0);
        let _ = std::fs::remove_file(&at);
        let per_second = (PER_SECOND * BETWEEN) as u16;
        assert_eq!(
            numbered(got.last().expect("something was carried")),
            10 * per_second - 1,
            "carried to the end of the range"
        );
        assert!(
            got.len() as u16 > 6 * per_second && (got.len() as u16) < 9 * per_second,
            "the spell passed over, the rest carried: {}",
            got.len()
        );
    }

    /// A spell that ends right after a damaged reading was taken, that reading
    /// garbled a little ahead (and agreeing with the one before it): the
    /// first sound reading after it is behind it, and taken for a wrap the
    /// clock leapt a day on and nothing more of the range was carried.
    /// References twenty a second, as a broadcast sends them.
    #[test]
    fn a_step_back_from_a_damaged_reading_is_not_a_wrap() {
        const STEP: i64 = 4_500;
        let mut out = Vec::new();
        let mut n = 0u16;
        for k in 0..200i64 {
            let mut clock = clock_packet(k * STEP);
            // Nine damaged readings from 3 s, the last of them -- the first
            // one a spell takes -- garbled 8,000 ticks ahead; sound after.
            if (60..69).contains(&k) {
                clock[1] |= 0x80;
                if k == 68 {
                    clock = clock_packet(k * STEP + 8_000);
                    clock[1] |= 0x80;
                }
            }
            out.extend_from_slice(&clock);
            out.extend_from_slice(&data_packet(n));
            n += 1;
        }
        let at = std::env::temp_dir().join("smartcut-carousel-slip.ts");
        std::fs::write(&at, &out).expect("write the sample");
        let input = crate::input::Input::plain(&at.to_string_lossy());
        let span = Span {
            pos: 0,
            skip: 0.0,
            length: 9.0,
        };
        let mut reader = Reader::open(&input, &[DATA], CLOCK, span, 0.0).expect("open");
        let got = drain(&mut reader, 0.0, 10.0);
        let _ = std::fs::remove_file(&at);
        assert_eq!(
            numbered(got.last().expect("something was carried")),
            179,
            "carried to the end of the range"
        );
    }

    /// The same slip back with the wrap between the two: the damaged reading
    /// taken is garbled past the wrap and the sound one after it is just
    /// short of it. The wrap counted for the first is taken back, where it
    /// stood the clock a day on and ended the range there.
    #[test]
    fn a_step_back_across_the_wrap_from_a_damaged_reading_is_not_a_wrap() {
        const STEP: i64 = 4_500;
        // The ninth damaged reading's true time 6,000 ticks short of the
        // wrap, its garbled one 2,000 past it, the next sound one 1,500 short.
        let from = PCR_WRAP - 6_000 - 68 * STEP;
        let mut out = Vec::new();
        let mut n = 0u16;
        for k in 0..200i64 {
            let ticks = (from + k * STEP).rem_euclid(PCR_WRAP);
            let mut clock = clock_packet(ticks);
            if (60..69).contains(&k) {
                if k == 68 {
                    clock = clock_packet((ticks + 8_000).rem_euclid(PCR_WRAP));
                }
                clock[1] |= 0x80;
            }
            out.extend_from_slice(&clock);
            out.extend_from_slice(&data_packet(n));
            n += 1;
        }
        let at = std::env::temp_dir().join("smartcut-carousel-slip-wrap.ts");
        std::fs::write(&at, &out).expect("write the sample");
        let input = crate::input::Input::plain(&at.to_string_lossy());
        let span = Span {
            pos: 0,
            skip: 0.0,
            length: 9.0,
        };
        let mut reader = Reader::open(&input, &[DATA], CLOCK, span, 0.0).expect("open");
        let got = drain(&mut reader, 0.0, 10.0);
        let _ = std::fs::remove_file(&at);
        assert_eq!(
            numbered(got.last().expect("something was carried")),
            179,
            "carried to the end of the range"
        );
    }

    /// A spell of rain the clock wraps in, its readings intact: read on
    /// through the wrap as sound readings are, where the readings after it
    /// stood behind the last one taken and the rest of the spell was passed
    /// over.
    #[test]
    fn a_spell_the_clock_wraps_in_keeps_the_clock() {
        let mut out = Vec::new();
        let mut n = 0u16;
        // Five seconds short of the wrap where the recording begins.
        let from = PCR_WRAP - 5 * 90_000;
        for tick in 0..12 * PER_SECOND {
            let ticks = (from + tick as i64 * 90_000 / PER_SECOND as i64).rem_euclid(PCR_WRAP);
            let mut clock = clock_packet(ticks);
            if (2 * PER_SECOND..10 * PER_SECOND).contains(&tick) {
                clock[1] |= 0x80;
            }
            out.extend_from_slice(&clock);
            for _ in 0..BETWEEN {
                out.extend_from_slice(&data_packet(n));
                n += 1;
            }
        }
        let at = std::env::temp_dir().join("smartcut-carousel-rain-wrap.ts");
        std::fs::write(&at, &out).expect("write the sample");
        let input = crate::input::Input::plain(&at.to_string_lossy());
        let span = Span {
            pos: 0,
            skip: 0.0,
            length: 11.0,
        };
        let mut reader = Reader::open(&input, &[DATA], CLOCK, span, 0.0).expect("open");
        let got = drain(&mut reader, 0.0, 13.0);
        let _ = std::fs::remove_file(&at);
        let per_second = PER_SECOND * BETWEEN;
        assert_eq!(got.len(), 11 * per_second, "the whole range, wrap and rain");
    }

    /// Nothing comes out before it was sent. The packets are dealt into the
    /// output where they arrived in the recording, and a caller whose clock
    /// has not got there yet is told there is nothing due.
    #[test]
    fn nothing_arrives_before_its_moment() {
        let at = a_recording("smartcut-carousel-timing.ts", 10);
        let input = crate::input::Input::plain(&at.to_string_lossy());
        let span = Span {
            pos: 0,
            skip: 0.0,
            length: 5.0,
        };
        let mut reader = Reader::open(&input, &[DATA], CLOCK, span, 0.0).expect("open");
        // A second in, a second's worth has come due and no more.
        let first = drain(&mut reader, 0.0, 1.0);
        let per_second = (PER_SECOND * BETWEEN) as usize;
        assert!(
            (first.len() as i64 - per_second as i64).abs() <= BETWEEN as i64,
            "about a second's worth by a second in, got {}",
            first.len()
        );
        // And the rest of it follows as the clock does.
        let rest = drain(&mut reader, 1.0, 5.0);
        assert!(rest.len() > first.len() * 3, "the rest follows the clock");
        let _ = std::fs::remove_file(&at);
    }

    /// What it costs, which is what the partial stream descriptor has to
    /// state before any of it has been written.
    #[test]
    fn the_rate_is_what_the_recording_spends_on_it() {
        let at = a_recording("smartcut-carousel-rate.ts", 10);
        let input = crate::input::Input::plain(&at.to_string_lossy());
        let want = (PER_SECOND * BETWEEN * PACKET * 8) as f64;
        let got = rate(&input, &[DATA], CLOCK, 0);
        assert!(
            (got - want).abs() < want * 0.05,
            "{got} bits per second against {want}"
        );
        let _ = std::fs::remove_file(&at);
    }

    /// And where every clock reference in the window came off a packet marked
    /// damaged: readings that agree with each other measure it, where passing
    /// over every one of them stated no rate at all.
    #[test]
    fn the_rate_is_measured_through_damaged_clock_packets() {
        let mut out = Vec::new();
        let mut n = 0u16;
        for tick in 0..10 * PER_SECOND {
            let mut clock = clock_packet(tick as i64 * 90_000 / PER_SECOND as i64);
            clock[1] |= 0x80;
            out.extend_from_slice(&clock);
            for _ in 0..BETWEEN {
                out.extend_from_slice(&data_packet(n));
                n += 1;
            }
        }
        let at = std::env::temp_dir().join("smartcut-carousel-rate-rain.ts");
        std::fs::write(&at, &out).expect("write the sample");
        let input = crate::input::Input::plain(&at.to_string_lossy());
        let want = (PER_SECOND * BETWEEN * PACKET * 8) as f64;
        let got = rate(&input, &[DATA], CLOCK, 0);
        let _ = std::fs::remove_file(&at);
        assert!(
            (got - want).abs() < want * 0.05,
            "{got} bits per second against {want}"
        );
    }

    /// The same over a window the clock wraps in.
    #[test]
    fn the_rate_is_measured_across_a_wrap_of_the_clock() {
        let mut out = Vec::new();
        let mut n = 0u16;
        let from = PCR_WRAP - 3 * 90_000;
        for tick in 0..10 * PER_SECOND {
            let at = (from + tick as i64 * 90_000 / PER_SECOND as i64) % PCR_WRAP;
            out.extend_from_slice(&clock_packet(at));
            for _ in 0..BETWEEN {
                out.extend_from_slice(&data_packet(n));
                n += 1;
            }
        }
        let at = std::env::temp_dir().join("smartcut-carousel-wrap.ts");
        std::fs::write(&at, &out).expect("write the sample");
        let input = crate::input::Input::plain(&at.to_string_lossy());
        let want = (PER_SECOND * BETWEEN * PACKET * 8) as f64;
        let got = rate(&input, &[DATA], CLOCK, 0);
        assert!(
            (got - want).abs() < want * 0.05,
            "{got} bits per second against {want}"
        );
        let _ = std::fs::remove_file(&at);
    }

    /// Not across the seam of two recordings joined end to end, where the
    /// clock goes back: read as one clock, that was a day of it and a rate of
    /// next to nothing.
    #[test]
    fn the_rate_is_not_measured_across_a_seam() {
        let mut out = Vec::new();
        let mut n = 0u16;
        let mut seam = 0;
        for tick in 0..10 * PER_SECOND {
            if tick == 5 * PER_SECOND {
                seam = out.len();
            }
            // The second recording began twenty seconds before the first
            // ended: further back than the window runs on.
            let back = if tick >= 5 * PER_SECOND { 20 * 90_000 } else { 0 };
            let at = 100 * 90_000 + tick as i64 * 90_000 / PER_SECOND as i64 - back;
            out.extend_from_slice(&clock_packet(at));
            for _ in 0..BETWEEN {
                out.extend_from_slice(&data_packet(n));
                n += 1;
            }
        }
        let at = std::env::temp_dir().join("smartcut-carousel-seam.ts");
        std::fs::write(&at, &out).expect("write the sample");
        let path = at.to_string_lossy().to_string();
        let want = (PER_SECOND * BETWEEN * PACKET * 8) as f64;
        let plain = crate::input::Input::plain(&path);
        assert!(rate(&plain, &[DATA], CLOCK, 0) < want * 0.01);
        let mut joined = plain.clone();
        joined.url = format!("restamp:cat188;0:0:0,{seam}:{}:{}|{path}", 25 * 90_000, 5 * 90_000);
        let got = rate(&joined, &[DATA], CLOCK, 0);
        assert!((got - want).abs() < want * 0.05, "{got} bits per second against {want}");
        let _ = std::fs::remove_file(&at);
    }
}
