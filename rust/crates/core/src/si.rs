//! The tables a broadcast carries about itself, and how to keep them.
//!
//! A recording is not only pictures and sound. Around them the broadcaster
//! sends a description of what is being sent: which service this is and what
//! it is called, what each PID contains and how to read it, which programme
//! is on now and which follows, and what time it is. Those are the tables --
//! PAT, PMT, SDT, EIT, TOT -- and they are what a recorder's library view,
//! a player's channel display and every downstream tool actually read.
//!
//! None of it survives a mux. libavformat writes its own PAT, PMT and SDT
//! from what it knows, which is the streams and nothing else: the caption
//! keeps its ARIB descriptors because the muxer knows that codec, and
//! everything else -- the audio's component tag, the copy-control
//! descriptor, the superimpose stream's identity -- is simply not written.
//! EIT and TOT are worse than lost: asked to copy PID 0x12 the muxer accepts
//! it as an anonymous private stream and puts it on a PID of its own
//! choosing, where nothing will ever look for it.
//!
//! So the tables are put back afterwards, by one pass over the finished file:
//!
//!   * the PMT is rebuilt with the recording's own descriptors,
//!   * the SDT is replaced with the recording's own section, which is how
//!     the service name arrives in ARIB's own character encoding without
//!     this program having to understand a byte of it,
//!   * EIT present/following and TOT are injected on the PIDs they belong
//!     on, taken from the recording at the point each kept range starts,
//!   * and every stream is put back on the PID it arrived on.
//!
//! What is put back is trimmed to what the file turned out to hold. The
//! recording describes a data broadcast, a superimposed crawl and every
//! sound track it was sent with; a cut carries the pictures, the sound and
//! the subtitles. A descriptor that names one of the streams left behind
//! would have the output announce something a player can then go looking
//! for and never find, so those come out -- of the map and of the programme
//! description alike.
//!
//! The pass is byte-level on purpose. Sections are not timed -- they carry
//! no PTS and are meant to be repeated -- so nothing here has to be spliced,
//! only placed and given a continuity counter that follows on.

use anyhow::{anyhow, bail, Context, Result};
use std::collections::{HashMap, HashSet};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};

/// One transport packet. The whole format is built on this being fixed.
pub const PACKET: usize = 188;

/// What one packet occupies on a Blu-ray. BDAV writes the same 188 bytes
/// behind four more that hold the time the packet arrived, so the packets are
/// where they always were and the spacing between them is not. Only the
/// reading side ever meets this: what is written out is a transport stream.
pub const M2TS_PACKET: usize = 192;

const PID_PAT: u16 = 0x0000;
/// Where the multiplex describes itself: which networks and which transport
/// streams, and -- the reason this is read at all -- which button on a
/// remote control each of them is behind. See [`ts_information`].
const PID_NIT: u16 = 0x0010;
const PID_SDT: u16 = 0x0011;
const PID_EIT: u16 = 0x0012;
const PID_TDT: u16 = 0x0014;
/// Where a partial transport stream says what it is. Reserved for exactly
/// this and nothing else, which is why a recording never carries it.
const PID_SIT: u16 = 0x001F;

/// The PID a Blu-ray keeps its clock on.
///
/// Blu-ray numbers the streams of a transport stream itself -- pictures on
/// 0x1011, sound from 0x1100 -- and 0x1001 is the one it sets aside for the
/// clock. Both reference discs put the clock there rather than in the
/// pictures' own packets, which is where a broadcast normally carries it and
/// where libavformat leaves it. See [`graft`].
pub const BDAV_PCR_PID: u16 = 0x1001;

const TABLE_PAT: u8 = 0x00;
const TABLE_PMT: u8 = 0x02;
/// Network information for the network this transport stream is on.
const TABLE_NIT_ACTUAL: u8 = 0x40;
/// Service description for services in *this* transport stream.
const TABLE_SDT_ACTUAL: u8 = 0x42;
/// Event information, present and following, for this transport stream.
/// What a player shows as the programme it is playing. The recorded
/// service's own schedule (0x50..0x5F) is carried across too, for its guide;
/// the other streams' (0x60..0x6F) is left behind. See [`is_own_schedule`].
const TABLE_EIT_PF_ACTUAL: u8 = 0x4E;
/// The first and last table ids of the programme guide for the stream a
/// recording is of: eight days of what is coming up, in the basic tables and
/// the extended ones. See [`is_own_schedule`].
const TABLE_EIT_SCHEDULE_FIRST: u8 = 0x50;
const TABLE_EIT_SCHEDULE_LAST: u8 = 0x5F;
/// Selection information: everything a partial transport stream says about
/// itself, in the one table that replaces the rest.
const TABLE_SIT: u8 = 0x7F;
const TABLE_TDT: u8 = 0x70;
const TABLE_TOT: u8 = 0x73;

/// Descriptor tags that must not be carried across into a rebuilt map, or
/// into the one table a partial transport stream describes itself with.
///
/// Two of them are about scrambling a cut does not have. 0x09 is the
/// conditional access descriptor -- it says where the entitlement messages
/// are and which system scrambles the service -- and 0xF6 is the same thing
/// in ARIB's own words, the access control descriptor. A Japanese broadcast
/// carries one of each in the programme loop and another pair beside the
/// captions, and a disc written with them left in announced an ECM stream on
/// a PID the disc does not have, in a file nothing had scrambled.
///
/// The other three are the conditions the broadcast was sent under: 0xC1 says
/// how many times it may be copied, 0xDE whether it may be kept at all, and
/// 0xC8 how a decoder is to handle the pictures of a service that is being
/// received off the air. **None of them is about the file.** A cut is made
/// from a recording already descrambled and already on a disk; restating the
/// terms of the transmission in the map of something that is no longer a
/// transmission describes a situation that has not existed since before the
/// recording was made.
///
/// Read off the authoring tool's own discs, which strip all five and leave
/// the programme loop empty: what its map carries is the stream identifier of
/// each stream, the data component descriptor beside the captions, and the
/// language of the sound. The recorder's own discs keep the last three in the
/// map and add a sixth of their own; between the two, the tool that was
/// handed a file is the one in the same position as this.
///
/// **Neither of them carries the copy control in its selection information
/// either**, which is the other place a recording states it -- the event's
/// own descriptor loop rather than the map's. So it goes from both; see
/// [`present_event`].
const DROP_DESCRIPTORS: [u8; 5] = [0x09, 0xC1, 0xC8, 0xDE, 0xF6];

/// Which account of itself a finished cut carries.
///
/// A recording is a slice out of a multiplex, and there are two established
/// ways to write one down. A partial transport stream -- what a recorder
/// writes, what DVB describes in EN 300 468 Annex C and ARIB in TR-B15 --
/// says everything in one table, the SIT, and carries none of the tables
/// that describe a live multiplex. Keeping the broadcast's own SDT, EIT and
/// TOT instead says the same things in the shape they arrived in, which is
/// what the tools built around Japanese recordings read.
///
/// Which of the two is right depends on where the cut is going rather than
/// on anybody's preference, so neither is *the* default; see
/// [`crate::cut::tables_for`]. A Blu-ray clip has to be a partial stream --
/// that is what the format is -- and a `.ts` is opened by players and
/// recorder software that read SDT and EIT and know nothing of a SIT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tables {
    /// The muxer's own, which describe the streams and nothing else.
    Muxer,
    /// The recording's own SDT, EIT and TOT, put back where they belong.
    Broadcast,
    /// One selection information table, the way a recording is written down.
    Partial,
}

impl Tables {
    pub fn as_str(self) -> &'static str {
        match self {
            Tables::Muxer => "muxer",
            Tables::Broadcast => "broadcast",
            Tables::Partial => "partial",
        }
    }
}

/// Whether a byte offset holds a packet, checked the way a demuxer checks.
///
/// One sync byte proves nothing -- 0x47 is a perfectly ordinary payload byte.
/// A run of them at exactly the packet spacing does.
pub(crate) fn sync_at(buf: &[u8], at: usize, stride: usize) -> bool {
    (0..5).all(|k| buf.get(at + k * stride) == Some(&0x47))
}

/// Find the first packet boundary in `buf`, for a stream already known to be
/// spaced `stride` apart.
fn find_sync(buf: &[u8], stride: usize) -> Option<usize> {
    (0..buf.len().min(stride * 8)).find(|&i| sync_at(buf, i, stride))
}

/// [`find_sync`], and on past a longer piece of damage: a disk's bad sector is
/// 4096 bytes of noughts, more than twice as far as that looks, and the
/// readers of the tables gave up there with what they had.
pub(crate) fn sync_on(buf: &[u8], stride: usize) -> Option<usize> {
    find_sync(buf, stride)
        .or_else(|| (0..buf.len()).find(|&i| sync_at(buf, i, stride)))
        .map(|at| past_the_stamp(buf, at, stride))
}

/// Where the packets themselves begin, for a run of 0x47 at `at` that may be
/// the arrival stamps'.
fn past_the_stamp(buf: &[u8], at: usize, stride: usize) -> usize {
    // The first of the four bytes in front of a 192-byte packet holds
    // the copy permission and the top of the arrival clock, and with
    // a permission of 01 it reads 0x47 for most of a second at a
    // time: a run found there is the header's, four bytes early.
    // The second holds the clock's next eight bits, which stay put
    // for a couple of milliseconds -- five packets and more of a
    // broadcast -- and read 0x47 one recording in 256: a run three
    // bytes early. So of the runs in the four bytes behind the
    // first, the one that keeps going is the packets', and where
    // more than one does, the last of them. Only three, four bytes
    // on, or none: one or two bytes past a packet's sync byte is its
    // PID, which reads 0x47 in every packet of a stream numbered
    // 0x?47 -- a run as long as the packets' own, and the later.
    if stride != M2TS_PACKET {
        return at;
    }
    let held = |at: usize| {
        (0..64)
            .take_while(|k| buf.get(at + k * stride) == Some(&0x47))
            .count()
    };
    let best = [0, 3, 4]
        .into_iter()
        .filter(|d| sync_at(buf, at + d, stride))
        .max_by_key(|d| (held(at + d), *d))
        .unwrap_or(0);
    at + best
}

/// Where the packets start and how far apart they are.
///
/// Five in a row at the same spacing is what settles it. A recording is
/// either a transport stream, packet after packet, or the same packets with
/// four bytes of arrival time in front of each -- which is what a Blu-ray
/// recording is, and what a `.m2ts` taken off one still is. Nothing else
/// gets this far: libavformat has already agreed the file is MPEG-TS.
pub(crate) fn framing(buf: &[u8]) -> Option<(usize, usize)> {
    [PACKET, M2TS_PACKET]
        .into_iter()
        .find_map(|stride| find_sync(buf, stride).map(|at| (at, stride)))
        .map(|(at, stride)| (past_the_stamp(buf, at, stride), stride))
}

/// [`framing`], past the damage `buf` may open on: a bad read just behind
/// the first packet of a range left it without its guide, its time of day and
/// its data broadcast. Looked for over 64 KB and no further, since a file
/// that is no transport stream at all is asked about as well.
pub(crate) fn boundary(buf: &[u8]) -> Option<(usize, usize)> {
    (0..buf.len().min(1 << 16)).step_by(PACKET).find_map(|from| {
        let (at, stride) = framing(&buf[from..])?;
        Some((from + at, stride))
    })
}

/// [`boundary`], as far as `buf` goes: for a range of what is known to be a
/// transport stream, with more than 64 KB of it unread behind its opening.
pub(crate) fn boundary_in(buf: &[u8]) -> Option<(usize, usize)> {
    (0..buf.len()).step_by(1 << 16).find_map(|from| {
        let (at, stride) = boundary(&buf[from..])?;
        Some((from + at, stride))
    })
}

pub(crate) fn pid_of(p: &[u8]) -> u16 {
    (((p[1] & 0x1F) as u16) << 8) | p[2] as u16
}

/// Where a packet's payload starts, or `None` when it carries none.
fn payload_start(p: &[u8]) -> Option<usize> {
    let afc = (p[3] >> 4) & 0x03;
    let start = match afc {
        1 => 4,
        3 => 5 + p[4] as usize,
        _ => return None, // 0 is reserved, 2 is adaptation field only
    };
    (start < PACKET).then_some(start)
}

/// The presentation time of the picture whose stream this packet opens, in
/// 90 kHz ticks: only a packet that starts a video PES with a time on it.
fn video_pts(p: &[u8]) -> Option<i64> {
    if p[1] & 0x40 == 0 {
        return None;
    }
    let pes = p.get(payload_start(p)?..)?;
    if pes.len() < 14 || pes[..3] != [0, 0, 1] || !matches!(pes[3], 0xE0..=0xEF | 0xFD) {
        return None;
    }
    if pes[7] & 0x80 == 0 {
        return None;
    }
    let t = &pes[9..14];
    Some(
        (i64::from(t[0] >> 1 & 0x07) << 30)
            | (i64::from(t[1]) << 22)
            | (i64::from(t[2] >> 1) << 15)
            | (i64::from(t[3]) << 7)
            | i64::from(t[4] >> 1),
    )
}

/// The program clock reference this packet carries, in 90 kHz ticks.
///
/// The clock is the only timeline the finished file has that can be read
/// without decoding anything, which is what decides where an injected
/// section goes.
pub(crate) fn pcr_of(p: &[u8]) -> Option<i64> {
    let afc = (p[3] >> 4) & 0x03;
    if afc < 2 || p[4] < 7 {
        return None;
    }
    if p[5] & 0x10 == 0 {
        return None;
    }
    let base = ((p[6] as i64) << 25)
        | ((p[7] as i64) << 17)
        | ((p[8] as i64) << 9)
        | ((p[9] as i64) << 1)
        | ((p[10] as i64) >> 7);
    Some(base)
}

/// How far from the last clock reading, either way, a sound one may be and be
/// taken unasked: a second, where references are a tenth of one apart. One
/// further off is a hole in the recording, a clock the station set again --
/// or one flipped bit in a packet the receiver did not mark. See [`flipped`].
pub(crate) const LEAP: i64 = 90_000;

/// Whether two clock readings are within [`LEAP`] of each other, either way.
pub(crate) fn within_a_leap(a: i64, b: i64) -> bool {
    use crate::carousel::on_from;
    on_from(a, b) <= LEAP || on_from(b, a) <= LEAP
}

/// Whether a reading over [`LEAP`] from `was`, the last, is a flipped bit
/// rather than the clock: the one after it is back beside the last. A clock
/// that really steps does not come back, and is followed at once; only one set
/// back by hardly more than [`LEAP`] is followed a reading later. Taken for
/// the clock, one such bit put it hours on, or a wrap on, and ended the data
/// broadcast for the rest of its range.
pub(crate) fn flipped(was: i64, next: Option<i64>) -> bool {
    next.is_some_and(|next| within_a_leap(was, next))
}

/// The clock reading of a packet on `pid` that the receiver did not mark
/// damaged.
pub(crate) fn sound_clock(p: &[u8], pid: u16) -> Option<i64> {
    (p[0] == 0x47 && p[1] & 0x80 == 0 && pid_of(p) == pid)
        .then(|| pcr_of(p))
        .flatten()
}

/// Take the clock reference out of the packet that carries it.
///
/// The six bytes come away and the flag that said they were there is
/// cleared; the room they took becomes stuffing, so the adaptation field is
/// the length it was and the payload behind it has not moved a byte. What
/// comes back goes into a packet of its own; see [`pcr_packet`].
fn take_pcr(p: &mut [u8]) -> Option<[u8; 6]> {
    if (p[3] >> 4) & 0x03 < 2 || p[4] < 7 || p[5] & 0x10 == 0 {
        return None;
    }
    let mut out = [0u8; 6];
    out.copy_from_slice(p.get(6..12)?);
    p[5] &= !0x10;
    p[6..12].fill(0xFF);
    Some(out)
}

/// A packet carrying a clock reference and nothing else.
///
/// All adaptation field and no payload, which is what a stream whose clock
/// has a PID to itself is made of. A packet with no payload does not advance
/// the continuity counter -- there is no payload for a decoder to have
/// missed -- so the field stays at nought, which is what both reference
/// discs have on theirs.
fn pcr_packet(pid: u16, pcr: &[u8; 6]) -> [u8; PACKET] {
    let mut p = [0xFFu8; PACKET];
    p[0] = 0x47;
    p[1] = ((pid >> 8) as u8) & 0x1F;
    p[2] = pid as u8;
    p[3] = 0x20;
    p[4] = (PACKET - 5) as u8;
    p[5] = 0x10;
    p[6..12].copy_from_slice(pcr);
    p
}

/// CRC-32/MPEG-2, which every section ends with and no section is accepted
/// without.
pub(crate) fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= (b as u32) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04C1_1DB7
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn section_len(sec: &[u8]) -> Option<usize> {
    (sec.len() >= 3).then(|| 3 + ((((sec[1] & 0x0F) as usize) << 8) | sec[2] as usize))
}

/// Reassemble sections arriving on one PID.
///
/// Sections are not packets: one packet can end a section and begin the next,
/// and a long section spans several packets. The pointer field in the first
/// payload byte of a unit-start packet says how far in the new section
/// begins, which is the whole of the trick.
#[derive(Default)]
struct SectionReader {
    buf: Vec<u8>,
    filling: bool,
    /// The last packet that went on with a section. One may be sent twice
    /// (ISO 13818-1, 2.4.3.3), and read twice it spoiled the section.
    went_on: Vec<u8>,
}

impl SectionReader {
    fn feed(&mut self, packet: &[u8], mut visit: impl FnMut(&[u8])) {
        let Some(start) = payload_start(packet) else {
            return;
        };
        let unit_start = packet[1] & 0x40 != 0;
        let mut data = &packet[start..];
        if unit_start {
            let Some(&pointer) = data.first() else { return };
            let pointer = pointer as usize;
            if self.filling && pointer > 0 {
                if let Some(tail) = data.get(1..1 + pointer) {
                    self.buf.extend_from_slice(tail);
                    self.drain(&mut visit);
                }
            }
            self.buf.clear();
            // A pointer past the end of the packet says nowhere a section
            // begins, and what follows on the next packets is the middle of
            // one: read as the start of a section, a table with no CRC to
            // check it by would be taken off those bytes.
            let Some(rest) = data.get(1 + pointer..) else {
                self.filling = false;
                return;
            };
            self.filling = true;
            data = rest;
            self.went_on.clear();
        } else if !self.filling || self.went_on == packet {
            return;
        } else {
            self.went_on.clear();
            self.went_on.extend_from_slice(packet);
        }
        self.buf.extend_from_slice(data);
        self.drain(&mut visit);
    }

    /// Hand over every whole section the buffer now holds.
    fn drain(&mut self, visit: &mut impl FnMut(&[u8])) {
        loop {
            // 0xFF is stuffing: the rest of the payload is padding.
            if self.buf.first().is_none_or(|&b| b == 0xFF) {
                self.filling = false;
                self.buf.clear();
                return;
            }
            let Some(len) = section_len(&self.buf) else {
                return;
            };
            if self.buf.len() < len {
                return;
            }
            let sec: Vec<u8> = self.buf.drain(..len).collect();
            // The syntax indicator says whether the section ends in a CRC.
            // Almost everything here does; time and date is the exception,
            // being short enough that the standard did not think it worth
            // one, and checking it for a CRC it never had would throw away
            // the only table that says when the recording was made.
            // The bit alone is not to be trusted, though: one flip of it
            // would let a damaged map through unchecked, and it would go
            // out re-signed with a fresh CRC. The tables that must have the
            // syntax are held to it, and the offset table, which carries a
            // CRC whatever its bit says, is checked.
            let crc = || sec.len() > 4 && crc32(&sec) == 0;
            let checked = match sec[0] {
                TABLE_TOT => crc(),
                0x00 | 0x02 | 0x40..=0x42 | 0x46 | 0x4E..=0x6F | 0x7F => {
                    sec[1] & 0x80 != 0 && crc()
                }
                _ if sec[1] & 0x80 == 0 => sec.len() >= 3,
                _ => crc(),
            };
            if checked {
                visit(&sec);
            }
        }
    }
}

/// One elementary stream, as the recording's own PMT describes it.
#[derive(Debug, Clone)]
pub struct ElementaryStream {
    pub pid: u16,
    pub stream_type: u8,
    /// The descriptor loop, minus anything in [`DROP_DESCRIPTORS`].
    pub descriptors: Vec<u8>,
}

impl ElementaryStream {
    /// The component tag, which is how ARIB names a stream: 0x00 the main
    /// video, 0x10 the main audio and 0x11 the second, 0x30..0x37 the
    /// captions and 0x38..0x3F the superimposed crawls.
    pub fn component_tag(&self) -> Option<u8> {
        descriptor(&self.descriptors, 0x52).and_then(|d| d.first().copied())
    }

    /// What kind of data the stream carries, out of the data component
    /// descriptor: 0x0008 is ARIB STD-B24, the character code a high
    /// definition broadcast writes its captions and its crawls in.
    ///
    /// A 4K recording carries neither this descriptor nor that code. Its
    /// subtitles are TTML -- an XML document per caption -- and the stream
    /// is described by a language and a byte this program has no use for.
    /// So "has the descriptor" is the question rather than "which code",
    /// and the absence of it is what says the text is not ARIB's.
    pub fn data_component_id(&self) -> Option<u16> {
        descriptor(&self.descriptors, 0xFD)
            .filter(|d| d.len() >= 2)
            .map(|d| u16::from_be_bytes([d[0], d[1]]))
    }

    /// What a receiver goes by, in a carousel's data component descriptor,
    /// to tell whether it can present the carousel and how to start it.
    ///
    /// The data_component_id names the coding -- the multimedia profile of
    /// one kind of network: the sampled stations say 0x0007, 0x000B and
    /// 0x000C -- and for those the info after it (ARIB STD-B24's
    /// additional_arib_bxml_info) says whether this component is the entry
    /// into the broadcast, whether it starts on its own, the screen it is
    /// written for and the version of the document language. That much is
    /// what this answers. The carousel info that follows it (cache and
    /// retrieval hints) is left out: one station rewrites it between
    /// programmes, and two recordings of one station are the same broadcast.
    /// For a coding this program does not know the layout of, the whole of
    /// the descriptor. `None` where there is no descriptor.
    pub fn data_coding(&self) -> Option<&[u8]> {
        let d = descriptor(&self.descriptors, 0xFD)?;
        if d.len() < 3 || !matches!(u16::from_be_bytes([d[0], d[1]]), 0x0007 | 0x000B | 0x000C)
        {
            return Some(d);
        }
        // transmission_format (2), entry_point_flag, ...: the rest of the
        // first byte is the start flag and the resolution, or reserved.
        let mut end = 3;
        if d[2] & 0x20 != 0 {
            // use_xml, default_version_flag, independent_flag,
            // style_for_tv_flag; then the BML version unless the default
            // one, and the B-XML version as well where XML is used.
            end = 4;
            if let Some(&flags) = d.get(3) {
                if flags & 0x40 == 0 {
                    end += if flags & 0x80 != 0 { 8 } else { 4 };
                }
            }
        }
        Some(&d[..end.min(d.len())])
    }
}

/// What the recording says about itself.
#[derive(Debug, Clone)]
pub struct Service {
    pub transport_stream_id: u16,
    pub original_network_id: u16,
    pub service_id: u16,
    pub service_type: u8,
    pub pmt_pid: u16,
    pub pcr_pid: u16,
    /// Programme-level descriptors from the PMT, minus the dropped ones.
    pub program_info: Vec<u8>,
    pub streams: Vec<ElementaryStream>,
    /// The SDT section for this service alone, ready to be written back.
    ///
    /// Kept as the bytes that arrived rather than as a decoded name. A
    /// service name is ARIB STD-B24 text, whose character set is neither
    /// UTF-8 nor anything a Rust `String` can hold without a table this
    /// program has no other use for -- and the muxer would only have to
    /// encode it again. Carrying the section across is exact and costs
    /// nothing.
    pub sdt: Option<Vec<u8>>,
    /// The transport stream information descriptor for this stream, whole,
    /// as the network information table carried it. See [`ts_information`].
    pub ts_information: Option<Vec<u8>>,
}

impl Service {
    pub fn stream(&self, pid: u16) -> Option<&ElementaryStream> {
        self.streams.iter().find(|s| s.pid == pid)
    }

    /// The same map with one descriptor gone from one stream's loop, for
    /// what the recording says about a stream that the cut no longer is --
    /// the Dolby Vision descriptor, 0xB0, on pictures written without it.
    pub fn without_stream_descriptor(&self, pid: u16, tag: u8) -> Service {
        let mut out = self.clone();
        for es in out.streams.iter_mut().filter(|es| es.pid == pid) {
            es.descriptors = drop_descriptors(&es.descriptors, &[tag]);
        }
        out
    }

    /// Which button on a remote control this transport stream is behind.
    pub fn remote_control_key(&self) -> Option<u8> {
        self.ts_information.as_deref().and_then(remote_control_key)
    }
}

/// The transport stream information descriptor, 0xCD.
///
/// ARIB's own, carried in the network information table beside each
/// transport stream it describes. It says which button on a remote control
/// the stream is behind, what the stream calls itself, and which services
/// are on it -- and it is the *only* place the button is written down. A
/// terrestrial service is numbered 1024 and up; the three digits a viewer
/// knows it by are built from that button and the service's own low bits,
/// and cannot be worked out from the service alone. See [`three_digit`].
///
/// ```text
///   0  remote_control_key_id    8
///   1  length_of_ts_name        6   then transmission_type_count in 2
///   2  ts_name_char             the length above
///      per transmission type:   a type, a count, and that many service ids
/// ```
fn remote_control_key(descriptor: &[u8]) -> Option<u8> {
    descriptor.first().copied().filter(|key| *key != 0)
}

/// Which services one of those descriptors names.
fn ts_information_services(descriptor: &[u8]) -> Vec<u16> {
    let mut out = Vec::new();
    let name_len = usize::from(descriptor.get(1).copied().unwrap_or(0) >> 2);
    let mut at = 2 + name_len;
    while at + 2 <= descriptor.len() {
        let count = usize::from(descriptor[at + 1]);
        at += 2;
        for _ in 0..count {
            let Some(pair) = descriptor.get(at..at + 2) else {
                return out;
            };
            out.push(u16::from_be_bytes([pair[0], pair[1]]));
            at += 2;
        }
    }
    out
}

/// Read the transport stream information descriptor out of a network
/// information section, for the stream that carries `service_id`.
///
/// A network table describes every transport stream on the network, so the
/// right entry has to be picked. The descriptor names its own services,
/// which settles it outright; a table with one stream in it settles it
/// anyway, which is what a recording of a single multiplex leaves.
fn ts_information(section: &[u8], service_id: u16) -> Option<Vec<u8>> {
    if *section.first()? != TABLE_NIT_ACTUAL {
        return None;
    }
    let end = section.len().checked_sub(4)?;
    let network_len = (usize::from(*section.get(8)? & 0x0F) << 8) | usize::from(*section.get(9)?);
    let mut at = 10 + network_len;
    let loop_len = (usize::from(*section.get(at)? & 0x0F) << 8) | usize::from(*section.get(at + 1)?);
    at += 2;
    let streams = section.get(at..(at + loop_len).min(end))?;
    let mut at = 0;
    let mut only = None;
    let mut streams_seen = 0;
    while at + 6 <= streams.len() {
        let len = (usize::from(streams[at + 4] & 0x0F) << 8) | usize::from(streams[at + 5]);
        let Some(body) = streams.get(at + 6..at + 6 + len) else {
            break;
        };
        at += 6 + len;
        streams_seen += 1;
        let Some(d) = descriptor(body, 0xCD) else {
            continue;
        };
        let named = ts_information_services(d);
        if named.contains(&service_id) {
            return Some(d.to_vec());
        }
        // One that names services, and not this one, is another stream's.
        if service_id == 0 || named.is_empty() {
            only = Some(d.to_vec());
        }
    }
    // And one stream in the section settles it only where the section is the
    // whole table: a network that describes its streams over several
    // sections can put one of them, somebody else's, in a section alone.
    only.filter(|_| streams_seen == 1 && section.get(7) == Some(&0))
}

/// Find one descriptor in a loop, by tag.
pub fn descriptor(loop_bytes: &[u8], tag: u8) -> Option<&[u8]> {
    let mut i = 0;
    while i + 2 <= loop_bytes.len() {
        let t = loop_bytes[i];
        let len = loop_bytes[i + 1] as usize;
        let body = loop_bytes.get(i + 2..i + 2 + len)?;
        if t == tag {
            return Some(body);
        }
        i += 2 + len;
    }
    None
}

/// The component a descriptor is about, when it is about one.
///
/// ARIB names streams by a one-byte tag rather than by PID, and three of the
/// descriptors a programme carries point at a stream that way: the component
/// and audio component descriptors say which stream they describe, and the
/// data content descriptor says which stream a viewer would enter the data
/// broadcast on. All three put the tag in the same place, third in the body.
///
/// Nothing else here refers to a stream. The event group descriptor points
/// at other *events*, and the series descriptor at other broadcasts; those
/// travel whole.
fn component_reference(tag: u8, body: &[u8]) -> Option<u8> {
    match tag {
        0x50 | 0xC4 | 0xC7 => body.get(2).copied(),
        _ => None,
    }
}

/// Which component tags the recording described, and which the cut carries.
///
/// The two are compared rather than the second used alone, because a
/// recording that names no components at all -- one that has been through a
/// muxer already, where the stream identifier descriptors did not survive --
/// would otherwise look like a cut that carries nothing, and every
/// descriptor naming a component would be thrown away on no evidence.
struct Components {
    described: HashSet<u8>,
    carried: HashSet<u8>,
}

impl Components {
    fn of(g: &Graft) -> Self {
        let described = g
            .service
            .streams
            .iter()
            .filter_map(|s| s.component_tag())
            .collect();
        let carried = g
            .streams
            .iter()
            // A downmixed track is not the track that was described; see
            // `GraftStream`. Its audio component descriptor names a channel
            // arrangement the output no longer has, so the tag counts as
            // uncarried and the descriptor goes with it.
            .filter(|gs| gs.faithful)
            .filter_map(|gs| g.service.stream(gs.was).and_then(|es| es.component_tag()))
            .collect();
        Components { described, carried }
    }

    /// Whether a descriptor about this component still describes the output.
    ///
    /// Only a component the recording itself described can be judged
    /// missing. One that appears nowhere in the recording's map is a
    /// disagreement between the broadcaster's own tables, and not something
    /// to settle here.
    fn still_true(&self, tag: u8) -> bool {
        self.carried.contains(&tag) || !self.described.contains(&tag)
    }
}

/// Copy a descriptor loop, leaving out anything that names a component the
/// cut does not carry.
///
/// A cut is a smaller file than the recording in more than length: the data
/// broadcast is gone, the superimposed crawl may be, a track the editor
/// switched off certainly is. The programme description that arrives with
/// the recording still speaks of all of them, and copied across whole it
/// would have the output announce an entry point into a data broadcast that
/// is not in the file. This is the same reasoning as [`DROP_DESCRIPTORS`],
/// applied to what the cut turned out to contain rather than to a fixed tag.
fn keep_carried(loop_bytes: &[u8], components: &Components) -> Vec<u8> {
    let mut out = Vec::with_capacity(loop_bytes.len());
    let mut i = 0;
    while i + 2 <= loop_bytes.len() {
        let tag = loop_bytes[i];
        let len = loop_bytes[i + 1] as usize;
        let Some(whole) = loop_bytes.get(i..i + 2 + len) else {
            break;
        };
        let keep = match component_reference(tag, &whole[2..]) {
            Some(component) => components.still_true(component),
            None => true,
        };
        if keep {
            out.extend_from_slice(whole);
        }
        i += 2 + len;
    }
    out
}

/// Add descriptors to a loop, leaving out any that are already in it.
///
/// A recording that already registers itself as HDMV -- one off a disc,
/// written back out as a transport stream -- says so once, not twice. The
/// comparison is of the whole descriptor and not of its tag alone: a
/// recording that registers itself as something else has said a different
/// thing, and the format identifier the cut's own stream types are to be
/// read by still has to be in there.
fn add_descriptors(into: &mut Vec<u8>, extra: &[u8]) {
    // Walked rather than searched for as a byte sequence: a descriptor's
    // body can hold anything, this one included, and a match that straddles
    // two of them is not a match at all.
    let holds = |loop_bytes: &[u8], want: &[u8]| {
        let mut i = 0;
        while i + 2 <= loop_bytes.len() {
            let len = loop_bytes[i + 1] as usize;
            let Some(whole) = loop_bytes.get(i..i + 2 + len) else {
                return false;
            };
            if whole == want {
                return true;
            }
            i += 2 + len;
        }
        false
    };
    let mut i = 0;
    while i + 2 <= extra.len() {
        let len = extra[i + 1] as usize;
        let Some(whole) = extra.get(i..i + 2 + len) else {
            break;
        };
        if !holds(into, whole) {
            into.extend_from_slice(whole);
        }
        i += 2 + len;
    }
}

/// Copy a descriptor loop, leaving out the tags that must not travel.
fn keep_descriptors(loop_bytes: &[u8]) -> Vec<u8> {
    drop_descriptors(loop_bytes, &DROP_DESCRIPTORS)
}

/// Copy a descriptor loop, leaving out the given tags.
fn drop_descriptors(loop_bytes: &[u8], drop: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(loop_bytes.len());
    let mut i = 0;
    while i + 2 <= loop_bytes.len() {
        let tag = loop_bytes[i];
        let len = loop_bytes[i + 1] as usize;
        let Some(whole) = loop_bytes.get(i..i + 2 + len) else {
            break;
        };
        if !drop.contains(&tag) {
            out.extend_from_slice(whole);
        }
        i += 2 + len;
    }
    out
}

/// How many of `wanted` a map actually describes.
///
/// The measure of whether a map is the right one; see [`read_service`]. An
/// empty `wanted` is satisfied by any map, which is what a caller that has
/// nothing particular to look for asks for.
fn names(service: &Service, wanted: &[u16]) -> usize {
    wanted
        .iter()
        .filter(|pid| service.streams.iter().any(|es| es.pid == **pid))
        .count()
}

/// Read the recording's own description of itself.
///
/// `video_pid` is the PID the pictures arrive on, and is how the recording's
/// own service is told apart from the others its PAT may name. Pass 0 when
/// it is not known; the first service whose map arrives is then taken.
///
/// `wanted` is the PIDs the caller is going to carry and therefore needs
/// described. **A recording's map is not fixed for the length of the
/// recording.** A station adds the caption stream to it when the programme
/// starts and takes it out again when the programme ends, and the same goes
/// for a second sound track: a recording that begins a few seconds early --
/// which is every recording -- opens on a map that names neither. Taking the
/// first map that arrives and asking no more of it wrote cuts whose caption
/// packets were all there and whose map did not mention them, so nothing
/// downstream could find them. Four of thirty-two stations sampled did this,
/// two of them changing the map inside the first second and two around eight
/// seconds in.
///
/// So the reading goes on until the map in hand names everything asked for,
/// and a later map that names more of it replaces the one before. A caller
/// with nothing to look for is answered by the first map, as before.
///
/// Only the head of the file is read: the tables repeat every few hundred
/// milliseconds, so a few megabytes is many copies of each. The window opens
/// further, once, when the first pass did not find everything -- a map that
/// changes does it near the start, and a recording that never names a stream
/// in its first minute was never going to.
/// The recording's own map, read for what it says about its streams rather
/// than to be written back.
///
/// **Nothing in an elementary stream says whether it is the subtitles or the
/// crawl.** Both are ARIB STD-B24 text under stream type 0x06, and libav
/// tells them apart only far enough to call one of them `arib_caption` and
/// the other `bin_data` -- which is also what it calls a 4K recording's
/// subtitles, that being neither. What separates the three is the component
/// tag the map carries, so the map is read here, once, and the streams it
/// describes are handed back for the caller to match against what the
/// demuxer found.
///
/// A window of its own, smaller than [`read_service`]'s: this is asked at
/// every open rather than at every cut, and a tag that is in the map at all
/// is in the first copy of it. A recording with no map -- a disc's clip
/// aside, anything that is not a transport stream -- answers with nothing,
/// and the caller falls back on what the demuxer alone could see.
///
/// **Unless the first copy of the map is not the whole of it.** `wanted` is
/// the streams the caller already knows are in the file, and a map that does
/// not name all of them is a map read before the broadcaster had finished
/// announcing the programme -- so the window opens once, as it does in
/// [`read_service`], and the better of the two answers is taken. A recording
/// whose map names everything the first time, which is nine in ten of them,
/// reads exactly what it read before.
pub fn stream_tags(
    input: &crate::input::Input,
    video_pid: u16,
    wanted: &[u16],
) -> Option<Service> {
    const NEAR: usize = 4 << 20;
    const FAR: usize = 16 << 20;
    let near = read_service_within(input, video_pid, wanted, NEAR).ok();
    if near
        .as_ref()
        .is_some_and(|s| names(s, wanted) == wanted.len())
    {
        return near;
    }
    match read_service_within(input, video_pid, wanted, FAR) {
        Ok(far) if near.as_ref().is_none_or(|n| names(&far, wanted) > names(n, wanted)) => Some(far),
        _ => near,
    }
}

/// What a broadcast says about one of the sound tracks it is sending.
///
/// A programme can arrive with more than one, and the two this corpus holds
/// are the two a viewer knows: a second language, and the commentary a
/// broadcaster sends for somebody who cannot see the picture. Nothing in the
/// sound itself tells them apart -- both are two channels of AAC at the same
/// rate, and a demuxer describes them identically -- so what separates them
/// is what the broadcast says, which is this.
#[derive(Debug, Clone)]
pub struct SoundTrack {
    /// How the map and the programme description both name the stream: 0x10
    /// the main sound, 0x11 the second.
    pub component_tag: u8,
    /// Whether the broadcaster calls this the main sound. Said outright in
    /// the descriptor rather than inferred from the tag, because it is the
    /// broadcaster's own answer to exactly this question.
    pub main: bool,
    /// The language it is in, as ISO 639 writes one.
    pub language: Option<String>,
    /// What the broadcaster calls it, in its own words -- 日本語, 英語,
    /// 音声解説. The one field here that says *which of the two kinds* of
    /// second track this is, since the arrangement and the language do not:
    /// a commentary track is stereo Japanese beside stereo Japanese.
    pub name: Option<String>,
    /// ARIB's own arrangement code: 0x01 one channel, 0x02 two programmes of
    /// one channel each, 0x03 stereo, 0x09 five and a low one.
    pub arrangement: u8,
}

/// How far in to look for the programme's description of its own sound.
///
/// Measured over the 37 recordings in a 400-recording corpus that carry more
/// than one sound track: the first description naming every track the map
/// names arrives between 3.6 and 15.3 megabytes in, 35 of the 37 of them
/// past twelve. The table repeats every couple of seconds, so the distance
/// is not the repeat rate -- it is that the recording opens on the end of
/// the programme before, whose description names one track and so is not an
/// answer to this at all.
const SOUND_WINDOW: usize = 16 << 20;

/// What the recording's own programme description says about its sound.
///
/// `wanted` is the component tags the map named, and is what makes this
/// answer about *this* programme. A recorder starts before the programme
/// does, so the description at the head of the file is the previous
/// programme's -- and a programme with one sound track describes one. So a
/// description that names fewer tags than the map carries is passed over
/// rather than half believed.
///
/// **Of those that name them all, the one on the air is taken, not the first
/// to arrive.** Present and following come as two sections on their own
/// schedules, and the following one -- the programme after this one -- is as
/// likely to come first. A recording of a programme with commentary, followed
/// on the air by a ball game with its stadium sound on the second track,
/// named its commentary 球場音声: 7 of the 54 two-track recordings in the
/// corpus took the next programme's description this way. So the window is
/// read to its end, and the description of the programme last seen present
/// is the answer; failing that, any present one; failing that -- a recording
/// that opens before its programme starts, on one whose description names
/// fewer tracks -- the first, which is then the following programme's, and
/// the right one.
///
/// Empty where the recording carries no such description: a cut this program
/// has already made, a clip off a disc, anything that is not a broadcast.
/// The caller then has the map's tags and nothing else, which still says
/// which track is the main one.
pub fn sound_tracks(
    input: &crate::input::Input,
    service_id: u16,
    wanted: &[u8],
) -> Vec<SoundTrack> {
    if wanted.is_empty() {
        return Vec::new();
    }
    let Ok(mut f) = input.open() else {
        return Vec::new();
    };
    let mut buf = vec![0u8; SOUND_WINDOW];
    let Ok(n) = read_fully(&mut f, &mut buf) else {
        return Vec::new();
    };
    buf.truncate(n);
    let Some((base, stride)) = boundary(&buf) else {
        return Vec::new();
    };

    let mut eit = SectionReader::default();
    // Every description that names every wanted tag, in the order they
    // arrived: whether it was the present section, which event, and what it
    // said.
    let mut named: Vec<(bool, u16, Vec<SoundTrack>)> = Vec::new();
    // The event last seen on the air, whatever it said about its sound.
    let mut on_air: Option<u16> = None;
    // Whether that description said nothing about any sound at all. A cut
    // this program made with its sound re-encoded is one: the present event
    // goes out with its audio component descriptors taken off (see
    // [`Components`]), and the following programme's, which is left whole,
    // would otherwise name this file's tracks -- 韓国語 read back as ENG.
    let mut on_air_silent = false;
    let mut at = base;
    while at + PACKET <= buf.len() {
        let p = &buf[at..at + PACKET];
        at += stride;
        if p[0] != 0x47 {
            match buf.get(at..).and_then(|rest| sync_on(rest, stride)) {
                Some(off) => at += off,
                None => break,
            }
            continue;
        }
        if pid_of(p) != PID_EIT {
            continue;
        }
        eit.feed(p, |sec| {
            // Both halves are read. Present and following describe two
            // programmes and only one of them is this file's -- which one is
            // settled below, once the window has been read.
            //
            // Thirty bytes is the shortest section with an event in it:
            // fourteen of header, twelve of event, four of CRC. See
            // [`programme`], where being four short brought the program
            // down.
            if sec[0] != TABLE_EIT_PF_ACTUAL || sec.len() < 30 {
                return;
            }
            if service_id != 0 && ((sec[3] as u16) << 8) | sec[4] as u16 != service_id {
                return;
            }
            let Some(event) = sec.get(14..sec.len() - 4) else {
                return;
            };
            let present = sec[6] == 0;
            let id = u16::from_be_bytes([event[0], event[1]]);
            if present {
                on_air = Some(id);
                on_air_silent = false;
            }
            let len = (((event[10] & 0x0F) as usize) << 8) | event[11] as usize;
            let Some(loop_bytes) = event.get(12..12 + len) else {
                return;
            };
            // Which network the table came off, which is what says how its
            // text is written; see [`crate::text`].
            let written = crate::text::Written::of_network(((sec[10] as u16) << 8) | sec[11] as u16);
            let said = audio_components(loop_bytes, written);
            if present {
                on_air_silent = said.is_empty();
            }
            if wanted.iter().all(|tag| said.iter().any(|s| s.component_tag == *tag)) {
                named.push((present, id, said));
            }
        });
    }
    // Known, left for after 1.0: a recording that opens more than one window
    // before its programme, on a programme before it that names every track
    // of its own, takes that previous programme's description.
    let pick = match named.iter().position(|(_, id, _)| Some(*id) == on_air) {
        Some(pick) => pick,
        // A programme on the air that describes no sound has not described
        // fewer tracks than the map carries; it has said nothing, and the
        // programme after it is not this file's.
        None if on_air_silent => return Vec::new(),
        None => named
            .iter()
            .position(|(present, _, _)| *present)
            .unwrap_or(0),
    };
    if pick < named.len() {
        named.swap_remove(pick).2
    } else {
        Vec::new()
    }
}

/// Every audio component descriptor in one event's descriptor loop.
///
/// ARIB STD-B10 part 2, 6.2.26. The body runs: four bits reserved and four
/// of stream content, then a byte each of component type, component tag,
/// stream type and simulcast group tag; then a byte of flags -- the top bit
/// saying a single track carries two languages, the next whether this is the
/// main sound; then the language, then a second language where that first
/// flag said so, and then the broadcaster's own name for the track.
fn audio_components(loop_bytes: &[u8], written: crate::text::Written) -> Vec<SoundTrack> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 2 <= loop_bytes.len() {
        let tag = loop_bytes[i];
        let len = loop_bytes[i + 1] as usize;
        let Some(body) = loop_bytes.get(i + 2..i + 2 + len) else {
            break;
        };
        i += 2 + len;
        if tag != 0xC4 || body.len() < 9 {
            continue;
        }
        let two_languages = body[5] & 0x80 != 0;
        let text_at = if two_languages { 12 } else { 9 };
        let text = body
            .get(text_at..)
            .map(|b| crate::arib::one_line(&crate::text::decode(b, written)))
            .filter(|t| !t.is_empty());
        out.push(SoundTrack {
            component_tag: body[2],
            main: body[5] & 0x40 != 0,
            language: std::str::from_utf8(&body[6..9])
                .ok()
                .map(str::to_string)
                .filter(|l| l.chars().all(|c| c.is_ascii_lowercase())),
            name: text,
            arrangement: body[1],
        });
    }
    out
}

pub fn read_service(
    input: &crate::input::Input,
    video_pid: u16,
    wanted: &[u16],
) -> Result<Service> {
    const NEAR: usize = 8 << 20;
    const FAR: usize = 64 << 20;
    let near = read_service_within(input, video_pid, wanted, NEAR)?;
    if names(&near, wanted) == wanted.len() {
        return Ok(near);
    }
    match read_service_within(input, video_pid, wanted, FAR) {
        Ok(far) if names(&far, wanted) > names(&near, wanted) => Ok(far),
        _ => Ok(near),
    }
}

fn read_service_within(
    input: &crate::input::Input,
    video_pid: u16,
    wanted: &[u16],
    window: usize,
) -> Result<Service> {
    let mut f = input.open()?;
    let mut buf = vec![0u8; window];
    let n = read_fully(&mut f, &mut buf)?;
    buf.truncate(n);
    let path = &input.spec;
    let (base, stride) =
        boundary(&buf).ok_or_else(|| anyhow!("{path} is not a transport stream"))?;

    let mut pat = SectionReader::default();
    // One per candidate map. A section is reassembled from the packets of
    // its own PID and no other, so several maps being followed at once means
    // several readers.
    let mut pmts: HashMap<u16, SectionReader> = HashMap::new();
    let mut sdt = SectionReader::default();
    let mut nit = SectionReader::default();
    let mut sit = SectionReader::default();

    let mut transport_stream_id = 0u16;
    // Every service the PAT names, and the PID its map is on.
    let mut services: Vec<(u16, u16)> = Vec::new();
    let mut found: Option<Service> = None;
    // The first map that was one of the PAT's, whichever service it was for.
    // What answers when the pictures cannot be matched to a service -- see
    // the fallback below.
    let mut any: Option<Service> = None;
    // The whole multiplex's, as it arrived. Which entry in it is this
    // recording's is not known until its map has been read, so the section
    // is kept whole and cut down afterwards.
    // Every section of it, since a multiplex whose description runs to more
    // than one puts each service in only one of them. Complete once as many
    // have arrived as the last section number says there are.
    let mut sdt_whole: Vec<Vec<u8>> = Vec::new();
    let complete =
        |have: &Vec<Vec<u8>>| have.first().is_some_and(|s| have.len() > usize::from(s[7]));
    // And the network's own table, kept for the same reason: which transport
    // stream in it is this one is settled by the service, which the map has
    // to arrive before anything knows. Every section of it too: a network
    // that describes its streams over several puts this one's in only one.
    let mut nit_whole: Vec<Vec<u8>> = Vec::new();
    // And, for a recording this program has already cut once, the one table
    // it carries instead of the four: the network it came off and the button
    // it was behind are in there and nowhere else. See below.
    let mut sit_whole: Option<Vec<u8>> = None;

    let mut at = base;
    while at + PACKET <= buf.len() {
        let p = &buf[at..at + PACKET];
        at += stride;
        if p[0] != 0x47 {
            // A recording can be cut short mid-packet or carry a bad read;
            // re-find the grid rather than giving up on the file.
            match buf.get(at..).and_then(|rest| sync_on(rest, stride)) {
                Some(off) => at += off,
                None => break,
            }
            continue;
        }
        let pid = pid_of(p);
        match pid {
            PID_PAT if services.is_empty() => pat.feed(p, |sec| {
                if sec[0] != TABLE_PAT || sec.len() < 12 {
                    return;
                }
                transport_stream_id = ((sec[3] as u16) << 8) | sec[4] as u16;
                let mut i = 8;
                while i + 4 <= sec.len() - 4 {
                    let number = ((sec[i] as u16) << 8) | sec[i + 1] as u16;
                    let pid = (((sec[i + 2] & 0x1F) as u16) << 8) | sec[i + 3] as u16;
                    // Programme 0 is the network information table, not a
                    // service. Every other entry is a candidate: a recorder
                    // that keeps the multiplex's own table writes the whole
                    // of it, and the services it names that were not
                    // recorded are as real in here as the one that was.
                    if number != 0 {
                        services.push((number, pid));
                        pmts.entry(pid).or_default();
                    }
                    i += 4;
                }
            }),
            // Not `found.is_none()`: a map that does not yet name everything
            // the caller has to carry is a map to keep looking past. See
            // [`read_service`].
            map_pid
                if pmts.contains_key(&map_pid)
                    && found
                        .as_ref()
                        .is_none_or(|f| names(f, wanted) < wanted.len()) =>
            {
                let reader = pmts.get_mut(&map_pid).expect("just checked");
                reader.feed(p, |sec| {
                    if sec[0] != TABLE_PMT || sec.len() < 16 {
                        return;
                    }
                    let number = ((sec[3] as u16) << 8) | sec[4] as u16;
                    if !services.contains(&(number, map_pid)) {
                        return;
                    }
                    let pcr_pid = (((sec[8] & 0x1F) as u16) << 8) | sec[9] as u16;
                    let info_len = (((sec[10] & 0x0F) as usize) << 8) | sec[11] as usize;
                    // Every loop stops short of the CRC: a length that runs
                    // into it would carry its four bytes into the rebuilt
                    // map as descriptors.
                    let end = sec.len() - 4;
                    let body = &sec[..end];
                    let Some(info) = body.get(12..12 + info_len) else {
                        return;
                    };
                    let program_info = keep_descriptors(info);
                    let mut streams = Vec::new();
                    let mut i = 12 + info_len;
                    while i + 5 <= end {
                        let stream_type = sec[i];
                        let pid = (((sec[i + 1] & 0x1F) as u16) << 8) | sec[i + 2] as u16;
                        let len = (((sec[i + 3] & 0x0F) as usize) << 8) | sec[i + 4] as usize;
                        let Some(desc) = body.get(i + 5..i + 5 + len) else {
                            break;
                        };
                        streams.push(ElementaryStream {
                            pid,
                            stream_type,
                            descriptors: keep_descriptors(desc),
                        });
                        i += 5 + len;
                    }
                    // Which service this recording is *of*: the one whose map
                    // names the pictures the file actually carries. On a
                    // recording of a single service that is the only map
                    // there is, and this decides nothing; on one that kept
                    // the whole PAT it is the difference between the
                    // recording's own tables and a neighbour's.
                    let ours = video_pid != 0 && streams.iter().any(|s| s.pid == video_pid);
                    let service = Service {
                        transport_stream_id,
                        original_network_id: 0,
                        service_id: number,
                        service_type: 0,
                        pmt_pid: map_pid,
                        pcr_pid,
                        program_info,
                        streams,
                        sdt: None,
                        ts_information: None,
                    };
                    if ours {
                        // The later map wins only where it says more. A map
                        // is replaced because it was incomplete, never
                        // because it was earlier.
                        if found
                            .as_ref()
                            .is_none_or(|had| names(&service, wanted) > names(had, wanted))
                        {
                            found = Some(service);
                        }
                    } else if any.is_none() {
                        any = Some(service);
                    }
                });
            }
            PID_SDT if !complete(&sdt_whole) => sdt.feed(p, |sec| {
                if sec[0] == TABLE_SDT_ACTUAL && sec.len() >= 15 {
                    gather(&mut sdt_whole, sec);
                }
            }),
            PID_SIT if sit_whole.is_none() => sit.feed(p, |sec| {
                if sec[0] == TABLE_SIT && sec.len() >= 14 {
                    sit_whole = Some(sec.to_vec());
                }
            }),
            PID_NIT if !complete(&nit_whole) => nit.feed(p, |sec| {
                if sec[0] == TABLE_NIT_ACTUAL && sec.len() >= 16 {
                    gather(&mut nit_whole, sec);
                }
            }),
            _ => {}
        }
        // The network table is not waited for: it is the one table here
        // nothing downstream needs, and a recording that carries no NIT --
        // every cut this program has already made is one -- would otherwise
        // read to the end of the window every time.
        if found
            .as_ref()
            .is_some_and(|f| names(f, wanted) == wanted.len())
            && complete(&sdt_whole)
        {
            break;
        }
    }

    // Nothing here matched the pictures. That is a recording whose map does
    // not name the video PID libav read them off -- a remux, or a file whose
    // PAT and PMT disagree -- and the map that did arrive still describes it
    // better than the muxer's defaults would.
    let mut service = found.or(any).ok_or_else(|| {
        anyhow!("{path} carries no program map table; there are no broadcast tables to keep")
    })?;
    'sections: for sec in sdt_whole {
        // Keep the one service this recording is of, and drop the rest of
        // the multiplex: the others are not in this file.
        let onid = ((sec[8] as u16) << 8) | sec[9] as u16;
        let mut i = 11;
        let end = sec.len() - 4;
        while i + 5 <= end {
            let sid = ((sec[i] as u16) << 8) | sec[i + 1] as u16;
            let len = (((sec[i + 3] & 0x0F) as usize) << 8) | sec[i + 4] as usize;
            // Not into the CRC. An entry whose loop ran over it was cut
            // down to a section four bytes longer than the one it came
            // from, which at the largest a section may be is a length
            // field that no longer holds its own length.
            let Some(body) = sec[..end].get(i..i + 5 + len) else {
                break;
            };
            if sid == service.service_id {
                service.original_network_id = onid;
                service.service_type = descriptor(&body[5..], 0x48)
                    .and_then(|d| d.first().copied())
                    .unwrap_or(0);
                service.sdt = Some(one_service_sdt(&sec, body));
                break 'sections;
            }
            i += 5 + len;
        }
    }
    service.ts_information = nit_whole
        .iter()
        .find_map(|sec| ts_information(sec, service.service_id));
    // And what a partial transport stream says about itself, which is where
    // the two facts above live once a recording has been through this
    // program once. **A cut is read back.** The clip index of a disc is built
    // by opening the `.m2ts` that was just written and asking it what it
    // carries -- and that file has no service description, because a partial
    // stream carries one table instead of four. Read from the SDT alone, the
    // network a recording came off came back as nought on every disc this
    // wrote, and the index said so.
    if let Some(sec) = sit_whole {
        if service.original_network_id == 0 {
            // The network identification descriptor: a country, a medium and
            // the number. See [`network_descriptor`], which writes it.
            service.original_network_id = sit_transmission(&sec)
                .and_then(|loop_bytes| descriptor(loop_bytes, 0xC2))
                .and_then(|d| Some(u16::from_be_bytes([*d.get(5)?, *d.get(6)?])))
                .unwrap_or(0);
        }
        if service.ts_information.is_none() {
            service.ts_information = sit_transmission(&sec)
                .and_then(|loop_bytes| descriptor(loop_bytes, 0xCD))
                .map(<[u8]>::to_vec);
        }
        // The service description a partial stream went without, made of the
        // service descriptor its own table carries. Written back as the
        // station's name in a `.ts`, where it was the muxer's `Service01`,
        // and read back into the table of another partial stream.
        if service.sdt.is_none() {
            if let Some(made) = sdt_from_sit(&sec, &service) {
                service.service_type = sit_service(&sec)
                    .and_then(|(_, described)| descriptor(described, 0x48))
                    .and_then(|d| d.first().copied())
                    .unwrap_or(service.service_type);
                service.sdt = Some(made);
            }
        }
    }
    Ok(service)
}

/// Add one section of a table that runs to several to those already held.
///
/// Numbered from the first one taken: a section of another version, or one
/// that says there are a different number of them, is of a table that has
/// changed since, and not to be mixed in with this one. The table in force is
/// the later one, so what was held is let go and the gathering starts again
/// from it -- a recording that opened on the last section of the old version
/// would otherwise hold that one alone and turn every section of the new one
/// away for as far as it was read. A section of the version that is to come
/// next is not in force yet, and is not taken at all.
fn gather(have: &mut Vec<Vec<u8>>, sec: &[u8]) {
    if sec[5] & 0x01 == 0 {
        return;
    }
    if have.first().is_some_and(|s| s[5] != sec[5] || s[7] != sec[7]) {
        have.clear();
    }
    if !have.iter().any(|s| s[6] == sec[6]) {
        have.push(sec.to_vec());
    }
}

/// Rewrite an SDT section so it describes one service instead of a multiplex.
fn one_service_sdt(sec: &[u8], service: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(11 + service.len() + 4);
    out.extend_from_slice(&sec[..11]);
    // One section is now the whole table. A multiplex whose description ran
    // to several may have handed over section 1 of 2, and written back with
    // those numbers it would have a receiver waiting for a section 0 that
    // never comes.
    out[6] = 0;
    out[7] = 0;
    out.extend_from_slice(service);
    finish_section(&mut out);
    out
}

/// Set a section's length field and append its CRC.
fn finish_section(sec: &mut Vec<u8>) {
    let len = sec.len() - 3 + 4;
    sec[1] = (sec[1] & 0xF0) | ((len >> 8) as u8 & 0x0F);
    sec[2] = len as u8;
    let crc = crc32(sec);
    sec.extend_from_slice(&crc.to_be_bytes());
}

/// The tables that describe what is on at one moment of the recording.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    /// Event information, present and following, for this service.
    pub eit: Vec<Vec<u8>>,
    /// Time and date, with the offset descriptor when the broadcaster sends
    /// one. Held as the section it arrived as; the clock inside it is moved
    /// on when it is written back, so a player is not told the same second
    /// for the length of the file.
    pub tot: Option<Vec<u8>>,
    /// Whether a bare time and date table was seen instead of the offset one.
    pub tdt: Option<Vec<u8>>,
    /// A partial transport stream's own table, for a recording that has no
    /// others: a recorder's disc, or a cut this program wrote as one. See
    /// [`Snapshot::from_partial`].
    pub sit: Option<Vec<u8>>,
    /// Set where `eit` was worked out of `sit` rather than read off the air.
    pub made_from_sit: bool,
    /// How many seconds after the range's opening picture is shown the
    /// section the clock is read from arrived: the time in it is the time
    /// *then*, not where the range opens. A time table goes out every five
    /// seconds, so written as the time at the opening it put every range's
    /// clock up to five seconds ahead. `None` where the window did not say,
    /// and the clock is written as it was read. See [`graft`].
    pub clock_after: Option<f64>,
    /// The same for `sit`, which can stand in for the clock; see
    /// [`Snapshot::from_partial`].
    pub sit_after: Option<f64>,
}

impl Snapshot {
    pub fn is_empty(&self) -> bool {
        self.eit.is_empty() && self.tot.is_none() && self.tdt.is_none()
    }

    /// Whether the recording itself sent present-and-following here, which
    /// is what says it is a broadcast with a guide to carry at all.
    pub fn heard_events(&self) -> bool {
        !self.eit.is_empty() && !self.made_from_sit
    }

    /// Stand in for the tables a partial transport stream went without.
    ///
    /// A recorder's disc -- and a `.m2ts` this program wrote -- says in one
    /// selection information table what a broadcast says in four: the
    /// service, the programme on, when it went out, what it was about. Cut
    /// into a `.ts`, where players read the four and nothing reads the one,
    /// all of that was lost: the muxer's `Service01` went out as the
    /// station's name and no programme at all. Cut into another partial
    /// stream it was lost as well, since that table is rebuilt out of the
    /// four. So the present event is put back together here, out of the
    /// table's own event time and the event's own descriptors, and the clock
    /// out of the time the table carries where it carries one. What the
    /// recording did send is never replaced.
    ///
    /// A recorder's own disc puts none of it in that table -- only what the
    /// stream is made of -- and the programme in its index instead. `listed`
    /// is that index's account, and stands in where the table has nothing.
    pub fn from_partial(&mut self, service: &Service, listed: Option<&Listed>) {
        if !self.eit.is_empty() {
            return;
        }
        let sit = self.sit.as_deref();
        let made = sit
            .and_then(|sit| event_from_sit(sit, service))
            .or_else(|| listed.and_then(|l| event_from_listing(l, service)));
        if let Some(sec) = made {
            self.eit.push(sec);
            self.made_from_sit = true;
        }
        if self.tot.is_none() && self.tdt.is_none() {
            self.tdt = sit.and_then(clock_from_sit);
            if self.tdt.is_some() {
                self.clock_after = self.sit_after;
            }
        }
    }
}

/// Whether the file at `path` is a transport stream, read off its first
/// packets: for a caller that has to say whether a recording's tables, and
/// so the data broadcast of a join, go into the output before it has opened
/// that recording. `false` where it cannot be read.
///
/// Named as a recording is named anywhere else, so a clip inside a disc
/// image (`disc.iso/BDAV/STREAM/00001.m2ts`) is read out of the image: taken
/// as a plain path it named nothing on disk, and a `--join` with such a
/// master listed every recording's carousel as "not carried" over a file
/// that carried them.
pub fn is_transport_stream(path: &str) -> bool {
    let Ok(input) = crate::input::Input::parse(path) else {
        return false;
    };
    let Ok(mut f) = input.open() else {
        return false;
    };
    // As far as [`boundary`] looks, and the run it looks for there.
    let mut buf = vec![0u8; (1 << 16) + M2TS_PACKET * 16];
    match read_fully(&mut f, &mut buf) {
        Ok(n) => boundary(&buf[..n]).is_some(),
        Err(_) => false,
    }
}

pub(crate) fn read_fully<R: Read>(f: &mut R, buf: &mut [u8]) -> Result<usize> {
    let mut got = 0;
    while got < buf.len() {
        match f.read(&mut buf[got..])? {
            0 => break,
            n => got += n,
        }
    }
    Ok(got)
}

/// Read the programme description in force at one point in the recording.
///
/// `pos` is a byte offset -- the one the access-point index recorded for the
/// picture a kept range opens on. Present-and-following changes only when
/// the programme does, so reading it beside each range's own first picture
/// is what makes a cut spanning two programmes describe both.
pub fn snapshot_at(input: &crate::input::Input, pos: i64, service_id: u16) -> Result<Snapshot> {
    // Long enough to hold several repetitions. Event information goes out
    // about every two seconds and time every five, which at broadcast rates
    // is a few megabytes.
    const WINDOW: usize = 24 << 20;
    let mut f = input.open()?;
    if pos > 0 {
        f.seek(SeekFrom::Start(pos as u64))?;
    }
    // Not past the end of the recording the range opens in, where the file
    // is several joined end to end: what comes after the seam is another
    // recording's -- another channel's time table, guide and clock, the time
    // of day moved back by the difference between two clocks that have
    // nothing to do with each other (07:12 written for a range that opened
    // at 17:01), or no guide at all for a service that is not on it. A range
    // opening just before a seam is cut off there (see
    // [`crate::plan::plan_on`]) and the next one, which opens after it, reads
    // its own.
    let window = next_seam(input, pos).map_or(WINDOW, |at| {
        usize::try_from(at - pos.max(0) as u64).map_or(WINDOW, |len| len.min(WINDOW))
    });
    let mut buf = vec![0u8; window];
    let n = read_fully(&mut f, &mut buf)?;
    buf.truncate(n);
    let Some((base, stride)) = boundary_in(&buf) else {
        return Ok(Snapshot::default());
    };

    let mut eit = SectionReader::default();
    let mut tdt = SectionReader::default();
    let mut sit = SectionReader::default();
    let mut out = Snapshot::default();
    // Present and following is two sections, numbered 0 and 1. Both are
    // wanted and either may be absent.
    let mut seen: HashSet<u8> = HashSet::new();
    // Whether anything at all went by on the event PID. A broadcast sends
    // the guide there many times a second; a partial stream sends nothing.
    let mut eit_pid_heard = false;
    // When a section arrived, against when the range's opening picture is
    // shown: the presentation time of the first picture after `pos`, which
    // is the one the index put there, and the latest clock reference on each
    // PID. The picture's own PID where that carries the clock, which is the
    // one counting the same time as its stamps; else the first that does.
    let mut opening: Option<(u16, i64)> = None;
    let mut clocks: HashMap<u16, i64> = HashMap::new();
    let mut first_clock: Option<u16> = None;
    // On each PID, the clock reference that came with the opening picture:
    // the one in force when it arrived, or the first after it.
    let mut opening_clocks: HashMap<u16, i64> = HashMap::new();
    // The difference on a 33-bit clock, either way round.
    let apart = |a: i64, b: i64| {
        let d = (a - b).rem_euclid(1 << 33);
        if d >= 1 << 32 { d - (1 << 33) } else { d }
    };
    let since = |opening: Option<(u16, i64)>,
                 opening_clocks: &HashMap<u16, i64>,
                 clocks: &HashMap<u16, i64>,
                 first: Option<u16>| {
        let (pid, shown) = opening?;
        let on = if clocks.contains_key(&pid) { pid } else { first? };
        let now = clocks.get(&on)?;
        // Not where the opening picture's own time is damage: a key hit by
        // reception damage (`crate::index::is_stray`) is listed at the time
        // the copy puts it back at, so a range opens on it, and its stamp
        // read here is out as far as the hit (4444 s ahead on one). No
        // picture is shown ten seconds after the clock reference that comes
        // with it, nor before it arrives; the range's clock is then written
        // from where it opens, as where nothing was heard. Judged against
        // that reference and not against the one the section came with: a
        // clock that steps between the two (recordings of one channel joined
        // end to end) is the station's own clock, and the difference across
        // it is the time that really went by.
        let lead = apart(shown, *opening_clocks.get(&on)?) as f64 / 90_000.0;
        if !(-3.0..=10.0).contains(&lead) {
            return None;
        }
        Some(apart(*now, shown) as f64 / 90_000.0)
    };

    let mut at = base;
    while at + PACKET <= buf.len() {
        let p = &buf[at..at + PACKET];
        at += stride;
        if p[0] != 0x47 {
            match buf.get(at..).and_then(|rest| sync_on(rest, stride)) {
                Some(off) => at += off,
                None => break,
            }
            continue;
        }
        let pid = pid_of(p);
        eit_pid_heard |= pid == PID_EIT;
        // Neither a clock nor an opening picture off a packet the receiver
        // marked damaged: what it says is what the reception left of it.
        let damaged = p[1] & 0x80 != 0;
        // Nor a clock with a bit flipped: the time of day is placed by the one
        // reading in front of it.
        let next = || {
            let packets = (at..(buf.len() + 1).saturating_sub(PACKET)).step_by(stride);
            packets.into_iter().find_map(|at| sound_clock(&buf[at..at + PACKET], pid))
        };
        let clock = pcr_of(p).filter(|&pcr| {
            !damaged
                && !clocks
                    .get(&pid)
                    .is_some_and(|&was| !within_a_leap(was, pcr) && flipped(was, next()))
        });
        if let Some(pcr) = clock {
            clocks.insert(pid, pcr);
            first_clock.get_or_insert(pid);
            if opening.is_some() {
                opening_clocks.entry(pid).or_insert(pcr);
            }
        }
        if opening.is_none() && !damaged {
            opening = video_pts(p).map(|pts| (pid, pts));
            if opening.is_some() {
                opening_clocks.clone_from(&clocks);
            }
        }
        match pid {
            PID_EIT => eit.feed(p, |sec| {
                if sec[0] != TABLE_EIT_PF_ACTUAL || sec.len() < 18 {
                    return;
                }
                if (((sec[3] as u16) << 8) | sec[4] as u16) != service_id {
                    return;
                }
                // Present and following, which are sections 0 and 1 and
                // nothing else; a table that numbered more would have them
                // all written into the output again and again.
                let number = sec[6];
                if number <= 1 && seen.insert(number) {
                    out.eit.push(sec.to_vec());
                }
            }),
            // Only one that holds a time: a table too short for one is not
            // written back (see [`advance_time`]), and taken as the first it
            // would have stood in the way of every whole one after it.
            PID_TDT => tdt.feed(p, |sec| match sec[0] {
                TABLE_TOT if out.tot.is_none() && sec.len() >= 14 => {
                    out.tot = Some(sec.to_vec());
                    out.clock_after = since(opening, &opening_clocks, &clocks, first_clock);
                }
                TABLE_TDT if out.tot.is_none() && out.tdt.is_none() && sec.len() >= 8 => {
                    out.tdt = Some(sec.to_vec());
                    out.clock_after = since(opening, &opening_clocks, &clocks, first_clock);
                }
                TABLE_TDT if out.tdt.is_none() && sec.len() >= 8 => out.tdt = Some(sec.to_vec()),
                _ => {}
            }),
            // The one table of a partial stream, for its service. A partial
            // stream carries a single service; the check is for a file that
            // carries one of these beside a broadcast's own tables.
            PID_SIT if out.sit.is_none() => sit.feed(p, |sec| {
                if sec[0] == TABLE_SIT
                    && sec.len() >= 14
                    && sit_service(sec).is_some_and(|(id, _)| id == service_id)
                {
                    out.sit = Some(sec.to_vec());
                    out.sit_after = since(opening, &opening_clocks, &clocks, first_clock);
                }
            }),
            _ => {}
        }
        if out.eit.len() >= 2 && out.tot.is_some() {
            break;
        }
        // A partial stream sends its table once a second and nothing else:
        // once it is in hand and a second's worth has gone by without event
        // information, there is none to wait for. Not where the event PID
        // carries anything at all: at a 4K rate that many packets is under
        // a second, and present-and-following goes out every two.
        if out.sit.is_some()
            && out.eit.is_empty()
            && !eit_pid_heard
            && at >= base + stride * 20_000
        {
            break;
        }
    }
    Ok(out)
}

/// The first byte after `pos` where one of several transport streams joined
/// end to end gives way to the next ([`crate::restamp::cat_of`]), for an
/// input read through the table that says so. `None` for every other
/// recording -- a disc's clip whose clocks are put back together included:
/// it is one recording, and read as it always was.
pub(crate) fn next_seam(input: &crate::input::Input, pos: i64) -> Option<u64> {
    // The URL [`crate::input::Input::parse`] gives such a file.
    let (table, _) = input.url.strip_prefix("restamp:")?.split_once('|')?;
    let table = crate::restamp::Restamp::decode(table)?;
    if !table.found() {
        return None;
    }
    let from = pos.max(0) as u64;
    table.seams().into_iter().map(|s| s.at).find(|&at| at > from)
}

// --- what the recording says the programme was ---------------------------
//
// Everywhere else in this module the broadcast's own text is carried across
// as the bytes it arrived as, because a player decodes them and this does
// not have to. Here it does: a disc names its recordings in its own index,
// and a name has to be a name before it can be written into one. See
// [`crate::bdav`].

/// When a programme began, as a broadcast writes it down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Began {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

/// What a recording says about the programme in it.
///
/// Every field is optional and independently so: a recording cut from the
/// middle of the night can carry a service name and no event, and a stream
/// that has been through a tool with no idea of any of this carries neither.
///
/// The shape is the one a recorder writes into a disc's own playlist -- the
/// programme, what it said about itself, when it went out, and which channel
/// it came off -- because that is where this goes. See [`crate::bdav`].
#[derive(Debug, Clone, Default)]
pub struct Programme {
    /// The event name, as a listing would print it.
    pub name: Option<String>,
    /// What the broadcaster said the programme was: the summary a listing
    /// carries, and the cast and staff behind it.
    pub description: Option<String>,
    /// What the channel calls itself.
    pub channel: Option<String>,
    /// The three digits a viewer knows the channel by, or 0 where the
    /// recording does not say. See [`three_digit`].
    pub channel_number: u16,
    pub began: Option<Began>,
    /// How long the programme ran on air, in seconds: the listing's own
    /// length, which is half an hour for a twenty-four minute episode. It
    /// sits beside the moment it began, in both of the two tables that carry
    /// either, and a disc's playlist has a field for it. See [`crate::bdav`].
    pub ran: Option<u32>,
}

/// The number a viewer knows a channel by, from the service it is and the
/// button it is behind.
///
/// On satellite the service and the number are the same: a service numbered
/// 161 is channel 161, and every BS and CS service is numbered in that range.
/// A terrestrial service is not. Its identifier is 1024 and up, and the three
/// digits are built from two things: the button on the remote control, which
/// only the network information table says ([`ts_information`]), and which of
/// that station's services this is, which is the bottom three bits of the
/// identifier. 011 is the first service behind button 1, 012 the second.
///
/// Read off a recorder's own disc: a terrestrial service numbered 0x1820,
/// behind button 1, is written into the playlist as 11 -- and the same
/// descriptor lists 0x1820 through 0x1823, which are 011 to 014.
///
/// Without the button there is nothing to build from, and 0 goes in: the
/// field saying it does not know, rather than a number that would be wrong.
fn three_digit(service_id: u16, remote_key: Option<u8>) -> u16 {
    if (100..1000).contains(&service_id) {
        return service_id;
    }
    match remote_key {
        Some(key) if service_id >= 1000 => u16::from(key) * 10 + (service_id & 0x07) + 1,
        _ => 0,
    }
}

impl Began {
    /// Read one back off a line of text, as the window sends it.
    ///
    /// `2026-08-17 01:00:00`, and the same without the seconds, which is
    /// what a recorder's own list shows.
    pub fn parse(text: &str) -> Option<Began> {
        let (date, clock) = text.trim().split_once(' ')?;
        let mut date = date.split('-');
        let mut clock = clock.split(':');
        let next = |it: &mut std::str::Split<char>| it.next()?.parse::<u16>().ok();
        // Narrowed with a check rather than a cast: a month of 257 is not
        // month 1, and the range test below cannot see what a cast threw away.
        let small = |it: &mut std::str::Split<char>| u8::try_from(next(it)?).ok();
        let began = Began {
            year: next(&mut date)?,
            month: small(&mut date)?,
            day: small(&mut date)?,
            hour: small(&mut clock)?,
            minute: small(&mut clock)?,
            // Seconds may be left off, but ones that are there must read.
            second: match clock.next() {
                Some(s) => s.parse::<u8>().ok()?,
                None => 0,
            },
        };
        // A date a field was misread out of is not a date. The year is the
        // one bound worth stating: everything else is bounded by its own
        // width.
        ((1970..=2200).contains(&began.year)
            && (1..=12).contains(&began.month)
            && (1..=31).contains(&began.day)
            && began.hour < 24
            && began.minute < 60
            && began.second < 60)
            .then_some(began)
    }
}

impl std::fmt::Display for Began {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Began {
            year,
            month,
            day,
            hour,
            minute,
            second,
        } = self;
        write!(
            f,
            "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}"
        )
    }
}

impl Programme {
    pub fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.description.is_none()
            && self.channel.is_none()
            && self.began.is_none()
    }
}

/// Read what the recording says about its programme.
///
/// Two shapes are read, because this program writes one of them. A
/// broadcast recording carries an event information table and a service
/// description, each on its own PID; a cut this program has already made
/// carries [`Tables::Partial`], which is the same facts in the one table a
/// partial transport stream has -- and a cut of a cut should not lose the
/// name it was carrying.
pub fn programme(input: &crate::input::Input, service_id: u16) -> Result<Programme> {
    // A programme description repeats about every two seconds and a service
    // description every ten, which at broadcast rates is a few megabytes.
    // The same window the snapshot uses, for the same reason.
    const WINDOW: usize = 24 << 20;
    let mut f = input.open()?;
    let mut buf = vec![0u8; WINDOW];
    let n = read_fully(&mut f, &mut buf)?;
    buf.truncate(n);
    let Some((base, stride)) = boundary(&buf) else {
        return Ok(Programme::default());
    };

    // Which service the file's tables are being read for. A recorder that
    // keeps the whole multiplex leaves five services described in a file
    // that holds one of them, and the first description in the file is as
    // likely to be a neighbour's as the recording's own -- a disc named
    // after somebody else's programme, off somebody else's channel.
    let want = if service_id != 0 {
        service_id
    } else {
        recorded_service(&buf, base, stride).unwrap_or(0)
    };

    let mut eit = SectionReader::default();
    let mut sdt = SectionReader::default();
    let mut sit = SectionReader::default();
    let mut nit = SectionReader::default();
    let mut out = Programme::default();
    // Which button on a remote control the recording came off. A terrestrial
    // channel's three digits cannot be built without it, and it arrives on
    // its own table -- later than the event does, and sometimes not at all.
    // See [`three_digit`].
    let mut remote_key: Option<u8> = None;
    let mut saw_nit = false;
    // Which service the tables that arrived were about, for the number to be
    // built from once the button is known.
    let mut saw_service = 0u16;
    // A network table that arrived before anything said which service the
    // recording is of. A satellite network describes every stream on it, and
    // which entry is this one's is settled by the service: read then, it
    // settled nothing, and counted as read it ended the wait for a number
    // the next one would have given. Held until the service is known.
    let mut nit_early: Option<Vec<u8>> = None;

    let mut at = base;
    while at + PACKET <= buf.len() {
        let p = &buf[at..at + PACKET];
        at += stride;
        if p[0] != 0x47 {
            match buf.get(at..).and_then(|rest| sync_on(rest, stride)) {
                Some(off) => at += off,
                None => break,
            }
            continue;
        }
        match pid_of(p) {
            PID_EIT => eit.feed(p, |sec| {
                // Present and following arrive as two sections and only the
                // first describes this file; the following one names a
                // programme that is not here.
                // Thirty bytes is the shortest section that has an event
                // in it: fourteen of header, twelve of event, four of CRC.
                // Twenty-six was four short, and a section between the two
                // read its own description length off the far side of the
                // event and brought the program down with it.
                if sec[0] != TABLE_EIT_PF_ACTUAL || sec.len() < 30 || sec[6] != 0 {
                    return;
                }
                let whose = ((sec[3] as u16) << 8) | sec[4] as u16;
                if want != 0 && whose != want {
                    return;
                }
                let Some(event) = sec.get(14..sec.len() - 4) else {
                    return;
                };
                out.began = out.began.or_else(|| began_at(&event[2..7]));
                out.ran = out.ran.or_else(|| event.get(7..10).and_then(ran_for));
                saw_service = whose;
                if out.channel_number == 0 {
                    out.channel_number = three_digit(whose, remote_key);
                }
                let len = (((event[10] & 0x0F) as usize) << 8) | event[11] as usize;
                if let Some(loop_bytes) = event.get(12..12 + len) {
                    // Which network the table came off, which is what says
                    // how its text is written; see [`crate::text`].
                    let written =
                        crate::text::Written::of_network(((sec[10] as u16) << 8) | sec[11] as u16);
                    out.name = out.name.take().or_else(|| event_name(loop_bytes, written));
                    out.description = out
                        .description
                        .take()
                        .or_else(|| event_description(loop_bytes, written));
                }
            }),
            PID_SDT => sdt.feed(p, |sec| {
                if sec[0] != TABLE_SDT_ACTUAL {
                    return;
                }
                // libavformat's own name for a service nobody named (see
                // `muxer_default_naming`) names no channel: off a `.ts` that
                // `ffmpeg -c copy` wrote, `Service01` went onto a disc's list
                // as the station.
                if let Some(d) = service_descriptor(sec, want)
                    .filter(|d| !d.get(2..).is_some_and(muxer_default_naming))
                {
                    // As above: the network the description came off says
                    // how the name on it is written.
                    let written =
                        crate::text::Written::of_network(((sec[8] as u16) << 8) | sec[9] as u16);
                    out.channel = out.channel.take().or_else(|| service_name(d, written));
                }
            }),
            PID_SIT => sit.feed(p, |sec| {
                if sec[0] != TABLE_SIT {
                    return;
                }
                let Some((whose, described)) = sit_service(sec) else {
                    return;
                };
                // A partial stream carries the button in its own table,
                // where this program put it; see [`build_sit`].
                saw_nit = true;
                remote_key = remote_key
                    .or_else(|| descriptor(sit_transmission(sec)?, 0xCD).and_then(remote_control_key));
                out.began = out
                    .began
                    .or_else(|| descriptor(described, 0xC3).and_then(|d| began_at(d.get(1..6)?)));
                // The same descriptor says how long it ran, in the three
                // bytes after the moment it began.
                out.ran = out
                    .ran
                    .or_else(|| descriptor(described, 0xC3).and_then(|d| ran_for(d.get(6..9)?)));
                saw_service = whose;
                if out.channel_number == 0 {
                    out.channel_number = three_digit(whose, remote_key);
                }
                // A partial stream carries no network number -- it is one
                // service off one multiplex, and the table that named the
                // network is not in it -- so its text is read the way text
                // is read when nothing says otherwise. Which is right: the
                // table is written by a Japanese recorder, or by this
                // program, and both write ARIB.
                let written = crate::text::Written::default();
                out.name = out.name.take().or_else(|| event_name(described, written));
                out.description = out
                    .description
                    .take()
                    .or_else(|| event_description(described, written));
                out.channel = out.channel.take().or_else(|| {
                    let whole = descriptor(described, 0x48)?;
                    // A cut of such a `.ts` carries the muxer's name on here.
                    if muxer_default_naming(whole) {
                        return None;
                    }
                    service_name(&[&[0x48, whole.len() as u8], whole].concat(), written)
                });
            }),
            PID_NIT if remote_key.is_none() => nit.feed(p, |sec| {
                if sec[0] != TABLE_NIT_ACTUAL || sec.len() < 16 {
                    return;
                }
                let of = if saw_service != 0 { saw_service } else { want };
                if of == 0 {
                    nit_early = Some(sec.to_vec());
                    return;
                }
                saw_nit = true;
                remote_key = ts_information(sec, of)
                    .as_deref()
                    .and_then(remote_control_key);
            }),
            _ => {}
        }
        if saw_service != 0 && remote_key.is_none() {
            if let Some(sec) = nit_early.take() {
                saw_nit = true;
                remote_key = ts_information(&sec, saw_service)
                    .as_deref()
                    .and_then(remote_control_key);
            }
        }
        if out.channel_number == 0 && saw_service != 0 {
            out.channel_number = three_digit(saw_service, remote_key);
        }
        // The number is waited for along with the rest, since the table that
        // settles it arrives on its own schedule -- but only while there is
        // still a table that could settle it. A recording whose network
        // table has already been read and said nothing is not going to
        // answer differently further in.
        if out.name.is_some()
            && out.description.is_some()
            && out.channel.is_some()
            && out.began.is_some()
            && (out.channel_number != 0 || saw_nit)
        {
            break;
        }
    }
    Ok(out)
}

/// A service description of one service, made of a partial stream's table.
///
/// Only the service descriptor goes in: the rest of that table's service
/// loop is the programme's, and goes into the event made beside it (see
/// [`event_from_sit`]). The event flag says present-and-following is sent,
/// because it is -- this pass writes it.
fn sdt_from_sit(sit: &[u8], service: &Service) -> Option<Vec<u8>> {
    let (id, described) = sit_service(sit)?;
    if id != service.service_id {
        return None;
    }
    let named = descriptor(described, 0x48)?;
    // libavformat's own name for a service nobody named, which a partial
    // stream written before its muxer stopped being asked for one carries in
    // its selection table: taken as the service's name, the channel the
    // disc's index gives was never put in its place.
    if muxer_default_naming(named) {
        return None;
    }
    Some(sdt_naming(service, named))
}

/// Whether the body of a service descriptor is libavformat's default: the
/// provider "FFmpeg" and a service "ServiceNN".
fn muxer_default_naming(named: &[u8]) -> bool {
    let Some(&plen) = named.get(1) else { return false };
    let plen = plen as usize;
    let Some(provider) = named.get(2..2 + plen) else { return false };
    let Some(&nlen) = named.get(2 + plen) else { return false };
    let Some(name) = named.get(3 + plen..3 + plen + nlen as usize) else { return false };
    provider == b"FFmpeg" && name.starts_with(b"Service")
}

/// A service description of the one service, carrying `named` -- the body of
/// a service descriptor -- and nothing else.
fn sdt_naming(service: &Service, named: &[u8]) -> Vec<u8> {
    let id = service.service_id;
    let mut sec = vec![
        TABLE_SDT_ACTUAL,
        0xF0,
        0x00,
        (service.transport_stream_id >> 8) as u8,
        service.transport_stream_id as u8,
        0xC1, // version 0, current
        0x00,
        0x00,
    ];
    sec.extend_from_slice(&service.original_network_id.to_be_bytes());
    sec.push(0xFF);
    sec.extend_from_slice(&id.to_be_bytes());
    sec.push(0xFD); // reserved and user bits, no schedule, present-and-following
    let len = 2 + named.len();
    sec.push(0x80 | ((len >> 8) as u8 & 0x0F)); // running, no scrambling
    sec.push(len as u8);
    sec.push(0x48);
    sec.push(named.len() as u8);
    sec.extend_from_slice(named);
    finish_section(&mut sec);
    sec
}

/// What a disc's own index says a recording was.
///
/// A recorder writes the programme into its playlist -- the name, what the
/// listing said, the channel, when it went out and for how long -- and into
/// the stream only what it is made of: the stream's own table there names
/// no service and no event. For a recording opened off such a disc, this is
/// the only account of it there is. See [`crate::disc::listing_of`].
#[derive(Debug, Clone, Default)]
pub struct Listed {
    pub channel: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub began: Option<Began>,
    pub ran: Option<u32>,
}

impl Service {
    /// Name the service after the channel a disc's index gives, where the
    /// stream named it nothing. See [`Listed`].
    pub fn name_from_listing(&mut self, listed: &Listed) {
        if self.sdt.is_some() {
            return;
        }
        let Some(channel) = listed.channel.as_deref().filter(|c| !c.trim().is_empty()) else {
            return;
        };
        if self.service_type == 0 {
            self.service_type = 0x01; // digital television
        }
        let name = written_text(channel, 64, self.original_network_id);
        // Type, an empty provider, and the name.
        let mut named = vec![self.service_type, 0x00, name.len() as u8];
        named.extend_from_slice(&name);
        self.sdt = Some(sdt_naming(self, &named));
    }
}

/// Text for a table this pass makes up, written the way the network writes
/// its own: ARIB's eight-unit code on a Japanese network, and on any other --
/// the 4K satellite service among them, whose recordings name themselves in
/// UTF-8 -- DVB's UTF-8, behind the byte that says so. Read back either way
/// by [`crate::text::decode`]; within `limit` bytes, cut at a whole character.
fn written_text(text: &str, limit: usize, onid: u16) -> Vec<u8> {
    if crate::text::Written::of_network(onid) == crate::text::Written::Arib {
        return crate::arib::encode_within(text, limit);
    }
    if text.is_empty() || limit < 2 {
        return Vec::new();
    }
    let mut end = text.len().min(limit - 1);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = vec![0x15];
    out.extend_from_slice(&text.as_bytes()[..end]);
    out
}

/// Modified Julian day and binary-coded decimal time, as a broadcast writes a
/// moment. The inverse of what [`programme`] reads.
fn broadcast_time(at: &Began) -> Option<[u8; 5]> {
    // Nor before 1900-03-01, where the reader stops as well: the year below
    // runs under nought for January and February of 1900.
    if !(1900..2100).contains(&at.year)
        || !(1..=12).contains(&at.month)
        || !(1..=31).contains(&at.day)
        || (at.year == 1900 && at.month <= 2)
    {
        return None;
    }
    if at.hour > 23 || at.minute > 59 || at.second > 59 {
        return None;
    }
    let early = u32::from(at.month <= 2);
    let y = u32::from(at.year) - 1900 - early;
    let m = u32::from(at.month) + 1 + early * 12;
    let mjd = 14956 + u32::from(at.day) + (f64::from(y) * 365.25) as u32 + (f64::from(m) * 30.6001) as u32;
    let bcd = |v: u8| ((v / 10) << 4) | (v % 10);
    let mjd = u16::try_from(mjd).ok()?;
    let [hi, lo] = mjd.to_be_bytes();
    Some([hi, lo, bcd(at.hour), bcd(at.minute), bcd(at.second)])
}

/// The present event a disc's index describes, as the section a broadcast
/// sends: when it went out, for how long, its name and what the listing said
/// in a short event descriptor. Only where the index says when it began,
/// since an event is a time before it is anything else.
fn event_from_listing(listed: &Listed, service: &Service) -> Option<Vec<u8>> {
    let start = broadcast_time(listed.began.as_ref()?)?;
    let bcd = |v: u32| (((v / 10) << 4) | (v % 10)) as u8;
    // A length the index does not give is written as not known -- all ones
    // -- rather than as nought, which says the programme on now has ended.
    let duration = listed.ran.map_or([0xFF; 3], |ran| {
        let ran = ran.min(99 * 3600 + 59 * 60 + 59);
        [bcd(ran / 3600), bcd(ran / 60 % 60), bcd(ran % 60)]
    });
    let onid = service.original_network_id;
    let name = written_text(listed.name.as_deref().unwrap_or(""), 96, onid);
    // Three of language, a length each, and the name: what is left of the
    // descriptor's 255 is the listing's sentence.
    let text = written_text(
        listed.description.as_deref().unwrap_or(""),
        255 - 3 - 2 - name.len(),
        onid,
    );
    let mut short = vec![0x4D, (3 + 1 + name.len() + 1 + text.len()) as u8];
    short.extend_from_slice(b"jpn");
    short.push(name.len() as u8);
    short.extend_from_slice(&name);
    short.push(text.len() as u8);
    short.extend_from_slice(&text);
    let id = service.service_id;
    let folded = start.iter().fold(0u16, |h, &b| h.rotate_left(5) ^ u16::from(b)).max(1);
    let mut sec = vec![
        TABLE_EIT_PF_ACTUAL,
        0xF0,
        0x00,
        (id >> 8) as u8,
        id as u8,
        0xC1,
        0x00,
        0x00,
    ];
    sec.extend_from_slice(&service.transport_stream_id.to_be_bytes());
    sec.extend_from_slice(&service.original_network_id.to_be_bytes());
    sec.push(0x00);
    sec.push(TABLE_EIT_PF_ACTUAL);
    sec.extend_from_slice(&folded.to_be_bytes());
    sec.extend_from_slice(&start);
    sec.extend_from_slice(&duration);
    sec.push(0x80 | ((short.len() >> 8) as u8 & 0x0F));
    sec.push(short.len() as u8);
    sec.extend_from_slice(&short);
    finish_section(&mut sec);
    Some(sec)
}

/// The present event of a partial stream, as the section a broadcast sends.
///
/// The table's time descriptor says when the programme went out and for how
/// long; every other descriptor in its service loop but the service's own is
/// the event's, and goes into the event as it came. It names no event id --
/// a partial stream has no guide for one to key into -- so the event group
/// descriptor's is taken where the table has one, and otherwise one is made
/// of the start time, which is the same for every range of one programme.
fn event_from_sit(sit: &[u8], service: &Service) -> Option<Vec<u8>> {
    let (id, described) = sit_service(sit)?;
    if id != service.service_id {
        return None;
    }
    let time = descriptor(described, 0xC3)?;
    let version = *time.first()?;
    let start = time.get(1..6)?;
    let duration = time.get(6..9)?;
    let mut events = Vec::new();
    let mut i = 0;
    while i + 2 <= described.len() {
        let len = 2 + described[i + 1] as usize;
        let one = described.get(i..i + len)?;
        if !matches!(one[0], 0xC3 | 0x48) {
            events.extend_from_slice(one);
        }
        i += len;
    }
    let event_id = descriptor(described, 0xD6)
        .and_then(|group| {
            // Only the counted pairs: a relay's group goes on with entries
            // of eight bytes for other networks' events.
            let count = usize::from(*group.first()? & 0x0F);
            group
                .get(1..)?
                .chunks_exact(4)
                .take(count)
                .find(|pair| u16::from_be_bytes([pair[0], pair[1]]) == id)
                .map(|pair| u16::from_be_bytes([pair[2], pair[3]]))
        })
        .unwrap_or_else(|| {
            let folded = start.iter().fold(0u16, |h, &b| h.rotate_left(5) ^ u16::from(b));
            folded.max(1)
        });
    let mut sec = vec![
        TABLE_EIT_PF_ACTUAL,
        0xF0,
        0x00,
        (id >> 8) as u8,
        id as u8,
        0xC1 | ((version & 0x1F) << 1),
        0x00, // present
        0x00, // and no following: a partial stream names none
    ];
    sec.extend_from_slice(&service.transport_stream_id.to_be_bytes());
    sec.extend_from_slice(&service.original_network_id.to_be_bytes());
    sec.push(0x00); // segment last section
    sec.push(TABLE_EIT_PF_ACTUAL);
    sec.extend_from_slice(&event_id.to_be_bytes());
    sec.extend_from_slice(start);
    sec.extend_from_slice(duration);
    // A section has a ceiling, as the table it came out of has; what does not
    // fit is dropped whole descriptors at a time, from the end.
    let room = SECTION_MAX - sec.len() - 2 - 4;
    let mut kept = 0usize;
    let mut j = 0;
    while j + 2 <= events.len() {
        let len = 2 + events[j + 1] as usize;
        if kept + len > room {
            break;
        }
        kept += len;
        j += len;
    }
    sec.push(0x80 | ((kept >> 8) as u8 & 0x0F)); // running
    sec.push(kept as u8);
    sec.extend_from_slice(&events[..kept]);
    finish_section(&mut sec);
    Some(sec)
}

/// The clock a partial stream's table carries, as a time and date table.
///
/// Only where the table says what time it is at this point: the flag is the
/// last of the time descriptor's three, and the time follows it. A table
/// that does not -- this program's own, and some recorders' -- gives no
/// clock, which is what the stream had.
fn clock_from_sit(sit: &[u8]) -> Option<Vec<u8>> {
    let (_, described) = sit_service(sit)?;
    let time = descriptor(described, 0xC3)?;
    let flags = *time.get(12)?;
    if flags & 0x01 == 0 {
        return None;
    }
    let now = time.get(13..18)?;
    let mut sec = vec![TABLE_TDT, 0x70, 0x05];
    sec.extend_from_slice(now);
    Some(sec)
}

/// The one service a partial transport stream's own table describes: which
/// it is, and what it says about itself.
///
/// One service, since a partial stream is one recording; what follows the
/// transmission information the table opens with is its loop.
/// The transmission descriptors a partial stream's table opens with: what is
/// true of the stream as a whole rather than of the service on it.
fn sit_transmission(sec: &[u8]) -> Option<&[u8]> {
    let body = sec.get(..sec.len().checked_sub(4)?)?;
    let len = (((body.get(8)? & 0x0F) as usize) << 8) | *body.get(9)? as usize;
    body.get(10..10 + len)
}

fn sit_service(sec: &[u8]) -> Option<(u16, &[u8])> {
    let body = sec.get(..sec.len().checked_sub(4)?)?;
    let transmission = ((((body.get(8)? & 0x0F) as usize) << 8) | *body.get(9)? as usize) + 10;
    let service = body.get(transmission..)?;
    let id = ((*service.first()? as u16) << 8) | *service.get(1)? as u16;
    let len = (((service.get(2)? & 0x0F) as usize) << 8) | *service.get(3)? as usize;
    Some((id, service.get(4..4 + len)?))
}

/// The event name out of a descriptor loop.
///
/// A short event descriptor names the programme and then describes it; only
/// the first is wanted, and it is ARIB text where a broadcaster wrote it and
/// whatever the muxer that rewrote the tables used where one did. See
/// [`crate::text`].
fn event_name(loop_bytes: &[u8], written: crate::text::Written) -> Option<String> {
    let d = descriptor(loop_bytes, 0x4D)?;
    let len = *d.get(3)? as usize;
    let text = crate::arib::one_line(&crate::text::decode(d.get(4..4 + len)?, written));
    (!text.is_empty()).then_some(text)
}

/// What the broadcaster said the programme was, out of a descriptor loop.
///
/// Two descriptors carry it and both are taken. The short event descriptor
/// holds the sentence a listing prints under the title; the extended event
/// descriptors hold what is under *that* -- the cast, the staff, the
/// episode's own summary -- as a list of named items, which is written out
/// the way a recorder writes it into a disc: `【item】text`, a line each.
///
/// An item whose name is empty is the previous item continued: the list is
/// spread over as many descriptors as it needs, and one item may straddle
/// two of them.
fn event_description(loop_bytes: &[u8], written: crate::text::Written) -> Option<String> {
    let mut out = String::new();
    if let Some(d) = descriptor(loop_bytes, 0x4D) {
        let name = *d.get(3)? as usize;
        let at = 4 + name;
        let len = *d.get(at)? as usize;
        if let Some(text) = d.get(at + 1..at + 1 + len) {
            out.push_str(&crate::text::decode(text, written));
        }
    }

    // Held as the bytes until the run is over. **An item continued into the
    // next descriptor is continued at the byte, not at the character**: the
    // broadcaster fills each descriptor to its length and carries on in the
    // next, and on every station sampled that cuts a kanji pair in half
    // (`0F 4B | 6B`) or leaves the set a locking shift invoked behind
    // (`1B 7C | A2 EB`, katakana read as hiragana). Decoded a piece at a
    // time, each piece starts again from the state a name starts in, and the
    // cast list comes out with a geta mark or a run of the wrong kana at
    // every join. A field with a DVB selector in front is the exception:
    // each piece of that carries its own, and is read on its own as before.
    let selector = |b: &[u8]| {
        written == crate::text::Written::Dvb || b.first().is_some_and(|c| (0x10..=0x15).contains(c))
    };
    let mut items: Vec<(&[u8], Vec<&[u8]>)> = Vec::new();
    for d in every_descriptor(loop_bytes, 0x4E) {
        // The number this descriptor is of the run, the language, and then
        // how many bytes of items follow.
        let Some(&len) = d.get(4) else { continue };
        let mut at = 5;
        while at < 5 + len as usize {
            let Some(&name_len) = d.get(at) else { break };
            let name = at + 1;
            let Some(&text_len) = d.get(name + name_len as usize) else {
                break;
            };
            let text = name + name_len as usize + 1;
            let (Some(name), Some(text)) = (
                d.get(name..name + name_len as usize),
                d.get(text..text + text_len as usize),
            ) else {
                break;
            };
            match (name.is_empty(), items.last_mut()) {
                (true, Some(last)) => last.1.push(text),
                _ => items.push((name, vec![text])),
            }
            // The two length bytes, the name, and the text.
            at += 2 + name_len as usize + text_len as usize;
        }
    }
    for (name, pieces) in items {
        let name = crate::text::decode(name, written);
        let text = match pieces.first() {
            Some(first) if selector(first) => {
                pieces.iter().map(|piece| crate::text::decode(piece, written)).collect()
            }
            _ => crate::text::decode(&pieces.concat(), written),
        };
        if !out.is_empty() {
            out.push('\n');
        }
        if name.is_empty() {
            out.push_str(&text);
        } else {
            out.push_str(&format!("【{name}】{text}"));
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Every descriptor in a loop with this tag, in the order they were sent.
///
/// [`descriptor`] finds the first, which is all a loop with one of anything
/// needs. A programme's own description is the exception: it is spread over
/// as many descriptors as it takes.
fn every_descriptor(loop_bytes: &[u8], tag: u8) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 2 <= loop_bytes.len() {
        let len = loop_bytes[i + 1] as usize;
        let Some(body) = loop_bytes.get(i + 2..i + 2 + len) else {
            break;
        };
        if loop_bytes[i] == tag {
            out.push(body);
        }
        i += 2 + len;
    }
    out
}

/// What a service calls itself, out of the descriptor that says so.
///
/// The provider comes first and is not it: on a Japanese broadcast that
/// field is usually empty and never what a listing shows.
fn service_name(whole: &[u8], written: crate::text::Written) -> Option<String> {
    let body = whole.get(2..)?;
    let provider = *body.get(1)? as usize;
    let len = *body.get(2 + provider)? as usize;
    let at = 3 + provider;
    let text = crate::arib::one_line(&crate::text::decode(body.get(at..at + len)?, written));
    (!text.is_empty()).then_some(text)
}

/// The five bytes a broadcast writes a moment in: a modified Julian day and
/// then the hours, minutes and seconds in binary coded decimal.
///
/// The day is turned into a date by the arithmetic in the specification's
/// own annex, which is exact for every date this will ever see.
fn began_at(raw: &[u8]) -> Option<Began> {
    let mjd = ((*raw.first()? as u32) << 8) | *raw.get(1)? as u32;
    // All ones is how a broadcaster says the time is not known. And before
    // 1900-03-01 (MJD 15079) is not a broadcast at all, and the arithmetic
    // below, which is ARIB's, runs below nought there.
    if mjd < 15079 || mjd == 0xFFFF {
        return None;
    }
    let d = |i: usize| -> Option<u8> {
        let b = *raw.get(i)?;
        let (hi, lo) = (b >> 4, b & 0x0F);
        (hi <= 9 && lo <= 9).then_some(hi * 10 + lo)
    };
    let yp = ((mjd as f64 - 15078.2) / 365.25) as u32;
    let mp = ((mjd as f64 - 14956.1 - (yp as f64 * 365.25).trunc()) / 30.6001) as u32;
    let day =
        mjd - 14956 - (yp as f64 * 365.25).trunc() as u32 - (mp as f64 * 30.6001).trunc() as u32;
    let k = u32::from(mp == 14 || mp == 15);
    let (hour, minute, second) = (d(2)?, d(3)?, d(4)?);
    // Two decimal digits are not a time of day: 45:70 is as well formed
    // as BCD as 21:00, and [`Began::parse`] would refuse it on the way back.
    // Nor is a year before any broadcast this could be a recording of, which
    // it refuses the same way: a moment written into a disc that the disc's
    // own reader turns away.
    let year = yp + k + 1900;
    (hour < 24 && minute < 60 && second < 60 && year >= 1970).then_some(Began {
        year: year as u16,
        month: (mp - 1 - k * 12) as u8,
        day: day as u8,
        hour,
        minute,
        second,
    })
}

/// The three bytes a broadcast writes a length in: hours, minutes and
/// seconds, each in binary coded decimal.
///
/// All ones is how a broadcaster says the length is not known, and so is any
/// pair that is not two digits.
fn ran_for(raw: &[u8]) -> Option<u32> {
    let d = |i: usize| -> Option<u32> {
        let b = *raw.get(i)?;
        let (hi, lo) = (b >> 4, b & 0x0F);
        (hi <= 9 && lo <= 9).then_some(u32::from(hi) * 10 + u32::from(lo))
    };
    let seconds = d(0)? * 3600 + d(1)? * 60 + d(2)?;
    (seconds > 0).then_some(seconds)
}

/// How a stream the cut wrote in another codec is to be declared.
///
/// A downmixed track is still the codec it was, so the recording's own entry
/// for it says the true thing about everything but the channels. A track
/// re-encoded as AC-3 is not: the entry says MPEG-2 AAC, and a player that
/// believes it will hand AC-3 frames to an AAC decoder. Nothing in the
/// recording's tables can be repaired into the truth here, so the entry is
/// written from what the cut actually produced instead.
///
/// The muxer knows all of this and writes it into its own map -- which the
/// graft then replaces. These are the same answers, restated where the
/// replacement is built, with one correction: asked for a plain transport
/// stream the muxer declares LPCM as private data of no stated kind, which
/// nothing reads back as sound. Asked for Blu-ray's own framing it declares
/// the same bytes as HDMV LPCM, which everything does. The bytes do not
/// differ, so the second declaration is the true one either way.
#[derive(Debug, Clone)]
pub struct Declared {
    /// The stream type byte for the codec the cut wrote.
    pub stream_type: u8,
    /// What the map has to say about the stream, in place of the
    /// recording's own -- an AC-3 registration descriptor, or nothing.
    pub descriptors: Vec<u8>,
    /// What the *programme* has to say about it, for a codec that is only
    /// legible in a transport stream that has announced itself: HDMV's
    /// registration descriptor, which is what makes stream type 0x80 mean
    /// LPCM rather than one of the other things 0x80 has meant.
    pub program_info: Vec<u8>,
}

/// One elementary stream as it is to be described in the rebuilt map.
#[derive(Debug, Clone)]
pub struct GraftStream {
    /// The PID it was written on.
    ///
    /// Usually the PID it arrived on -- the muxer takes an explicit stream
    /// id and honours it -- and not always: a cut written in Blu-ray's own
    /// framing is numbered the way a Blu-ray is numbered, because the map of
    /// one of those is on a PID a broadcast may already be using. See
    /// `cut::Pids`.
    pub pid: u16,
    /// The PID it arrived on, which is how the recording's own tables name
    /// it. What the map to be written says about a stream is looked up
    /// under this and written under [`GraftStream::pid`].
    pub was: u16,
    /// Whether the stream in the output is still the stream that was
    /// described. A track that was downmixed is not: its audio component
    /// descriptor names a channel arrangement the file no longer contains,
    /// so only the identity of the stream survives and the description of
    /// its contents is dropped.
    pub faithful: bool,
    /// Set where the codec itself changed, which the recording's own entry
    /// cannot be trimmed into describing. See [`Declared`].
    pub declared: Option<Declared>,
    /// What language the track is in, when something outside the stream knew.
    ///
    /// A broadcast says so in its own map and that copy travels untouched. A
    /// Blu-ray says so in `CLIPINF` and its map says nothing at all, so a cut
    /// of one used to arrive with two sound tracks and no way to tell which
    /// was which -- not in the file, and not in the index of a disc written
    /// from the file either, since that index is read back off the stream.
    /// See [`crate::disc::carry_languages`].
    pub language: Option<String>,
    /// Descriptors to add to this stream's own loop, on top of whatever the
    /// recording said about it.
    ///
    /// What a disc's stream needs and a broadcast's does not: the
    /// registration descriptor that says the stream types in this map are to
    /// be read as Blu-ray's. A recorder's own disc writes one on the
    /// pictures; a broadcast has no reason to. Added only where the same
    /// descriptor is not already there.
    pub extra: Vec<u8>,
}

/// The registration descriptor a disc's own stream carries on its pictures.
///
/// `HDMV`, and then what the clip index will say about the same stream: the
/// coding, the shape of the frame with the rate it is shown at, and the shape
/// of the picture inside it. A recorder's own disc writes exactly this, with
/// the low half of the last byte set rather than reserved.
///
/// It is what makes the stream types in the map Blu-ray's rather than
/// something else's -- the same reason the one beside LPCM and the subtitles
/// is written, in four bytes, where those are declared.
pub fn hdmv_registration(coding: u8, attributes: &[u8]) -> Vec<u8> {
    let mut d = vec![0x05, 0x08, b'H', b'D', b'M', b'V', 0xFF, coding];
    d.push(attributes.first().copied().unwrap_or(0));
    d.push(attributes.get(1).copied().unwrap_or(0) | 0x0F);
    d
}

/// An ISO 639 language descriptor: three letters and an audio type.
///
/// Type 0 is "undefined", which here means "ordinary": the other values name
/// a clean effects track, a commentary, a track for the hard of hearing. A
/// recording that arrived saying one of those said it in its own descriptor,
/// which is kept as it came; this is only written where there was none.
fn iso639(language: &str) -> Vec<u8> {
    let mut out = vec![0x0A, 4, 0, 0, 0, 0];
    for (slot, b) in out[2..5].iter_mut().zip(language.bytes()) {
        *slot = b;
    }
    out
}

/// A stretch of the output, and what was being broadcast where it came from.
#[derive(Debug, Clone)]
pub struct GraftRange {
    /// Where this range begins on the output timeline, in seconds.
    pub start: f64,
    /// The tables that were in force at the source point it opens on.
    pub snapshot: Snapshot,
    /// Where in the recording this range came from, for the streams that are
    /// carried as bytes rather than muxed. `None` where nothing is being
    /// carried that way, or where the index could not say which byte the
    /// range opens on. See [`crate::carousel`].
    pub source: Option<crate::carousel::Span>,
}

/// Everything the pass needs to put the recording's own tables back.
pub struct Graft<'a> {
    pub service: &'a Service,
    pub streams: Vec<GraftStream>,
    /// The PID the clock is expected on, which is the video's. Only used
    /// when the finished file's own map does not say -- it normally does.
    pub pcr_pid: u16,
    pub ranges: Vec<GraftRange>,
    /// Which account of itself the output is to carry.
    pub tables: Tables,
    /// The recording, for what this pass carries across itself.
    ///
    /// A data broadcast cannot be muxed -- libavformat delivers no packets
    /// for a stream of sections -- so its bytes are read out of the recording
    /// here and dealt back into the output as it is written. The programme
    /// guide comes the same way, where the broadcast's own tables are being
    /// written: see [`is_own_schedule`]. `None` and nothing extra is read.
    /// See [`crate::carousel`].
    pub input: Option<&'a crate::input::Input>,
    /// Which of the recording's PIDs are carried that way.
    pub carry: Vec<u16>,
    /// The PID the *recording's* clock is on, which is what those packets are
    /// timed by. Not always the same PID as the output's: a satellite service
    /// in the sample keeps its clock on a PID of its own, and a cut of one
    /// puts it back in the pictures.
    pub source_pcr_pid: u16,
    /// The stretches of the output that came off *another* recording -- the
    /// reels of a join other than the one the output is shaped like -- and
    /// carry that recording's own data broadcast. Only those that have one:
    /// a stretch with nothing to carry is not listed, and the master's range
    /// before it carries on as it always did.
    ///
    /// **Only the carousel.** The map, the service, the event and the clock
    /// stay the master's over these stretches as over the rest of the file:
    /// the file is one service, and it says so once. Nor the programme
    /// guide, which is the master's days ahead and nobody else's.
    pub feeds: Vec<Feed<'a>>,
}

/// One stretch of the output whose data broadcast is read out of another
/// recording than [`Graft::input`]. See [`Graft::feeds`].
pub struct Feed<'a> {
    /// How many of [`Graft::ranges`] are written before this stretch, which
    /// is what places it among them: two stretches can begin at the same
    /// moment (a range shorter than a picture writes nothing), and the order
    /// they are written in is the order they are read in.
    pub after: usize,
    /// Where it begins on the output timeline, in seconds.
    pub start: f64,
    /// The recording it came off.
    pub input: &'a crate::input::Input,
    /// Each PID carried, as (on in that recording, on in the output). Not
    /// always the same: a carousel goes out on the PID the master's map
    /// names for the same component, so the map a receiver reads is the one
    /// that finds it.
    pub carry: Vec<(u16, u16)>,
    /// The PID that recording's clock is on. See [`Graft::source_pcr_pid`].
    pub source_pcr_pid: u16,
    /// Where in that recording the stretch came from. `None` where its index
    /// could not say, and nothing is carried.
    pub source: Option<crate::carousel::Span>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Stats {
    /// Program map sections written in place of the muxer's.
    pub pmt: usize,
    /// Service description sections written in place of the muxer's.
    pub sdt: usize,
    /// Event information sections injected.
    pub eit: usize,
    /// Time and date sections injected.
    pub tot: usize,
    /// Selection information sections written, in a partial transport stream.
    pub sit: usize,
    /// Program association sections written in place of the muxer's.
    pub pat: usize,
    /// Clock references moved onto a PID of their own. See [`graft`].
    pub pcr: usize,
    /// Packets of the data broadcast carried across from the recording. See
    /// [`crate::carousel`].
    pub data: usize,
    /// Sections of the programme guide carried across. See
    /// [`is_own_schedule`].
    pub schedule: usize,
}

/// Whether a section is the programme guide of the service being written.
///
/// What a player's 番組表 is drawn from: the days ahead, sent round a few
/// sections at a time, so that a full turn of them takes minutes rather than
/// the two seconds present-and-following does. No window read at the head of
/// a range holds all of it, so it is not read that way. It is carried across
/// section by section as it was sent during the material kept, which is what
/// the recording itself gives a player that is played through.
///
/// The recorded service's own and nobody else's. A multiplex sends the guide
/// of every service on it, and a satellite one the guide of every service on
/// the network; the service description written beside it names one service,
/// and a guide for services the file does not say it has is a guide to
/// nothing that is in it.
fn is_own_schedule(sec: &[u8], service_id: u16) -> bool {
    sec.len() >= 18
        && (TABLE_EIT_SCHEDULE_FIRST..=TABLE_EIT_SCHEDULE_LAST).contains(&sec[0])
        && u16::from_be_bytes([sec[3], sec[4]]) == service_id
}

/// How often each table is repeated through the output.
///
/// Broadcast practice, near enough: event information about every two
/// seconds, time about every five. A player that joins the file part way
/// through -- which is what seeking is -- has to wait one interval before it
/// can say what it is playing, so these are short on purpose.
const EIT_PERIOD: f64 = 2.0;
const TOT_PERIOD: f64 = 5.0;

/// How often a partial transport stream's own table goes out, and how long
/// each one of them is dealt out over.
///
/// **A second, because that is what a recorder does.** Measured on the
/// reference discs, section start to section start: a recorder's own disc
/// sends one every 998 milliseconds, an authoring tool's every 800. This used
/// to ride on whatever slot libavformat wrote a service description in, which
/// was every 500 -- more often than either, for no reason anybody chose.
///
/// **The packets of one section are spread across that second**, one at a
/// time, rather than written as a burst. That is the recorder's shape too:
/// the five packets of its table are dealt out through the second between
/// sections, which is what leaves its PID with something on it every two
/// hundred milliseconds rather than for five packets in a thousand. A player
/// joining part way through still waits a whole interval either way; what the
/// spreading buys is that the table never arrives as a lump the buffer has to
/// find room for at once.
const SIT_PERIOD: f64 = 1.0;

/// Wrap a section into transport packets on one PID.
fn packetize(pid: u16, section: &[u8], cc: &mut u8, out: &mut Vec<u8>) {
    let mut first = true;
    let mut rest = section;
    while first || !rest.is_empty() {
        let mut p = Vec::with_capacity(PACKET);
        p.push(0x47);
        let hi = ((pid >> 8) as u8) & 0x1F | if first { 0x40 } else { 0x00 };
        p.push(hi);
        p.push(pid as u8);
        p.push(0x10 | (*cc & 0x0F));
        *cc = cc.wrapping_add(1) & 0x0F;
        if first {
            p.push(0x00); // pointer field: the section starts here
        }
        let room = PACKET - p.len();
        let take = rest.len().min(room);
        p.extend_from_slice(&rest[..take]);
        rest = &rest[take..];
        p.resize(PACKET, 0xFF);
        out.extend_from_slice(&p);
        first = false;
    }
}

/// Build the list of programmes the output carries.
///
/// One service, since a cut is of one recording, and -- in a partial
/// transport stream -- the entry that says where the stream describes
/// itself. Programme nought is not a service: it names the PID the network
/// information would be on, and a partial stream puts its own table there.
/// Both reference discs write that entry; libavformat writes neither it nor
/// a program number this program can rely on, which is the other reason the
/// table is written again here rather than left alone. See [`build_pmt`],
/// which names the same service.
fn build_pat(transport_stream_id: u16, service_id: u16, pmt_pid: u16, network_pid: u16) -> Vec<u8> {
    let mut sec = vec![
        TABLE_PAT,
        0xB0, // syntax indicator, then the length, filled in below
        0x00,
        (transport_stream_id >> 8) as u8,
        transport_stream_id as u8,
        0xC1, // version 0, current
        0x00, // section number
        0x00, // last section number
    ];
    if network_pid != 0 {
        sec.extend_from_slice(&[
            0x00,
            0x00,
            0xE0 | ((network_pid >> 8) as u8 & 0x1F),
            network_pid as u8,
        ]);
    }
    sec.extend_from_slice(&[
        (service_id >> 8) as u8,
        service_id as u8,
        0xE0 | ((pmt_pid >> 8) as u8 & 0x1F),
        pmt_pid as u8,
    ]);
    finish_section(&mut sec);
    sec
}

/// Make each range's present-and-following say it changed where it did.
///
/// A receiver keeps the table it has until the version number changes, so a
/// range whose sections say something else under the version the range
/// before went out with is never read: the output names the earlier range's
/// programme over this one. That happens where the two ranges came from far
/// enough apart that the version, five bits, came round to the same number,
/// and where a version the recording reused is not the one the output used
/// last. Such a range goes out under the next version instead, and every
/// other range as the recording sent it -- the usual case, and the one where
/// its bytes should travel untouched.
fn versioned_by_range(mut eit: Vec<Vec<Vec<u8>>>) -> Vec<Vec<Vec<u8>>> {
    let version = |sec: &[u8]| (sec[5] >> 1) & 0x1F;
    // What a receiver compares: everything but the version and the CRC.
    let body = |sec: &[u8]| {
        let mut b = sec[..sec.len() - 4].to_vec();
        b[5] &= !0x3E;
        b
    };
    let mut last: Option<usize> = None;
    for r in 0..eit.len() {
        if eit[r].is_empty() {
            continue;
        }
        if let Some(l) = last {
            let had = &eit[l];
            let clash = eit[r].iter().any(|sec| {
                had.iter().any(|old| {
                    old[6] == sec[6] && version(old) == version(sec) && body(old) != body(sec)
                })
            });
            if clash {
                let used: Vec<u8> = had.iter().map(|sec| version(sec)).collect();
                let mut next = (used.iter().copied().max().unwrap_or(0) + 1) & 0x1F;
                while used.contains(&next) {
                    next = (next + 1) & 0x1F;
                }
                for sec in &mut eit[r] {
                    sec.truncate(sec.len() - 4);
                    sec[5] = (sec[5] & !0x3E) | (next << 1);
                    finish_section(sec);
                }
            }
        }
        last = Some(r);
    }
    eit
}

/// Build the program map the recording had, for the streams that were kept.
///
/// A program map section holds 1021 bytes after its length field, and the
/// length field is twelve bits: a map that grew past that -- the recording's
/// own descriptors, plus a language and a registration for each stream this
/// adds -- was written with its length wrapped round, which a receiver reads
/// as a short, corrupt table. Where that would happen the map is written
/// again with only what the streams cannot do without, and that is said.
fn build_pmt(g: &Graft, pcr_pid: u16, components: &Components) -> Vec<u8> {
    let sec = build_pmt_as(g, pcr_pid, components, false);
    if sec.len() - 3 <= PMT_MOST {
        return sec;
    }
    crate::note_once(
        "note: the recording's program map, with what this cut adds to it, is longer than a \
         program map may be; it is written with the descriptors each stream needs and the \
         rest of the recording's own left out"
            .to_string(),
    );
    build_pmt_as(g, pcr_pid, components, true)
}

/// The most a program map section may hold after its length field.
const PMT_MOST: usize = 1021;

fn build_pmt_as(g: &Graft, pcr_pid: u16, components: &Components, lean: bool) -> Vec<u8> {
    let s = g.service;
    // The programme-level loop can name components too -- a data content
    // descriptor sits there as readily as in an event. The per-stream loops
    // below are not filtered this way: a stream's own descriptors are about
    // that stream, and it is in the output or it is not written at all.
    let mut program_info = if lean {
        // Nothing the programme loop says is needed to play the file. The
        // copy control that was once kept here is gone from the loop already,
        // with the rest of `DROP_DESCRIPTORS`, when the map is read.
        Vec::new()
    } else {
        keep_carried(&s.program_info, components)
    };
    // What a re-encoded track needs the programme to say about it, added
    // once however many tracks ask for it.
    for gs in &g.streams {
        if let Some(d) = &gs.declared {
            add_descriptors(&mut program_info, &d.program_info);
        }
    }
    let mut sec = vec![
        TABLE_PMT,
        0xB0, // syntax indicator, then the length, filled in below
        0x00,
        (s.service_id >> 8) as u8,
        s.service_id as u8,
        0xC1, // version 0, current
        0x00, // section number
        0x00, // last section number
        0xE0 | ((pcr_pid >> 8) as u8 & 0x1F),
        pcr_pid as u8,
        0xF0 | ((program_info.len() >> 8) as u8 & 0x0F),
        program_info.len() as u8,
    ];
    sec.extend_from_slice(&program_info);
    for gs in &g.streams {
        // A stream the source's own map did not describe is written the way
        // the muxer would have: the type it was given, and nothing said
        // about it. Nothing here can invent a descriptor.
        // Which stream it is survives everything: the tag is how the rest of
        // the tables point at it, and a re-encoded track is still the track
        // the programme described.
        let identity = |es: &ElementaryStream| match descriptor(&es.descriptors, 0x52) {
            // One byte of tag, whatever length the source claimed for it:
            // written with the source's length and one byte of body, a
            // descriptor that said two put the rest of the loop out of step,
            // and one that said nought had no byte to take.
            Some(&[tag, ..]) => vec![0x52, 1, tag],
            _ => Vec::new(),
        };
        let (stream_type, mut desc) = match (s.stream(gs.was), &gs.declared) {
            // Written in another codec, so nothing the recording says about
            // the contents of this stream is true of the file. See
            // `Declared`.
            (es, Some(d)) => {
                let mut desc = es.map(identity).unwrap_or_default();
                desc.extend_from_slice(&d.descriptors);
                (d.stream_type, desc)
            }
            (Some(es), None) if gs.faithful && !lean => (es.stream_type, es.descriptors.clone()),
            // Only the stream's identity survives; see `GraftStream`.
            (Some(es), None) => (es.stream_type, identity(es)),
            (None, None) => continue,
        };
        // Only where the recording's own map had none. Where it had one, it
        // is already in `desc` and it is the authority.
        if let Some(language) = &gs.language {
            if descriptor(&desc, 0x0A).is_none() {
                desc.extend_from_slice(&iso639(language));
            }
        }
        add_descriptors(&mut desc, &gs.extra);
        sec.push(stream_type);
        sec.push(0xE0 | ((gs.pid >> 8) as u8 & 0x1F));
        sec.push(gs.pid as u8);
        sec.push(0xF0 | ((desc.len() >> 8) as u8 & 0x0F));
        sec.push(desc.len() as u8);
        sec.extend_from_slice(&desc);
    }
    finish_section(&mut sec);
    sec
}

/// Rewrite an event information section for the streams the cut carries.
///
/// The section arrives from the recording and is written back as it came,
/// except for the descriptors that name a stream the cut left behind. Those
/// are taken out and the section is closed again -- a new length, a new CRC.
///
/// Only the present event is trimmed this way. Present and following arrive
/// as two sections, numbered 0 and 1, and only the first is about this file:
/// the second is a note about what came next on the air, a programme whose
/// streams were never going to be in here. Judging its description against
/// what this file carries would answer a question nobody asked -- and would
/// throw away the one true thing it says, which is what was coming.
///
/// Returns `None` when nothing had to change, which is the usual case and
/// the one where the recording's own bytes should travel untouched, and also
/// when the section does not parse as event information, where saying
/// nothing is better than writing a guess.
fn prune_events(section: &[u8], components: &Components) -> Option<Vec<u8>> {
    if *section.get(6)? != 0 {
        return None;
    }
    // Everything but the CRC, which is recomputed over whatever is left.
    let body = section.get(..section.len().checked_sub(4)?)?;
    // Table id, length, service, version, section numbers, transport stream,
    // network, and the two that say where this section sits in the schedule.
    let mut out = body.get(..14)?.to_vec();
    let mut at = 14;
    let mut changed = false;
    while at + 12 <= body.len() {
        let len = (((body[at + 10] & 0x0F) as usize) << 8) | body[at + 11] as usize;
        let descriptors = body.get(at + 12..at + 12 + len)?;
        let kept = keep_carried(descriptors, components);
        changed |= kept.len() != descriptors.len();
        // Event id, start time, duration and running status are untouched:
        // which programme this is and when it went out is a fact about the
        // broadcast, not about what was kept of it.
        out.extend_from_slice(&body[at..at + 10]);
        out.push((body[at + 10] & 0xF0) | ((kept.len() >> 8) as u8 & 0x0F));
        out.push(kept.len() as u8);
        out.extend_from_slice(&kept);
        at += 12 + len;
    }
    // A trailing byte means the walk and the section disagree about where
    // the events end, so the walk was wrong about all of it.
    if at != body.len() || !changed {
        return None;
    }
    finish_section(&mut out);
    Some(out)
}

/// The largest a section may be, counting the three bytes before the length
/// field and the four of CRC after the body.
const SECTION_MAX: usize = 4096;

/// What the programme on now says about itself, ready to go into a SIT.
struct Present {
    /// The version of the section it was read from, which is what a partial
    /// transport stream calls the event version.
    version: u8,
    /// Modified Julian day and three bytes of binary-coded decimal.
    start: [u8; 5],
    /// Binary-coded decimal, hours to seconds.
    duration: [u8; 3],
    /// The event's own descriptor loop, trimmed to the streams that are here
    /// and to what a file may say about itself.
    descriptors: Vec<u8>,
}

/// Read the present event out of a snapshot.
///
/// Present and following arrive as two sections and only the first describes
/// this file. The following one names a programme that is not here, and a
/// partial transport stream has nowhere to put it: the SIT describes what
/// the file *is*.
///
/// The loop is trimmed twice over. [`keep_carried`] takes out what names a
/// stream the cut does not carry; [`keep_descriptors`] takes out the terms
/// the broadcast was sent under, which are no more true of a file here than
/// they are in the map -- and which neither reference disc has in this table
/// either. **The event is still the broadcast's own event.** What it was
/// called, when it went out and what it was about all travel as they came;
/// what goes is the copy control, and it goes from both places or from
/// neither.
fn present_event(snapshot: &Snapshot, components: &Components) -> Option<Present> {
    // Thirty bytes is the shortest section with an event in it: fourteen of
    // header, twelve of event, four of CRC. Twenty-seven was four short, and
    // a section between the two reads the length of its descriptor loop off
    // the far side of the event -- which is past the end of the section, and
    // is what brought the program down where [`programme`] reads the same
    // table.
    let section = snapshot.eit.iter().find(|s| s.len() >= 30 && s[6] == 0)?;
    let body = &section[..section.len() - 4];
    let event = body.get(14..)?;
    let len = (((event[10] & 0x0F) as usize) << 8) | event[11] as usize;
    let descriptors = keep_descriptors(&keep_carried(event.get(12..12 + len)?, components));
    Some(Present {
        version: (section[5] >> 1) & 0x1F,
        start: event[2..7].try_into().ok()?,
        duration: event[7..10].try_into().ok()?,
        descriptors,
    })
}

/// The service descriptor, dug out of the recording's own service description.
///
/// The name arrives as ARIB text and leaves as ARIB text; this only has to
/// find where it starts and how far it runs.
fn service_descriptor(sdt: &[u8], want: u16) -> Option<&[u8]> {
    // Section header, then a service each: its id, the event flags, and the
    // running status and length that open its descriptor loop. A recording
    // of one service off a multiplex still carries the multiplex's own
    // table, with every service on it -- so `want` says which of them is
    // being asked about, and 0 takes the first, which is all a partial
    // stream's table has.
    let services = sdt.get(11..sdt.len().checked_sub(4)?)?;
    let mut at = 0;
    while at + 5 <= services.len() {
        let whose = ((services[at] as u16) << 8) | services[at + 1] as u16;
        let len = (((services[at + 3] & 0x0F) as usize) << 8) | services[at + 4] as usize;
        let loop_bytes = services.get(at + 5..at + 5 + len)?;
        at += 5 + len;
        if want != 0 && whose != want {
            continue;
        }
        let mut i = 0;
        while i + 2 <= loop_bytes.len() {
            let whole = loop_bytes.get(i..i + 2 + loop_bytes[i + 1] as usize)?;
            if whole[0] == 0x48 {
                return Some(whole);
            }
            i += whole.len();
        }
    }
    None
}

/// Which service a recording is of, out of a file that describes several.
///
/// The programme association table names every service the multiplex
/// carried and where each one's map is; a recorder that kept one service
/// wrote that service's map into the file and left the others' out. So the
/// service whose map is here is the service this is a recording of.
///
/// `None` where that does not settle it -- no table, or a file that kept
/// every map there was -- and the caller then reads the tables as it always
/// did, first description first.
fn recorded_service(buf: &[u8], base: usize, stride: usize) -> Option<u16> {
    let mut pat = SectionReader::default();
    let mut programs: Vec<(u16, u16)> = Vec::new();
    let mut mapped = vec![false; 0x2000];
    let mut at = base;
    while at + PACKET <= buf.len() {
        let p = &buf[at..at + PACKET];
        at += stride;
        if p[0] != 0x47 {
            match buf.get(at..).and_then(|rest| sync_on(rest, stride)) {
                Some(off) => at += off,
                None => break,
            }
            continue;
        }
        let pid = pid_of(p);
        if maps_a_service(p) {
            mapped[pid as usize] = true;
        }
        if pid != PID_PAT || !programs.is_empty() {
            continue;
        }
        pat.feed(p, |sec| {
            if sec[0] != TABLE_PAT {
                return;
            }
            let Some(body) = sec.get(8..sec.len().saturating_sub(4)) else {
                return;
            };
            for entry in body.as_chunks::<4>().0 {
                let number = ((entry[0] as u16) << 8) | entry[1] as u16;
                let map = (((entry[2] & 0x1F) as u16) << 8) | entry[3] as u16;
                // Program 0 is the network information, not a service.
                if number != 0 {
                    programs.push((number, map));
                }
            }
        });
    }
    let mut here = programs.iter().filter(|(_, map)| mapped[*map as usize]);
    let (number, _) = here.next()?;
    here.next().is_none().then_some(*number)
}

/// Whether this packet begins a program map.
///
/// Read off the packet rather than out of a reassembled section, because
/// what is being asked is only whether the map is in the file at all -- and
/// a map is one packet's worth of table that goes out ten times a second,
/// so its first packet is in any window that holds any of it.
fn maps_a_service(p: &[u8]) -> bool {
    if p[1] & 0x40 == 0 {
        return false;
    }
    let Some(start) = payload_start(p) else {
        return false;
    };
    let pointer = *p.get(start).unwrap_or(&0xFF) as usize;
    p.get(start + 1 + pointer) == Some(&TABLE_PMT)
}

/// How fast the partial transport stream runs, in the 400 bit/s the
/// descriptor counts in.
fn partial_stream_descriptor(peak_rate: u32) -> Vec<u8> {
    let peak = peak_rate.min(0x3F_FFFF);
    vec![
        0x63,
        0x08,
        0xC0 | ((peak >> 16) as u8 & 0x3F),
        (peak >> 8) as u8,
        peak as u8,
        // The smoothing rate and buffer are what a device would need to feed
        // this back into a decoder at a steady rate. Nothing here measures
        // either, and all ones is how the descriptor says so.
        0xFF,
        0xFF,
        0xFF,
        0xFF,
        0xFF,
    ]
}

/// Which network the recording came off, when the network id says plainly.
///
/// The original network id is allocated per country and per medium, so the
/// three that matter in Japan can be read straight off it. An id outside
/// them is left undescribed rather than guessed at.
fn network_descriptor(original_network_id: u16) -> Option<Vec<u8>> {
    let medium = match original_network_id {
        0x0004 => b"BS",
        0x0006 | 0x0007 => b"CS",
        0x7880..=0x7FEF => b"TB",
        _ => return None,
    };
    let mut d = vec![0xC2, 0x07, b'J', b'P', b'N'];
    d.extend_from_slice(medium);
    d.extend_from_slice(&original_network_id.to_be_bytes());
    Some(d)
}

/// When the programme went out and how long it ran.
///
/// This is where a partial transport stream keeps what an event information
/// table would have said, and it is the reason the times in it are the
/// broadcast's own rather than the file's: the descriptor is about the event,
/// not about how much of it was kept.
fn partial_time_descriptor(present: &Present) -> Vec<u8> {
    let mut d = vec![0xC3, 0x0D, present.version];
    d.extend_from_slice(&present.start);
    d.extend_from_slice(&present.duration);
    // No offset from the time given, so the offset itself is zero and the
    // flag that would say to read it is clear.
    d.extend_from_slice(&[0x00, 0x00, 0x00]);
    // Reserved bits set, then three flags: whether to read the offset above,
    // whether the event's other descriptors follow in this loop, and whether
    // the time is already the broadcaster's local one. The offset is zero so
    // the first is clear; the descriptors do follow, so the second is set.
    d.push(0b1111_1000 | 0b010);
    d
}

/// Build the one table a partial transport stream carries.
///
/// Everything a player would otherwise read from four tables is here: which
/// service this is and what it is called, which programme, when it went out
/// and for how long, and what the broadcaster said about it. The bytes are
/// the recording's own wherever there were any -- only the frame around them
/// is written here.
fn build_sit(service: &Service, present: Option<&Present>, version: u8, peak_rate: u32) -> Vec<u8> {
    let mut transmission = partial_stream_descriptor(peak_rate);
    if let Some(d) = network_descriptor(service.original_network_id) {
        transmission.extend_from_slice(&d);
    }
    // Which button on a remote control the recording came off, which is the
    // only place the three digits a viewer knows a terrestrial channel by
    // can be worked back out of. A recorder's own disc carries it here; a
    // cut this program makes of that disc can then read it back. See
    // [`ts_information`].
    if let Some(d) = &service.ts_information {
        transmission.push(0xCD);
        transmission.push(d.len() as u8);
        transmission.extend_from_slice(d);
    }

    let mut described = Vec::new();
    if let Some(p) = present {
        described.extend_from_slice(&partial_time_descriptor(p));
    }
    // Already the one service (see `one_service_sdt`), so nothing to pick
    // between.
    if let Some(d) = service
        .sdt
        .as_deref()
        .and_then(|sec| service_descriptor(sec, 0))
    {
        described.extend_from_slice(d);
    }
    if let Some(p) = present {
        described.extend_from_slice(&p.descriptors);
    }

    let mut sec = vec![
        TABLE_SIT,
        0xF0, // syntax indicator and the reserved bits, then the length
        0x00,
        0xFF, // reserved
        0xFF,
        0xC0 | ((version & 0x1F) << 1) | 0x01, // current
        0x00,                                  // section number
        0x00,                                  // last section number
        0xF0 | ((transmission.len() >> 8) as u8 & 0x0F),
        transmission.len() as u8,
    ];
    sec.extend_from_slice(&transmission);

    // A section has a ceiling and a long programme description can reach it:
    // the extended event descriptors alone ran to a kilobyte on the recording
    // this was written against. What does not fit is dropped whole
    // descriptors at a time, from the end, rather than truncated -- the
    // service and the times come first for that reason.
    let room = SECTION_MAX - sec.len() - 4 - 4;
    let mut kept = 0usize;
    let mut i = 0;
    while i + 2 <= described.len() {
        let len = 2 + described[i + 1] as usize;
        if kept + len > room {
            break;
        }
        kept += len;
        i += len;
    }
    sec.extend_from_slice(&service.service_id.to_be_bytes());
    // Running status undefined: a recording is not on the air.
    sec.push(0x80 | ((kept >> 8) as u8 & 0x0F));
    sec.push(kept as u8);
    sec.extend_from_slice(&described[..kept]);
    finish_section(&mut sec);
    sec
}

/// Move a time and date table's clock on by `seconds`.
///
/// The table says what time it is, and the copy taken at a range's opening
/// would otherwise say so for the length of the range. Broadcast time is
/// carried as a modified Julian day and three bytes of binary-coded decimal,
/// so moving it is arithmetic on the day and the clock separately.
fn advance_time(section: &[u8], seconds: f64) -> Option<Vec<u8>> {
    // An offset table has its descriptor loop length and CRC after the
    // time; one too short for them would have the CRC written over the time.
    if section.first() == Some(&TABLE_TOT) && section.len() < 14 {
        return None;
    }
    let time = section.get(3..8)?;
    let mjd = ((time[0] as i64) << 8) | time[1] as i64;
    let bcd = |b: u8| (b >> 4) as i64 * 10 + (b & 0x0F) as i64;
    let of_day = bcd(time[2]) * 3600 + bcd(time[3]) * 60 + bcd(time[4]);
    // Backwards as well as forwards: a join whose master is not its first
    // clip opens on the master's first range, whose start the clock has not
    // reached yet, and a table read just after midnight would otherwise be
    // written with a negative number of seconds in its BCD.
    let total = of_day + seconds.round() as i64;
    let mjd = mjd + total.div_euclid(86_400);
    let total = total.rem_euclid(86_400);
    let to_bcd = |v: i64| ((v / 10) << 4) as u8 | (v % 10) as u8;
    let mut out = section.to_vec();
    out[3] = (mjd >> 8) as u8;
    out[4] = mjd as u8;
    out[5] = to_bcd(total / 3600);
    out[6] = to_bcd(total / 60 % 60);
    out[7] = to_bcd(total % 60);
    // Time and date carries no CRC; the offset table does, despite saying it
    // has no syntax to check, and it has to be recomputed over what changed.
    if section[0] == TABLE_TOT && out.len() >= 4 {
        let body = out.len() - 4;
        let crc = crc32(&out[..body]);
        out[body..].copy_from_slice(&crc.to_be_bytes());
    }
    Some(out)
}

/// Where the muxer actually put the map, and which PID carries the clock.
///
/// Asked of the finished file rather than assumed. The muxer is *told* both
/// -- the PMT PID the recording used, and a stream id per stream -- but it
/// declines a PMT PID that would collide with the run it numbers streams
/// from, and picks its own. Writing the rebuilt map onto the PID it was
/// asked to use would then leave the muxer's own map in place beside it, on
/// a PID this never wrote to, and the output would carry two.
///
/// And which service number and transport stream the muxer's list of
/// programmes gave it, which [`graft`] holds against the service its own
/// tables name; and how long after the first clock reference the first
/// picture is shown, in seconds, which is what puts the output's clock
/// references against the times the ranges begin at.
fn output_layout(path: &str) -> Result<(u16, u16, u16, u16, Option<f64>)> {
    let mut f = std::fs::File::open(path)?;
    let mut buf = vec![0u8; 4 << 20];
    let n = read_fully(&mut f, &mut buf)?;
    buf.truncate(n);
    let (base, stride) =
        framing(&buf).ok_or_else(|| anyhow!("{path} is not a transport stream"))?;

    let mut pat = SectionReader::default();
    let mut pmt = SectionReader::default();
    let mut pmt_pid = 0u16;
    let mut service_id = 0u16;
    let mut transport_stream_id = 0u16;
    let mut pcr_pid = 0u16;
    let mut first_pcr: Option<i64> = None;
    let mut first_shown: Option<i64> = None;
    let mut at = base;
    while at + PACKET <= buf.len() {
        let p = &buf[at..at + PACKET];
        at += stride;
        if p[0] != 0x47 {
            break;
        }
        match pid_of(p) {
            PID_PAT if pmt_pid == 0 => pat.feed(p, |sec| {
                if sec[0] != TABLE_PAT || sec.len() < 12 {
                    return;
                }
                transport_stream_id = u16::from_be_bytes([sec[3], sec[4]]);
                let mut i = 8;
                while i + 4 <= sec.len() - 4 {
                    let number = ((sec[i] as u16) << 8) | sec[i + 1] as u16;
                    if number != 0 {
                        service_id = number;
                        pmt_pid = (((sec[i + 2] & 0x1F) as u16) << 8) | sec[i + 3] as u16;
                        break;
                    }
                    i += 4;
                }
            }),
            pid if pid != 0 && pid == pmt_pid && pcr_pid == 0 => pmt.feed(p, |sec| {
                if sec[0] == TABLE_PMT && sec.len() >= 16 {
                    pcr_pid = (((sec[8] & 0x1F) as u16) << 8) | sec[9] as u16;
                }
            }),
            _ => {}
        }
        if first_shown.is_none() {
            first_shown = video_pts(p);
        }
        if pcr_pid != 0 && pid_of(p) == pcr_pid && first_pcr.is_none() {
            first_pcr = pcr_of(p);
        }
        if pmt_pid != 0 && pcr_pid != 0 && first_pcr.is_some() && first_shown.is_some() {
            break;
        }
    }
    let shown_after = first_pcr.zip(first_shown).map(|(pcr, shown)| {
        let d = (shown - pcr).rem_euclid(1 << 33);
        (if d >= 1 << 32 { d - (1 << 33) } else { d }) as f64 / 90_000.0
    });
    if pmt_pid == 0 {
        bail!("{path} carries no program association table");
    }
    Ok((pmt_pid, pcr_pid, service_id, transport_stream_id, shown_after))
}

/// How fast the finished cut runs at its fastest, in the 400 bit/s a partial
/// transport stream descriptor counts in.
///
/// Measured rather than assumed. The rate a mux comes out at is neither the
/// recording's nor a constant, and this is the one number in the table that
/// cannot be copied from anywhere -- the recording never described itself as
/// a partial stream, because it was not one.
///
/// The window is a second because that is the shortest span a rate is
/// meaningful over: measured tighter, one large picture reads as a burst the
/// file never sustains, and the descriptor would name a rate no device needs
/// to provide. `added` is what the tables written here will themselves take
/// up, since they are not in the file being measured yet.
///
/// This is a whole extra pass over the output, which is why it is only asked
/// for when a partial stream is being written.
fn peak_rate(path: &str, pcr_pid: u16, stride: usize, added: f64) -> Result<u32> {
    let mut src = BufReader::with_capacity(1 << 20, std::fs::File::open(path)?);
    let mut frame = vec![0u8; stride];
    let mut at: u64 = 0;
    let mut base: Option<i64> = None;
    let mut window: std::collections::VecDeque<(u64, f64)> = std::collections::VecDeque::new();
    let mut peak = 0f64;
    let mut last = 0f64;
    loop {
        match src.read_exact(&mut frame) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e).context("measuring the rate of the cut"),
        }
        // The rate the descriptor states is the transport stream's own, so
        // the arrival times a Blu-ray puts in front of the packets are not
        // counted into it: they are how the stream is stored, not how much
        // of it there is.
        at += PACKET as u64;
        let packet = &frame[stride - PACKET..];
        if pid_of(packet) != pcr_pid {
            continue;
        }
        let Some(pcr) = pcr_of(packet) else { continue };
        let start = *base.get_or_insert(pcr);
        let mut ticks = pcr - start;
        if ticks < 0 {
            ticks += 1 << 33;
        }
        let now = ticks as f64 / 90_000.0;
        last = now;
        window.push_back((at, now));
        while window.front().is_some_and(|&(_, t)| now - t > 1.0) {
            window.pop_front();
        }
        if let Some(&(from, t)) = window.front() {
            // Under half a second is not a window, it is two clocks close
            // together; the rate between them says nothing.
            if now - t >= 0.5 {
                peak = peak.max((at - from) as f64 * 8.0 / (now - t));
            }
        }
    }
    // A file too short to hold a window still has an average, and an average
    // is a truer floor for the peak than zero.
    if last > 0.0 {
        peak = peak.max(at as f64 * 8.0 / last);
    }
    Ok((((peak + added) / 400.0).ceil() as u64).min(0x3F_FFFF) as u32)
}

/// How a file this program has already written is framed.
///
/// A cut written as a `.ts` is packet after packet; one written for a
/// Blu-ray is the same packets with four bytes of arrival time in front of
/// each. A pass that puts tables into the second has to leave those four
/// bytes where they are and put four of its own in front of anything it
/// adds -- so everything below reads a *frame*, which is a packet and
/// whatever is in front of it.
fn framing_of(path: &str) -> Result<usize> {
    let mut f = std::fs::File::open(path)?;
    let mut buf = vec![0u8; M2TS_PACKET * 16];
    let n = read_fully(&mut f, &mut buf)?;
    buf.truncate(n);
    match framing(&buf) {
        // A `.ts` opens on a sync byte and a `.m2ts` four bytes past one.
        // Anything else is a file with something in front of the stream,
        // which is not something this program writes.
        Some((base, stride)) if base == stride - PACKET => Ok(stride),
        _ => bail!("{path} is not packet aligned; the cut was not written as a transport stream"),
    }
}

/// Put the recording's own tables back into a finished cut.
///
/// One pass, packet by packet. The map and the service description are
/// written over the muxer's, at the same cadence the muxer chose; event
/// information and the clock are inserted, since there is nothing in the
/// output to write over. Everything else is passed through untouched --
/// which is the point: the pictures and the sound this walks past are the
/// ones that were copied bit for bit, and they stay that way.
pub fn graft(output: &str, on: Option<&(dyn Fn(f64) + Sync)>, g: &Graft) -> Result<Stats> {
    if g.ranges.is_empty() {
        bail!("nothing to graft onto: no ranges");
    }
    let (out_pmt_pid, out_pcr_pid, out_service_id, out_transport_stream_id, out_shown_after) =
        output_layout(output)?;
    let pcr_pid = if out_pcr_pid > 0 {
        out_pcr_pid
    } else {
        g.pcr_pid
    };
    // 188 or 192: see [`framing_of`]. Everything below reads and writes a
    // frame, whose last 188 bytes are the packet and whose first `lead` are
    // the arrival time a Blu-ray keeps in front of it.
    let stride = framing_of(output)?;
    let lead = stride - PACKET;
    // Which of the two this is, and so whether the stream is to be numbered
    // the way a Blu-ray numbers one. The clock goes on a PID of its own
    // there; see [`BDAV_PCR_PID`].
    let bluray = lead > 0;
    let said_pcr_pid = if bluray { BDAV_PCR_PID } else { pcr_pid };
    // Beside the output rather than in a temporary directory: the two are
    // renamed into each other at the end, and a rename across filesystems is
    // a copy of the whole file.
    let temp = format!("{output}.si");
    let mut stats = Stats::default();
    // How far through, for a caller that is showing somebody a bar. This is a
    // second pass over a file that has just been written -- the cut says it
    // is finished and then this reads all of it and writes all of it again --
    // and until it said so, that was a window with nothing moving on it for
    // as long as the cut itself had taken.
    let whole = std::fs::metadata(output).map(|m| m.len().max(1)).unwrap_or(1);
    // The PIDs carried as bytes, less any this pass or the muxer already
    // writes something else on. A map is the recording's to say what it
    // likes in, and one that names a carousel on the PAT's PID, a table's,
    // or the PID a stream was renumbered onto would have the recording's
    // packets dealt in among the output's own on the same PID.
    let free = |pid: u16| {
        pid > PID_SIT
            && pid != 0x1FFF
            && pid != out_pmt_pid
            && pid != pcr_pid
            && !(bluray && pid == BDAV_PCR_PID)
            && !g.streams.iter().any(|s| s.pid == pid && s.was != pid)
    };
    let carry: Vec<u16> = g.carry.iter().copied().filter(|&pid| free(pid)).collect();
    // The same of every other recording's, judged by the PID each goes out
    // on here, and the PID it is read off there checked as the recording's
    // own are: nothing on a table's PID or on the null one.
    let fed: Vec<Vec<(u16, u16)>> = g
        .feeds
        .iter()
        .map(|f| {
            f.carry
                .iter()
                .copied()
                .filter(|&(from, to)| from > PID_SIT && from != 0x1FFF && free(to))
                .collect()
        })
        .collect();
    // What the carousel is read from, stretch by stretch, in the order they
    // are written: the master's own ranges with every other recording's
    // stretches in among them. With no other recording carrying anything
    // this is the master's ranges and nothing else, one for one, which is
    // what it was before a join carried more than the master's.
    #[derive(Clone, Copy)]
    enum Slot {
        Own(usize),
        Fed(usize),
    }
    let mut slots: Vec<(f64, Slot)> = Vec::with_capacity(g.ranges.len() + g.feeds.len());
    for i in 0..=g.ranges.len() {
        for (j, f) in g.feeds.iter().enumerate() {
            if f.after == i && !fed[j].is_empty() {
                slots.push((f.start, Slot::Fed(j)));
            }
        }
        if let Some(r) = g.ranges.get(i) {
            slots.push((r.start, Slot::Own(i)));
        }
    }
    let mut told = crate::Told::new();
    let mut read: u64 = 0;
    let outcome = (|| -> Result<()> {
        let mut src = BufReader::with_capacity(1 << 20, std::fs::File::open(output)?);
        // Made afresh and never opened through what is there, as the stamp
        // pass does ([`crate::bdav`]): a `.si` beside the output that is a
        // link to a file elsewhere would have had that file truncated and
        // filled with the cut, and then been renamed over the output.
        let _ = std::fs::remove_file(&temp);
        let mut dst = std::io::BufWriter::with_capacity(
            1 << 20,
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)?,
        );

        let components = Components::of(g);
        let pmt_section = build_pmt(g, said_pcr_pid, &components);
        // Written again rather than left alone only where the output is a
        // partial stream, which is the shape that has an entry the muxer
        // cannot write: programme nought, naming the PID the stream
        // describes itself on. See [`build_pat`].
        //
        // And wherever the muxer's list names the service by another number
        // than the map written below does. The muxer was told the number of
        // the programme libavformat put the pictures in, and the map, the
        // service description and the event are of the service
        // [`read_service`] matched to the pictures; two maps naming the same
        // pictures, and the two rules could pick different ones. A map whose
        // number the list does not have is a file a player cannot follow from
        // one to the other, so the list is written again with the one number
        // every other table here carries. Where the two agree -- every
        // recording measured -- the muxer's own list goes out untouched.
        let pat_section = if g.tables == Tables::Partial {
            Some(build_pat(
                g.service.transport_stream_id,
                g.service.service_id,
                out_pmt_pid,
                PID_SIT,
            ))
        } else if out_service_id != g.service.service_id {
            Some(build_pat(out_transport_stream_id, g.service.service_id, out_pmt_pid, 0))
        } else {
            None
        };
        let sdt_section = g.service.sdt.clone();
        // What the data broadcast will add to the file, measured off the
        // recording before any of it is added: the one table that states a
        // rate has to state it for a stream this pass has not finished
        // writing. Measured only where such a table is being written, since
        // it is a read of its own; see [`crate::carousel::rate`].
        //
        // A join's other recordings each send their own carousel at their
        // own rate, one at a time, so the peak is the busiest of them rather
        // than their sum.
        let data_rate = |g: &Graft| {
            let own = match (g.input, carry.is_empty()) {
                (Some(input), false) => crate::carousel::rate(
                    input,
                    &carry,
                    g.source_pcr_pid,
                    g.ranges.first().and_then(|r| r.source).map_or(0, |s| s.pos),
                ),
                _ => 0.0,
            };
            g.feeds
                .iter()
                .zip(&fed)
                .filter(|(_, pairs)| !pairs.is_empty())
                .fold(own, |most, (f, pairs)| {
                    let from: Vec<u16> = pairs.iter().map(|p| p.0).collect();
                    most.max(crate::carousel::rate(
                        f.input,
                        &from,
                        f.source_pcr_pid,
                        f.source.map_or(0, |s| s.pos),
                    ))
                })
        };
        // One selection information table per range, so a cut spanning two
        // programmes names each over its own stretch -- the same reason the
        // event information is read per range. A range whose table comes out
        // identical to the one before keeps its version number: a version
        // that changes when nothing has says a player should re-read a table
        // it already has.
        let sit = if g.tables == Tables::Partial {
            // Measured before the pass, against the file as the muxer left
            // it, plus what these tables and the data broadcast will add.
            // The largest a section can be, since which range holds the
            // largest table is not known before the rate they all carry is.
            let biggest = SECTION_MAX.div_ceil(PACKET - 5) as f64;
            let rate = peak_rate(
                output,
                pcr_pid,
                stride,
                biggest * PACKET as f64 * 8.0 / SIT_PERIOD + data_rate(g),
            )?;
            let mut sections: Vec<Vec<u8>> = Vec::with_capacity(g.ranges.len());
            let mut version = 0u8;
            for r in &g.ranges {
                let present = present_event(&r.snapshot, &components);
                let probe = build_sit(g.service, present.as_ref(), version, rate);
                if sections.last().is_some_and(|last| *last != probe) {
                    version = version.wrapping_add(1) & 0x1F;
                    sections.push(build_sit(g.service, present.as_ref(), version, rate));
                } else {
                    sections.push(probe);
                }
            }
            sections
        } else {
            Vec::new()
        };
        // Done once per range rather than at every injection: the same two
        // sections go out every couple of seconds for the length of the
        // range, and what has to come out of them does not change within it.
        let eit: Vec<Vec<Vec<u8>>> = g
            .ranges
            .iter()
            .map(|r| {
                r.snapshot
                    .eit
                    .iter()
                    .map(|sec| prune_events(sec, &components).unwrap_or_else(|| sec.clone()))
                    .collect()
            })
            .collect();
        let eit = versioned_by_range(eit);
        let mut cc: HashMap<u16, u8> = HashMap::new();
        let mut scratch: Vec<u8> = Vec::with_capacity(PACKET * 4);

        // The output's own clock, which is what an injected section is
        // placed against. It starts wherever the muxer started it.
        let mut first_pcr: Option<i64> = None;
        let mut now = 0.0f64;
        let mut next_eit = 0.0f64;
        let mut next_tot = 0.0f64;
        let mut next_sit = 0.0f64;
        // A partial stream's own table, in the packets it was cut into and
        // waiting to be dealt out one at a time. `sent` is how many of this
        // section have gone, and `began` is when the first of them did; see
        // [`SIT_PERIOD`].
        let mut pending: std::collections::VecDeque<Vec<u8>> = std::collections::VecDeque::new();
        let mut sent = 0usize;
        let mut began = 0.0f64;
        // Which range the clock is inside, so a cut spanning two programmes
        // describes each of them over its own stretch.
        let mut range = 0usize;
        // The recording's own data broadcast, read alongside the cut and
        // dealt back into it: one reader per kept range, opened as the clock
        // reaches that range. See [`crate::carousel`].
        // And the programme guide, read by the same reader so the recording
        // is read once for both: its sections share PID 0x12 with the
        // present-and-following this pass writes itself, so they are put
        // back together here and written whole. Only where the broadcast's
        // own tables are going in -- a partial stream has no guide, and a
        // recording with no tables of its own has none to give.
        //
        // Which is judged by whether present-and-following was found
        // anywhere: a map alone is not a broadcast's tables. A Blu-ray's
        // clip, a disc a recorder wrote, a stream some other tool made --
        // each has a map and no event information at all, and reading for a
        // guide in one reads every kept byte of it a second time, a whole
        // film of it, and finds nothing. Nor into Blu-ray's own framing,
        // asked for broadcast tables or not: a disc's stream has nowhere for
        // a guide any more than for the carousel (see
        // `cut::can_carry_data_broadcast`), and a recorder dubbing to disc
        // drops both.
        let guide = g.tables == Tables::Broadcast
            && !bluray
            && g.ranges.iter().any(|r| r.snapshot.heard_events());
        let reading_pids: Vec<u16> = carry.iter().copied().chain(guide.then_some(PID_EIT)).collect();
        // What a failed read loses, named as what was being read: a recording
        // with no carousel is only losing its guide.
        let own_what = match (carry.is_empty(), guide) {
            (false, true) => "the data broadcast and the programme guide",
            (false, false) => "the data broadcast",
            _ => "the programme guide",
        };
        let mut reading_what = own_what;
        let own_reads = g.input.is_some() && !reading_pids.is_empty();
        let carrying = own_reads || fed.iter().any(|pairs| !pairs.is_empty());
        let mut carousel: Option<crate::carousel::Reader> = None;
        let mut guide_sections = SectionReader::default();
        let mut guide_found: Vec<Vec<u8>> = Vec::new();
        // Which stretch the reader in hand was opened for (see `slots`), and
        // where its packets go out: on the PIDs they came on, or -- off
        // another recording -- on the PIDs the master's map names for them.
        // Nothing is open to begin with, and the first packet written opens
        // the first one.
        let mut reading = usize::MAX;
        let mut slot = 0usize;
        let mut onto: &[(u16, u16)] = &[];
        // Whether the map has gone out yet. A stream opens with the map and
        // not with a description of what the map is about -- both reference
        // discs do, and libavformat writes its service description first --
        // so nothing of the table below goes out in front of the first one.
        let mut opened = false;

        let mut frame = vec![0u8; stride];
        // A section this pass writes goes out behind the arrival time of the
        // packet it is standing in for, or of the one it is being inserted
        // in front of: a table arrives when the packet it displaces did.
        // Two packets sharing an arrival time is a burst, which is a thing a
        // recorder writes; an arrival time out of order is not.
        let put = |dst: &mut std::io::BufWriter<std::fs::File>,
                   at: &[u8],
                   packets: &[u8]|
         -> std::io::Result<()> {
            for one in packets.chunks(PACKET) {
                dst.write_all(at)?;
                dst.write_all(one)?;
            }
            Ok(())
        };
        loop {
            read += stride as u64;
            told.at(on, read as f64 / whole as f64);
            match src.read_exact(&mut frame) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Err(e) => return Err(e).context("reading the cut back"),
            }
            // Taken out of the frame rather than borrowed from it, because
            // the frame itself is written to further down: a packet whose
            // clock reference is moving onto a PID of its own loses those
            // six bytes before it goes out.
            let mut stamp = [0u8; 4];
            stamp[..lead].copy_from_slice(&frame[..lead]);
            let arrival = &stamp[..lead];
            let packet = &frame[lead..];
            if packet[0] != 0x47 {
                bail!(
                    "{output} is not packet aligned; the cut was not written as a transport stream"
                );
            }
            let pid = pid_of(packet);
            if pid == pcr_pid {
                if let Some(pcr) = pcr_of(packet) {
                    let base = *first_pcr.get_or_insert(pcr);
                    // The clock is 33 bits and wraps every 26.5 hours. A
                    // recording that long is not the case worth handling
                    // wrongly, so a step backwards is read as the wrap.
                    let mut ticks = pcr - base;
                    if ticks < 0 {
                        ticks += 1 << 33;
                    }
                    now = ticks as f64 / 90_000.0;
                }
            }
            while range + 1 < g.ranges.len() && now >= g.ranges[range + 1].start {
                range += 1;
                // Each range opens with what was on where it came from,
                // rather than waiting out the interval.
                next_eit = now;
                next_tot = now;
                // And the table it describes itself with, which is a
                // different table now. What is left of the one in flight
                // belongs to the range that has ended; a reader throws away
                // a section the next one interrupts, which is what this is.
                pending.clear();
                next_sit = now;
            }
            while slot + 1 < slots.len() && now >= slots[slot + 1].0 {
                slot += 1;
            }

            match pid {
                PID_PAT if pat_section.is_some() => {
                    let c = cc.entry(PID_PAT).or_default();
                    scratch.clear();
                    packetize(PID_PAT, pat_section.as_ref().unwrap(), c, &mut scratch);
                    put(&mut dst, arrival, &scratch)?;
                    stats.pat += 1;
                    continue;
                }
                p if p == out_pmt_pid => {
                    let c = cc.entry(p).or_default();
                    scratch.clear();
                    packetize(p, &pmt_section, c, &mut scratch);
                    put(&mut dst, arrival, &scratch)?;
                    stats.pmt += 1;
                    opened = true;
                    continue;
                }
                // A partial stream carries its own table instead of the four
                // it replaces, and the muxer's service description is one of
                // them. Dropping it outright is what leaves PID 0x11 out of
                // the output altogether; the table that stands in its place
                // is written on a clock of its own, below.
                PID_SDT if g.tables == Tables::Partial => continue,
                PID_SDT if sdt_section.is_some() => {
                    let c = cc.entry(PID_SDT).or_default();
                    scratch.clear();
                    packetize(PID_SDT, sdt_section.as_ref().unwrap(), c, &mut scratch);
                    put(&mut dst, arrival, &scratch)?;
                    stats.sdt += 1;
                    continue;
                }
                _ => {}
            }

            // The clock onto the PID a Blu-ray keeps it on. libavformat puts
            // it in the adaptation field of the pictures, which is where a
            // broadcast carries it; both reference discs give it 0x1001 to
            // itself, and the clip index of each says so. The reference
            // itself does not change -- it comes out of one packet and goes
            // into another arriving at the same moment -- and the picture it
            // was riding in keeps every byte of its payload, in the same
            // place. See [`take_pcr`].
            if bluray && pid == pcr_pid {
                if let Some(pcr) = take_pcr(&mut frame[lead..]) {
                    dst.write_all(arrival)?;
                    dst.write_all(&pcr_packet(BDAV_PCR_PID, &pcr))?;
                    stats.pcr += 1;
                }
            }
            dst.write_all(&frame)?;

            // The data broadcast, one packet at a time. A packet per packet
            // written is far more than the rate it arrived at -- the busiest
            // carousel in the sample is a fifth of a multiplex, and this is
            // room for a half -- so the stream comes out spread the way it
            // went in rather than in a burst at every clock reference, which
            // is what taking everything due at once would do.
            if carrying {
                if reading != slot {
                    reading = slot;
                    // A section begun at the far end of the range before is
                    // of material that was not kept.
                    guide_sections = SectionReader::default();
                    let from: Vec<u16>;
                    let opening = match slots.get(slot).map(|s| s.1) {
                        Some(Slot::Own(i)) if own_reads => {
                            onto = &[];
                            reading_what = own_what;
                            g.input.zip(g.ranges[i].source).map(|(input, span)| {
                                (input, &reading_pids[..], g.source_pcr_pid, span, g.ranges[i].start)
                            })
                        }
                        Some(Slot::Fed(j)) => {
                            onto = &fed[j];
                            reading_what = "the data broadcast";
                            from = fed[j].iter().map(|p| p.0).collect();
                            let f = &g.feeds[j];
                            f.source
                                .map(|span| (f.input, &from[..], f.source_pcr_pid, span, f.start))
                        }
                        _ => None,
                    };
                    carousel = match opening {
                        Some((input, pids, clock_pid, span, start)) => crate::carousel::Reader::open(
                            input,
                            pids,
                            clock_pid,
                            span,
                            start,
                        )
                        // A cut that came out right is not worth failing over
                        // a stream nothing but a receiver reads. Say what was
                        // lost and carry on writing the file.
                        .map_err(|e| {
                            crate::say!("note: {reading_what} could not be read back: {e}");
                        })
                        .ok(),
                        _ => None,
                    };
                }
                // A read that fails part way -- a share that drops the
                // recording under it -- ends the carrying and not the pass,
                // for the reason the open above says.
                //
                // A packet of the guide does not use up the turn: most of
                // them are other services' and write nothing, and a data
                // broadcast packet kept waiting behind them would come out
                // later than it did before the guide was read at all -- and,
                // at the end of a range, not at all. So the guide is read
                // through to the next data broadcast packet due, and that
                // one packet goes out as it always did.
                loop {
                    let due = match carousel.as_mut().map(|reader| reader.due(now)) {
                        Some(Ok(one)) => one,
                        Some(Err(e)) => {
                            crate::say!("note: {reading_what} could not be read back: {e}");
                            carousel = None;
                            None
                        }
                        None => None,
                    };
                    let Some(mut one) = due else { break };
                    // A packet of the guide is not written as it came: it
                    // shares a PID with sections this pass writes, and a
                    // section of somebody else's guide may be half of it.
                    // What goes out is each whole section of this service's,
                    // when its last packet is due.
                    if pid_of(&one) == PID_EIT {
                        guide_found.clear();
                        let sid = g.service.service_id;
                        guide_sections.feed(&one, |sec| {
                            if is_own_schedule(sec, sid) {
                                guide_found.push(sec.to_vec());
                            }
                        });
                        if !guide_found.is_empty() {
                            let c = cc.entry(PID_EIT).or_default();
                            scratch.clear();
                            for sec in &guide_found {
                                packetize(PID_EIT, sec, c, &mut scratch);
                            }
                            put(&mut dst, arrival, &scratch)?;
                            stats.schedule += guide_found.len();
                        }
                        continue;
                    }
                    // Renumbered because the stream is no longer
                    // continuous: what fell between two kept ranges was
                    // not written, and a receiver reads a gap in the
                    // count as packets it missed. The counter advances
                    // for a packet *with a payload*; one without repeats
                    // the number the packet before it carried, which is
                    // what the standard says and what a receiver checks.
                    //
                    // Off another recording, onto the PID the output's map
                    // names it on first, so that the count is the count of
                    // that PID: one carousel giving way to another on the
                    // same component is one stream to a receiver.
                    if let Some(&(_, to)) = onto.iter().find(|p| p.0 == pid_of(&one)) {
                        one[1] = (one[1] & 0xE0) | ((to >> 8) as u8 & 0x1F);
                        one[2] = to as u8;
                    }
                    let c = cc.entry(pid_of(&one)).or_default();
                    if one[3] & 0x10 != 0 {
                        one[3] = (one[3] & 0xF0) | (*c & 0x0F);
                        *c = c.wrapping_add(1) & 0x0F;
                    } else {
                        one[3] = (one[3] & 0xF0) | (c.wrapping_sub(1) & 0x0F);
                    }
                    put(&mut dst, arrival, &one)?;
                    stats.data += 1;
                    break;
                }
            }

            // A partial stream has said everything it has to say in the one
            // table; the tables below are the ones it exists instead of. It
            // is written here rather than over a slot the muxer chose,
            // because when it goes out is a thing a disc has an answer to and
            // libavformat has not: a section a second, dealt out a packet at
            // a time across that second. See [`SIT_PERIOD`].
            if g.tables == Tables::Partial {
                // Nothing in front of the first map: a stream opens with what
                // its tables are about, not with a description of them.
                if !opened {
                    continue;
                }
                if pending.is_empty() && now >= next_sit {
                    // Cut up against a counter of its own, because the one
                    // the PID is really on only advances as a packet *goes
                    // out*. A section abandoned half sent -- which is what a
                    // programme boundary does to the one in flight -- would
                    // otherwise take the numbers of its unsent packets with
                    // it and leave a hole in the count.
                    let mut spare = 0u8;
                    scratch.clear();
                    packetize(PID_SIT, &sit[range], &mut spare, &mut scratch);
                    pending = scratch.chunks(PACKET).map(<[u8]>::to_vec).collect();
                    sent = 0;
                    began = now;
                    next_sit = now + SIT_PERIOD;
                    stats.sit += 1;
                }
                // The nth packet of a section of m is due a nth of the way
                // through the interval, so the last of them goes out just
                // before the next section starts.
                let whole = (sent + pending.len()) as f64;
                if !pending.is_empty() && now >= began + SIT_PERIOD * sent as f64 / whole {
                    let mut one = pending.pop_front().expect("just checked it was not empty");
                    let c = cc.entry(PID_SIT).or_default();
                    one[3] = (one[3] & 0xF0) | (*c & 0x0F);
                    *c = c.wrapping_add(1) & 0x0F;
                    put(&mut dst, arrival, &one)?;
                    sent += 1;
                }
                continue;
            }
            // Only the map is being corrected: the muxer's own tables name
            // a stream of its own numbering, and the recording's event and
            // clock written beside them would describe a different one.
            if g.tables == Tables::Muxer {
                continue;
            }
            let snap = &g.ranges[range].snapshot;
            if now >= next_eit && !eit[range].is_empty() {
                next_eit = now + EIT_PERIOD;
                let c = cc.entry(PID_EIT).or_default();
                scratch.clear();
                for sec in &eit[range] {
                    packetize(PID_EIT, sec, c, &mut scratch);
                }
                put(&mut dst, arrival, &scratch)?;
                stats.eit += 1;
            }
            if now >= next_tot {
                if let Some(sec) = snap.tot.as_ref().or(snap.tdt.as_ref()) {
                    next_tot = now + TOT_PERIOD;
                    // How far the clock has run since the range's first
                    // picture was shown. Both ends are put on the pictures:
                    // here, by how long after the clock reference the
                    // output's first picture is shown; there, by how long
                    // after the access point the range opens on the section
                    // arrived, less how far past that point the range
                    // begins. See [`Snapshot::clock_after`]. Where either is
                    // not known, from where the range opens as before.
                    let skip = g.ranges[range].source.map_or(0.0, |s| s.skip);
                    let elapsed = match (snap.clock_after, out_shown_after) {
                        (Some(after), Some(shown)) => {
                            now - shown - g.ranges[range].start + skip - after
                        }
                        _ => now - g.ranges[range].start,
                    };
                    if let Some(moved) = advance_time(sec, elapsed) {
                        let c = cc.entry(PID_TDT).or_default();
                        scratch.clear();
                        packetize(PID_TDT, &moved, c, &mut scratch);
                        put(&mut dst, arrival, &scratch)?;
                        stats.tot += 1;
                    }
                }
            }
        }
        dst.flush()?;
        Ok(())
    })();
    // A half-written copy is worse than none: it is the size of the cut and
    // it looks like one. The cut itself is untouched either way -- this pass
    // only ever reads it.
    if let Err(e) = outcome {
        let _ = std::fs::remove_file(&temp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&temp, output) {
        let _ = std::fs::remove_file(&temp);
        return Err(anyhow::Error::new(e).context(format!("replacing {output}")));
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_coding_leaves_out_the_carousel_info() {
        let es = |fd: &[u8]| ElementaryStream {
            pid: 0x140,
            stream_type: 0x0D,
            descriptors: [&[0x52, 1, 0x40][..], &[0xFD, fd.len() as u8], fd].concat(),
        };
        // An entry with the BML version, one with the default version, and
        // a component that is no entry: what follows is carousel info.
        let v1 = es(&[0, 7, 0x33, 0x3F, 0, 1, 0, 0, 0xFF, 0xFF]);
        assert_eq!(v1.data_coding(), Some(&[0, 7, 0x33, 0x3F, 0, 1, 0, 0][..]));
        let dflt = es(&[0, 7, 0x33, 0x5F, 0xFF, 0xBF]);
        assert_eq!(dflt.data_coding(), Some(&[0, 7, 0x33, 0x5F][..]));
        let sub = es(&[0, 0x0C, 0x1F, 0xFF, 0xBF]);
        let sub_short = es(&[0, 0x0C, 0x1F, 0xFF]);
        assert_eq!(sub.data_coding(), sub_short.data_coding());
        // Another network's profile is another coding.
        let cs = es(&[0, 0x0B, 0x33, 0x3F, 0, 2, 0, 0, 0xFF, 0xFF]);
        assert_ne!(cs.data_coding(), v1.data_coding());
        // A coding of unknown layout is compared whole; none is none.
        let other = es(&[0, 0x20, 1, 2, 3]);
        assert_eq!(other.data_coding(), Some(&[0, 0x20, 1, 2, 3][..]));
        let bare = ElementaryStream {
            pid: 0x140,
            stream_type: 0x0D,
            descriptors: vec![0x52, 1, 0x40],
        };
        assert_eq!(bare.data_coding(), None);
    }

    /// Every section `drain` hands over out of these bytes.
    fn drained(bytes: &[u8]) -> Vec<Vec<u8>> {
        let mut r = SectionReader { buf: bytes.to_vec(), filling: true, ..Default::default() };
        let mut out = Vec::new();
        r.drain(&mut |sec: &[u8]| out.push(sec.to_vec()));
        out
    }

    /// A piece of over 64 KB unread behind a range's first packets.
    #[test]
    fn a_boundary_is_found_behind_a_long_bad_read() {
        for (stride, lead) in [(PACKET, 0usize), (M2TS_PACKET, 4)] {
            let mut buf = Vec::new();
            for _ in 0..1500 {
                let mut frame = vec![0u8; stride];
                frame[lead] = 0x47;
                buf.extend_from_slice(&frame);
            }
            let bad = 1300 * stride;
            buf[3 * stride..bad].fill(0);
            assert_eq!(boundary(&buf), None);
            assert_eq!(boundary_in(&buf), Some((bad + lead, stride)));
        }
    }

    /// Nor behind damage: found again off the grid it was on, a run of 0x47
    /// in the arrival stamps is not the packets.
    #[test]
    fn a_boundary_behind_damage_is_not_the_arrival_stamp() {
        for stamp in [0usize, 1] {
            let mut buf = vec![0u8; 5000];
            for _ in 0..40 {
                let mut frame = [0u8; M2TS_PACKET];
                frame[stamp] = 0x47;
                frame[4] = 0x47;
                buf.extend_from_slice(&frame);
            }
            assert_eq!(sync_on(&buf, M2TS_PACKET), Some(5004), "{stamp}");
        }
    }

    /// A packet in the middle of a section sent twice, as the standard lets
    /// any be, leaves the section whole.
    #[test]
    fn a_packet_sent_twice_does_not_spoil_its_section() {
        let len = 400usize;
        let mut sec = vec![0x4E, 0xB0 | ((len - 3) >> 8) as u8, (len - 3) as u8];
        sec.extend((3..len - 4).map(|i| i as u8));
        let crc = crc32(&sec);
        sec.extend_from_slice(&crc.to_be_bytes());
        let mut body = vec![0u8];
        body.extend_from_slice(&sec);
        let mut reader = SectionReader::default();
        let mut got = Vec::new();
        for (k, part) in body.chunks(PACKET - 4).enumerate() {
            let mut p = [0xFFu8; PACKET];
            p[..4].copy_from_slice(&[0x47, if k == 0 { 0x40 } else { 0 }, 0x12, 0x10 | k as u8]);
            p[4..4 + part.len()].copy_from_slice(part);
            reader.feed(&p, |s| got.push(s.to_vec()));
            reader.feed(&p, |s| got.push(s.to_vec()));
        }
        assert_eq!(got, [sec]);
    }

    #[test]
    fn a_clip_header_reading_0x47_is_not_taken_for_the_sync_byte() {
        let mut buf = vec![0u8; M2TS_PACKET * 8];
        for p in buf.chunks_mut(M2TS_PACKET) {
            p[0] = 0x47; // copy permission 01, clock top bits 000111
            p[4] = 0x47;
        }
        assert_eq!(framing(&buf), Some((4, M2TS_PACKET)));
        for p in buf.chunks_mut(M2TS_PACKET) {
            p[0] = 0x00;
        }
        assert_eq!(framing(&buf), Some((4, M2TS_PACKET)));
        let ts: Vec<u8> = (0..PACKET * 8).map(|i| if i % PACKET == 0 { 0x47 } else { 0 }).collect();
        assert_eq!(framing(&ts), Some((0, PACKET)));
        // Behind a bad read of the first packets, which holds no run.
        let mut torn = ts.repeat(8);
        torn[PACKET..PACKET + 4096].fill(0);
        assert_eq!((framing(&torn), boundary(&torn)), (None, Some((23 * PACKET, PACKET))));
        assert_eq!(boundary(&vec![0u8; 1 << 18]), None);
        // The clock's second byte reading 0x47 for the first several
        // packets, and then moving on as a clock does.
        let mut buf = vec![0u8; M2TS_PACKET * 80];
        for (i, p) in buf.chunks_mut(M2TS_PACKET).enumerate() {
            p[1] = if i < 20 { 0x47 } else { 0x48 };
            p[4] = 0x47;
        }
        assert_eq!(framing(&buf), Some((4, M2TS_PACKET)));
        // Every packet of one stream, numbered 0x0147: its PID's low byte
        // runs as long as the sync bytes do, two bytes after them.
        let mut buf = vec![0u8; M2TS_PACKET * 80];
        for p in buf.chunks_mut(M2TS_PACKET) {
            p[4] = 0x47;
            p[5] = 0x41;
            p[6] = 0x47;
        }
        assert_eq!(framing(&buf), Some((4, M2TS_PACKET)));
    }

    #[test]
    fn a_map_is_held_to_its_crc_whatever_its_syntax_bit_says() {
        let mut sec = vec![TABLE_PMT, 0xB0, 0x00, 0x00, 0x01, 0xC1, 0x00, 0x00, 0xE1, 0x00, 0xF0, 0x00];
        finish_section(&mut sec);
        assert_eq!(drained(&sec).len(), 1, "a whole map goes through");
        // One bit flipped, and a stream type damaged behind it.
        let mut bad = sec.clone();
        bad[1] &= 0x7F;
        bad[9] ^= 0x10;
        assert!(drained(&bad).is_empty(), "the bit does not excuse the map its CRC");
    }

    #[test]
    fn the_offset_table_is_checked_and_the_clock_is_not() {
        // TOT: syntax bit clear, a CRC all the same.
        let mut tot = vec![TABLE_TOT, 0x70, 0x00, 0xEE, 0x48, 0x12, 0x00, 0x00, 0xF0, 0x00];
        finish_section(&mut tot);
        assert_eq!(drained(&tot).len(), 1);
        let mut bad = tot.clone();
        bad[5] ^= 0x01;
        assert!(drained(&bad).is_empty(), "a damaged offset table is not re-signed");
        // TDT: no CRC at all, and taken as it is.
        let tdt = vec![0x70, 0x70, 0x05, 0xEE, 0x48, 0x12, 0x00, 0x00];
        assert_eq!(drained(&tdt).len(), 1);
    }

    /// A program association table naming one service.
    fn pat(service: u16, map_pid: u16) -> Vec<u8> {
        let mut sec = vec![
            TABLE_PAT,
            0xB0,
            0x00,
            0x00,
            0x01,
            0xC1,
            0x00,
            0x00,
            (service >> 8) as u8,
            service as u8,
            0xE0 | ((map_pid >> 8) as u8 & 0x1F),
            map_pid as u8,
        ];
        finish_section(&mut sec);
        sec
    }

    /// A program map table naming `pids`, at version `version`.
    fn pmt(service: u16, version: u8, pids: &[u16]) -> Vec<u8> {
        let mut sec = vec![
            TABLE_PMT,
            0xB0,
            0x00,
            (service >> 8) as u8,
            service as u8,
            0xC1 | (version << 1),
            0x00,
            0x00,
            0xE0 | ((pids[0] >> 8) as u8 & 0x1F),
            pids[0] as u8,
            0xF0,
            0x00,
        ];
        for &pid in pids {
            sec.extend_from_slice(&[
                0x02,
                0xE0 | ((pid >> 8) as u8 & 0x1F),
                pid as u8,
                0xF0,
                0x00,
            ]);
        }
        finish_section(&mut sec);
        sec
    }

    /// A recording whose map gains a stream part way through, which is what
    /// a station does when the programme it is about to show has captions.
    fn a_recording_whose_map_changes(name: &str) -> std::path::PathBuf {
        let (video, caption) = (0x200u16, 0x300u16);
        let mut out = Vec::new();
        let mut cc = 0u8;
        packetize(PID_PAT, &pat(1, 0x100), &mut cc, &mut out);
        let mut before = 0u8;
        for _ in 0..4 {
            packetize(0x100, &pmt(1, 5, &[video]), &mut before, &mut out);
        }
        let mut after = 0u8;
        for _ in 0..4 {
            packetize(0x100, &pmt(1, 6, &[video, caption]), &mut after, &mut out);
        }
        let at = std::env::temp_dir().join(name);
        std::fs::write(&at, &out).expect("write the sample");
        at
    }

    #[test]
    fn follows_a_map_that_gains_a_stream() {
        let at = a_recording_whose_map_changes("smartcut-map-change.ts");
        let input = crate::input::Input::plain(&at.to_string_lossy());

        // Asked for the caption stream, the reading goes past the map that
        // does not name it.
        let asked = read_service(&input, 0x200, &[0x200, 0x300]).expect("a map");
        assert!(
            asked.stream(0x300).is_some(),
            "the later map should have been taken"
        );

        // Asked for nothing in particular, the first map still answers: a
        // caller with nothing to look for pays for no extra reading.
        let plain = read_service(&input, 0x200, &[]).expect("a map");
        assert_eq!(plain.streams.len(), 1);

        let _ = std::fs::remove_file(&at);
    }

    /// A multiplex whose service description runs to two sections, and whose
    /// recording opens on the one that does not describe this service.
    #[test]
    fn the_service_is_found_in_whichever_section_holds_it() {
        let section = |number: u8, id: u16| {
            let mut sec = vec![
                TABLE_SDT_ACTUAL,
                0xF0,
                0x00,
                0x00,
                0x01,
                0xC1,
                number,
                0x01, // two sections
                0x00,
                0x04,
                0xFF,
            ];
            sec.extend_from_slice(&id.to_be_bytes());
            sec.extend_from_slice(&[0xFC, 0x80, 0x03, 0x48, 0x01, 0x01]);
            finish_section(&mut sec);
            sec
        };
        let mut out = Vec::new();
        let (mut a, mut b, mut c) = (0u8, 0u8, 0u8);
        packetize(PID_PAT, &pat(1, 0x100), &mut a, &mut out);
        // Enough packets for the framing to be settled by.
        for _ in 0..4 {
            packetize(0x100, &pmt(1, 0, &[0x200]), &mut b, &mut out);
        }
        packetize(PID_SDT, &section(1, 2), &mut c, &mut out);
        packetize(PID_SDT, &section(0, 1), &mut c, &mut out);
        let at = std::env::temp_dir().join("smartcut-sdt-sections.ts");
        std::fs::write(&at, &out).expect("write the sample");
        let input = crate::input::Input::plain(&at.to_string_lossy());

        let service = read_service(&input, 0x200, &[0x200]).expect("a map");
        let sdt = service.sdt.expect("the service's own entry");
        // Written back as the whole of a table of one section.
        assert_eq!((sdt[6], sdt[7]), (0, 0));
        assert_eq!(service.original_network_id, 0x0004);
        let _ = std::fs::remove_file(&at);
    }

    /// A service description whose version changes after the recording has
    /// taken one section of the old one: the new version is what is read,
    /// rather than the old section alone and the new ones turned away.
    #[test]
    fn a_service_description_that_changes_is_read_as_it_now_is() {
        let section = |version: u8, number: u8, last: u8, id: u16| {
            let mut sec = vec![
                TABLE_SDT_ACTUAL,
                0xF0,
                0x00,
                0x00,
                0x01,
                0xC1 | (version << 1),
                number,
                last,
                0x00,
                0x04,
                0xFF,
            ];
            sec.extend_from_slice(&id.to_be_bytes());
            sec.extend_from_slice(&[0xFC, 0x80, 0x03, 0x48, 0x01, 0x01]);
            finish_section(&mut sec);
            sec
        };
        let mut out = Vec::new();
        let (mut a, mut b, mut c) = (0u8, 0u8, 0u8);
        packetize(PID_PAT, &pat(1, 0x100), &mut a, &mut out);
        for _ in 0..4 {
            packetize(0x100, &pmt(1, 0, &[0x200]), &mut b, &mut out);
        }
        // The last of two sections of version 0, about somebody else.
        packetize(PID_SDT, &section(0, 1, 1, 2), &mut c, &mut out);
        // And then version 1, one section, with this service in it.
        packetize(PID_SDT, &section(1, 0, 0, 1), &mut c, &mut out);
        let at = std::env::temp_dir().join("smartcut-sdt-version.ts");
        std::fs::write(&at, &out).expect("write the sample");
        let input = crate::input::Input::plain(&at.to_string_lossy());

        let service = read_service(&input, 0x200, &[0x200]).expect("a map");
        assert!(service.sdt.is_some());
        assert_eq!(service.original_network_id, 0x0004);
        let _ = std::fs::remove_file(&at);
    }

    /// A program map naming sound on `pids`, each with the component tag
    /// beside it that ARIB names a stream by: 0x10 the main sound, 0x11 the
    /// second.
    fn pmt_with_sound(service: u16, version: u8, video: u16, pids: &[u16]) -> Vec<u8> {
        let mut sec = vec![
            TABLE_PMT,
            0xB0,
            0x00,
            (service >> 8) as u8,
            service as u8,
            0xC1 | (version << 1),
            0x00,
            0x00,
            0xE0 | ((video >> 8) as u8 & 0x1F),
            video as u8,
            0xF0,
            0x00,
        ];
        sec.extend_from_slice(&[0x02, 0xE0 | ((video >> 8) as u8 & 0x1F), video as u8, 0xF0, 0x00]);
        for (n, &pid) in pids.iter().enumerate() {
            sec.extend_from_slice(&[
                0x0F,
                0xE0 | ((pid >> 8) as u8 & 0x1F),
                pid as u8,
                0xF0,
                0x03,
                0x52,
                0x01,
                0x10 + n as u8,
            ]);
        }
        finish_section(&mut sec);
        sec
    }

    /// One audio component descriptor: stereo, in `language`, named by four
    /// bytes of ARIB text.
    fn audio_component(tag: u8, main: bool, language: &[u8; 3], name: &[u8]) -> Vec<u8> {
        let mut d = vec![
            0xC4,
            0x00,
            0xF2,
            0x03,
            tag,
            0x0F,
            0xFF,
            if main { 0x6F } else { 0x2F },
        ];
        d.extend_from_slice(language);
        d.extend_from_slice(name);
        d[1] = (d.len() - 2) as u8;
        d
    }

    /// A present-and-following section describing one event whose sound is
    /// `components`.
    fn eit_pf(service: u16, section: u8, components: &[Vec<u8>]) -> Vec<u8> {
        let loop_bytes: Vec<u8> = components.concat();
        let mut sec = vec![
            TABLE_EIT_PF_ACTUAL,
            0xB0,
            0x00,
            (service >> 8) as u8,
            service as u8,
            0xC1,
            section,
            0x01,
            0x00,
            0x00,
            0x7F,
            0xE0,
            0x00,
            0x00,
        ];
        // The event: two bytes of id, five of start time, three of duration,
        // then the running status and the length of what follows.
        sec.extend_from_slice(&[0x00, 0x01, 0xE5, 0x09, 0x19, 0x00, 0x00, 0x00, 0x30, 0x00]);
        sec.extend_from_slice(&[
            0x80 | ((loop_bytes.len() >> 8) as u8 & 0x0F),
            loop_bytes.len() as u8,
        ]);
        sec.extend_from_slice(&loop_bytes);
        finish_section(&mut sec);
        sec
    }

    /// 日本語 and 英語, as ARIB writes them: two bytes a character, in the
    /// kanji set a broadcast's tables open in.
    const JAPANESE: [u8; 6] = [0x46, 0x7C, 0x4B, 0x5C, 0x38, 0x6C];
    const ENGLISH: [u8; 4] = [0x31, 0x51, 0x38, 0x6C];

    #[test]
    fn reads_what_a_broadcast_says_about_its_sound() {
        let said = audio_components(
            &[
                audio_component(0x10, true, b"jpn", &JAPANESE),
                audio_component(0x11, false, b"eng", &ENGLISH),
            ]
            .concat(),
            crate::text::Written::Arib,
        );
        assert_eq!(said.len(), 2);
        assert_eq!(said[0].component_tag, 0x10);
        assert!(said[0].main, "the first track is the main sound");
        assert_eq!(said[0].language.as_deref(), Some("jpn"));
        assert_eq!(said[0].name.as_deref(), Some("日本語"));
        assert_eq!(said[0].arrangement, 0x03);
        assert_eq!(said[1].component_tag, 0x11);
        assert!(!said[1].main, "the second track is not");
        assert_eq!(said[1].language.as_deref(), Some("eng"));
        assert_eq!(said[1].name.as_deref(), Some("英語"));
    }

    /// A track that carries two languages at once puts a second language
    /// code where the name would otherwise start, and a reader that missed
    /// it would print three bytes of ISO 639 as the track's name.
    #[test]
    fn a_track_carrying_two_languages_is_named_past_the_second_of_them() {
        let mut d = audio_component(0x10, true, b"jpn", &JAPANESE);
        d.insert(11, b'g');
        d.insert(11, b'n');
        d.insert(11, b'e');
        d[1] = (d.len() - 2) as u8;
        d[7] |= 0x80;
        let said = audio_components(&d, crate::text::Written::Arib);
        assert_eq!(said.len(), 1);
        assert_eq!(said[0].language.as_deref(), Some("jpn"));
        assert_eq!(said[0].name.as_deref(), Some("日本語"));
    }

    /// A recording that begins during the programme before this one: its
    /// first map names one sound track, and the description on the air at
    /// that moment describes one. Neither is this recording's answer.
    #[test]
    fn finds_the_second_sound_track_and_what_the_broadcast_calls_it() {
        let (service, video) = (1u16, 0x200u16);
        let (main, second) = (0x110u16, 0x111u16);
        let mut out = Vec::new();
        let mut cc = 0u8;
        packetize(PID_PAT, &pat(service, 0x100), &mut cc, &mut out);
        let (mut before, mut early) = (0u8, 0u8);
        for _ in 0..4 {
            packetize(0x100, &pmt_with_sound(service, 5, video, &[main]), &mut before, &mut out);
            packetize(
                PID_EIT,
                &eit_pf(service, 0, &[audio_component(0x10, true, b"jpn", &JAPANESE)]),
                &mut early,
                &mut out,
            );
        }
        let (mut after, mut late) = (0u8, 0u8);
        for _ in 0..4 {
            packetize(
                0x100,
                &pmt_with_sound(service, 6, video, &[main, second]),
                &mut after,
                &mut out,
            );
            packetize(
                PID_EIT,
                &eit_pf(
                    service,
                    0,
                    &[
                        audio_component(0x10, true, b"jpn", &JAPANESE),
                        audio_component(0x11, false, b"eng", &ENGLISH),
                    ],
                ),
                &mut late,
                &mut out,
            );
        }
        let at = std::env::temp_dir().join("smartcut-two-languages.ts");
        std::fs::write(&at, &out).expect("write the sample");
        let input = crate::input::Input::plain(&at.to_string_lossy());

        // The map: asked for both tracks, the reading goes past the one that
        // names a single track.
        let map = stream_tags(&input, video, &[main, second]).expect("a map");
        assert_eq!(
            map.stream(second).and_then(ElementaryStream::component_tag),
            Some(0x11),
            "the later map names the second track"
        );

        // The description: the first one on the air names one track and is
        // passed over, because it is the programme before this one's.
        let said = sound_tracks(&input, service, &[0x10, 0x11]);
        assert_eq!(said.len(), 2, "the description naming both tracks is taken");
        assert_eq!(said[1].name.as_deref(), Some("英語"));

        // And a caller with nothing to look for reads the first map, as it
        // did before any of this.
        let plain = stream_tags(&input, video, &[]).expect("a map");
        assert!(plain.stream(second).is_none());

        let _ = std::fs::remove_file(&at);
    }

    /// The same section about another event: the id is the first two bytes
    /// of the event, and the checksum is taken again over the change.
    fn eit_pf_of(service: u16, section: u8, event: u16, components: &[Vec<u8>]) -> Vec<u8> {
        let mut sec = eit_pf(service, section, components);
        sec.truncate(sec.len() - 4);
        sec[14..16].copy_from_slice(&event.to_be_bytes());
        finish_section(&mut sec);
        sec
    }

    /// A recording whose programme is on the air from its first byte, and
    /// whose next programme -- a ball game, its stadium sound on the second
    /// track -- is described first. The commentary is this recording's; the
    /// stadium sound is not.
    #[test]
    fn the_programme_on_the_air_names_the_sound_not_the_one_after_it() {
        let (service, video) = (1u16, 0x200u16);
        let (main, second) = (0x110u16, 0x111u16);
        const COMMENTARY: [u8; 4] = [0x32, 0x72, 0x40, 0x62]; // 解説
        const STADIUM: [u8; 4] = [0x35, 0x65, 0x3E, 0x6C]; // 球場
        let mut out = Vec::new();
        let mut cc = 0u8;
        packetize(PID_PAT, &pat(service, 0x100), &mut cc, &mut out);
        let (mut map, mut eit) = (0u8, 0u8);
        let next = eit_pf_of(
            service,
            1,
            2,
            &[
                audio_component(0x10, true, b"jpn", &JAPANESE),
                audio_component(0x11, false, b"jpn", &STADIUM),
            ],
        );
        let this = eit_pf_of(
            service,
            0,
            1,
            &[
                audio_component(0x10, true, b"jpn", &JAPANESE),
                audio_component(0x11, false, b"jpn", &COMMENTARY),
            ],
        );
        for _ in 0..4 {
            packetize(0x100, &pmt_with_sound(service, 5, video, &[main, second]), &mut map, &mut out);
            packetize(PID_EIT, &next, &mut eit, &mut out);
        }
        for _ in 0..4 {
            packetize(PID_EIT, &this, &mut eit, &mut out);
            packetize(PID_EIT, &next, &mut eit, &mut out);
        }
        let at = std::env::temp_dir().join("smartcut-sound-on-the-air.ts");
        std::fs::write(&at, &out).expect("write the sample");
        let input = crate::input::Input::plain(&at.to_string_lossy());
        let said = sound_tracks(&input, service, &[0x10, 0x11]);
        let _ = std::fs::remove_file(&at);
        assert_eq!(said.len(), 2);
        assert_eq!(said[1].name.as_deref(), Some("解説"));
    }

    /// A recording that opens on the programme before its own. Where that
    /// programme describes fewer tracks than the map carries, the following
    /// description -- this recording's programme -- is the answer; and where
    /// the programme changes on the air inside the window, the one that came
    /// on is, whatever the one before it said.
    #[test]
    fn a_recording_that_opens_before_its_programme_names_its_own_sound() {
        let (service, video) = (1u16, 0x200u16);
        let (main, second) = (0x110u16, 0x111u16);
        const COMMENTARY: [u8; 4] = [0x32, 0x72, 0x40, 0x62]; // 解説
        let both = |name: &[u8]| {
            vec![audio_component(0x10, true, b"jpn", &JAPANESE), audio_component(0x11, false, b"eng", name)]
        };
        let sample = |sections: &[Vec<u8>], name: &str| {
            let mut out = Vec::new();
            let mut cc = 0u8;
            packetize(PID_PAT, &pat(service, 0x100), &mut cc, &mut out);
            let (mut map, mut eit) = (0u8, 0u8);
            for sec in sections {
                packetize(0x100, &pmt_with_sound(service, 5, video, &[main, second]), &mut map, &mut out);
                packetize(PID_EIT, sec, &mut eit, &mut out);
            }
            let at = std::env::temp_dir().join(name);
            std::fs::write(&at, &out).expect("write the sample");
            let input = crate::input::Input::plain(&at.to_string_lossy());
            let said = sound_tracks(&input, service, &[0x10, 0x11]);
            let _ = std::fs::remove_file(&at);
            said
        };

        // The programme before describes one track: passed over, and the
        // following description taken.
        let before = eit_pf_of(service, 0, 1, &[audio_component(0x10, true, b"jpn", &JAPANESE)]);
        let this = eit_pf_of(service, 1, 2, &both(&ENGLISH));
        let said = sample(&[before.clone(), this.clone(), before, this], "smartcut-sound-opens-early.ts");
        assert_eq!(said.len(), 2);
        assert_eq!(said[1].name.as_deref(), Some("英語"));

        // The programme before describes two tracks of its own, and this
        // one comes on the air inside the window.
        let before = eit_pf_of(service, 0, 1, &both(&COMMENTARY));
        let next = eit_pf_of(service, 1, 2, &both(&ENGLISH));
        let on = eit_pf_of(service, 0, 2, &both(&ENGLISH));
        let said = sample(&[before.clone(), next.clone(), before, next, on], "smartcut-sound-comes-on.ts");
        assert_eq!(said.len(), 2);
        assert_eq!(said[1].name.as_deref(), Some("英語"));
    }

    /// A cut whose sound was re-encoded, read back: its present event goes
    /// out with no audio component descriptor, and the following programme
    /// -- in another language -- is not what its tracks are.
    #[test]
    fn a_present_event_that_describes_no_sound_names_nothing() {
        let (service, video) = (1u16, 0x200u16);
        let (main, second) = (0x110u16, 0x111u16);
        let mut out = Vec::new();
        let mut cc = 0u8;
        packetize(PID_PAT, &pat(service, 0x100), &mut cc, &mut out);
        let (mut map, mut eit) = (0u8, 0u8);
        let this = eit_pf_of(service, 0, 1, &[]);
        let next = eit_pf_of(
            service,
            1,
            2,
            &[audio_component(0x10, true, b"eng", &ENGLISH), audio_component(0x11, false, b"eng", &ENGLISH)],
        );
        for _ in 0..4 {
            packetize(0x100, &pmt_with_sound(service, 5, video, &[main, second]), &mut map, &mut out);
            packetize(PID_EIT, &next, &mut eit, &mut out);
            packetize(PID_EIT, &this, &mut eit, &mut out);
        }
        let at = std::env::temp_dir().join("smartcut-sound-pruned.ts");
        std::fs::write(&at, &out).expect("write the sample");
        let input = crate::input::Input::plain(&at.to_string_lossy());
        let said = sound_tracks(&input, service, &[0x10, 0x11]);
        let _ = std::fs::remove_file(&at);
        assert!(said.is_empty(), "{said:?}");
    }

    /// An event-information section with no room in it for an event.
    ///
    /// Fourteen bytes of header and four of checksum leave ten, and a whole
    /// event needs twelve. Nothing broadcasts one -- but a section is only
    /// as trustworthy as the recording it was read out of, and the length of
    /// the description used to be read off the far side of the event, which
    /// took the program down with it.
    #[test]
    fn an_event_section_too_short_to_hold_an_event_is_left_alone() {
        let mut sec = vec![0u8; 24];
        sec[0] = TABLE_EIT_PF_ACTUAL;
        sec[1] = 0x80; // it has a checksum, and the length goes here
        sec[4] = 0x01; // service 1
        finish_section(&mut sec);
        assert_eq!(sec.len(), 28, "the section this is about is 28 bytes long");

        // Six copies, because the framing is only settled by a run of them.
        let mut out = Vec::new();
        let mut cc = 0u8;
        for _ in 0..6 {
            packetize(PID_EIT, &sec, &mut cc, &mut out);
        }
        let at = std::env::temp_dir().join("smartcut-short-eit.ts");
        std::fs::write(&at, &out).expect("write the sample");

        let input = crate::input::Input::plain(&at.to_string_lossy());
        // The whole of the assertion is that the read returns at all.
        let read = programme(&input, 0).expect("a reading");
        assert!(read.name.is_none(), "there is no event here to be named by");
        let _ = std::fs::remove_file(&at);
    }

    /// libavformat's name for a service nobody named is no channel: a `.ts`
    /// that `ffmpeg -c copy` wrote put `Service01` on a disc's list as the
    /// station. Any other provider's name is still read.
    #[test]
    fn the_muxers_service_name_names_no_channel() {
        let read = |provider: &[u8]| {
            let mut named = vec![0x01, provider.len() as u8];
            named.extend_from_slice(provider);
            named.push(9);
            named.extend_from_slice(b"Service01");
            let mut service = recording(None);
            (service.transport_stream_id, service.original_network_id, service.service_id) =
                (1, 0xFF01, 1);
            let sdt = sdt_naming(&service, &named);
            let mut out = Vec::new();
            let (mut a, mut b, mut c) = (0u8, 0u8, 0u8);
            for _ in 0..4 {
                packetize(PID_PAT, &pat(1, 0x100), &mut a, &mut out);
                packetize(0x100, &pmt(1, 0, &[0x200]), &mut b, &mut out);
                packetize(PID_SDT, &sdt, &mut c, &mut out);
            }
            let at = std::env::temp_dir()
                .join(format!("smartcut-muxer-name-{}.ts", provider.len()));
            std::fs::write(&at, &out).expect("write the sample");
            let input = crate::input::Input::plain(&at.to_string_lossy());
            let read = programme(&input, 0).expect("a reading");
            let _ = std::fs::remove_file(&at);
            read.channel
        };
        assert_eq!(read(b"FFmpeg"), None);
        assert!(read(b"Station").is_some());
    }

    /// A component descriptor, which is about one stream and says so third.
    fn component(tag: u8) -> Vec<u8> {
        vec![0x50, 0x06, 0x01, 0xB3, tag, 0x6A, 0x70, 0x6E]
    }

    /// A data content descriptor, whose third byte is the component a viewer
    /// would enter the data broadcast on.
    fn data_content(entry: u8) -> Vec<u8> {
        vec![0xC7, 0x07, 0x00, 0x07, entry, 0x00, 0x6A, 0x70, 0x6E]
    }

    /// A short event descriptor, which is about the programme and not about
    /// any one stream, so it travels whatever happens around it.
    fn short_event() -> Vec<u8> {
        vec![0x4D, 0x06, 0x6A, 0x70, 0x6E, 0x02, 0x41, 0x42]
    }

    /// One present-and-following section carrying one event.
    fn eit(section_number: u8, descriptors: &[Vec<u8>]) -> Vec<u8> {
        let loop_bytes: Vec<u8> = descriptors.concat();
        let mut sec = vec![
            TABLE_EIT_PF_ACTUAL,
            0xF0,
            0x00, // length, filled in by finish_section
            0x00,
            0xB5, // service
            0xC1, // version 0, current
            section_number,
            0x01, // last section number
            0x40,
            0xD1, // transport stream
            0x00,
            0x04, // original network
            0x01, // segment last section number
            TABLE_EIT_PF_ACTUAL,
        ];
        sec.extend_from_slice(&[0x0B, 0x29]); // event id
        sec.extend_from_slice(&[0xEF, 0x58, 0x00, 0x00, 0x00]); // start time
        sec.extend_from_slice(&[0x00, 0x30, 0x00]); // duration
                                                    // Running status 0 and not scrambled, then the loop length.
        sec.push((loop_bytes.len() >> 8) as u8 & 0x0F);
        sec.push(loop_bytes.len() as u8);
        sec.extend_from_slice(&loop_bytes);
        finish_section(&mut sec);
        sec
    }

    /// A recording that sent five components, of which a cut kept three.
    fn broadcast() -> Components {
        Components {
            described: [0x00, 0x10, 0x30, 0x38, 0x40].into_iter().collect(),
            carried: [0x00, 0x10, 0x30].into_iter().collect(),
        }
    }

    /// The descriptor tags a section's one event carries, in order.
    fn tags(sec: &[u8]) -> Vec<u8> {
        let loop_bytes = &sec[26..sec.len() - 4];
        let mut out = Vec::new();
        let mut i = 0;
        while i + 2 <= loop_bytes.len() {
            out.push(loop_bytes[i]);
            i += 2 + loop_bytes[i + 1] as usize;
        }
        out
    }

    /// The map a plain `.ts` gets for a disc's subtitles.
    ///
    /// Both halves matter and neither works alone. 0x90 is what a player
    /// looks for; it means presentation graphics only in a programme that
    /// has registered itself as HDMV, and means other things in one that has
    /// not. See [`Declared`].
    #[test]
    fn a_graphics_stream_is_named_and_its_programme_registered() {
        let service = recording(None);
        let graft = Graft {
            service: &service,
            streams: vec![GraftStream {
                pid: 0x1200,
                was: 0x1200,
                faithful: true,
                declared: Some(Declared {
                    stream_type: 0x90,
                    descriptors: Vec::new(),
                    program_info: vec![0x05, 0x04, b'H', b'D', b'M', b'V'],
                }),
                language: Some("jpn".into()),
                extra: Vec::new(),
            }],
            pcr_pid: 0x1011,
            ranges: Vec::new(),
            tables: Tables::Muxer,
            input: None,
            carry: Vec::new(),
            source_pcr_pid: 0x1011,
            feeds: Vec::new(),
        };
        let sec = build_pmt(
            &graft,
            0x1011,
            &Components {
                described: HashSet::new(),
                carried: HashSet::new(),
            },
        );
        // The programme's own loop, and then the one stream's entry.
        let info_len = (((sec[10] & 0x0F) as usize) << 8) | sec[11] as usize;
        assert_eq!(
            &sec[12..12 + info_len],
            [0x05, 0x04, b'H', b'D', b'M', b'V']
        );
        let es = &sec[12 + info_len..];
        assert_eq!(es[0], 0x90, "the stream type a player looks for");
        assert_eq!(u16::from_be_bytes([es[1] & 0x1F, es[2]]), 0x1200);
        // The language the disc's index knew and the map never said.
        let desc_len = (((es[3] & 0x0F) as usize) << 8) | es[4] as usize;
        assert_eq!(&es[5..5 + desc_len], [0x0A, 0x04, b'j', b'p', b'n', 0x00]);
    }

    #[test]
    fn a_program_map_too_long_is_written_lean() {
        // Two streams whose own descriptors come to 600 bytes each: more than
        // a program map may hold, together.
        let mut service = recording(None);
        let big = |tag: u8| {
            let mut d = vec![0x52, 1, tag];
            for _ in 0..3 {
                d.push(0xC4); // a private descriptor, 197 bytes of body
                d.push(197);
                d.extend(std::iter::repeat_n(0xAA, 197));
            }
            d
        };
        service.streams = vec![
            ElementaryStream { pid: 0x0111, stream_type: 0x02, descriptors: big(0x00) },
            ElementaryStream { pid: 0x0112, stream_type: 0x0F, descriptors: big(0x10) },
        ];
        let stream = |pid| GraftStream {
            pid,
            was: pid,
            faithful: true,
            declared: None,
            language: None,
            extra: Vec::new(),
        };
        let graft = Graft {
            service: &service,
            streams: vec![stream(0x0111), stream(0x0112)],
            pcr_pid: 0x0111,
            ranges: Vec::new(),
            tables: Tables::Muxer,
            input: None,
            carry: Vec::new(),
            source_pcr_pid: 0x0111,
            feeds: Vec::new(),
        };
        let none = Components { described: HashSet::new(), carried: HashSet::new() };
        let sec = build_pmt(&graft, 0x0111, &none);
        let len = (((sec[1] & 0x0F) as usize) << 8) | sec[2] as usize;
        assert_eq!(len, sec.len() - 3, "the length says what is there");
        assert!(len <= PMT_MOST, "within what a program map may hold: {len}");
        // Each stream keeps what names it.
        assert!(sec.windows(3).any(|w| w == [0x52, 1, 0x00]));
        assert!(sec.windows(3).any(|w| w == [0x52, 1, 0x10]));
    }

    #[test]
    fn a_section_about_streams_that_are_all_there_is_left_alone() {
        let sec = eit(0, &[component(0x00), short_event(), data_content(0x30)]);
        assert!(prune_events(&sec, &broadcast()).is_none());
    }

    #[test]
    fn the_description_of_a_dropped_stream_does_not_travel() {
        let sec = eit(0, &[component(0x00), short_event(), data_content(0x40)]);
        let out = prune_events(&sec, &broadcast()).expect("the data broadcast is not in the cut");
        assert_eq!(tags(&out), vec![0x50, 0x4D]);
        // What is left is the recording's own bytes, in the order they came.
        // Up to byte 24 only: which event, when it started and how long it
        // ran. The nibble after that is the loop length, and it is the one
        // thing that has to have changed.
        assert_eq!(&out[14..24], &sec[14..24], "the event itself must not move");
        assert_eq!(out[24] & 0xF0, sec[24] & 0xF0, "nor its running status");
        assert_eq!(
            &out[26..out.len() - 4],
            [component(0x00), short_event()].concat()
        );
    }

    /// And the other way round: a cut that carries the data broadcast is a
    /// cut the description still fits, so nothing comes out of the event at
    /// all. What decides it is whether the component is carried, which is
    /// the same question for a carousel as for a sound track.
    #[test]
    fn the_description_of_a_carried_carousel_travels() {
        let sec = eit(0, &[component(0x00), short_event(), data_content(0x40)]);
        let carrying = Components {
            described: [0x00, 0x10, 0x30, 0x38, 0x40].into_iter().collect(),
            carried: [0x00, 0x10, 0x30, 0x40].into_iter().collect(),
        };
        assert!(
            prune_events(&sec, &carrying).is_none(),
            "an event that describes only what the cut has is left as it came"
        );
    }

    #[test]
    fn what_is_left_is_still_a_section() {
        let sec = eit(0, &[component(0x00), short_event(), data_content(0x40)]);
        let out = prune_events(&sec, &broadcast()).unwrap();
        let length = (((out[1] & 0x0F) as usize) << 8) | out[2] as usize;
        assert_eq!(
            length + 3,
            out.len(),
            "the length has to describe what is there"
        );
        let event_loop = (((out[24] & 0x0F) as usize) << 8) | out[25] as usize;
        assert_eq!(
            event_loop,
            out.len() - 4 - 26,
            "and so does the event's own"
        );
        assert_eq!(crc32(&out), 0, "a section is not accepted without its CRC");
    }

    #[test]
    fn the_programme_that_followed_is_not_judged_against_this_file() {
        // Section 1 is the next programme, whose streams were never going to
        // be in here. Naming a component this file lacks is correct of it.
        let sec = eit(1, &[component(0x00), data_content(0x40)]);
        assert!(prune_events(&sec, &broadcast()).is_none());
    }

    #[test]
    fn a_component_the_recording_never_described_is_left_where_it_is() {
        // The broadcaster's own tables disagreeing is not something to settle
        // here: 0x11 is in no map this program read, so nothing is known
        // about whether the cut should have carried it.
        let sec = eit(0, &[component(0x11)]);
        assert!(prune_events(&sec, &broadcast()).is_none());
    }

    #[test]
    fn a_recording_that_named_no_components_loses_nothing() {
        // A source that has been through a muxer already carries no stream
        // identifier descriptors, so nothing can be judged missing.
        let muxed = Components {
            described: HashSet::new(),
            carried: HashSet::new(),
        };
        let sec = eit(0, &[component(0x00), data_content(0x40)]);
        assert!(prune_events(&sec, &muxed).is_none());
    }

    #[test]
    fn a_downmixed_track_is_not_the_track_that_was_described() {
        // Carried, but not faithfully: the tag is in the recording's map and
        // out of the cut's, which is the same case as a dropped stream.
        let folded = Components {
            described: [0x00, 0x10].into_iter().collect(),
            carried: [0x00].into_iter().collect(),
        };
        let sec = eit(0, &[component(0x00), vec![0xC4, 0x03, 0x01, 0x03, 0x10]]);
        let out = prune_events(&sec, &folded).expect("the audio is no longer as described");
        assert_eq!(tags(&out), vec![0x50]);
    }

    #[test]
    fn a_section_that_does_not_parse_is_not_rewritten() {
        let mut sec = eit(0, &[component(0x00), data_content(0x40)]);
        // An event loop that runs past the end of the section.
        sec[25] = 0xFF;
        assert!(prune_events(&sec, &broadcast()).is_none());
        assert!(prune_events(&[], &broadcast()).is_none());
        assert!(prune_events(&[TABLE_EIT_PF_ACTUAL, 0xF0, 0x00], &broadcast()).is_none());
    }

    /// A service description carrying one service and the descriptors given.
    fn sdt(descriptors: &[u8]) -> Vec<u8> {
        sdt_of(&[(0x00B5, descriptors)])
    }

    /// The table that names the services on a multiplex and where each
    /// one's map is.
    fn pat_of(programs: &[(u16, u16)]) -> Vec<u8> {
        let mut sec = vec![TABLE_PAT, 0xB0, 0x00, 0x00, 0x01, 0xC1, 0x00, 0x00];
        for (number, map) in programs {
            sec.extend_from_slice(&number.to_be_bytes());
            sec.extend_from_slice(&(map | 0xE000).to_be_bytes());
        }
        finish_section(&mut sec);
        sec
    }

    /// A service description with as many services in it as a multiplex's
    /// own has.
    fn sdt_of(services: &[(u16, &[u8])]) -> Vec<u8> {
        let mut sec = vec![
            TABLE_SDT_ACTUAL,
            0xF0,
            0x00,
            0x40,
            0xD1, // transport stream
            0xC1,
            0x00,
            0x00,
            0x00,
            0x04, // original network
            0xFF,
        ];
        for (id, descriptors) in services {
            sec.extend_from_slice(&id.to_be_bytes());
            sec.push(0xFC); // reserved, and both event information flags
            sec.push(0x80 | ((descriptors.len() >> 8) as u8 & 0x0F));
            sec.push(descriptors.len() as u8);
            sec.extend_from_slice(descriptors);
        }
        finish_section(&mut sec);
        sec
    }

    /// The service descriptor as a broadcast sends it: the type, then the
    /// provider and the name as ARIB text.
    fn service_name() -> Vec<u8> {
        vec![0x48, 0x06, 0x01, 0x02, b'A', b'B', 0x01, b'C']
    }

    fn recording(sdt_section: Option<Vec<u8>>) -> Service {
        Service {
            transport_stream_id: 0x40D1,
            original_network_id: 0x0004,
            service_id: 0x00B5,
            service_type: 0x01,
            pmt_pid: 0x0101,
            pcr_pid: 0x0100,
            program_info: Vec::new(),
            streams: Vec::new(),
            sdt: sdt_section,
            ts_information: None,
        }
    }

    fn snapshot_of(section: Vec<u8>) -> Snapshot {
        Snapshot {
            eit: vec![section],
            ..Default::default()
        }
    }

    /// The descriptor tags a built SIT carries, service loop only.
    fn sit_tags(sec: &[u8]) -> Vec<u8> {
        let til = (((sec[8] & 0x0F) as usize) << 8) | sec[9] as usize;
        let body = &sec[10 + til..sec.len() - 4];
        let len = (((body[2] & 0x0F) as usize) << 8) | body[3] as usize;
        let loop_bytes = &body[4..4 + len];
        let mut out = Vec::new();
        let mut i = 0;
        while i + 2 <= loop_bytes.len() {
            out.push(loop_bytes[i]);
            i += 2 + loop_bytes[i + 1] as usize;
        }
        out
    }

    #[test]
    fn one_table_says_what_four_used_to() {
        let service = recording(Some(sdt(&service_name())));
        let snapshot = snapshot_of(eit(
            0,
            &[short_event(), component(0x00), data_content(0x40)],
        ));
        let present = present_event(&snapshot, &broadcast()).expect("a programme is on");
        let sec = build_sit(&service, Some(&present), 0, 46235);

        assert_eq!(sec[0], TABLE_SIT);
        assert_eq!(crc32(&sec), 0, "a section is not accepted without its CRC");
        let length = (((sec[1] & 0x0F) as usize) << 8) | sec[2] as usize;
        assert_eq!(
            length + 3,
            sec.len(),
            "the length has to describe what is there"
        );
        // The times, the name, then the programme's own descriptors -- and
        // not the one naming the data broadcast, which is not in the cut.
        assert_eq!(sit_tags(&sec), vec![0xC3, 0x48, 0x4D, 0x50]);
    }

    #[test]
    fn the_transmission_loop_describes_the_stream_and_the_network() {
        let sec = build_sit(&recording(None), None, 0, 46235);
        let til = (((sec[8] & 0x0F) as usize) << 8) | sec[9] as usize;
        let loop_bytes = &sec[10..10 + til];
        assert_eq!(
            loop_bytes[0], 0x63,
            "a partial stream says how fast it runs"
        );
        let peak = (((loop_bytes[2] & 0x3F) as u32) << 16)
            | ((loop_bytes[3] as u32) << 8)
            | loop_bytes[4] as u32;
        assert_eq!(peak, 46235);
        // The partial stream descriptor is ten bytes, then the network's:
        // read the medium and the original network id off the end of it.
        assert_eq!(loop_bytes[10], 0xC2);
        assert_eq!(
            &loop_bytes[12..19],
            &[b'J', b'P', b'N', b'B', b'S', 0x00, 0x04]
        );
    }

    #[test]
    fn a_network_nobody_here_knows_is_left_undescribed() {
        assert!(network_descriptor(0x2000).is_none());
        assert_eq!(&network_descriptor(0x7FE0).unwrap()[2..7], b"JPNTB");
        assert_eq!(&network_descriptor(0x0006).unwrap()[2..7], b"JPNCS");
        assert_eq!(network_descriptor(0x0004).unwrap()[7..9], [0x00, 0x04]);
    }

    #[test]
    fn the_times_are_the_broadcasts_and_not_the_files() {
        let snapshot = snapshot_of(eit(0, &[short_event()]));
        let present = present_event(&snapshot, &broadcast()).unwrap();
        let d = partial_time_descriptor(&present);
        assert_eq!(d[0], 0xC3);
        assert_eq!(d[1] as usize, d.len() - 2);
        // The event started when it was broadcast and ran for half an hour,
        // whatever was kept of it.
        assert_eq!(&d[3..8], &[0xEF, 0x58, 0x00, 0x00, 0x00]);
        assert_eq!(&d[8..11], &[0x00, 0x30, 0x00]);
        assert_eq!(&d[11..14], &[0x00, 0x00, 0x00], "no offset from that time");
        assert_eq!(d[14] & 0b010, 0b010, "the event's own descriptors follow");
    }

    #[test]
    fn a_programme_too_long_to_fit_is_cut_at_a_descriptor() {
        // Extended event descriptors run to a kilobyte on a real recording;
        // enough of them will not fit in a section however large it is.
        let long: Vec<Vec<u8>> = (0..40)
            .map(|_| {
                let mut d = vec![0x4E, 0xFF];
                d.extend(std::iter::repeat_n(0x41, 0xFF));
                d
            })
            .collect();
        let snapshot = snapshot_of(eit(0, &long));
        let present = present_event(&snapshot, &broadcast()).unwrap();
        let sec = build_sit(&recording(Some(sdt(&service_name()))), Some(&present), 0, 1);
        assert!(
            sec.len() <= SECTION_MAX,
            "a section has a ceiling: {}",
            sec.len()
        );
        assert_eq!(crc32(&sec), 0);
        // Whole descriptors were dropped, not the tail of one, and the two
        // that have to survive are still at the front.
        let tags = sit_tags(&sec);
        assert_eq!(&tags[..2], &[0xC3, 0x48]);
        assert!(tags[2..].iter().all(|&t| t == 0x4E));
        assert!(tags.len() < 42, "something had to go");
    }

    /// An item carried on into the next extended event descriptor is carried
    /// on at the byte: the shapes measured off the air, a kanji pair cut in
    /// half and a locking shift left in force across the join.
    #[test]
    fn an_item_split_across_descriptors_is_read_as_one() {
        let extended = |number: u8, items: &[(&[u8], &[u8])]| {
            let mut body = Vec::new();
            for (name, text) in items {
                body.push(name.len() as u8);
                body.extend_from_slice(name);
                body.push(text.len() as u8);
                body.extend_from_slice(text);
            }
            let mut d = vec![0x4E, 0, number << 4 | 1, b'j', b'p', b'n', body.len() as u8];
            d.extend_from_slice(&body);
            d.push(0); // no text outside the items
            d[1] = (d.len() - 2) as u8;
            d
        };
        let cast = crate::arib::encode("出演");
        let whole = crate::arib::encode("山田太郎");
        // Cut after the first byte of the second kanji: LS0 and the size,
        // one pair, and half of the next.
        let (head, rest) = whole.split_at(5);
        let loop_bytes =
            [extended(0, &[(&cast, head)]), extended(1, &[(b"", rest)])].concat();
        let written = crate::text::Written::Arib;
        assert_eq!(
            event_description(&loop_bytes, written).as_deref(),
            Some("【出演】山田太郎")
        );
        // Katakana invoked over the right half by the first piece and still
        // in force in the second, which on its own reads as hiragana.
        let shifted: &[u8] = &[0x1B, 0x7C, 0xA2]; // LS3R, ア
        let loop_bytes =
            [extended(0, &[(&cast, shifted)]), extended(1, &[(b"", &[0xA4])])].concat();
        assert_eq!(
            event_description(&loop_bytes, written).as_deref(),
            Some("【出演】アイ")
        );
    }

    #[test]
    fn a_recording_with_no_service_description_still_gets_a_table() {
        let snapshot = snapshot_of(eit(0, &[short_event()]));
        let present = present_event(&snapshot, &broadcast()).unwrap();
        let sec = build_sit(&recording(None), Some(&present), 3, 1);
        assert_eq!((sec[5] >> 1) & 0x1F, 3, "the version it was asked for");
        assert_eq!(sit_tags(&sec), vec![0xC3, 0x4D]);
    }

    #[test]
    fn the_following_programme_is_not_what_the_file_is() {
        // Only section 0 describes this file, so a snapshot holding just the
        // following event describes nothing here.
        let snapshot = snapshot_of(eit(1, &[short_event()]));
        assert!(present_event(&snapshot, &broadcast()).is_none());
    }

    #[test]
    fn the_service_name_is_found_where_the_broadcast_put_it() {
        let section = sdt(&[service_name(), vec![0xC1, 0x01, 0x84]].concat());
        assert_eq!(service_descriptor(&section, 0), Some(&service_name()[..]));
        assert_eq!(
            service_descriptor(&section, 0x00B5),
            Some(&service_name()[..])
        );
        assert!(service_descriptor(&sdt(&[]), 0).is_none());
    }

    /// A multiplex describes every service on it in the one table, and a
    /// recording of one of them keeps that table whole. The name wanted is
    /// the recording's own, which is not the first one in it.
    #[test]
    fn the_service_name_is_the_recordings_own() {
        let neighbour = vec![0x48, 0x03, 0x01, 0x00, 0x00];
        let section = sdt_of(&[(0x00B4, &neighbour), (0x00B5, &service_name())]);
        assert_eq!(
            service_descriptor(&section, 0x00B5),
            Some(&service_name()[..])
        );
        assert_eq!(service_descriptor(&section, 0), Some(&neighbour[..]));
        assert!(service_descriptor(&section, 0x00B6).is_none());
    }

    /// And which service that is: the one whose map the recorder kept. The
    /// programme association table names both, and only one of them has a
    /// map in the file.
    #[test]
    fn the_recorded_service_is_the_one_with_a_map() {
        let mut cc = 0;
        let mut buf = Vec::new();
        packetize(
            PID_PAT,
            &pat_of(&[(0x00B4, 0x0100), (0x00B5, 0x0200)]),
            &mut cc,
            &mut buf,
        );
        packetize(
            0x0200,
            &[
                TABLE_PMT, 0xB0, 0x0D, 0x00, 0xB5, 0xC1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ],
            &mut cc,
            &mut buf,
        );
        while buf.len() < PACKET * 8 {
            packetize(0x1FFF, &[0xFF; 8], &mut cc, &mut buf);
        }
        assert_eq!(recorded_service(&buf, 0, PACKET), Some(0x00B5));
        // Both maps kept, and the file no longer says which service it is
        // of; the caller reads the tables as it did before.
        packetize(
            0x0100,
            &[
                TABLE_PMT, 0xB0, 0x0D, 0x00, 0xB4, 0xC1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ],
            &mut cc,
            &mut buf,
        );
        assert_eq!(recorded_service(&buf, 0, PACKET), None);
    }

    /// A time and offset table reading `mjd`, `hh:mm:ss`, with a CRC over it.
    fn tot(mjd: u16, h: u8, m: u8, sec: u8) -> Vec<u8> {
        let bcd = |v: u8| (v / 10) << 4 | (v % 10);
        let mut s = vec![
            TABLE_TOT,
            0x70,
            0x00,
            (mjd >> 8) as u8,
            mjd as u8,
            bcd(h),
            bcd(m),
            bcd(sec),
            0xF0,
            0x00,
        ];
        finish_section(&mut s);
        s
    }

    #[test]
    fn the_clock_runs_on_from_where_the_range_opened() {
        // Ten seconds into a range that opened at 23:59:55 on MJD 61000:
        // the day turns over, and the clock reads five past midnight on the
        // day after. A cut that crosses midnight is the ordinary case for a
        // programme that starts at half past eleven.
        let moved = advance_time(&tot(61_000, 23, 59, 55), 10.0).expect("a well formed table");
        assert_eq!(&moved[3..8], &[0xEE, 0x49, 0x00, 0x00, 0x05]);
        // And what it says is checkable: the offset table carries a CRC,
        // which has to be the one over the bytes as they now read.
        let body = moved.len() - 4;
        assert_eq!(
            crc32(&moved[..body]),
            u32::from_be_bytes(moved[body..].try_into().expect("four bytes")),
        );
        // A range that opened at the start needs no arithmetic at all.
        assert_eq!(
            advance_time(&tot(61_000, 9, 0, 0), 0.0).expect("a well formed table"),
            tot(61_000, 9, 0, 0),
        );
        // Two days of it, which is longer than any one recording but is what
        // the day arithmetic rather than a single subtraction is there for.
        let moved = advance_time(&tot(61_000, 12, 0, 0), 2.0 * 86_400.0 + 60.0)
            .expect("a well formed table");
        assert_eq!(&moved[3..8], &[0xEE, 0x4A, 0x12, 0x01, 0x00]);
        // And back over midnight: a join whose master is not its first clip
        // is ahead of the master's first range until the clock gets there.
        let moved = advance_time(&tot(61_000, 0, 0, 5), -10.0).expect("a well formed table");
        assert_eq!(&moved[3..8], &[0xEE, 0x47, 0x23, 0x59, 0x55]);
        // Too short to hold a time: nothing to move, and nothing written.
        assert_eq!(advance_time(&[TABLE_TOT, 0x70, 0x00], 1.0), None);
    }

    /// A section whose last loop claims the four bytes of its own CRC.
    ///
    /// Well formed as far as the CRC goes, since the CRC is computed over
    /// whatever the section says. The service entry and the stream entry
    /// that run into it are not carried across: kept, the SDT was cut down
    /// to a section longer than the one it came from, and the map took the
    /// CRC's bytes into a stream's descriptors.
    #[test]
    fn a_loop_that_runs_into_the_crc_is_not_carried() {
        let into_crc = |mut sec: Vec<u8>, at: usize| {
            sec.truncate(sec.len() - 4);
            let len = ((((sec[at] & 0x0F) as usize) << 8) | sec[at + 1] as usize) + 4;
            sec[at] = (sec[at] & 0xF0) | (len >> 8) as u8;
            sec[at + 1] = len as u8;
            finish_section(&mut sec);
            sec
        };
        let (video, map) = (0x200u16, 0x100u16);
        // One service, its descriptor loop four bytes longer than it is.
        let sdt = into_crc(sdt_of(&[(1, &service_name())]), 11 + 3);
        // Two streams, the second with a descriptor loop of four bytes and
        // none of them there.
        let pmt = into_crc(pmt(1, 0, &[video, 0x300]), 12 + 5 + 3);
        let mut out = Vec::new();
        let (mut a, mut b, mut c) = (0u8, 0u8, 0u8);
        for _ in 0..4 {
            packetize(PID_PAT, &pat(1, map), &mut a, &mut out);
            packetize(map, &pmt, &mut b, &mut out);
            packetize(PID_SDT, &sdt, &mut c, &mut out);
        }
        let at = std::env::temp_dir().join("smartcut-loop-into-crc.ts");
        std::fs::write(&at, &out).expect("write the sample");
        let input = crate::input::Input::plain(&at.to_string_lossy());
        let service = read_service(&input, video, &[]).expect("a map");
        let _ = std::fs::remove_file(&at);
        assert_eq!(
            service.streams.iter().map(|s| s.pid).collect::<Vec<_>>(),
            vec![video],
            "the stream whose loop is the CRC is not described"
        );
        assert!(service.sdt.is_none(), "nor is the service");
    }

    #[test]
    fn a_date_is_not_what_a_cast_left_of_it() {
        assert!(Began::parse("2026-08-17 01:00:00").is_some());
        // 257 is 1 once the top byte is thrown away, and 280 is 24.
        assert_eq!(Began::parse("2026-257-17 01:00"), None);
        assert_eq!(Began::parse("2026-08-273 01:00"), None);
        assert_eq!(Began::parse("2026-08-17 257:00"), None);
    }

    /// A moment written for a made-up event reads back as itself, every day
    /// the five bytes can hold -- the turns of the year and February
    /// included -- and a date before the arithmetic's own start is refused
    /// rather than wrapped.
    #[test]
    fn a_made_up_start_time_reads_back_as_itself() {
        // 1970-01-01 is MJD 40587: what [`Began::parse`] reads back.
        for mjd in 40587u16..0xFFFF {
            let [hi, lo] = mjd.to_be_bytes();
            let raw = [hi, lo, 0x23, 0x59, 0x07];
            let at = began_at(&raw).expect("a date");
            assert_eq!(broadcast_time(&at), Some(raw), "{at:?}");
            assert_eq!(Began::parse(&at.to_string()), Some(at), "{at:?}");
        }
        for mjd in 15079u16..40587 {
            let [hi, lo] = mjd.to_be_bytes();
            assert_eq!(began_at(&[hi, lo, 0x23, 0x59, 0x07]), None, "{mjd}");
        }
        let early = Began { year: 1900, month: 2, day: 28, hour: 0, minute: 0, second: 0 };
        assert_eq!(broadcast_time(&early), None);
        let past = Began { year: 2038, month: 4, day: 23, hour: 0, minute: 0, second: 0 };
        assert_eq!(broadcast_time(&past), None);
        let odd = Began { year: 2026, month: 1, day: 32, hour: 0, minute: 0, second: 0 };
        assert_eq!(broadcast_time(&odd), None);
    }

    /// The event made of a disc's listing keeps its short event descriptor
    /// within the 255 bytes its length can say, however long the listing.
    #[test]
    fn a_long_listing_still_fits_its_descriptor() {
        let long = "\u{3042}".repeat(400);
        for onid in [0x0004u16, 0x000B] {
            let mut service = recording(None);
            service.original_network_id = onid;
            let listed = Listed {
                channel: Some(long.clone()),
                name: Some(long.clone()),
                description: Some("x".repeat(600)),
                began: Some(Began { year: 2026, month: 9, day: 27, hour: 21, minute: 0, second: 0 }),
                ran: Some(3600),
            };
            let sec = event_from_listing(&listed, &service).expect("an event");
            let loop_len = (((sec[24] & 0x0F) as usize) << 8) | sec[25] as usize;
            assert_eq!(26 + loop_len + 4, sec.len());
            assert_eq!(sec[27] as usize + 2, loop_len);
            service.name_from_listing(&listed);
            let sdt = service.sdt.expect("a service description");
            assert_eq!(section_length(&sdt), sdt.len());
        }
    }

    /// Whatever a partial stream's table holds, making an event of it does
    /// not panic.
    #[test]
    fn a_broken_selection_table_makes_no_event_and_no_panic() {
        let service = recording(None);
        let mut seed = 0x1234_5678u32;
        for n in 0..20_000usize {
            let len = 14 + n % 60;
            let mut sec: Vec<u8> = (0..len)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    seed as u8
                })
                .collect();
            sec[0] = TABLE_SIT;
            // Mostly a short transmission loop and this service, so that
            // the service loop is reached.
            sec[8] &= 0xF0;
            sec[9] %= 4;
            let at = 10 + sec[9] as usize;
            if at + 4 <= sec.len() {
                sec[at] = 0x00;
                sec[at + 1] = 0xB5;
            }
            let _ = event_from_sit(&sec, &service);
            let _ = clock_from_sit(&sec);
            let _ = sdt_from_sit(&sec, &service);
        }
    }

    fn section_length(sec: &[u8]) -> usize {
        ((((sec[1] & 0x0F) as usize) << 8) | sec[2] as usize) + 3
    }

    fn with_version(mut sec: Vec<u8>, version: u8) -> Vec<u8> {
        sec.truncate(sec.len() - 4);
        sec[5] = (sec[5] & !0x3E) | (version << 1);
        finish_section(&mut sec);
        sec
    }

    fn crc_holds(sec: &[u8]) -> bool {
        let body = sec.len() - 4;
        crc32(&sec[..body]) == u32::from_be_bytes(sec[body..].try_into().expect("four bytes"))
    }

    #[test]
    fn a_range_that_says_something_else_says_so_with_its_version() {
        let (a, b) = (eit_pf_of(0x400, 0, 1, &[]), eit_pf_of(0x400, 0, 2, &[]));
        let ranges = vec![
            vec![with_version(a.clone(), 5)],
            // Another programme under the same number: the version came
            // round, and a receiver holding the first would never read it.
            vec![with_version(b.clone(), 5)],
            // The same programme again, with what the recording numbered it.
            vec![with_version(b.clone(), 9)],
            // Nothing read here: the next is held against the one before.
            vec![],
            vec![with_version(a.clone(), 9)],
        ];
        let out = versioned_by_range(ranges.clone());
        let version = |sec: &[u8]| (sec[5] >> 1) & 0x1F;
        // The first, and every range that does not clash, as it came.
        assert_eq!(out[0], ranges[0]);
        assert_eq!(out[2], ranges[2]);
        assert!(out[3].is_empty());
        // The clashing ones under the next number, and still sections.
        assert_eq!(version(&out[1][0]), 6);
        assert!(crc_holds(&out[1][0]));
        assert_eq!(&out[1][0][6..out[1][0].len() - 4], &ranges[1][0][6..ranges[1][0].len() - 4]);
        assert_eq!(version(&out[4][0]), 10);
        assert!(crc_holds(&out[4][0]));
        // And the same section twice under one version is left alone.
        let same = vec![vec![with_version(a.clone(), 3)], vec![with_version(a, 3)]];
        assert_eq!(versioned_by_range(same.clone()), same);
    }

    fn pcr_at(pid: u16, seconds: f64) -> [u8; PACKET] {
        let base = (seconds * 90_000.0) as i64;
        let pcr = [
            (base >> 25) as u8,
            (base >> 17) as u8,
            (base >> 9) as u8,
            (base >> 1) as u8,
            (((base & 1) << 7) as u8) | 0x7E,
            0,
        ];
        pcr_packet(pid, &pcr)
    }

    #[test]
    fn the_clock_is_read_as_of_when_it_arrived() {
        // A time table that goes out 2.4 seconds after the range's opening
        // picture arrives -- 1.4 after it is shown -- says the time then.
        // Written as the time at the opening, every range after the first
        // ran its clock ahead by up to the five seconds between two of them.
        let mut out = Vec::new();
        let mut cc = 0u8;
        for tenth in 0..40 {
            out.extend_from_slice(&pcr_at(0x1FF, 100.0 + f64::from(tenth) / 10.0));
            if tenth == 0 {
                let pts = 101 * 90_000i64;
                let mut p = vec![0x47, 0x41, 0xFF, 0x10, 0, 0, 1, 0xE0, 0, 0, 0x80, 0x80, 5];
                p.extend_from_slice(&[
                    0x21 | (((pts >> 30) & 7) << 1) as u8,
                    (pts >> 22) as u8,
                    (((pts >> 15) & 0x7F) << 1) as u8 | 1,
                    (pts >> 7) as u8,
                    ((pts & 0x7F) << 1) as u8 | 1,
                ]);
                p.resize(PACKET, 0xFF);
                assert_eq!(video_pts(&p), Some(pts));
                out.extend_from_slice(&p);
            }
            if tenth == 24 {
                packetize(PID_TDT, &tot(61_000, 9, 0, 0), &mut cc, &mut out);
            }
        }
        let at = std::env::temp_dir().join("smartcut-clock-after.ts");
        std::fs::write(&at, &out).expect("write the sample");
        let input = crate::input::Input::plain(&at.to_string_lossy());
        let after = || {
            let snap = snapshot_at(&input, 0, 1).expect("a reading");
            assert!(snap.tot.is_some());
            snap.clock_after.expect("a picture and a clock to read it by")
        };
        assert!((after() - 1.4).abs() < 1e-3, "{}", after());
        // Nor hours out for one flipped bit in the reading in front of it.
        for bit in 0..33 {
            let mut flipped = out.clone();
            flipped[25 * PACKET + 6 + bit / 8] ^= 0x80 >> (bit % 8);
            std::fs::write(&at, &flipped).expect("write the sample");
            assert!((after() - 1.4).abs() < 1.0, "{bit}: {}", after());
        }
        let _ = std::fs::remove_file(&at);
    }

    #[test]
    fn the_tables_behind_a_bad_sector_are_read() {
        for noughts in [512, 4096, 1 << 20] {
            let mut out = Vec::new();
            for tenth in 0..10 {
                out.extend_from_slice(&pcr_at(0x1FF, f64::from(tenth) / 10.0));
            }
            out.resize(out.len() + noughts, 0);
            packetize(PID_TDT, &tot(61_000, 9, 0, 0), &mut 0, &mut out);
            for tenth in 0..10 {
                out.extend_from_slice(&pcr_at(0x1FF, 2.0 + f64::from(tenth) / 10.0));
            }
            let at = std::env::temp_dir().join(format!("smartcut-bad-sector-{noughts}.ts"));
            std::fs::write(&at, &out).expect("write the sample");
            let snap = snapshot_at(&crate::input::Input::plain(&at.to_string_lossy()), 0, 1);
            let _ = std::fs::remove_file(&at);
            assert!(snap.expect("a reading").tot.is_some(), "{noughts}");
        }
        // And the file is known for what it is with the sector at its head.
        let at = std::env::temp_dir().join("smartcut-bad-head.ts");
        let mut out = pcr_at(0x1FF, 0.0).to_vec();
        out.resize(PACKET + 4096, 0);
        for tenth in 0..10 {
            out.extend_from_slice(&pcr_at(0x1FF, f64::from(tenth) / 10.0));
        }
        std::fs::write(&at, &out).expect("write the sample");
        let known = is_transport_stream(&at.to_string_lossy());
        std::fs::write(&at, vec![b' '; 1 << 18]).expect("write the sample");
        let text = is_transport_stream(&at.to_string_lossy());
        let _ = std::fs::remove_file(&at);
        assert!(known && !text);
    }

    #[test]
    fn a_damaged_opening_stamp_is_not_a_clock_that_stepped() {
        // The opening picture shown `lead` seconds after the clock reference
        // it came with, and the clock stepping by `step` seconds a second
        // before the time table goes out.
        let reading = |name: &str, lead: f64, step: f64| {
            let mut out = Vec::new();
            let mut cc = 0u8;
            for tenth in 0..40 {
                let t = 2000.0 + f64::from(tenth) / 10.0 + if tenth >= 14 { step } else { 0.0 };
                out.extend_from_slice(&pcr_at(0x1FF, t));
                if tenth == 0 {
                    let pts = ((2000.0 + lead) * 90_000.0) as i64;
                    let mut p = vec![0x47, 0x41, 0xFF, 0x10, 0, 0, 1, 0xE0, 0, 0, 0x80, 0x80, 5];
                    p.extend_from_slice(&[
                        0x21 | (((pts >> 30) & 7) << 1) as u8,
                        (pts >> 22) as u8,
                        (((pts >> 15) & 0x7F) << 1) as u8 | 1,
                        (pts >> 7) as u8,
                        ((pts & 0x7F) << 1) as u8 | 1,
                    ]);
                    p.resize(PACKET, 0xFF);
                    out.extend_from_slice(&p);
                }
                if tenth == 24 {
                    packetize(PID_TDT, &tot(61_000, 9, 0, 0), &mut cc, &mut out);
                }
            }
            let at = std::env::temp_dir().join(name);
            std::fs::write(&at, &out).expect("write the sample");
            let input = crate::input::Input::plain(&at.to_string_lossy());
            let snap = snapshot_at(&input, 0, 1).expect("a reading");
            let _ = std::fs::remove_file(&at);
            assert!(snap.tot.is_some());
            snap.clock_after
        };
        // A stamp hit by damage, ahead or behind: the clock is not read by it.
        assert_eq!(reading("smartcut-stamp-ahead.ts", 4444.0, 0.0), None);
        assert_eq!(reading("smartcut-stamp-behind.ts", -5.8, 0.0), None);
        // Two recordings of one channel joined end to end, the later one
        // first: the clock steps back half an hour between the opening and
        // the table, and the difference across the step is still the time.
        let after = reading("smartcut-clock-back.ts", 1.0, -1800.0).expect("a clock");
        assert!((after - (1.4 - 1800.0)).abs() < 1e-3, "{after}");
        let after = reading("smartcut-clock-on.ts", 1.0, 1800.0).expect("a clock");
        assert!((after - (1.4 + 1800.0)).abs() < 1e-3, "{after}");
    }

    #[test]
    fn the_clock_is_not_read_past_a_seam_into_the_next_recording() {
        // A picture, the clock a tenth at a time, and two recordings joined
        // at the twentieth packet: the time table and the guide arrive only
        // after the join, on the other recording's clock.
        let mut out = Vec::new();
        let (mut cc, mut ec) = (0u8, 0u8);
        let mut seam = 0;
        for tenth in 0..40 {
            if tenth == 20 {
                seam = out.len();
            }
            let t = if tenth >= 20 { 7000.0 } else { 29_000.0 } + f64::from(tenth) / 10.0;
            out.extend_from_slice(&pcr_at(0x1FF, t));
            if tenth == 0 {
                let pts = (29_001.0 * 90_000.0) as i64;
                let mut p = vec![0x47, 0x41, 0xFF, 0x10, 0, 0, 1, 0xE0, 0, 0, 0x80, 0x80, 5];
                p.extend_from_slice(&[
                    0x21 | (((pts >> 30) & 7) << 1) as u8,
                    (pts >> 22) as u8,
                    (((pts >> 15) & 0x7F) << 1) as u8 | 1,
                    (pts >> 7) as u8,
                    ((pts & 0x7F) << 1) as u8 | 1,
                ]);
                p.resize(PACKET, 0xFF);
                out.extend_from_slice(&p);
            }
            if tenth == 24 {
                packetize(PID_EIT, &eit_pf(1, 0, &[]), &mut ec, &mut out);
                packetize(PID_TDT, &tot(61_000, 1, 0, 50), &mut cc, &mut out);
            }
        }
        let at = std::env::temp_dir().join("smartcut-past-a-seam.ts");
        std::fs::write(&at, &out).expect("write the sample");
        let path = at.to_string_lossy().to_string();
        // Read as the one recording it says it is, everything is taken.
        let plain = crate::input::Input::plain(&path);
        let snap = snapshot_at(&plain, 0, 1).expect("a reading");
        assert!(snap.tot.is_some() && !snap.eit.is_empty());
        // Read as two joined end to end, nothing of the second is.
        let mut joined = plain.clone();
        joined.url = format!("restamp:cat188;0:0:0,{seam}:0:0|{path}");
        assert_eq!(next_seam(&joined, 0), Some(seam as u64));
        assert_eq!(next_seam(&joined, seam as i64), None);
        let snap = snapshot_at(&joined, 0, 1).expect("a reading");
        assert!(snap.tot.is_none() && snap.eit.is_empty(), "{snap:?}");
        // After the seam, the second recording's own.
        let snap = snapshot_at(&joined, seam as i64, 1).expect("a reading");
        assert!(snap.tot.is_some() && !snap.eit.is_empty());
        // A disc's table is one recording: read through as before.
        let mut disc = plain.clone();
        disc.url = format!("restamp:0:0:0,{seam}:0:0|{path}");
        assert_eq!(next_seam(&disc, 0), None);
        let _ = std::fs::remove_file(&at);
    }

    fn nit_of(streams: &[(u16, u8, u16)]) -> Vec<u8> {
        // Network 0x7FE0, no network descriptors, then a transport stream
        // each with the information descriptor naming its key and service.
        let mut entries = Vec::new();
        for &(tsid, key, service) in streams {
            let d = [0xCD, 6, key, 0x01, 0x0F, 1, (service >> 8) as u8, service as u8];
            entries.extend_from_slice(&tsid.to_be_bytes());
            entries.extend_from_slice(&0x7FE0u16.to_be_bytes());
            entries.extend_from_slice(&[0xF0, d.len() as u8]);
            entries.extend_from_slice(&d);
        }
        let mut sec = vec![TABLE_NIT_ACTUAL, 0xF0, 0x00, 0x7F, 0xE0, 0xC1, 0x00, 0x00, 0xF0, 0x00];
        sec.extend_from_slice(&[0xF0 | (entries.len() >> 8) as u8, entries.len() as u8]);
        sec.extend_from_slice(&entries);
        finish_section(&mut sec);
        sec
    }

    #[test]
    fn a_network_table_before_the_event_still_gives_the_number() {
        // Two services' maps, so the file does not say which it is of, and a
        // network table describing two streams before any event: read then
        // it could settle nothing, and counted as read it ended the wait.
        let mut out = Vec::new();
        let (mut a, mut b, mut c, mut d, mut e) = (0u8, 0u8, 0u8, 0u8, 0u8);
        packetize(PID_NIT, &nit_of(&[(0x7FE0, 4, 0x0408), (0x7FE1, 6, 0x0410)]), &mut e, &mut out);
        for _ in 0..4 {
            packetize(PID_PAT, &pat_of(&[(0x0408, 0x100), (0x0410, 0x110)]), &mut a, &mut out);
            packetize(0x100, &pmt(0x0408, 0, &[0x200]), &mut b, &mut out);
            packetize(0x110, &pmt(0x0410, 0, &[0x210]), &mut c, &mut out);
            packetize(PID_EIT, &eit_pf_of(0x0408, 0, 1, &[]), &mut d, &mut out);
        }
        let at = std::env::temp_dir().join("smartcut-nit-first.ts");
        std::fs::write(&at, &out).expect("write the sample");
        let input = crate::input::Input::plain(&at.to_string_lossy());
        let read = programme(&input, 0).expect("a reading");
        let _ = std::fs::remove_file(&at);
        assert_eq!(read.channel_number, 41);
    }
}
