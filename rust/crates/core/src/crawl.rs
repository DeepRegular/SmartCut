//! Carrying a broadcast's crawl (文字スーパー) into a cut.
//!
//! The text is the captions' and [`crate::caption`] reads it. What differs is
//! how it is sent: a PES packet of `private_stream_2`, which has no header
//! and so no presentation time. A receiver puts a statement up as it arrives.
//!
//! So a crawl's packet is given the decode time of the picture it was sent
//! behind ([`Timed`]), in the cut and in the editor's preview (`subs.rs`)
//! alike, and from there it travels as a caption does. The time only places
//! the packet among the output's: libavformat's muxer keeps the stream id it
//! came with, and a `private_stream_2` packet is written with no time in it,
//! as it was sent.
//!
//! And a crawl left up at the end of a range is taken down where the next one
//! opens ([`Shown`]). A caption is not: its next statement is seconds away.
//! A crawl's may be hours away.

use std::collections::{BTreeMap, HashMap, VecDeque};

use ffmpeg_next as ff;

use crate::caption::{self, Left};

/// How far a picture's decode time may be from the one before it and be taken
/// at once. One further off is passed over, and believed where the next is
/// not back on the clock: a recording can really stand still or start again,
/// and a damaged time is one picture's.
const STRAY: f64 = 2.0;

/// A read of a recording in which the crawl's packets are given times.
///
/// **By when each picture is decoded**, which only climbs, so that a look back
/// in front of a range and the segments place one packet at one instant,
/// wherever each began to read. By the entry points alone, a packet was up to
/// a GOP earlier than it was sent. A broadcast's GOP is half a second, but one
/// put through an encoder with its captions kept has ten: what was sent well
/// inside a range was timed in front of it, past where the look back stops
/// reading ([`crate::cut`]), and half of a range's statements were lost.
///
/// **And by where the two lie in the file, not by which was handed over
/// first.** A picture comes out of the demuxer once the next one's bytes have
/// begun, after everything that was sent inside it. So each packet waits for
/// the next picture handed over, which may be the one it was sent behind.
/// Timed by the last one handed over, what is sent inside a recording's first
/// picture had none -- and that is where a cut writes the line its first
/// range opens on, which a cut of that cut then left out.
pub(crate) struct Timed<I: Iterator> {
    inner: I,
    video: usize,
    crawls: Vec<usize>,
    clock: Clock,
    /// Crawl packets waiting for the next picture.
    held: Vec<I::Item>,
    ready: VecDeque<I::Item>,
    over: bool,
}

/// The last picture's decode time, in its stream's ticks and in seconds.
#[derive(Default)]
struct Clock {
    now: Option<(i64, f64)>,
    strayed: bool,
}

impl Clock {
    fn seen(&mut self, ticks: i64, at: f64) {
        let far = self.now.is_some_and(|(_, was)| (at - was).abs() > STRAY);
        if far && !self.strayed {
            self.strayed = true;
            return;
        }
        self.strayed = false;
        self.now = Some((ticks, at));
    }
}

impl<I: Iterator> Timed<I> {
    /// Over `inner`, for the crawls on streams `crawls`, by the pictures of
    /// stream `video`. With no crawl every packet goes through as it is.
    pub(crate) fn new(inner: I, video: usize, crawls: Vec<usize>) -> Self {
        Timed {
            inner,
            video,
            crawls,
            clock: Clock::default(),
            held: Vec::new(),
            ready: VecDeque::new(),
            over: false,
        }
    }

    /// The read below.
    pub(crate) fn inner(&self) -> &I {
        &self.inner
    }
}

impl<'a, I> Timed<I>
where
    I: Iterator<Item = (ff::format::stream::Stream<'a>, ff::Packet)>,
{
    /// Let the held packets go: those lying at or past byte `from` with the
    /// clock's time, those in front of it with `before`.
    fn release(&mut self, before: Option<(i64, f64)>, from: Option<isize>) {
        for (stream, mut packet) in self.held.drain(..) {
            let behind = from.is_some_and(|from| packet.position() >= from);
            // Left with none in front of the first picture: nothing to say
            // when it was sent. Every stream of a transport stream counts in
            // the same ticks.
            if let Some((ticks, _)) = if behind { self.clock.now } else { before } {
                packet.set_pts(Some(ticks));
                packet.set_dts(Some(ticks));
            }
            self.ready.push_back((stream, packet));
        }
    }
}

impl<'a, I> Iterator for Timed<I>
where
    I: Iterator<Item = (ff::format::stream::Stream<'a>, ff::Packet)>,
{
    type Item = I::Item;

    fn next(&mut self) -> Option<Self::Item> {
        if self.crawls.is_empty() {
            return self.inner.next();
        }
        loop {
            if let Some(ready) = self.ready.pop_front() {
                return Some(ready);
            }
            if self.over {
                return None;
            }
            let Some((stream, packet)) = self.inner.next() else {
                self.over = true;
                self.release(self.clock.now, None);
                continue;
            };
            if stream.index() == self.video {
                let before = self.clock.now;
                if let Some(dts) = packet.dts() {
                    self.clock.seen(dts, dts as f64 * f64::from(stream.time_base()));
                }
                let from = Some(packet.position()).filter(|&p| p >= 0);
                self.release(before, from);
                self.ready.push_back((stream, packet));
            } else if packet.pts().is_none() && self.crawls.contains(&stream.index()) {
                self.held.push((stream, packet));
            } else {
                return Some((stream, packet));
            }
        }
    }
}

/// `bytes` as a packet otherwise like `like`: its times, its flags and, what
/// matters, the stream id it was sent with, which libavformat keeps beside
/// the packet and writes the next one under.
pub(crate) fn with_data(like: &ff::Packet, bytes: &[u8]) -> ff::Packet {
    use ff::packet::{Mut, Ref};
    let mut packet = ff::Packet::copy(bytes);
    // SAFETY: both are packets this program owns, and the call copies the
    // properties alone. Where it runs out of memory the packet goes without.
    unsafe {
        ff::ffi::av_packet_copy_props(packet.as_mut_ptr(), like.as_ptr());
    }
    packet
}

/// What a crawl track has left on the screen of whoever plays the output.
#[derive(Default)]
pub(crate) struct Shown {
    layouts: HashMap<u8, caption::Layout>,
    /// Per language, the id of the statement that is up and the packet that
    /// sent it.
    up: BTreeMap<u8, (u8, ff::Packet)>,
}

impl Shown {
    /// A packet written to the track.
    pub(crate) fn wrote(&mut self, packet: &ff::Packet) {
        let Some(data) = packet.data() else { return };
        caption::data_groups(data, |id, body| {
            if !caption::is_statement(id) {
                return;
            }
            let language = id & 0x0F;
            let layout = self.layouts.entry(language).or_default();
            // As it is sent, not once its own waits have passed: one that
            // turns pages or takes itself down does it on a receiver's clock,
            // which a range's end does not stop, and what was left of it ran
            // on into the next. A clear of a plane already empty is nothing.
            match caption::left_up(layout, body, 0.0) {
                None => {}
                Some(Left::Nothing) => {
                    self.up.remove(&language);
                }
                Some(_) => {
                    self.up.insert(language, (id, packet.clone()));
                }
            }
        });
    }

    /// The packets that take down what is up.
    pub(crate) fn clears(&self) -> Vec<ff::Packet> {
        self.up
            .values()
            .map(|(id, packet)| with_data(packet, &caption::clear(*id)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crawl_is_timed_by_the_picture_before_it() {
        let mut clock = Clock::default();
        clock.seen(90, 1.0);
        clock.seen(135, 1.5);
        assert_eq!(clock.now, Some((135, 1.5)));
        // One damaged time is passed over.
        clock.seen(9_000, 5_000.0);
        assert_eq!(clock.now, Some((135, 1.5)));
        clock.seen(225, 2.5);
        assert_eq!(clock.now, Some((225, 2.5)));
        // Two in a row are where the recording has gone.
        clock.seen(9_000, 5_000.0);
        clock.seen(9_045, 5_000.5);
        assert_eq!(clock.now, Some((9_045, 5_000.5)));
    }

    /// A statement left up is taken down by one that clears, in its own
    /// language and nothing else, and a track with nothing up says nothing.
    #[test]
    fn a_crawl_left_up_is_taken_down() {
        crate::init().expect("libav");
        let mut shown = Shown::default();
        assert!(shown.clears().is_empty());
        let line = |id: u8, text: &[u8]| ff::Packet::copy(&caption::packed(0x81, id, text));
        shown.wrote(&line(1, &[0x0C, 0x30, 0x21, 0x30, 0x22]));
        shown.wrote(&line(0x22, &[0x0C, 0x30, 0x21]));
        let clears = shown.clears();
        assert_eq!(clears.len(), 2);
        // What it writes is read back as taking the line down.
        for packet in &clears {
            shown.wrote(packet);
        }
        assert!(shown.clears().is_empty());
        // One that takes itself down may still be waiting to, and one that
        // waits to go up may yet.
        shown.wrote(&line(1, &[0x0C, 0x30, 0x21, 0x9D, 0x20, 0x54, 0x0C]));
        assert_eq!(shown.clears().len(), 1);
        shown.wrote(&line(1, &[0x0C]));
        assert!(shown.clears().is_empty());
        shown.wrote(&line(1, &[0x0C, 0x9D, 0x20, 0x54, 0x30, 0x21]));
        assert_eq!(shown.clears().len(), 1);
    }

    /// The stream id is what makes the muxer write the packet with no time.
    #[test]
    fn a_packet_made_here_keeps_the_stream_id() {
        use ff::packet::{Mut, Ref};
        crate::init().expect("libav");
        let kind = ff::ffi::AVPacketSideDataType::AV_PKT_DATA_MPEGTS_STREAM_ID;
        let mut sent = ff::Packet::copy(&[1, 2, 3]);
        sent.set_pts(Some(90));
        unsafe {
            let at = ff::ffi::av_packet_new_side_data(sent.as_mut_ptr(), kind, 1);
            assert!(!at.is_null());
            *at = 0xBF;
        }
        let made = with_data(&sent, &[4, 5]);
        assert_eq!((made.data(), made.pts()), (Some(&[4u8, 5][..]), Some(90)));
        let id = unsafe {
            let mut size = 0;
            let at = ff::ffi::av_packet_get_side_data(made.as_ptr(), kind, &mut size);
            assert_eq!(size, 1);
            *at
        };
        assert_eq!(id, 0xBF);
    }
}
