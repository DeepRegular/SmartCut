//! The parameter set numbers an HEVC seam is written under.
//!
//! **A seam's sets differ from the recording's, and under the same number a
//! remux reads the seam by the recording's.** libx265 numbers its video,
//! sequence and picture parameter sets 0, and so does nearly every
//! recording. An MP4 or Matroska output keeps the recording's sets in its
//! `hvcC`, and the seam states its own in band; that is a valid `hev1` track
//! and decodes clean. But `ffmpeg -c copy x.ts` (its `hevc_mp4toannexb`)
//! writes the `hvcC`'s sets in front of every key picture *after* the ones
//! the picture carries, and under the same numbers the recording's then
//! replace the seam's: a phone's HEVC cut to `.mp4` (137 pictures, clean)
//! came out of the remux with 23 decoding errors and 126 pictures, a 4K x265
//! one with 6 pictures left.
//!
//! libx265 has no setting for the numbers, so what it writes is renumbered
//! on the way out (see [`Renumber`]): each set under a number the recording
//! does not use, and every slice, every picture set's sequence set and every
//! sequence set's video set rewritten to match. Written in every container:
//! a `.ts` whose copies state their sets at the head alone is read the same
//! way past a seam that restated set 0.

use anyhow::{anyhow, Result};
use std::collections::HashMap;

/// The parameter set numbers a recording uses, one bit each: video and
/// sequence sets count to 16, picture sets to 64.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Used {
    pub(crate) vps: u16,
    pub(crate) sps: u16,
    pub(crate) pps: u64,
}

impl Used {
    /// Take in the numbers one NAL unit (payload, two-byte header first)
    /// states, where it is a parameter set. Anything unreadable is passed by.
    pub(crate) fn take(&mut self, nal: &[u8]) {
        let Some(&head) = nal.first() else { return };
        let mut r = Rbsp::new(nal.get(2..).unwrap_or(&[]));
        match (head >> 1) & 0x3F {
            32 => {
                if let Some(v) = r.u(4) {
                    self.vps |= 1 << v;
                }
            }
            33 => {
                if let Some(s) = sequence_ids(&mut r) {
                    self.vps |= 1 << s.vps;
                    if s.sps < 16 {
                        self.sps |= 1 << s.sps;
                    }
                }
            }
            34 => {
                if let (Some(p), Some(s)) = (r.ue(), r.ue()) {
                    if p < 64 {
                        self.pps |= 1 << p;
                    }
                    if s < 16 {
                        self.sps |= 1 << s;
                    }
                }
            }
            _ => {}
        }
    }
}

/// libx265's output, renumbered as it goes out. See the module's head.
///
/// **Decided on the first packet, which carries the encoder's sets.** Where
/// that packet cannot be renumbered -- every number of a kind taken (16
/// video or sequence sets, 64 picture sets), a set or slice written with a
/// syntax this does not read (the screen content and multi-layer
/// extensions), or an SEI naming a set in a form this does not rewrite (a
/// scalable nesting, a buffering period with alternative parameters) -- the
/// seam is written as the encoder wrote it, as it was before this existed.
///
/// **The buffering period and active parameter sets SEI are rewritten too.**
/// They name a sequence set, and libx265 writes them at every key picture
/// once it has an HRD, which a seam of a Dolby Vision recording always asks
/// for (x265 hangs the vision data on it). Left as a reason to stop, every
/// iPhone HDR video's seams kept the encoder's numbers. Once renumbering has
/// begun, a packet that cannot be renumbered is an error rather than a
/// picture read by the recording's sets.
pub(crate) struct Renumber {
    used: Used,
    /// The encoder's numbers and what each is written as.
    vps: [Option<u8>; 16],
    sps: [Option<u8>; 16],
    pps: [Option<u8>; 64],
    /// The encoder's own sets, by the encoder's numbers: what its slices
    /// are read against.
    seq: HashMap<u32, Seq>,
    pic: HashMap<u32, Pic>,
    state: State,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Undecided,
    On,
    Off,
}

impl Renumber {
    pub(crate) fn new(used: Used) -> Self {
        Renumber {
            used,
            vps: [None; 16],
            sps: [None; 16],
            pps: [None; 64],
            seq: HashMap::new(),
            pic: HashMap::new(),
            state: State::Undecided,
        }
    }

    /// One packet of the encoder's (start codes), renumbered; `None` where
    /// it goes out as it is.
    pub(crate) fn rewrite(&mut self, data: &[u8]) -> Result<Option<Vec<u8>>> {
        match self.state {
            State::Off => Ok(None),
            State::Undecided => {
                let out = self.packet(data);
                self.state = if out.is_some() { State::On } else { State::Off };
                Ok(out)
            }
            State::On => self.packet(data).map(Some).ok_or_else(|| {
                anyhow!(
                    "a re-encoded HEVC picture could not be given the parameter set numbers \
                     its seam was written under"
                )
            }),
        }
    }

    fn packet(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        if !crate::bitstream::is_annexb(data) {
            return None;
        }
        let nals = crate::bitstream::nal_payloads(data, crate::bitstream::NalFraming::AnnexB);
        let mut out = Vec::with_capacity(data.len() + 16);
        let mut at = 0usize;
        for nal in nals {
            let start = nal.as_ptr() as usize - data.as_ptr() as usize;
            out.extend_from_slice(data.get(at..start)?);
            at = start + nal.len();
            let head = *nal.first()?;
            let layer = ((u16::from(head) & 1) << 5) | u16::from(*nal.get(1)? >> 3);
            let kind = (head >> 1) & 0x3F;
            if layer != 0 && kind < 41 {
                return None;
            }
            match kind {
                32 => out.extend_from_slice(&self.video_set(nal)?),
                33 => out.extend_from_slice(&self.sequence_set(nal)?),
                34 => out.extend_from_slice(&self.picture_set(nal)?),
                0..=9 | 16..=21 => out.extend_from_slice(&self.slice(nal, kind)?),
                10..=15 | 22..=31 => return None,
                39 | 40 => out.extend_from_slice(&self.sei(nal)?),
                _ => out.extend_from_slice(nal),
            }
        }
        out.extend_from_slice(data.get(at..)?);
        Some(out)
    }

    fn video_set(&mut self, nal: &[u8]) -> Option<Vec<u8>> {
        let r = Rbsp::new(nal.get(2..)?);
        let old = r.clone().u(4)?;
        let new = allocate(&mut self.vps, u64::from(self.used.vps), old, 16)?;
        let mut w = Out::default();
        w.put(u32::from(new), 4);
        w.copy(&r, 4, r.stop_bit()? + 1);
        Some(w.nal(&nal[..2]))
    }

    fn sequence_set(&mut self, nal: &[u8]) -> Option<Vec<u8>> {
        let r = Rbsp::new(nal.get(2..)?);
        let mut b = r.clone();
        let ids = sequence_ids(&mut b)?;
        let seq = read_seq(&mut b, ids.profile, ids.sub_layers)?;
        let vps = (*self.vps.get(ids.vps as usize)?)?;
        let new = allocate(&mut self.sps, u64::from(self.used.sps), ids.sps, 16)?;
        let mut w = Out::default();
        w.put(u32::from(vps), 4);
        w.copy(&r, 4, ids.at);
        w.ue(u32::from(new));
        w.copy(&r, ids.after, r.stop_bit()? + 1);
        self.seq.insert(ids.sps, seq);
        Some(w.nal(&nal[..2]))
    }

    fn picture_set(&mut self, nal: &[u8]) -> Option<Vec<u8>> {
        let r = Rbsp::new(nal.get(2..)?);
        let mut b = r.clone();
        let old = b.ue()?;
        let sps = b.ue()?;
        let after = b.position();
        let pic = read_pic(&mut b, sps)?;
        let to_sps = (*self.sps.get(sps as usize)?)?;
        if !self.seq.contains_key(&sps) {
            return None;
        }
        let new = allocate(&mut self.pps, self.used.pps, old, 64)?;
        let mut w = Out::default();
        w.ue(u32::from(new));
        w.ue(u32::from(to_sps));
        w.copy(&r, after, r.stop_bit()? + 1);
        self.pic.insert(old, pic);
        Some(w.nal(&nal[..2]))
    }

    fn slice(&self, nal: &[u8], kind: u8) -> Option<Vec<u8>> {
        let payload = nal.get(2..)?;
        let r = Rbsp::new(payload);
        let mut b = r.clone();
        let first = b.u(1)? == 1;
        if (16..=23).contains(&kind) {
            b.skip(1)?; // no_output_of_prior_pics_flag
        }
        let at = b.position();
        let old = b.ue()?;
        let after = b.position();
        let pic = self.pic.get(&old)?;
        let seq = self.seq.get(&pic.sps)?;
        let new = (*self.pps.get(old as usize)?)?;
        let end = slice_header(&mut b, kind, first, pic, seq)?;
        // byte_alignment(): a one, then zeros to the byte. Met anywhere else,
        // the header was not read as it was written.
        if b.u(1)? != 1 {
            return None;
        }
        while !b.position().is_multiple_of(8) {
            if b.u(1)? != 0 {
                return None;
            }
        }
        let data = b.position() / 8;
        let mut w = Out::default();
        w.copy(&r, 0, at);
        w.ue(u32::from(new));
        w.copy(&r, after, end);
        w.put(1, 1);
        w.align();
        // The slice data is the picture's own bytes, emulation prevention
        // included -- entry point offsets count them. The header ends in a
        // byte with its alignment bit set, so no prevention byte stands
        // between the two, in either version.
        let mut out = nal[..2].to_vec();
        escape(&w.bytes, &mut out);
        out.extend_from_slice(payload.get(escaped_index(payload, data)?..)?);
        Some(out)
    }

    /// An SEI NAL of the encoder's: as it is where it names no set, else
    /// with its buffering period and active parameter sets messages naming
    /// the sets as they were written.
    fn sei(&self, nal: &[u8]) -> Option<Vec<u8>> {
        if sei_names_no_set(nal) {
            return Some(nal.to_vec());
        }
        let rbsp = Rbsp::new(nal.get(2..)?).data;
        let mut w = Vec::with_capacity(rbsp.len() + 4);
        let mut i = 0;
        loop {
            if i + 1 == rbsp.len() && rbsp[i] == 0x80 {
                break;
            }
            let kind = sei_number(&rbsp, &mut i)?;
            let size = sei_number(&rbsp, &mut i)?;
            let payload = rbsp.get(i..i.checked_add(size)?)?;
            i += size;
            let payload = match kind {
                0 => self.buffering_period(payload)?,
                129 => self.active_sets(payload)?,
                133 => return None,
                _ => payload.to_vec(),
            };
            for v in [kind, payload.len()] {
                w.extend(std::iter::repeat_n(0xFF, v / 255));
                w.push((v % 255) as u8);
            }
            w.extend_from_slice(&payload);
        }
        w.push(0x80);
        let mut out = nal[..2].to_vec();
        escape(&w, &mut out);
        Some(out)
    }

    /// `active_parameter_sets()` (D.2.21), single layer: the video set and
    /// every sequence set it lists, as written.
    fn active_sets(&self, payload: &[u8]) -> Option<Vec<u8>> {
        let mut r = Rbsp { data: payload.to_vec(), pos: 0 };
        let vps = r.u(4)?;
        let flags = r.u(2)?;
        let n = r.ue()?;
        if n > 15 {
            return None;
        }
        let mut w = Out::default();
        w.put(u32::from((*self.vps.get(vps as usize)?)?), 4);
        w.put(flags, 2);
        w.ue(n);
        for _ in 0..=n {
            let sps = r.ue()?;
            w.ue(u32::from((*self.sps.get(sps as usize)?)?));
        }
        only_alignment(&r).then(|| w.payload())
    }

    /// `buffering_period()` (D.2.2): its sequence set as written. The rest
    /// is copied; its length comes from that set's HRD.
    fn buffering_period(&self, payload: &[u8]) -> Option<Vec<u8>> {
        let mut r = Rbsp { data: payload.to_vec(), pos: 0 };
        let sps = r.ue()?;
        let after = r.position();
        let hrd = self.seq.get(&sps)?.hrd.as_ref()?;
        let irap = !hrd.sub_pic && r.u(1)? == 1;
        if irap {
            r.skip(hrd.au_length + hrd.dpb_length)?;
        }
        r.skip(1 + hrd.au_length)?; // concatenation_flag, au_cpb_removal_delay_delta_minus1
        let each = if hrd.sub_pic || irap { 4 } else { 2 };
        let parts = usize::from(hrd.nal) + usize::from(hrd.vcl);
        r.skip(parts * hrd.cpb_count * each * hrd.initial_length)?;
        // Anything more (use_alt_cpb_params_flag, an extension) is not
        // rewritten.
        if !only_alignment(&r) {
            return None;
        }
        let mut w = Out::default();
        w.ue(u32::from((*self.sps.get(sps as usize)?)?));
        w.copy(&r, after, r.position());
        Some(w.payload())
    }
}

/// An SEI message's type or size: 0xFF bytes, each 255, then the rest.
fn sei_number(rbsp: &[u8], i: &mut usize) -> Option<usize> {
    let mut v = 0usize;
    while rbsp.get(*i) == Some(&0xFF) {
        v += 255;
        *i += 1;
    }
    v += usize::from(*rbsp.get(*i)?);
    *i += 1;
    Some(v)
}

/// Whether an SEI payload read up to `r`'s position holds nothing more than
/// its alignment: a one and zeros to the byte where the position is not on
/// one, else nothing at all.
fn only_alignment(r: &Rbsp) -> bool {
    let at = r.position();
    let len = r.data.len() * 8;
    if at.is_multiple_of(8) {
        return at == len;
    }
    let end = (at / 8 + 1) * 8;
    end == len && r.bit(at) == Some(1) && (at + 1..end).all(|b| r.bit(b) == Some(0))
}

/// The encoder's number `old` as written, given the lowest number from one
/// up that the recording does not use and no other of the encoder's has
/// taken. Never 0, so that a cut of a cut whose head was re-encoded does
/// not take the number its copies use (as [`super::seam_set_id`] for H.264).
fn allocate(map: &mut [Option<u8>], used: u64, old: u32, count: u32) -> Option<u8> {
    let slot = map.get_mut(old as usize)?;
    if let Some(new) = *slot {
        return Some(new);
    }
    let taken = |i: u32| used & (1u64 << i) != 0;
    let new = (1..count).find(|&i| !taken(i) && !map.contains(&Some(i as u8)))? as u8;
    map[old as usize] = Some(new);
    Some(new)
}

/// Whether an SEI NAL names no parameter set: neither a buffering period (0)
/// nor active parameter sets (129), nor a nesting (133) that could hold one.
fn sei_names_no_set(nal: &[u8]) -> bool {
    let Some(payload) = nal.get(2..) else { return false };
    let rbsp = Rbsp::new(payload).data;
    let mut i = 0;
    while i < rbsp.len() {
        if i + 1 == rbsp.len() && rbsp[i] == 0x80 {
            return true; // rbsp_trailing_bits
        }
        let mut kind = 0usize;
        while rbsp.get(i) == Some(&0xFF) {
            kind += 255;
            i += 1;
        }
        let Some(&k) = rbsp.get(i) else { return false };
        kind += usize::from(k);
        i += 1;
        let mut size = 0usize;
        while rbsp.get(i) == Some(&0xFF) {
            size += 255;
            i += 1;
        }
        let Some(&s) = rbsp.get(i) else { return false };
        size += usize::from(s);
        i += 1;
        if matches!(kind, 0 | 129 | 133) {
            return false;
        }
        i += size;
    }
    true
}

/// A NAL payload's bits with the emulation prevention bytes taken out.
#[derive(Clone)]
struct Rbsp {
    data: Vec<u8>,
    pos: usize,
}

impl Rbsp {
    fn new(escaped: &[u8]) -> Self {
        let mut data = Vec::with_capacity(escaped.len());
        let mut zeros = 0;
        for &b in escaped {
            if zeros >= 2 && b == 3 {
                zeros = 0;
                continue;
            }
            data.push(b);
            zeros = if b == 0 { zeros + 1 } else { 0 };
        }
        Rbsp { data, pos: 0 }
    }

    fn position(&self) -> usize {
        self.pos
    }

    fn bit(&self, at: usize) -> Option<u32> {
        let byte = *self.data.get(at >> 3)?;
        Some(u32::from((byte >> (7 - (at & 7))) & 1))
    }

    fn u(&mut self, n: usize) -> Option<u32> {
        if n > 32 {
            return None;
        }
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | self.bit(self.pos)?;
            self.pos += 1;
        }
        Some(v)
    }

    fn skip(&mut self, n: usize) -> Option<()> {
        self.pos = self.pos.checked_add(n)?;
        (self.pos <= self.data.len() * 8).then_some(())
    }

    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0usize;
        while self.u(1)? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        if zeros == 0 {
            return Some(0);
        }
        ((1u32 << zeros) - 1).checked_add(self.u(zeros)?)
    }

    fn se(&mut self) -> Option<i32> {
        let k = self.ue()?;
        Some(if k % 2 == 1 { k.div_ceil(2) as i32 } else { -((k / 2) as i32) })
    }

    /// The rbsp_stop_one_bit: the last bit set.
    fn stop_bit(&self) -> Option<usize> {
        let last = self.data.iter().rposition(|&b| b != 0)?;
        Some(last * 8 + 7 - self.data[last].trailing_zeros() as usize)
    }
}

/// Where the escaped payload's byte for unescaped byte `k` is.
fn escaped_index(escaped: &[u8], k: usize) -> Option<usize> {
    let mut zeros = 0;
    let mut n = 0usize;
    for (i, &b) in escaped.iter().enumerate() {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        if n == k {
            return Some(i);
        }
        n += 1;
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
    (n == k).then_some(escaped.len())
}

/// `rbsp` with emulation prevention bytes put in, after a header that ends
/// in a byte other than 0.
fn escape(rbsp: &[u8], out: &mut Vec<u8>) {
    let mut zeros = 0;
    for &b in rbsp {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        out.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
    if rbsp.last() == Some(&0) {
        out.push(3);
    }
}

/// Bits being written.
#[derive(Default)]
struct Out {
    bytes: Vec<u8>,
    bits: usize,
}

impl Out {
    fn put(&mut self, v: u32, n: usize) {
        for i in (0..n).rev() {
            if self.bits.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if (v >> i) & 1 == 1 {
                let last = self.bytes.len() - 1;
                self.bytes[last] |= 0x80 >> (self.bits % 8);
            }
            self.bits += 1;
        }
    }

    fn ue(&mut self, v: u32) {
        let x = u64::from(v) + 1;
        let len = 64 - x.leading_zeros() as usize;
        self.put(0, len - 1);
        for i in (0..len).rev() {
            self.put(((x >> i) & 1) as u32, 1);
        }
    }

    /// Bits `from..to` of `r`, as they are.
    fn copy(&mut self, r: &Rbsp, from: usize, to: usize) {
        for at in from..to {
            self.put(r.bit(at).unwrap_or(0), 1);
        }
    }

    fn align(&mut self) {
        while !self.bits.is_multiple_of(8) {
            self.put(0, 1);
        }
    }

    /// An SEI payload: these bits, and where they do not end on a byte, a
    /// one and zeros to it (`payload_bit_equal_to_one`).
    fn payload(mut self) -> Vec<u8> {
        if !self.bits.is_multiple_of(8) {
            self.put(1, 1);
            self.align();
        }
        self.bytes
    }

    /// A parameter set: these bits, which end on its stop bit, padded and
    /// escaped behind `head`.
    fn nal(mut self, head: &[u8]) -> Vec<u8> {
        self.align();
        let mut out = head.to_vec();
        escape(&self.bytes, &mut out);
        out
    }
}

fn ceil_log2(x: u64) -> usize {
    if x <= 1 {
        0
    } else {
        64 - (x - 1).leading_zeros() as usize
    }
}

/// What a sequence set's opening says, and where its own number is.
struct SequenceIds {
    vps: u32,
    sps: u32,
    profile: u32,
    /// `sps_max_sub_layers_minus1 + 1`.
    sub_layers: usize,
    /// Bit positions of `sps_seq_parameter_set_id`.
    at: usize,
    after: usize,
}

fn sequence_ids(r: &mut Rbsp) -> Option<SequenceIds> {
    let vps = r.u(4)?;
    let max_sub = r.u(3)? as usize;
    r.skip(1)?; // sps_temporal_id_nesting_flag
    r.skip(3)?; // general_profile_space, general_tier_flag
    let profile = r.u(5)?;
    r.skip(32 + 48 + 8)?; // compatibility, constraint flags, general_level_idc
    let mut present = Vec::with_capacity(max_sub);
    for _ in 0..max_sub {
        present.push((r.u(1)? == 1, r.u(1)? == 1));
    }
    if max_sub > 0 {
        r.skip(2 * (8 - max_sub))?;
    }
    for (p, l) in present {
        if p {
            r.skip(88)?;
        }
        if l {
            r.skip(8)?;
        }
    }
    let at = r.position();
    let sps = r.ue()?;
    Some(SequenceIds { vps, sps, profile, sub_layers: max_sub + 1, at, after: r.position() })
}

/// A reference picture set: the pictures before (`s0`) and after (`s1`),
/// each as its distance and whether the picture is used by the current one.
#[derive(Clone, Default)]
struct Rps {
    s0: Vec<(i32, bool)>,
    s1: Vec<(i32, bool)>,
}

/// What a slice header of the encoder's is read against, from its sequence set.
struct Seq {
    chroma: u32,
    separate_planes: bool,
    address_bits: usize,
    poc_bits: usize,
    sets: Vec<Rps>,
    /// `used_by_curr_pic_lt_sps_flag` of each long-term picture the set
    /// lists, where long-term pictures are allowed at all.
    long_term: Option<Vec<bool>>,
    temporal_mvp: bool,
    sao: bool,
    /// Where the set describes an HRD: what its buffering period SEI is
    /// read against.
    hrd: Option<Hrd>,
}

/// The lengths a buffering period SEI is written in, from `hrd_parameters()`
/// (E.2.2) of the sequence set it names.
struct Hrd {
    nal: bool,
    vcl: bool,
    sub_pic: bool,
    initial_length: usize,
    au_length: usize,
    dpb_length: usize,
    cpb_count: usize,
}

/// The HRD of a sequence set, read from just past
/// `sps_temporal_mvp_enabled_flag`; `None` where it has none, or one this
/// does not read (sub-layers that count their buffers differently).
fn vui_hrd(r: &mut Rbsp, sub_layers: usize) -> Option<Hrd> {
    r.skip(1)?; // strong_intra_smoothing_enabled_flag
    if r.u(1)? == 0 {
        return None; // vui_parameters_present_flag
    }
    if r.u(1)? == 1 && r.u(8)? == 255 {
        r.skip(32)?; // sar_width, sar_height
    }
    if r.u(1)? == 1 {
        r.skip(1)?; // overscan_appropriate_flag
    }
    if r.u(1)? == 1 {
        r.skip(4)?; // video_format, video_full_range_flag
        if r.u(1)? == 1 {
            r.skip(24)?; // colour_primaries, transfer, matrix
        }
    }
    if r.u(1)? == 1 {
        r.ue()?;
        r.ue()?; // chroma_sample_loc_type top and bottom
    }
    r.skip(3)?; // neutral_chroma_indication, field_seq, frame_field_info_present
    if r.u(1)? == 1 {
        for _ in 0..4 {
            r.ue()?; // default display window
        }
    }
    if r.u(1)? == 0 {
        return None; // vui_timing_info_present_flag
    }
    r.skip(64)?; // num_units_in_tick, time_scale
    if r.u(1)? == 1 {
        r.ue()?; // num_ticks_poc_diff_one_minus1
    }
    if r.u(1)? == 0 {
        return None; // vui_hrd_parameters_present_flag
    }
    let nal = r.u(1)? == 1;
    let vcl = r.u(1)? == 1;
    let (mut sub_pic, mut initial_length, mut au_length, mut dpb_length) = (false, 24, 24, 24);
    if nal || vcl {
        sub_pic = r.u(1)? == 1;
        if sub_pic {
            r.skip(8 + 5 + 1 + 5)?;
        }
        r.skip(8)?; // bit_rate_scale, cpb_size_scale
        if sub_pic {
            r.skip(4)?; // cpb_size_du_scale
        }
        initial_length = r.u(5)? as usize + 1;
        au_length = r.u(5)? as usize + 1;
        dpb_length = r.u(5)? as usize + 1;
    }
    let mut counts = Vec::with_capacity(sub_layers);
    for _ in 0..sub_layers {
        let within = r.u(1)? == 1 || r.u(1)? == 1; // fixed_pic_rate general, within CVS
        let low_delay = if within {
            r.ue()?; // elemental_duration_in_tc_minus1
            false
        } else {
            r.u(1)? == 1
        };
        let count = if low_delay { 1 } else { r.ue()? as usize + 1 };
        if count > 32 {
            return None;
        }
        for _ in 0..usize::from(nal) + usize::from(vcl) {
            for _ in 0..count {
                r.ue()?;
                r.ue()?;
                if sub_pic {
                    r.ue()?;
                    r.ue()?;
                }
                r.skip(1)?; // cbr_flag
            }
        }
        counts.push(count);
    }
    let cpb_count = *counts.first()?;
    if counts.iter().any(|&c| c != cpb_count) {
        return None;
    }
    Some(Hrd { nal, vcl, sub_pic, initial_length, au_length, dpb_length, cpb_count })
}

/// What a slice header of the encoder's is read against, from its picture set.
struct Pic {
    sps: u32,
    dependent_slices: bool,
    output_flag: bool,
    extra_bits: usize,
    cabac_init: bool,
    l0: u32,
    l1: u32,
    chroma_qp_offsets: bool,
    weighted_pred: bool,
    weighted_bipred: bool,
    entry_points: bool,
    loop_filter_across_slices: bool,
    deblocking_override: bool,
    deblocking_disabled: bool,
    lists_modification: bool,
    header_extension: bool,
    chroma_qp_offset_list: bool,
}

/// The rest of a sequence set, from just past its number. Only the
/// profiles libx265 writes (Main, Main 10, Main Still Picture, the range
/// extensions): the others add syntax to a slice header that is not read here.
fn read_seq(r: &mut Rbsp, profile: u32, sub_layers: usize) -> Option<Seq> {
    if !(1..=4).contains(&profile) {
        return None;
    }
    let chroma_format = r.ue()?;
    let separate_planes = chroma_format == 3 && r.u(1)? == 1;
    let width = u64::from(r.ue()?);
    let height = u64::from(r.ue()?);
    if r.u(1)? == 1 {
        for _ in 0..4 {
            r.ue()?;
        }
    }
    r.ue()?; // bit_depth_luma_minus8
    r.ue()?; // bit_depth_chroma_minus8
    let poc_bits = r.ue()? as usize + 4;
    if poc_bits > 16 {
        return None;
    }
    // sps_sub_layer_ordering_info_present_flag
    let subs = if r.u(1)? == 1 { sub_layers } else { 1 };
    for _ in 0..subs {
        r.ue()?;
        r.ue()?;
        r.ue()?;
    }
    let min_cb = r.ue()? as usize + 3;
    let ctb = min_cb + r.ue()? as usize;
    if ctb > 6 || width == 0 || height == 0 {
        return None;
    }
    for _ in 0..4 {
        r.ue()?; // transform block sizes, the two hierarchy depths
    }
    if r.u(1)? == 1 && r.u(1)? == 1 {
        scaling_list_data(r)?;
    }
    r.skip(1)?; // amp_enabled_flag
    let sao = r.u(1)? == 1;
    if r.u(1)? == 1 {
        r.skip(8)?;
        r.ue()?;
        r.ue()?;
        r.skip(1)?;
    }
    let count = r.ue()? as usize;
    if count > 64 {
        return None;
    }
    let mut sets = Vec::with_capacity(count);
    for i in 0..count {
        let set = st_ref_pic_set(r, i, count, &sets)?;
        sets.push(set);
    }
    let long_term = if r.u(1)? == 1 {
        let n = r.ue()? as usize;
        if n > 32 {
            return None;
        }
        let mut used = Vec::with_capacity(n);
        for _ in 0..n {
            r.skip(poc_bits)?;
            used.push(r.u(1)? == 1);
        }
        Some(used)
    } else {
        None
    };
    let temporal_mvp = r.u(1)? == 1;
    // On a copy: a set whose VUI this cannot read is renumbered as before,
    // only its buffering periods cannot be.
    let hrd = vui_hrd(&mut r.clone(), sub_layers);
    let side = 1u64 << ctb;
    let ctbs = width.div_ceil(side) * height.div_ceil(side);
    Some(Seq {
        chroma: if separate_planes { 0 } else { chroma_format },
        separate_planes,
        address_bits: ceil_log2(ctbs),
        poc_bits,
        sets,
        long_term,
        temporal_mvp,
        sao,
        hrd,
    })
}

fn scaling_list_data(r: &mut Rbsp) -> Option<()> {
    for size in 0..4usize {
        let step = if size == 3 { 3 } else { 1 };
        let mut matrix = 0;
        while matrix < 6 {
            if r.u(1)? == 0 {
                r.ue()?;
            } else {
                let coefficients = std::cmp::min(64, 1 << (4 + (size << 1)));
                if size > 1 {
                    r.se()?;
                }
                for _ in 0..coefficients {
                    r.se()?;
                }
            }
            matrix += step;
        }
    }
    Some(())
}

/// `st_ref_pic_set(idx)`, derived as the standard derives it (7.4.8): a set
/// predicted from another needs that one's distances, not just its count.
fn st_ref_pic_set(r: &mut Rbsp, idx: usize, count: usize, sets: &[Rps]) -> Option<Rps> {
    if idx != 0 && r.u(1)? == 1 {
        let back = if idx == count { r.ue()? as usize + 1 } else { 1 };
        let from = sets.get(idx.checked_sub(back)?)?;
        let sign = r.u(1)?;
        let abs = r.ue()?;
        if abs >= 1 << 15 {
            return None;
        }
        let delta = if sign == 1 { -(abs as i32 + 1) } else { abs as i32 + 1 };
        let n = from.s0.len() + from.s1.len();
        let mut used = Vec::with_capacity(n + 1);
        let mut keep = Vec::with_capacity(n + 1);
        for _ in 0..=n {
            let u = r.u(1)? == 1;
            used.push(u);
            keep.push(u || r.u(1)? == 1);
        }
        let neg = from.s0.len();
        let mut s0 = Vec::new();
        let mut s1 = Vec::new();
        for j in (0..from.s1.len()).rev() {
            let d = from.s1[j].0 + delta;
            if d < 0 && keep[neg + j] {
                s0.push((d, used[neg + j]));
            }
        }
        if delta < 0 && keep[n] {
            s0.push((delta, used[n]));
        }
        for j in 0..neg {
            let d = from.s0[j].0 + delta;
            if d < 0 && keep[j] {
                s0.push((d, used[j]));
            }
        }
        for j in (0..neg).rev() {
            let d = from.s0[j].0 + delta;
            if d > 0 && keep[j] {
                s1.push((d, used[j]));
            }
        }
        if delta > 0 && keep[n] {
            s1.push((delta, used[n]));
        }
        for j in 0..from.s1.len() {
            let d = from.s1[j].0 + delta;
            if d > 0 && keep[neg + j] {
                s1.push((d, used[neg + j]));
            }
        }
        if s0.len() + s1.len() > 32 {
            return None;
        }
        return Some(Rps { s0, s1 });
    }
    let negative = r.ue()?;
    let positive = r.ue()?;
    if negative > 16 || positive > 16 {
        return None;
    }
    let mut rps = Rps::default();
    let mut at = 0i32;
    for _ in 0..negative {
        let d = r.ue()?;
        if d >= 1 << 15 {
            return None;
        }
        at -= d as i32 + 1;
        rps.s0.push((at, r.u(1)? == 1));
    }
    at = 0;
    for _ in 0..positive {
        let d = r.ue()?;
        if d >= 1 << 15 {
            return None;
        }
        at += d as i32 + 1;
        rps.s1.push((at, r.u(1)? == 1));
    }
    Some(rps)
}

/// The rest of a picture set, from just past its two numbers.
fn read_pic(r: &mut Rbsp, sps: u32) -> Option<Pic> {
    let dependent_slices = r.u(1)? == 1;
    let output_flag = r.u(1)? == 1;
    let extra_bits = r.u(3)? as usize;
    r.skip(1)?; // sign_data_hiding_enabled_flag
    let cabac_init = r.u(1)? == 1;
    let l0 = r.ue()?;
    let l1 = r.ue()?;
    if l0 > 14 || l1 > 14 {
        return None;
    }
    r.se()?; // init_qp_minus26
    r.skip(1)?; // constrained_intra_pred_flag
    let transform_skip = r.u(1)? == 1;
    if r.u(1)? == 1 {
        r.ue()?; // diff_cu_qp_delta_depth
    }
    r.se()?;
    r.se()?;
    let chroma_qp_offsets = r.u(1)? == 1;
    let weighted_pred = r.u(1)? == 1;
    let weighted_bipred = r.u(1)? == 1;
    r.skip(1)?; // transquant_bypass_enabled_flag
    let tiles = r.u(1)? == 1;
    let sync = r.u(1)? == 1;
    if tiles {
        let columns = r.ue()?;
        let rows = r.ue()?;
        if columns > 64 || rows > 64 {
            return None;
        }
        if r.u(1)? == 0 {
            for _ in 0..columns + rows {
                r.ue()?;
            }
        }
        r.skip(1)?; // loop_filter_across_tiles_enabled_flag
    }
    let loop_filter_across_slices = r.u(1)? == 1;
    let (mut deblocking_override, mut deblocking_disabled) = (false, false);
    if r.u(1)? == 1 {
        deblocking_override = r.u(1)? == 1;
        deblocking_disabled = r.u(1)? == 1;
        if !deblocking_disabled {
            r.se()?;
            r.se()?;
        }
    }
    if r.u(1)? == 1 {
        scaling_list_data(r)?;
    }
    let lists_modification = r.u(1)? == 1;
    r.ue()?; // log2_parallel_merge_level_minus2
    let header_extension = r.u(1)? == 1;
    let mut chroma_qp_offset_list = false;
    if r.u(1)? == 1 {
        let range = r.u(1)? == 1;
        // Multi-layer, 3D and screen content: each adds to the slice header.
        if r.u(3)? != 0 {
            return None;
        }
        r.skip(4)?; // pps_extension_4bits
        if range {
            if transform_skip {
                r.ue()?;
            }
            r.skip(1)?; // cross_component_prediction_enabled_flag
            chroma_qp_offset_list = r.u(1)? == 1;
        }
    }
    Some(Pic {
        sps,
        dependent_slices,
        output_flag,
        extra_bits,
        cabac_init,
        l0,
        l1,
        chroma_qp_offsets,
        weighted_pred,
        weighted_bipred,
        entry_points: tiles || sync,
        loop_filter_across_slices,
        deblocking_override,
        deblocking_disabled,
        lists_modification,
        header_extension,
        chroma_qp_offset_list,
    })
}

/// A slice segment header from just past its picture set number to where
/// its `byte_alignment()` begins (7.3.6.1).
fn slice_header(r: &mut Rbsp, kind: u8, first: bool, pic: &Pic, seq: &Seq) -> Option<usize> {
    let mut dependent = false;
    if !first {
        if pic.dependent_slices {
            dependent = r.u(1)? == 1;
        }
        r.skip(seq.address_bits)?;
    }
    if !dependent {
        r.skip(pic.extra_bits)?;
        let slice_type = r.ue()?;
        if slice_type > 2 {
            return None;
        }
        if pic.output_flag {
            r.skip(1)?;
        }
        if seq.separate_planes {
            r.skip(2)?;
        }
        let mut temporal_mvp = false;
        let mut total = 0usize;
        if kind != 19 && kind != 20 {
            r.skip(seq.poc_bits)?;
            let current = if r.u(1)? == 0 {
                st_ref_pic_set(r, seq.sets.len(), seq.sets.len(), &seq.sets)?
            } else {
                let n = seq.sets.len();
                let i = if n > 1 { r.u(ceil_log2(n as u64))? as usize } else { 0 };
                seq.sets.get(i)?.clone()
            };
            total = current.s0.iter().chain(&current.s1).filter(|(_, used)| *used).count();
            if let Some(listed) = &seq.long_term {
                let from_sps = if listed.is_empty() { 0 } else { r.ue()? as usize };
                let own = r.ue()? as usize;
                if from_sps > listed.len() || own > 32 {
                    return None;
                }
                for i in 0..from_sps + own {
                    let used = if i < from_sps {
                        let k = if listed.len() > 1 {
                            r.u(ceil_log2(listed.len() as u64))? as usize
                        } else {
                            0
                        };
                        *listed.get(k)?
                    } else {
                        r.skip(seq.poc_bits)?;
                        r.u(1)? == 1
                    };
                    if used {
                        total += 1;
                    }
                    if r.u(1)? == 1 {
                        r.ue()?; // delta_poc_msb_cycle_lt
                    }
                }
            }
            if seq.temporal_mvp {
                temporal_mvp = r.u(1)? == 1;
            }
        }
        let (mut sao_luma, mut sao_chroma) = (false, false);
        if seq.sao {
            sao_luma = r.u(1)? == 1;
            if seq.chroma != 0 {
                sao_chroma = r.u(1)? == 1;
            }
        }
        if slice_type != 2 {
            let b = slice_type == 0;
            let (mut l0, mut l1) = (pic.l0, pic.l1);
            if r.u(1)? == 1 {
                l0 = r.ue()?;
                if b {
                    l1 = r.ue()?;
                }
            }
            if l0 > 14 || l1 > 14 {
                return None;
            }
            if pic.lists_modification && total > 1 {
                let bits = ceil_log2(total as u64);
                if r.u(1)? == 1 {
                    r.skip(bits * (l0 as usize + 1))?;
                }
                if b && r.u(1)? == 1 {
                    r.skip(bits * (l1 as usize + 1))?;
                }
            }
            if b {
                r.skip(1)?; // mvd_l1_zero_flag
            }
            if pic.cabac_init {
                r.skip(1)?;
            }
            if temporal_mvp {
                let from_l0 = if b { r.u(1)? == 1 } else { true };
                if (from_l0 && l0 > 0) || (!from_l0 && l1 > 0) {
                    r.ue()?; // collocated_ref_idx
                }
            }
            if (pic.weighted_pred && !b) || (pic.weighted_bipred && b) {
                pred_weight_table(r, seq.chroma, l0, b.then_some(l1))?;
            }
            r.ue()?; // five_minus_max_num_merge_cand
        }
        r.se()?; // slice_qp_delta
        if pic.chroma_qp_offsets {
            r.se()?;
            r.se()?;
        }
        if pic.chroma_qp_offset_list {
            r.skip(1)?;
        }
        let overridden = pic.deblocking_override && r.u(1)? == 1;
        let mut disabled = pic.deblocking_disabled;
        if overridden {
            disabled = r.u(1)? == 1;
            if !disabled {
                r.se()?;
                r.se()?;
            }
        }
        if pic.loop_filter_across_slices && (sao_luma || sao_chroma || !disabled) {
            r.skip(1)?;
        }
    }
    if pic.entry_points {
        let n = r.ue()? as usize;
        if n > 0 {
            let len = r.ue()? as usize + 1;
            if len > 32 {
                return None;
            }
            r.skip(len.checked_mul(n)?)?;
        }
    }
    if pic.header_extension {
        let n = r.ue()? as usize;
        r.skip(n.checked_mul(8)?)?;
    }
    Some(r.position())
}

fn pred_weight_table(r: &mut Rbsp, chroma: u32, l0: u32, l1: Option<u32>) -> Option<()> {
    r.ue()?; // luma_log2_weight_denom
    if chroma != 0 {
        r.se()?;
    }
    for count in std::iter::once(l0).chain(l1) {
        let n = count as usize + 1;
        let mut luma = Vec::with_capacity(n);
        for _ in 0..n {
            luma.push(r.u(1)? == 1);
        }
        let mut chromas = vec![false; n];
        if chroma != 0 {
            for c in chromas.iter_mut() {
                *c = r.u(1)? == 1;
            }
        }
        for i in 0..n {
            if luma[i] {
                r.se()?;
                r.se()?;
            }
            if chromas[i] {
                for _ in 0..4 {
                    r.se()?;
                }
            }
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ffmpeg_next as ff;

    #[test]
    fn numbers_are_taken_from_the_free_ones() {
        let mut map = [None; 16];
        assert_eq!(allocate(&mut map, 0b1, 0, 16), Some(1));
        assert_eq!(allocate(&mut map, 0b1, 0, 16), Some(1));
        assert_eq!(allocate(&mut map, 0b1, 3, 16), Some(2));
        let mut map = [None; 16];
        assert_eq!(allocate(&mut map, 0b111, 0, 16), Some(3));
        let mut map = [None; 16];
        assert_eq!(allocate(&mut map, 0xFFFE, 0, 16), None);
        let mut out = Out::default();
        for v in [0, 1, 2, 3, 6, 7, 14, 15, 63] {
            out.ue(v);
        }
        out.align();
        let mut r = Rbsp { data: out.bytes.clone(), pos: 0 };
        for v in [0, 1, 2, 3, 6, 7, 14, 15, 63] {
            assert_eq!(r.ue(), Some(v));
        }
        let mut e = Vec::new();
        escape(&[0, 0, 1, 0, 0, 0, 5], &mut e);
        assert_eq!(e, [0, 0, 3, 1, 0, 0, 3, 0, 5]);
        assert_eq!(Rbsp::new(&e).data, [0, 0, 1, 0, 0, 0, 5]);
        assert_eq!(escaped_index(&e, 2), Some(3));
        assert_eq!(escaped_index(&e, 5), Some(7));
    }

    /// Pictures that move, and fade, so that the encoder predicts and weighs.
    fn frames(w: u32, h: u32, n: i64) -> Vec<ff::frame::Video> {
        (0..n)
            .map(|i| {
                let mut f = ff::frame::Video::new(ff::format::Pixel::YUV420P, w, h);
                for p in 0..3 {
                    let (pw, ph) = if p == 0 { (w, h) } else { (w / 2, h / 2) };
                    let stride = f.stride(p);
                    let data = f.data_mut(p);
                    for y in 0..ph as usize {
                        for x in 0..pw as usize {
                            let v = (x as i64 * 3 + y as i64 * 2 + i * 5 * (p as i64 + 1)) % 200
                                + if (x / 16 + y / 16 + i as usize).is_multiple_of(3) { 40 } else { 0 }
                                + i * 2;
                            data[y * stride + x] = v.clamp(16, 235) as u8;
                        }
                    }
                }
                f.set_pts(Some(i));
                f
            })
            .collect()
    }

    fn encode(params: &str, w: u32, h: u32, n: i64) -> Option<Vec<ff::Packet>> {
        let codec = ff::encoder::find_by_name("libx265")?;
        let mut enc = ff::codec::context::Context::new_with_codec(codec).encoder().video().ok()?;
        enc.set_width(w);
        enc.set_height(h);
        enc.set_format(ff::format::Pixel::YUV420P);
        enc.set_time_base(ff::Rational::new(1, 25));
        enc.set_frame_rate(Some(ff::Rational::new(25, 1)));
        let mut opts = ff::Dictionary::new();
        // One frame thread: with more, libx265 now and then never comes back
        // from the flush at the end of an encode (a wake-up lost between
        // `setFinalFrameCount` and `rateControlEnd`).
        opts.set("x265-params", &format!("log-level=none:frame-threads=1:{params}"));
        let mut enc = enc.open_as_with(codec, opts).ok()?;
        let mut out = Vec::new();
        let drain = |enc: &mut ff::encoder::video::Encoder, out: &mut Vec<ff::Packet>| {
            let mut p = ff::Packet::empty();
            while enc.receive_packet(&mut p).is_ok() {
                out.push(p.clone());
            }
        };
        for f in frames(w, h, n) {
            enc.send_frame(&f).ok()?;
            drain(&mut enc, &mut out);
        }
        enc.send_eof().ok()?;
        drain(&mut enc, &mut out);
        Some(out)
    }

    fn decode(packets: &[Vec<u8>]) -> Vec<Vec<u8>> {
        let codec = ff::decoder::find(ff::codec::Id::HEVC).unwrap();
        // One thread: a stream whose sets change size or shape midway is
        // what the case before the fix decodes, and FFmpeg's frame threads
        // are not where this test should be looking.
        let mut ctx = ff::codec::context::Context::new_with_codec(codec);
        unsafe {
            (*ctx.as_mut_ptr()).thread_count = 1;
        }
        let mut dec = ctx.decoder().video().unwrap();
        let mut out = Vec::new();
        let mut frame = ff::frame::Video::empty();
        let mut take = |dec: &mut ff::decoder::Video, out: &mut Vec<Vec<u8>>| {
            while dec.receive_frame(&mut frame).is_ok() {
                let mut v = Vec::new();
                for p in 0..3 {
                    v.extend_from_slice(frame.data(p));
                }
                out.push(v);
            }
        };
        for (i, data) in packets.iter().enumerate() {
            let mut p = ff::Packet::copy(data);
            p.set_pts(Some(i as i64));
            let _ = dec.send_packet(&p);
            take(&mut dec, &mut out);
        }
        let _ = dec.send_eof();
        take(&mut dec, &mut out);
        out
    }

    fn ids_in(packets: &[Vec<u8>]) -> Used {
        let mut used = Used::default();
        for p in packets {
            for nal in crate::bitstream::nal_payloads(p, crate::bitstream::NalFraming::AnnexB) {
                used.take(nal);
            }
        }
        used
    }

    /// The parameter sets of a packet, as start codes.
    fn sets_of(packet: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for nal in crate::bitstream::nal_payloads(packet, crate::bitstream::NalFraming::AnnexB) {
            if matches!((nal[0] >> 1) & 0x3F, 32..=34) {
                out.extend_from_slice(&[0, 0, 0, 1]);
                out.extend_from_slice(nal);
            }
        }
        out
    }

    /// A key picture with `sets` put in front of its first slice, after its
    /// own: what `hevc_mp4toannexb` does with an `hvcC`.
    fn with_sets_after(packet: &[u8], sets: &[u8]) -> Vec<u8> {
        let nals = crate::bitstream::nal_payloads(packet, crate::bitstream::NalFraming::AnnexB);
        let mut out = Vec::new();
        let mut put = false;
        for nal in nals {
            let kind = (nal[0] >> 1) & 0x3F;
            if !put && (16..=23).contains(&kind) {
                out.extend_from_slice(sets);
                put = true;
            }
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nal);
        }
        out
    }

    #[test]
    fn a_renumbered_seam_decodes_as_it_was_written() {
        let _ = ff::init();
        // The recording's sets: another encode of the same size, under the
        // same numbers.
        let Some(other) = encode("bframes=0:keyint=1:sao=0:amp=0", 352, 288, 1) else {
            eprintln!("no libx265 here; skipped");
            return;
        };
        let foreign = sets_of(other[0].data().unwrap());
        // No `slices=`: libx265 4.1 crashes on the CI runners when asked for
        // several slices (not on the development machine), and the cut never
        // asks for them.
        for params in [
            "",
            "bframes=8:b-pyramid=1:weightb=1:ref=5",
            "wpp=0:sao=0",
            "keyint=7:min-keyint=7:open-gop=1",
            "deblock=-2,2:rect=1:amp=1:tskip=1",
            "lossless=1",
            "constrained-intra=1:weightp=1:bframes=3:b-adapt=2:limit-refs=0",
        ] {
            let packets: Vec<Vec<u8>> = encode(params, 352, 288, 30)
                .unwrap()
                .iter()
                .map(|p| p.data().unwrap().to_vec())
                .collect();
            let mut renumber = Renumber::new(Used { vps: 1, sps: 1, pps: 1 });
            let written: Vec<Vec<u8>> = packets
                .iter()
                .map(|p| renumber.rewrite(p).unwrap().unwrap_or_else(|| panic!("{params}: not renumbered")))
                .collect();
            assert_eq!(renumber.state, State::On, "{params}");
            let ids = ids_in(&written);
            assert_eq!(ids, Used { vps: 1 << 1, sps: 1 << 1, pps: 1 << 1 }, "{params}");
            let plain = decode(&packets);
            assert_eq!(plain.len(), 30, "{params}");
            assert!(decode(&written) == plain, "{params}: renumbered pictures differ");
            // And read with the recording's sets put after its own, as a
            // remux of an MP4 does: the seam's are no longer replaced.
            let remuxed: Vec<Vec<u8>> = written.iter().map(|p| with_sets_after(p, &foreign)).collect();
            assert!(decode(&remuxed) == plain, "{params}: remuxed pictures differ");
            // Which is what went wrong before.
            let before: Vec<Vec<u8>> = packets.iter().map(|p| with_sets_after(p, &foreign)).collect();
            assert!(decode(&before) != plain, "{params}: the case did not fail before");
        }
    }

    /// Every number a set can be given, each shifting the headers behind it
    /// by its own length: some of them come out with `00 00 0x` in the
    /// rewritten bits, which must be escaped and still decode.
    #[test]
    fn every_number_decodes_as_it_was_written() {
        let _ = ff::init();
        let Some(packets) = encode("bframes=3:keyint=10:min-keyint=10", 352, 288, 30) else {
            return;
        };
        let packets: Vec<Vec<u8>> = packets.iter().map(|p| p.data().unwrap().to_vec()).collect();
        let plain = decode(&packets);
        let prevention = |p: &[u8]| p.windows(3).filter(|w| *w == [0, 0, 3]).count();
        let before: usize = packets.iter().map(|p| prevention(p)).sum();
        let mut escaped = 0;
        for k in 1..64u32 {
            let low = |n: u32| (1u64 << n) - 1;
            let used = Used { vps: low(k % 16) as u16, sps: low((k * 7) % 16) as u16, pps: low(k) };
            let mut renumber = Renumber::new(used);
            let written: Vec<Vec<u8>> =
                packets.iter().map(|p| renumber.rewrite(p).unwrap().unwrap()).collect();
            let ids = ids_in(&written);
            assert_eq!(ids.pps, 1 << k, "{k}");
            assert!(decode(&written) == plain, "{k}: renumbered pictures differ");
            if written.iter().map(|p| prevention(p)).sum::<usize>() > before {
                escaped += 1;
            }
        }
        eprintln!("numbers whose rewrite added emulation prevention: {escaped} of 63");
    }

    /// The SEI messages of a packet, as (type, payload) in RBSP.
    fn messages(packet: &[u8]) -> Vec<(usize, Vec<u8>)> {
        let mut out = Vec::new();
        for nal in crate::bitstream::nal_payloads(packet, crate::bitstream::NalFraming::AnnexB) {
            if !matches!((nal[0] >> 1) & 0x3F, 39 | 40) {
                continue;
            }
            let rbsp = Rbsp::new(&nal[2..]).data;
            let mut i = 0;
            while i + 1 < rbsp.len() {
                let kind = sei_number(&rbsp, &mut i).unwrap();
                let size = sei_number(&rbsp, &mut i).unwrap();
                out.push((kind, rbsp[i..i + size].to_vec()));
                i += size;
            }
        }
        out
    }

    /// `n` bits of an SEI payload from `from`.
    fn bits(payload: &[u8], from: usize, n: usize) -> Vec<u32> {
        let r = Rbsp { data: payload.to_vec(), pos: 0 };
        (from..from + n).map(|at| r.bit(at).unwrap()).collect()
    }

    /// What a seam of a Dolby Vision recording is encoded with: an HRD, and
    /// so a buffering period and active parameter sets at every key picture,
    /// both naming a sequence set. Each message in an SEI of its own, as
    /// libx265 writes them by default, and all of a picture's in one SEI
    /// beside messages that name no set (`single-sei`, with the encoder's
    /// own user data in front).
    #[test]
    fn an_hrd_s_messages_name_the_sets_as_written() {
        let _ = ff::init();
        for extra in ["", ":single-sei=1:info=1"] {
            hrd_messages(extra);
        }
    }

    fn hrd_messages(extra: &str) {
        let Some(packets) = encode(
            &format!("hrd=1:vbv-maxrate=3000:vbv-bufsize=3000:keyint=10:min-keyint=10:bframes=3{extra}"),
            352,
            288,
            30,
        ) else {
            return;
        };
        let keys: Vec<bool> = packets.iter().map(|p| p.is_key()).collect();
        let packets: Vec<Vec<u8>> = packets.iter().map(|p| p.data().unwrap().to_vec()).collect();
        let mut renumber = Renumber::new(Used { vps: 1, sps: 1, pps: 1 });
        let written: Vec<Vec<u8>> = packets.iter().map(|p| renumber.rewrite(p).unwrap().unwrap()).collect();
        assert_eq!(renumber.state, State::On);
        assert_eq!(ids_in(&written), Used { vps: 1 << 1, sps: 1 << 1, pps: 1 << 1 });
        assert!(decode(&written) == decode(&packets), "renumbered pictures differ");
        if !extra.is_empty() {
            // The key picture's messages really are in one SEI together.
            let seis = crate::bitstream::nal_payloads(&written[0], crate::bitstream::NalFraming::AnnexB)
                .into_iter()
                .filter(|nal| (nal[0] >> 1) & 0x3F == 39)
                .count();
            let kinds: Vec<usize> = messages(&written[0]).iter().map(|(kind, _)| *kind).collect();
            assert_eq!(seis, 1, "{kinds:?}");
            assert!([5, 129, 0].iter().all(|k| kinds.contains(k)), "{kinds:?}");
        }
        let (mut periods, mut actives) = (0, 0);
        for ((a, b), key) in packets.iter().zip(&written).zip(&keys) {
            // libx265's `single-sei` leaves stray bytes ahead of the timing
            // message of a picture that is not a key (its own SEI cannot be
            // read; it names no set and is passed on as it is): only the key
            // pictures' are compared there.
            if !extra.is_empty() && !key {
                continue;
            }
            let (a, b) = (messages(a), messages(b));
            assert_eq!(a.len(), b.len());
            for ((kind, a), (other, b)) in a.iter().zip(&b) {
                assert_eq!(kind, other);
                let (mut ra, mut rb) =
                    (Rbsp { data: a.clone(), pos: 0 }, Rbsp { data: b.clone(), pos: 0 });
                match kind {
                    0 => {
                        assert_eq!((ra.ue(), rb.ue()), (Some(0), Some(1)));
                        // Everything but the last byte is the message's own
                        // (its alignment is at most seven bits), and moved
                        // along by the two bits the number grew by.
                        let n = a.len() * 8 - 8;
                        assert_eq!(bits(a, 1, n), bits(b, 3, n));
                        assert!(b.len() >= a.len() && b.len() <= a.len() + 1);
                        periods += 1;
                    }
                    129 => {
                        assert_eq!((ra.u(4), rb.u(4)), (Some(0), Some(1)));
                        assert_eq!(ra.u(2), rb.u(2));
                        assert_eq!((ra.ue(), rb.ue()), (Some(0), Some(0)));
                        assert_eq!((ra.ue(), rb.ue()), (Some(0), Some(1)));
                        assert!(only_alignment(&ra) && only_alignment(&rb));
                        actives += 1;
                    }
                    _ => assert_eq!(a, b),
                }
            }
        }
        assert!(periods >= 3 && actives >= 3, "{extra}: {periods} buffering periods, {actives} active sets");
    }

    #[test]
    fn a_recording_that_uses_every_number_keeps_the_encoder_s() {
        let _ = ff::init();
        let Some(packets) = encode("", 320, 240, 4) else {
            return;
        };
        let mut renumber = Renumber::new(Used { vps: 1, sps: 0xFFFF, pps: 1 });
        for p in &packets {
            assert!(renumber.rewrite(p.data().unwrap()).unwrap().is_none());
        }
        assert_eq!(renumber.state, State::Off);
        // The numbers a cut of a cut met: never the old seam's.
        let mut renumber = Renumber::new(Used { vps: 0b11, sps: 0b11, pps: 0b11 });
        let first = renumber.rewrite(packets[0].data().unwrap()).unwrap().unwrap();
        assert_eq!(ids_in(&[first]), Used { vps: 1 << 2, sps: 1 << 2, pps: 1 << 2 });
    }
}
