//! The pixel arithmetic a transition is made of.
//!
//! Small, and deliberately the only place any of it is written. A dissolve,
//! a wipe, a slide and a fade are four descriptions of the same operation --
//! for each sample of the output, choose between two numbers or mix them --
//! and what differs between them is one function of where the sample is and
//! how far through the crossing it is. Written four times they would be four
//! places to get the chroma subsampling wrong.
//!
//! ## What a plane is here
//!
//! Every format this touches is planar YUV: one plane of luma at the frame's
//! own size, two of chroma at that size divided by whatever the format
//! subsamples by, and samples that are one byte or two. That covers
//! everything SmartCut decodes -- `yuv420p` off a broadcast, `yuv422p10le`
//! off a professional recorder, `yuv420p10le` off a 4K one. Planar RGB
//! (`gbrp`) is three planes of one size, and is blended as it is; packed RGB
//! (a QuickTime Animation master's `rgb24`, `argb`) is turned into planar RGB
//! around each blend and back ([`working`]). Any other format is refused
//! rather than guessed at: what a transition would do to a frame it does not
//! understand is write nonsense into it and carry on.
//!
//! Two-byte samples are little-endian in every such format libavutil has,
//! and the descriptor says so; what is not little-endian is refused with
//! everything else.

use anyhow::{bail, Result};
use ffmpeg_next as ff;
use crate::input::ReadPackets;

use crate::transition::{Shade, Side};

/// What a frame's planes look like, read once off the format's descriptor.
#[derive(Debug, Clone, Copy)]
pub struct Shape {
    /// Bits per sample: 8 for a broadcast, 10 for a 4K recorder.
    pub depth: u32,
    /// Bytes per sample -- one or two, which is what the loops step by.
    pub step: usize,
    /// How much the chroma planes are divided by, as shifts.
    pub log2_w: u32,
    pub log2_h: u32,
    /// Planar RGB (`gbrp` and its kind) rather than YUV: no chroma, and a
    /// black and a white that are the same number in every plane.
    pub rgb: bool,
    /// How many planes there are: three, or four where the fourth is alpha.
    pub planes: usize,
}

impl Shape {
    /// The width and height of one plane, in samples.
    pub fn plane(&self, width: u32, height: u32, nth: usize) -> (usize, usize) {
        // The alpha plane, where there is one, is at the luma's size.
        if nth == 0 || nth == 3 {
            (width as usize, height as usize)
        } else {
            // Rounded up, as libav sizes them: an odd-sized 4:2:0 picture
            // has a last chroma column and row that cover one luma sample,
            // and rounding down left them untouched by every effect -- a
            // strip of the previous instant down one edge.
            (
                width.div_ceil(1 << self.log2_w).max(1) as usize,
                height.div_ceil(1 << self.log2_h).max(1) as usize,
            )
        }
    }
}

/// What a picture of this format is made of, or why it cannot be blended.
pub fn shape_of(format: ff::format::Pixel) -> Result<Shape> {
    let raw: ff::ffi::AVPixelFormat = format.into();
    let desc = unsafe { ff::ffi::av_pix_fmt_desc_get(raw) };
    if desc.is_null() {
        bail!("libavutil has no description of {format:?}");
    }
    let d = unsafe { &*desc };
    let planar = d.flags & ff::ffi::AV_PIX_FMT_FLAG_PLANAR as u64 != 0;
    let rgb = d.flags & ff::ffi::AV_PIX_FMT_FLAG_RGB as u64 != 0;
    let big_endian = d.flags & ff::ffi::AV_PIX_FMT_FLAG_BE as u64 != 0;
    let depth = u32::from(d.comp[0].depth.max(0) as u16);
    // Three planes of their own, samples at the bottom of their bytes. NV12
    // and its kind flag themselves planar with the chroma interleaved in one
    // plane, and P010 keeps its bits at the top: read as three planes, the
    // first asked for a plane that is not there.
    let three = d.comp[0].plane != d.comp[1].plane && d.comp[1].plane != d.comp[2].plane;
    let low = d.comp[0].shift == 0;
    // Samples that are numbers to add, not floating point: `gbrpf32` (an
    // OpenEXR decode) is planar RGB too, and was mixed two bytes at a time
    // as if its samples were sixteen-bit integers.
    let float = d.flags & ff::ffi::AV_PIX_FMT_FLAG_FLOAT as u64 != 0;
    // Planar RGB is blended as it is, three planes of the same size.
    if !planar || big_endian || float || d.nb_components < 3 || !three || !low {
        bail!(
            "a transition cannot be made in {format:?} pictures: it is made in planar YUV or \
             RGB of whole-number samples (not floating point), or in packed RGB of 8 or 16 \
             bits a sample. Such a recording can still be \
             joined, with no transition between the clips"
        );
    }
    let alpha = d.flags & ff::ffi::AV_PIX_FMT_FLAG_ALPHA as u64 != 0 && d.nb_components == 4;
    // One byte per sample up to eight bits, two above it. Anything the
    // descriptor says is packed into a stride this does not expect is
    // refused above.
    let step = if depth <= 8 { 1 } else { 2 };
    Ok(Shape {
        depth,
        step,
        log2_w: u32::from(d.log2_chroma_w),
        log2_h: u32::from(d.log2_chroma_h),
        rgb,
        planes: if alpha { 4 } else { 3 },
    })
}

/// The planar format a packed RGB picture is blended in, where `format` is
/// one: `gbrp` (or `gbrap` with alpha), sixteen-bit where the samples are
/// wider than eight.
///
/// **A QuickTime Animation master is RGB24, and packed.** Refused, a join of
/// two such recordings with any transition stopped at the crossing, while
/// the window that sets the transition showed it -- that window composites
/// in YUV whatever the master is. The picture is turned into planes and back
/// around each blend; both ways are a rearrangement of the same numbers, so
/// what is not blended comes out as it went in.
fn working(format: ff::format::Pixel) -> Option<ff::format::Pixel> {
    use ff::format::Pixel as P;
    let d = unsafe { ff::ffi::av_pix_fmt_desc_get(format.into()) };
    if d.is_null() {
        return None;
    }
    let d = unsafe { &*d };
    let flag = |f: u32| d.flags & u64::from(f) != 0;
    if !flag(ff::ffi::AV_PIX_FMT_FLAG_RGB as u32)
        || flag(ff::ffi::AV_PIX_FMT_FLAG_PLANAR as u32)
        || flag(ff::ffi::AV_PIX_FMT_FLAG_PAL as u32)
        || flag(ff::ffi::AV_PIX_FMT_FLAG_BITSTREAM as u32)
        || flag(ff::ffi::AV_PIX_FMT_FLAG_HWACCEL as u32)
        || flag(ff::ffi::AV_PIX_FMT_FLAG_FLOAT as u32)
        || d.nb_components < 3
    {
        return None;
    }
    let alpha = flag(ff::ffi::AV_PIX_FMT_FLAG_ALPHA as u32);
    // Eight bits a sample or sixteen, which go into the planes and back
    // exact. The five- and six-bit ones (`rgb565`, `rgb555`) and `x2rgb10`
    // come back with samples moved (measured), and are refused as before.
    let all = |bits: i32| (0..usize::from(d.nb_components)).all(|c| d.comp[c].depth == bits);
    let wide = if all(8) {
        false
    } else if all(16) {
        true
    } else {
        return None;
    };
    Some(match (wide, alpha) {
        (false, false) => P::GBRP,
        (false, true) => P::GBRAP,
        (true, false) => P::GBRP16LE,
        (true, true) => P::GBRAP16LE,
    })
}

/// `frame` in `format`, at its own size, nothing mixed.
fn rearranged(frame: &ff::frame::Video, format: ff::format::Pixel) -> Result<ff::frame::Video> {
    let mut out = ff::frame::Video::new(format, frame.width(), frame.height());
    ff::software::scaling::Context::get(
        frame.format(),
        frame.width(),
        frame.height(),
        format,
        frame.width(),
        frame.height(),
        ff::software::scaling::Flags::POINT | ff::software::scaling::Flags::BITEXACT,
    )?
    .run(frame, &mut out)?;
    out.set_color_range(frame.color_range());
    alpha_as_it_was(frame, &mut out);
    Ok(out)
}

/// **The alpha copied across by hand, where it is eight bits.** libswscale
/// turns `rgba`, `argb` and their kind into `gbrap` with some of the alpha
/// samples one higher than they were, and the same again on the way back
/// (measured: about half of them each way), so every picture of a crossing
/// over such a master, the untouched ones too, came out a little more solid.
/// The sixteen-bit ones come back exact. One of the two frames is packed and
/// the other planar.
fn alpha_as_it_was(from: &ff::frame::Video, to: &mut ff::frame::Video) {
    let desc = |p: ff::format::Pixel| unsafe { &*ff::ffi::av_pix_fmt_desc_get(p.into()) };
    let (df, dt) = (desc(from.format()), desc(to.format()));
    let eight = |d: &ff::ffi::AVPixFmtDescriptor| d.nb_components == 4 && d.comp[3].depth == 8;
    if !eight(df) || !eight(dt) {
        return;
    }
    // One of the two packed, its alpha in plane 0, and the other planar.
    let (fp, tp) = (df.comp[3].plane as usize, dt.comp[3].plane as usize);
    if (fp == 0) == (tp == 0) {
        return;
    }
    let (w, h) = (from.width() as usize, from.height() as usize);
    let (fs, ts) = (from.stride(fp), to.stride(tp));
    let (fstep, foff) = (df.comp[3].step as usize, df.comp[3].offset as usize);
    let (tstep, toff) = (dt.comp[3].step as usize, dt.comp[3].offset as usize);
    let src = from.data(fp);
    let dst = to.data_mut(tp);
    for y in 0..h {
        for x in 0..w {
            dst[y * ts + x * tstep + toff] = src[y * fs + x * fstep + foff];
        }
    }
}

/// Write `planar` back into `out`, which is in the packed format it was
/// made from.
fn put_back(planar: &ff::frame::Video, out: &mut ff::frame::Video) -> Result<()> {
    let back = rearranged(planar, out.format())?;
    let ok = unsafe { ff::ffi::av_frame_copy(out.as_mut_ptr(), back.as_ptr()) };
    if ok < 0 {
        bail!("a picture could not be copied: {}", ff::Error::from(ok));
    }
    Ok(())
}

/// Whether two frames can stand in for each other, which is what every
/// two-picture blend below needs.
fn alike(a: &ff::frame::Video, b: &ff::frame::Video) -> Result<()> {
    if (a.width(), a.height(), a.format()) != (b.width(), b.height(), b.format()) {
        bail!(
            "a transition has {}x{} {:?} on one side and {}x{} {:?} on the other; both clips \
             are brought to the master's shape before this, so one of them was not",
            a.width(),
            a.height(),
            a.format(),
            b.width(),
            b.height(),
            b.format(),
        );
    }
    Ok(())
}

/// Read one sample.
#[inline]
fn get(row: &[u8], x: usize, step: usize) -> u32 {
    if step == 1 {
        u32::from(row[x])
    } else {
        u32::from(u16::from_le_bytes([row[x * 2], row[x * 2 + 1]]))
    }
}

/// Write one sample.
#[inline]
fn put(row: &mut [u8], x: usize, step: usize, v: u32) {
    if step == 1 {
        row[x] = v as u8;
    } else {
        let b = (v as u16).to_le_bytes();
        row[x * 2] = b[0];
        row[x * 2 + 1] = b[1];
    }
}

/// Copy one picture's samples into another of the same shape.
///
/// **A fresh frame per output picture, and not a scratch one reused.** An
/// encoder handed a frame keeps a reference to its buffers until it has
/// finished with it, so writing the next picture into the same buffer
/// rewrites one already queued. Every blend below therefore writes into a
/// frame of its own, and this is what puts the picture into it.
pub fn copy_into(from: &ff::frame::Video, to: &mut ff::frame::Video) -> Result<()> {
    alike(from, to)?;
    let ok = unsafe { ff::ffi::av_frame_copy(to.as_mut_ptr(), from.as_ptr()) };
    if ok < 0 {
        bail!("a picture could not be copied: {}", ff::Error::from(ok));
    }
    // The samples alone are copied, and [`tint`] reads the range off the
    // frame it is handed -- which is this fresh one. Left unset, a full-range
    // picture that is not a YUVJ format (HEVC, every 10-bit one) faded to
    // studio black, a grey in the range it is written in.
    to.set_color_range(from.color_range());
    Ok(())
}

/// Take a picture towards a colour. `mix` is 0 for the picture untouched and
/// 1 for the colour alone.
pub fn tint(frame: &mut ff::frame::Video, shade: Shade, mix: f64) -> Result<()> {
    if let (Err(_), Some(work)) = (shape_of(frame.format()), working(frame.format())) {
        let mut planar = rearranged(frame, work)?;
        tint(&mut planar, shade, mix)?;
        return put_back(&planar, frame);
    }
    let shape = shape_of(frame.format())?;
    let mix = mix.clamp(0.0, 1.0);
    if mix <= 0.0 {
        return Ok(());
    }
    // A full-range picture's black is nought and its white full scale; the
    // studio levels in it are a dark grey and a light one.
    let full = full_range_frame(frame);
    let (luma, chroma) = shade.yuv_in(shape.depth, full);
    // RGB's black is nought in every plane and its white full scale, which
    // is the full-range luma's.
    let (luma, chroma) = if shape.rgb {
        let (l, _) = shade.yuv_in(shape.depth, true);
        (l, l)
    } else {
        (luma, chroma)
    };
    let (width, height) = (frame.width(), frame.height());
    let scaled = (mix * 4096.0).round() as u32;
    for nth in 0..3 {
        let (w, h) = shape.plane(width, height, nth);
        let target = u32::from(if nth == 0 { luma } else { chroma });
        let stride = frame.stride(nth);
        let step = shape.step;
        let data = frame.data_mut(nth);
        for y in 0..h {
            let row = &mut data[y * stride..y * stride + w * step];
            for x in 0..w {
                let was = get(row, x, step);
                // Integer throughout: a per-sample float multiply over a
                // 4K frame is the difference between a transition that
                // encodes as fast as it writes and one that does not.
                let now = (was * (4096 - scaled) + target * scaled) >> 12;
                put(row, x, step, now);
            }
        }
    }
    Ok(())
}

/// One picture fading through the other. `mix` is 0 for `a` alone and 1 for
/// `b` alone.
pub fn dissolve(
    a: &ff::frame::Video,
    b: &ff::frame::Video,
    out: &mut ff::frame::Video,
    mix: f64,
) -> Result<()> {
    alike(a, b)?;
    alike(a, out)?;
    if let (Err(_), Some(work)) = (shape_of(a.format()), working(a.format())) {
        let mut planar = ff::frame::Video::new(work, a.width(), a.height());
        dissolve(&rearranged(a, work)?, &rearranged(b, work)?, &mut planar, mix)?;
        return put_back(&planar, out);
    }
    let shape = shape_of(a.format())?;
    let scaled = (mix.clamp(0.0, 1.0) * 4096.0).round() as u32;
    let (width, height) = (a.width(), a.height());
    // The alpha too, where there is one: `out` is a fresh frame, and a plane
    // left alone in it is whatever the allocation held.
    for nth in 0..shape.planes {
        let (w, h) = shape.plane(width, height, nth);
        let (sa, sb, so) = (a.stride(nth), b.stride(nth), out.stride(nth));
        let step = shape.step;
        let (da, db) = (a.data(nth), b.data(nth));
        let dout = out.data_mut(nth);
        for y in 0..h {
            let ra = &da[y * sa..y * sa + w * step];
            let rb = &db[y * sb..y * sb + w * step];
            let ro = &mut dout[y * so..y * so + w * step];
            for x in 0..w {
                let va = get(ra, x, step);
                let vb = get(rb, x, step);
                put(ro, x, step, (va * (4096 - scaled) + vb * scaled) >> 12);
            }
        }
    }
    Ok(())
}

/// An edge travelling across the frame, `b` behind it and `a` in front.
///
/// `at` is how far the edge has travelled, 0 to 1. `side` is the side `b`
/// comes in from, so a wipe from the left has `b` filling the frame from the
/// left edge rightwards.
///
/// `moving` is what makes this a slide rather than a wipe: with it, both
/// pictures travel with the edge -- `b` sliding in and `a` being pushed out
/// -- and without it both stand still and only the edge moves.
pub fn wipe(
    a: &ff::frame::Video,
    b: &ff::frame::Video,
    out: &mut ff::frame::Video,
    side: Side,
    at: f64,
    moving: bool,
) -> Result<()> {
    alike(a, b)?;
    alike(a, out)?;
    if let (Err(_), Some(work)) = (shape_of(a.format()), working(a.format())) {
        let mut planar = ff::frame::Video::new(work, a.width(), a.height());
        let (a, b) = (rearranged(a, work)?, rearranged(b, work)?);
        wipe(&a, &b, &mut planar, side, at, moving)?;
        return put_back(&planar, out);
    }
    let shape = shape_of(a.format())?;
    let at = at.clamp(0.0, 1.0);
    let (width, height) = (a.width(), a.height());
    // The alpha too, as in [`dissolve`].
    for nth in 0..shape.planes {
        let (w, h) = shape.plane(width, height, nth);
        let (sa, sb, so) = (a.stride(nth), b.stride(nth), out.stride(nth));
        let step = shape.step;
        // Where the edge stands in this plane's own samples. Rounded rather
        // than truncated, so the luma edge and the chroma edge are at the
        // same place on screen at every instant -- a half-sample apart is a
        // coloured fringe travelling across the picture.
        let across = match side {
            Side::Left | Side::Right => (at * w as f64).round() as isize,
            Side::Top | Side::Bottom => (at * h as f64).round() as isize,
        };
        let (da, db) = (a.data(nth), b.data(nth));
        let dout = out.data_mut(nth);
        for y in 0..h {
            let ro = &mut dout[y * so..y * so + w * step];
            for x in 0..w {
                // Which picture this sample comes from, and -- where the
                // pictures move -- which sample of it.
                let (from_b, sx, sy) = place(side, x, y, w, h, across, moving);
                let (src, stride) = if from_b { (db, sb) } else { (da, sa) };
                let v = if sx < w && sy < h {
                    get(&src[sy * stride..sy * stride + w * step], sx, step)
                } else {
                    // Off the edge of the picture it was asked of, which a
                    // slide reaches at its very last frame. The nearest
                    // sample stands in; the alternative is a line of
                    // whatever the buffer held.
                    let (cx, cy) = (sx.min(w - 1), sy.min(h - 1));
                    get(&src[cy * stride..cy * stride + w * step], cx, step)
                };
                put(ro, x, step, v);
            }
        }
    }
    Ok(())
}

/// Where one output sample is read from: which picture, and where in it.
#[inline]
fn place(
    side: Side,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    across: isize,
    moving: bool,
) -> (bool, usize, usize) {
    let (along, extent) = match side {
        Side::Left | Side::Right => (x as isize, w as isize),
        Side::Top | Side::Bottom => (y as isize, h as isize),
    };
    // How far into the frame the edge is, measured from the side `b` comes
    // in from.
    let from_edge = match side {
        Side::Left | Side::Top => along,
        Side::Right | Side::Bottom => extent - 1 - along,
    };
    let from_b = from_edge < across;
    if !moving {
        return (from_b, x, y);
    }
    // Both pictures travel with the edge. `b` is drawn as though its own
    // far edge were at the travelling edge, and `a` as though it had been
    // pushed the same distance.
    let shifted = if from_b {
        from_edge + (extent - across)
    } else {
        from_edge - across
    };
    let back = match side {
        Side::Left | Side::Top => shifted,
        Side::Right | Side::Bottom => extent - 1 - shifted,
    };
    let back = back.clamp(0, extent - 1) as usize;
    match side {
        Side::Left | Side::Right => (from_b, back, y),
        Side::Top | Side::Bottom => (from_b, x, back),
    }
}

/// A still picture laid over the frame.
///
/// The image is in the frame's own format and size -- brought there once
/// when it was read, not per frame -- and carries one alpha value per
/// sample of luma. `opacity` scales the whole of it, which is what a title
/// fading up is.
pub struct Laid {
    /// The picture, in the shape the frames are in.
    pub picture: ff::frame::Video,
    /// One byte per *luma* sample: how much of the image is there. The
    /// chroma planes are read at the same place divided down, which is what
    /// every subsampled composite does.
    pub alpha: Vec<u8>,
}

/// Draw one over the frame.
pub fn over(frame: &mut ff::frame::Video, laid: &Laid, opacity: f64) -> Result<()> {
    alike(&laid.picture, frame)?;
    if let (Err(_), Some(work)) = (shape_of(frame.format()), working(frame.format())) {
        if opacity <= 0.0 {
            return Ok(());
        }
        let mut planar = rearranged(frame, work)?;
        over_planes(&mut planar, &rearranged(&laid.picture, work)?, &laid.alpha, opacity)?;
        return put_back(&planar, frame);
    }
    over_planes(frame, &laid.picture, &laid.alpha, opacity)
}

/// [`over`], in a planar format.
fn over_planes(
    frame: &mut ff::frame::Video,
    picture: &ff::frame::Video,
    alpha: &[u8],
    opacity: f64,
) -> Result<()> {
    let shape = shape_of(frame.format())?;
    let opacity = opacity.clamp(0.0, 1.0);
    if opacity <= 0.0 {
        return Ok(());
    }
    let (width, height) = (frame.width(), frame.height());
    let scale = (opacity * 4096.0).round() as u32;
    for nth in 0..3 {
        let (w, h) = shape.plane(width, height, nth);
        let (si, so) = (picture.stride(nth), frame.stride(nth));
        let step = shape.step;
        let (shift_w, shift_h) = if nth == 0 {
            (0, 0)
        } else {
            (shape.log2_w, shape.log2_h)
        };
        let over = picture.data(nth);
        let data = frame.data_mut(nth);
        for y in 0..h {
            let ri = &over[y * si..y * si + w * step];
            let ro = &mut data[y * so..y * so + w * step];
            for x in 0..w {
                // The alpha is kept at luma resolution, so a chroma sample
                // asks the luma sample it sits over.
                // Clamped: the last chroma sample of an odd size sits over a
                // luma sample one past the edge.
                let ly = (y << shift_h).min(height as usize - 1);
                let lx = (x << shift_w).min(width as usize - 1);
                let a = u32::from(alpha[ly * width as usize + lx]);
                let mix = (a * scale) / 255;
                if mix == 0 {
                    continue;
                }
                let was = get(ro, x, step);
                let now = get(ri, x, step);
                put(ro, x, step, (was * (4096 - mix) + now * mix) >> 12);
            }
        }
    }
    Ok(())
}

/// A scaler, told the two ranges where they differ.
///
/// The scaler reads a range off the format alone -- full for the YUVJ ones,
/// studio for everything else -- and a picture already the size and format
/// it is going to is copied as it is, levels and all. So a full-range clip
/// in a plain format, joined to a studio-range master, went out with its
/// black at nought where the master's is sixteen. The ranges have to be
/// given before the scaler is built, for it to choose a path that converts
/// them rather than the copy: libswscale's own options, set on a context
/// made by hand, which is what `-vf scale=in_range=..:out_range=..` does.
/// Where they agree, the ordinary scaler.
pub(crate) enum Scaler {
    Plain(ff::software::scaling::Context),
    Ranged(*mut ff::ffi::SwsContext),
}

// A context is only ever used by the one thread that made it.
unsafe impl Send for Scaler {}

impl Scaler {
    pub(crate) fn new(
        from: (u32, u32, ff::format::Pixel, bool),
        to: (u32, u32, ff::format::Pixel, bool),
    ) -> Result<Scaler> {
        // Bicubic: this is the whole of a clip rather than the second at a
        // seam, so what it costs is paid for the length of the reel, and the
        // cheaper filters show on the kind of material that gets joined -- a
        // clip scaled up from standard definition to fit a high one.
        Scaler::with_flags(from, to, ff::software::scaling::Flags::BICUBIC)
    }

    /// As [`Self::new`], with the filter chosen by the caller.
    pub(crate) fn with_flags(
        from: (u32, u32, ff::format::Pixel, bool),
        to: (u32, u32, ff::format::Pixel, bool),
        flags: ff::software::scaling::Flags,
    ) -> Result<Scaler> {
        // The ordinary scaler only where the range it reads off each format
        // is the true one. Two full-range sides are not enough: a YUVJ clip
        // going to a full-range master in a plain format was squeezed to
        // studio levels, and a full-range plain clip going to a YUVJ master
        // stretched from them.
        if from.3 == full_by_format(from.2) && to.3 == full_by_format(to.2) {
            return Ok(Scaler::Plain(ff::software::scaling::Context::get(
                from.2, from.0, from.1, to.2, to.0, to.1, flags,
            )?));
        }
        unsafe {
            let c = ff::ffi::sws_alloc_context();
            if c.is_null() {
                bail!("no memory for a scaler");
            }
            let set = |name: &str, v: i64| {
                let name = std::ffi::CString::new(name).expect("no NUL in an option name");
                ff::ffi::av_opt_set_int(c.cast(), name.as_ptr(), v, 0)
            };
            let fmt = |p: ff::format::Pixel| ff::ffi::AVPixelFormat::from(p) as i64;
            let failed = [
                set("srcw", i64::from(from.0)),
                set("srch", i64::from(from.1)),
                set("src_format", fmt(from.2)),
                set("dstw", i64::from(to.0)),
                set("dsth", i64::from(to.1)),
                set("dst_format", fmt(to.2)),
                set("sws_flags", i64::from(flags.bits())),
                set("src_range", i64::from(from.3)),
                set("dst_range", i64::from(to.3)),
            ]
            .iter()
            .any(|&r| r < 0);
            if failed || ff::ffi::sws_init_context(c, std::ptr::null_mut(), std::ptr::null_mut()) < 0 {
                ff::ffi::sws_freeContext(c);
                bail!(
                    "cannot convert {:?} {}x{} to {:?} {}x{} between ranges",
                    from.2, from.0, from.1, to.2, to.0, to.1
                );
            }
            // And the levels themselves said again, now it is built, the way
            // `vf_scale` says them: unity gain, no brightness, the matrices
            // it chose, and the two ranges. libswscale 7.1 has them so after
            // `sws_init_context` already (measured); this keeps it so on a
            // build that does not. A flat grey out of a join onto a black
            // master is not this: that master's few kilobits a second are
            // what the clip is encoded at.
            let mut inv: *mut i32 = std::ptr::null_mut();
            let mut table: *mut i32 = std::ptr::null_mut();
            let (mut src_range, mut dst_range) = (0, 0);
            let (mut brightness, mut contrast, mut saturation) = (0, 0, 0);
            if ff::ffi::sws_getColorspaceDetails(
                c,
                &mut inv,
                &mut src_range,
                &mut table,
                &mut dst_range,
                &mut brightness,
                &mut contrast,
                &mut saturation,
            ) >= 0
            {
                ff::ffi::sws_setColorspaceDetails(
                    c,
                    inv,
                    i32::from(from.3),
                    table,
                    i32::from(to.3),
                    0,
                    1 << 16,
                    1 << 16,
                );
            }
            Ok(Scaler::Ranged(c))
        }
    }

    pub(crate) fn run(&mut self, frame: &ff::frame::Video, out: &mut ff::frame::Video) -> Result<()> {
        match self {
            Scaler::Plain(ctx) => ctx.run(frame, out)?,
            Scaler::Ranged(c) => unsafe {
                let r = ff::ffi::sws_scale_frame(*c, out.as_mut_ptr(), frame.as_ptr());
                if r < 0 {
                    return Err(ff::Error::from(r).into());
                }
            },
        }
        Ok(())
    }
}

impl Drop for Scaler {
    fn drop(&mut self) {
        if let Scaler::Ranged(c) = *self {
            unsafe { ff::ffi::sws_freeContext(c) };
        }
    }
}

/// Whether a pixel format is full range by definition: the YUVJ ones, which
/// say so in their name and nowhere else.
pub(crate) fn full_by_format(p: ff::format::Pixel) -> bool {
    use ff::format::Pixel::{YUVJ411P, YUVJ420P, YUVJ422P, YUVJ440P, YUVJ444P};
    matches!(p, YUVJ420P | YUVJ422P | YUVJ444P | YUVJ440P | YUVJ411P)
}

/// **A palette picture's colours, looked up.** libswscale turns a palette
/// into YUV with BT.601's numbers whatever matrix it is told (see
/// [`read_laid_in`]), so a reel of one -- a 256-colour QuickTime Animation,
/// a palette PNG `.mov`, an 8-bit `.avi` -- joined onto a high-definition
/// master went in through BT.601 where the same reel in RGB was right. Its
/// colours as RGBA, each index looked up as it is, with what the frame says
/// about itself; `None` for a picture that is not a palette.
pub(crate) fn palette_as_rgba(frame: &ff::frame::Video) -> Option<ff::frame::Video> {
    if frame.format() != ff::format::Pixel::PAL8 {
        return None;
    }
    let (w, h) = (frame.width() as usize, frame.height() as usize);
    let mut out = ff::frame::Video::new(ff::format::Pixel::RGBA, frame.width(), frame.height());
    // The palette is 256 entries of a native-endian 0xAARRGGBB each, in the
    // frame's second data pointer (not a plane to `data()`).
    let table = unsafe { (*frame.as_ptr()).data[1] };
    if table.is_null() {
        return None;
    }
    let table = unsafe { std::slice::from_raw_parts(table, 1024) };
    let colours: Vec<[u8; 4]> = table
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| {
            let p = u32::from_ne_bytes(*c);
            [(p >> 16) as u8, (p >> 8) as u8, p as u8, (p >> 24) as u8]
        })
        .collect();
    let ts = out.stride(0);
    // Read by way of [`crate::Luma8`], which knows of rows that run up the
    // memory: an uncompressed 256-colour `.avi` as Windows writes one ended
    // the run here with "index out of bounds".
    let src = crate::Luma8::of(frame);
    let dst = out.data_mut(0);
    for y in 0..h {
        for x in 0..w {
            let c = colours[usize::from(src.at(x, y))];
            dst[y * ts + 4 * x..y * ts + 4 * x + 4].copy_from_slice(&c);
        }
    }
    unsafe {
        ff::ffi::av_frame_copy_props(out.as_mut_ptr(), frame.as_ptr());
    }
    Some(out)
}

/// `frame` with its rows running down the memory, where the decoder handed
/// them over running up it (a negative `linesize`: an uncompressed RGB `.avi`
/// as Windows writes one); `None` for every other picture. Everything here
/// that walks a plane takes its stride for a count of bytes, and the 32-bit
/// ones' alpha was looked for outside the picture.
pub(crate) fn rows_down(frame: &ff::frame::Video) -> Option<ff::frame::Video> {
    // SAFETY: a decoded picture's own fields, and a copy into a frame of the
    // same format and size.
    unsafe {
        if (*frame.as_ptr()).linesize.iter().all(|&by| by >= 0) {
            return None;
        }
        let mut out = ff::frame::Video::new(frame.format(), frame.width(), frame.height());
        if ff::ffi::av_frame_copy(out.as_mut_ptr(), frame.as_ptr()) < 0
            || ff::ffi::av_frame_copy_props(out.as_mut_ptr(), frame.as_ptr()) < 0
        {
            return None;
        }
        Some(out)
    }
}

/// Whether a decoded picture's samples are full range: said so, or implied
/// by its format.
pub(crate) fn full_range_frame(frame: &ff::frame::Video) -> bool {
    frame.color_range() == ff::util::color::Range::JPEG || full_by_format(frame.format())
}

/// Read a still image and bring it to the shape the frames are in.
///
/// Read through libavcodec, like everything else here: a PNG, a JPEG, a BMP
/// or anything else it has a decoder for. What is wanted from it is two
/// things at once -- the colours in the frames' own format, and how much of
/// the image is there at each pixel -- so it is scaled twice, once into the
/// output's YUV and once into RGBA for the alpha channel. Twice over a
/// still, once per run.
///
/// An image with no alpha of its own is solid, which is what libswscale
/// fills the channel with.
///
/// Here rather than beside the cutter that writes the transition, because
/// the window that *sets* one reads the same image to show it: an overlay
/// that looked one way in the preview and another in the output would be
/// worse than no preview at all. See [`crate::crossview`].
pub fn read_laid(
    path: &str,
    width: u32,
    height: u32,
    want: ff::format::Pixel,
    full: bool,
) -> Result<Laid> {
    read_laid_in(path, width, height, want, full, None, Turn::default())
}

/// Whether `path` is an image [`read_laid`] can lay over a transition: it
/// opens, has a picture in it, and that picture decodes. Asked before a run
/// writes anything, since the image is first read where the first crossing
/// is written -- and a file that opens but does not decode (a PNG cut short)
/// failed there, once the whole first recording had been cut.
pub fn check_laid(path: &str) -> Result<()> {
    laid_picture(path).map(|_| ())
}

/// The first picture of the image at `path`, as it was decoded.
fn laid_picture(path: &str) -> Result<ff::frame::Video> {
    let mut ictx = crate::input::open_still(path)
        .map_err(|e| anyhow::anyhow!("the image over the transition, {path}: {e}"))?;
    let stream = crate::input::main_pictures(&ictx)
        .ok_or_else(|| anyhow::anyhow!("{path} has no picture in it to lay over the transition"))?;
    let index = stream.index();
    let mut decoder = crate::video_context(stream.parameters())?.decoder().video()?;
    let mut frame = ff::frame::Video::empty();
    let mut got = None;
    for (s, packet) in ictx.read_packets() {
        if s.index() != index {
            continue;
        }
        decoder.send_packet(&packet)?;
        if decoder.receive_frame(&mut frame).is_ok() {
            got = Some(());
            break;
        }
    }
    if got.is_none() {
        decoder.send_eof()?;
        if decoder.receive_frame(&mut frame).is_err() {
            bail!("{path} could not be decoded into a picture");
        }
    }
    Ok(frame)
}

/// As [`read_laid`], into the YUV matrix `matrix` (an `AVColorSpace`, as
/// [`crate::conform::read_matrix`] answers it) of the frames it is laid
/// over; `None` reads it by their size, as a player reads an unstated one.
///
/// **An image is RGB, and the frames' YUV has a matrix.** libswscale makes
/// YUV out of RGB with BT.601's unless told another, so a title laid over a
/// high-definition master went in through the wrong matrix and showed in
/// other colours than the image -- a pure red some 8 % darker, greens bluer
/// -- in the output and in the window that sets it alike. Told the frames'
/// matrix, the image is what it was. A standard-definition master's is
/// BT.601 already, and there nothing changes.
///
/// `file` is how the file's pictures are turned to be shown: a title laid
/// over two clips a phone took upright, whose pictures are stored on their
/// side, was laid on its side with them. It is stored as they are.
pub fn read_laid_in(
    path: &str,
    width: u32,
    height: u32,
    want: ff::format::Pixel,
    full: bool,
    matrix: Option<i32>,
    file: Turn,
) -> Result<Laid> {
    // A format no blend can be made in is refused as the blend would refuse
    // it, before a scaler is asked for it: a palette master's transition
    // image stopped the run with "cannot convert RGBA ... to PAL8".
    if working(want).is_none() {
        shape_of(want)?;
    }
    let mut frame = laid_picture(path)?;
    // **A palette image is RGB too.** libswscale turns a palette into YUV
    // with BT.601's numbers whatever matrix it is told, so an indexed PNG or
    // a GIF over a high-definition master went in through BT.601 and showed
    // through BT.709 -- a pure red 255,25,0, a green a sixth darker -- where
    // the same image saved as RGB was right. Its colours are looked up first,
    // at its own size and nothing mixed, and it goes on from there as an RGB
    // image does.
    // The palette lookup below makes a new frame with no side data, so the
    // orientation is read off the decoded picture first.
    let turn = turn_of(&frame).unwrap_or_default().within(file);
    let palette = unsafe {
        let d = ff::ffi::av_pix_fmt_desc_get(frame.format().into());
        !d.is_null() && (*d).flags & (ff::ffi::AV_PIX_FMT_FLAG_PAL as u64) != 0
    };
    if palette {
        let mut looked_up =
            ff::frame::Video::new(ff::format::Pixel::RGBA, frame.width(), frame.height());
        ff::software::scaling::Context::get(
            frame.format(),
            frame.width(),
            frame.height(),
            ff::format::Pixel::RGBA,
            frame.width(),
            frame.height(),
            ff::software::scaling::Flags::POINT,
        )?
        .run(&frame, &mut looked_up)?;
        looked_up.set_color_range(frame.color_range());
        unsafe {
            (*looked_up.as_mut_ptr()).colorspace = (*frame.as_ptr()).colorspace;
        }
        frame = looked_up;
    }
    // **A photograph stands the way its camera says it does.** A phone
    // stores a portrait photo on its side and an EXIF orientation that says
    // so, which libavcodec hands over as the picture's display matrix; read
    // as it was stored, such a photo was laid over the crossing on its side
    // (and stretched to the frame), in the window that sets it and in the
    // output alike. Turned as ffmpeg's own autorotate turns it; an image
    // that says nothing is read as before.
    if let Some(turn) = turn {
        frame = turned(&frame, turn)?;
    }

    let (w, h) = (width, height);
    // Stretched to the frame rather than placed in a corner. Where to put a
    // smaller image is a question with no answer that suits everybody, and
    // an image with an alpha channel answers it itself: what is transparent
    // is where the programme shows through.
    let mut colour = ff::frame::Video::new(want, w, h);
    // Into the range of the pictures it is laid over, `full`: read off the
    // format alone, an image over a full-range picture in a plain format
    // went in at studio levels, its black a grey. See [`Scaler`].
    let full_in = full_range_frame(&frame);
    let mut scaler = Scaler::new(
        (frame.width(), frame.height(), frame.format(), full_in),
        (w, h, want, full),
    )?;
    {
        use ff::ffi::AVColorSpace as S;
        let bt601 = S::AVCOL_SPC_SMPTE170M as i32;
        let to = matrix
            .or_else(|| crate::conform::read_matrix(S::AVCOL_SPC_UNSPECIFIED as i32, w, h))
            .unwrap_or(bt601);
        let rgb = |p: ff::format::Pixel| unsafe {
            let d = ff::ffi::av_pix_fmt_desc_get(p.into());
            d.is_null() || (*d).flags & (ff::ffi::AV_PIX_FMT_FLAG_RGB as u64) != 0
        };
        // An image that is YUV already (a JPEG) is BT.601 unless it says.
        let from = if rgb(frame.format()) {
            to
        } else {
            let stated = unsafe { (*frame.as_ptr()).colorspace as i32 };
            crate::conform::read_matrix(stated, 0, 0).unwrap_or(bt601)
        };
        // Only where it is not libswscale's own BT.601 both ways, so that a
        // standard-definition master's overlay is made as it always was.
        if !rgb(want) && (from != bt601 || to != bt601) {
            unsafe {
                let c = match &mut scaler {
                    Scaler::Plain(s) => s.as_mut_ptr(),
                    Scaler::Ranged(c) => *c,
                };
                ff::ffi::sws_setColorspaceDetails(
                    c,
                    ff::ffi::sws_getCoefficients(from),
                    i32::from(full_in),
                    ff::ffi::sws_getCoefficients(to),
                    i32::from(full),
                    0,
                    1 << 16,
                    1 << 16,
                );
            }
        }
    }
    scaler.run(&frame, &mut colour)?;

    let mut rgba = ff::frame::Video::new(ff::format::Pixel::RGBA, w, h);
    ff::software::scaling::Context::get(
        frame.format(),
        frame.width(),
        frame.height(),
        ff::format::Pixel::RGBA,
        w,
        h,
        ff::software::scaling::Flags::BICUBIC,
    )?
    .run(&frame, &mut rgba)?;
    let stride = rgba.stride(0);
    let data = rgba.data(0);
    let mut alpha = vec![0u8; (w as usize) * (h as usize)];
    for y in 0..h as usize {
        for x in 0..w as usize {
            alpha[y * w as usize + x] = data[y * stride + x * 4 + 3];
        }
    }
    Ok(Laid {
        picture: colour,
        alpha,
    })
}

/// How a picture is turned to stand as it is shown: shown `(x, y)` is
/// stored `(a, b)` -- `(y, x)` where `swap` -- each read from the far edge
/// where `flip_x` / `flip_y`.
///
/// The default is a picture shown as it is stored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Turn {
    swap: bool,
    flip_x: bool,
    flip_y: bool,
}

impl Turn {
    /// The turn a stream's record states for all of its pictures: an MP4's
    /// or QuickTime's track matrix, a Matroska's projection roll. None
    /// stated, or not a quarter turn, is the default.
    pub(crate) fn stated(params: &ff::codec::Parameters) -> Turn {
        unsafe {
            let p = params.as_ptr();
            let side = ff::ffi::av_packet_side_data_get(
                (*p).coded_side_data,
                (*p).nb_coded_side_data,
                ff::ffi::AVPacketSideDataType::AV_PKT_DATA_DISPLAYMATRIX,
            );
            if side.is_null() || (*side).data.is_null() {
                return Turn::default();
            }
            turn_by(std::slice::from_raw_parts((*side).data, (*side).size)).unwrap_or_default()
        }
    }

    /// What a picture turned `self` has done to it to be stored in a file
    /// that is shown turned `file`: shown there, it stands as it did.
    /// `None` where the two agree.
    pub(crate) fn within(self, file: Turn) -> Option<Turn> {
        let swap = self.swap != file.swap;
        let (fx, fy) = if swap { (file.flip_y, file.flip_x) } else { (file.flip_x, file.flip_y) };
        let turn = Turn { swap, flip_x: self.flip_x != fx, flip_y: self.flip_y != fy };
        (turn != Turn::default()).then_some(turn)
    }

    /// The crossing to make in the stored pictures of a file turned `self`
    /// for `kind` to be what is seen: a wipe from the left over clips stored
    /// on their side came in from the bottom.
    pub(crate) fn stored(self, kind: crate::transition::Crossing) -> crate::transition::Crossing {
        use crate::transition::Crossing;
        // The stored side a shown side is read from: see [`Turn`].
        let side = |side: Side| {
            let (across, far) = match side {
                Side::Left => (true, false),
                Side::Right => (true, true),
                Side::Top => (false, false),
                Side::Bottom => (false, true),
            };
            let across = across != self.swap;
            match (across, far != if across { self.flip_x } else { self.flip_y }) {
                (true, false) => Side::Left,
                (true, true) => Side::Right,
                (false, false) => Side::Top,
                (false, true) => Side::Bottom,
            }
        };
        match kind {
            Crossing::Wipe(s) => Crossing::Wipe(side(s)),
            Crossing::Slide(s) => Crossing::Slide(side(s)),
            other => other,
        }
    }

    /// `n` quarter turns clockwise.
    #[cfg(test)]
    pub(crate) fn quarter(n: u32) -> Turn {
        let t = |swap, flip_x, flip_y| Turn { swap, flip_x, flip_y };
        match n % 4 {
            0 => Turn::default(),
            1 => t(true, false, true),
            2 => t(false, true, true),
            _ => t(true, true, false),
        }
    }
}

/// Degrees clockwise, as a camera and MediaInfo count them, and `+ flip`
/// after them for a picture that is mirrored left to right before it is
/// turned.
impl std::fmt::Display for Turn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match (self.swap, self.flip_x, self.flip_y) {
            (false, false, false) => "0°",
            (true, false, true) => "90°",
            (false, true, true) => "180°",
            (true, true, false) => "270°",
            (false, true, false) => "0° + flip",
            (true, true, true) => "90° + flip",
            (false, false, true) => "180° + flip",
            (true, false, false) => "270° + flip",
        })
    }
}

/// The turn `frame`'s display matrix asks for, read as ffmpeg's autorotate
/// reads it (`get_rotation` and the transpose / flip it picks); `None` for
/// none, and for an angle that is not a quarter turn.
fn turn_of(frame: &ff::frame::Video) -> Option<Turn> {
    turn_by(frame.side_data(ff::frame::side_data::Type::DisplayMatrix)?.data())
}

/// ...and the matrix itself, nine native 32-bit numbers, wherever it was
/// stated.
fn turn_by(bytes: &[u8]) -> Option<Turn> {
    if bytes.len() < 36 {
        return None;
    }
    let mut m = [0i32; 9];
    for (nth, v) in m.iter_mut().enumerate() {
        *v = i32::from_ne_bytes(bytes[nth * 4..nth * 4 + 4].try_into().ok()?);
    }
    let theta = -unsafe { ff::ffi::av_display_rotation_get(m.as_ptr()) }.round();
    if !theta.is_finite() {
        return None;
    }
    let theta = theta - 360.0 * (theta / 360.0 + 0.9 / 360.0).floor();
    let turn = |swap, flip_x, flip_y| Turn { swap, flip_x, flip_y };
    let t = if (theta - 90.0).abs() < 1.0 {
        // "cclock_flip" where m[3] > 0, else "clock".
        if m[3] > 0 { turn(true, false, false) } else { turn(true, false, true) }
    } else if (theta - 180.0).abs() < 1.0 {
        turn(false, m[0] < 0, m[4] < 0)
    } else if (theta - 270.0).abs() < 1.0 {
        // "clock_flip" where m[3] < 0, else "cclock".
        if m[3] < 0 { turn(true, true, true) } else { turn(true, true, false) }
    } else if theta.abs() < 1.0 {
        turn(false, false, m[4] < 0)
    } else {
        return None;
    };
    (t != turn(false, false, false)).then_some(t)
}

/// `frame` turned by `turn`: in RGBA where it is RGB, else in 4:4:4 YUV (a
/// subsampled picture's chroma would not turn with it), with its range and
/// matrix as they were.
fn turned(frame: &ff::frame::Video, turn: Turn) -> Result<ff::frame::Video> {
    use ff::format::Pixel;
    let (w, h) = (frame.width(), frame.height());
    let (flags, depth) = unsafe {
        let d = ff::ffi::av_pix_fmt_desc_get(frame.format().into());
        if d.is_null() { (ff::ffi::AV_PIX_FMT_FLAG_RGB as u64, 8) } else { ((*d).flags, (*d).comp[0].depth) }
    };
    // In 16 bits where the image has more than 8 (a 10-bit AVIF or HEIC, a
    // 16-bit PNG): turned in 8, it lost them on the way to a deep master.
    let deep = depth > 8;
    let (work, bpp) = if flags & (ff::ffi::AV_PIX_FMT_FLAG_RGB as u64) != 0 {
        if deep { (Pixel::RGBA64LE, 8) } else { (Pixel::RGBA, 4) }
    } else if flags & (ff::ffi::AV_PIX_FMT_FLAG_ALPHA as u64) != 0 {
        if deep { (Pixel::YUVA444P16LE, 2) } else { (Pixel::YUVA444P, 1) }
    } else if deep {
        (Pixel::YUV444P16LE, 2)
    } else {
        (Pixel::YUV444P, 1)
    };
    // RGBA is one plane of whole pixels; the YUV ones a plane a component.
    let packed = flags & (ff::ffi::AV_PIX_FMT_FLAG_RGB as u64) != 0;
    let full = full_range_frame(frame);
    let mut flat = ff::frame::Video::new(work, w, h);
    Scaler::with_flags(
        (w, h, frame.format(), full),
        (w, h, work, full),
        ff::software::scaling::Flags::POINT,
    )?
    .run(frame, &mut flat)?;
    let (tw, th) = if turn.swap { (h, w) } else { (w, h) };
    let mut out = ff::frame::Video::new(work, tw, th);
    let planes = if packed { 1 } else { flat.planes() };
    let size = (w as usize, h as usize);
    for p in 0..planes {
        let (from, to) = (flat.stride(p), out.stride(p));
        let src = flat.data(p);
        let dst = out.data_mut(p);
        match bpp {
            1 => turn_plane::<1>(src, from, dst, to, size, turn),
            2 => turn_plane::<2>(src, from, dst, to, size, turn),
            4 => turn_plane::<4>(src, from, dst, to, size, turn),
            _ => turn_plane::<8>(src, from, dst, to, size, turn),
        }
    }
    out.set_color_range(if full_by_format(frame.format()) {
        ff::util::color::Range::JPEG
    } else {
        frame.color_range()
    });
    unsafe {
        (*out.as_mut_ptr()).colorspace = (*frame.as_ptr()).colorspace;
    }
    Ok(out)
}

/// One plane of [`turned`], `N` bytes a pixel, stored `w` by `h`.
///
/// **In small squares, and `N` known to the compiler.** This runs over every
/// picture of a reel turned into the master's file, in the cut and in the
/// seam window's playback, and a quarter turn reads down the columns: taken a
/// whole row at a time, each of its pixels came from another line of memory.
fn turn_plane<const N: usize>(
    src: &[u8],
    from: usize,
    dst: &mut [u8],
    to: usize,
    (w, h): (usize, usize),
    turn: Turn,
) {
    const SQUARE: usize = 32;
    let (tw, th) = if turn.swap { (h, w) } else { (w, h) };
    for top in (0..th).step_by(SQUARE) {
        for left in (0..tw).step_by(SQUARE) {
            for y in top..(top + SQUARE).min(th) {
                let right = (left + SQUARE).min(tw);
                let row = &mut dst[y * to + left * N..y * to + right * N];
                for (x, px) in (left..right).zip(row.as_chunks_mut::<N>().0) {
                    let (a, b) = if turn.swap { (y, x) } else { (x, y) };
                    let sx = if turn.flip_x { w - 1 - a } else { a };
                    let sy = if turn.flip_y { h - 1 - b } else { b };
                    let s = sy * from + sx * N;
                    px.copy_from_slice(&src[s..s + N]);
                }
            }
        }
    }
}

/// A reel's picture turned to stand upright in a file of the master's turn
/// ([`Turn::within`]), for the scaler that brings it to the master's size.
///
/// **On its side, it is given bars rather than stretched.** An upright phone
/// clip and a sideways one are 9:16 and 16:9: filled into the master's frame
/// as a reel of another size is, everybody in it came out over three times as
/// wide as they are. `shown` is the shape of the master's stored frame,
/// width over height with its pixel aspect in it; black is laid either side
/// until the picture has it. A half turn or a mirror leaves the shape as it
/// was and lays none.
pub(crate) fn stood(frame: &ff::frame::Video, turn: Turn, shown: f64) -> Result<ff::frame::Video> {
    let mut out = turned(frame, turn)?;
    let sar = unsafe { (*frame.as_ptr()).sample_aspect_ratio };
    let sar = if sar.num > 0 && sar.den > 0 { sar } else { ff::ffi::AVRational { num: 1, den: 1 } };
    if turn.swap && shown.is_finite() && shown > 0.0 {
        let (w, h) = (out.width(), out.height());
        // Turned, the picture's pixels are as wide as they were high.
        let want = shown * f64::from(sar.num) / f64::from(sar.den);
        let have = f64::from(w) / f64::from(h.max(1));
        // Held to eight times the picture: no two real shapes are further.
        let to = |n: f64, least: u32| (n.round() as u32).clamp(least, least.saturating_mul(8));
        let (cw, ch) = if have < want {
            (to(f64::from(h) * want, w), h)
        } else {
            (w, to(f64::from(w) / want, h))
        };
        if (cw, ch) != (w, h) {
            out = on_black(&out, cw, ch);
        }
    }
    unsafe {
        let (o, f) = (out.as_mut_ptr(), frame.as_ptr());
        (*o).pts = (*f).pts;
        (*o).sample_aspect_ratio =
            if turn.swap { ff::ffi::AVRational { num: sar.den, den: sar.num } } else { (*f).sample_aspect_ratio };
        // An unstated matrix is read by the size the picture was stored at,
        // which the turn and the bars have just changed.
        let space = crate::raw_enum(std::ptr::addr_of!((*f).colorspace));
        if space == ff::ffi::AVColorSpace::AVCOL_SPC_UNSPECIFIED as i32 && out_is_yuv(&out) {
            if let Some(read) = crate::conform::read_matrix(space, frame.width(), frame.height()) {
                crate::set_raw_enum(std::ptr::addr_of_mut!((*out.as_mut_ptr()).colorspace), read);
            }
        }
    }
    Ok(out)
}

fn out_is_yuv(frame: &ff::frame::Video) -> bool {
    use ff::format::Pixel;
    !matches!(frame.format(), Pixel::RGBA | Pixel::RGBA64LE)
}

/// `frame`, in one of the formats [`turned`] writes, in the middle of a black
/// one `w` by `h`.
fn on_black(frame: &ff::frame::Video, w: u32, h: u32) -> ff::frame::Video {
    use ff::format::Pixel;
    let mut out = ff::frame::Video::new(frame.format(), w, h);
    let deep = matches!(frame.format(), Pixel::RGBA64LE | Pixel::YUVA444P16LE | Pixel::YUV444P16LE);
    let packed = !out_is_yuv(frame);
    let depth = if deep { 2 } else { 1 };
    let bpp = if packed { 4 * depth } else { depth };
    let (left, top) = (((w - frame.width()) / 2) as usize, ((h - frame.height()) / 2) as usize);
    let (fw, fh) = (frame.width() as usize, frame.height() as usize);
    let luma: u8 = if full_range_frame(frame) { 0 } else { 16 };
    for p in 0..out.planes() {
        // One pixel of black: the high byte of each number is the second.
        let mut black = [0u8; 8];
        if packed {
            black[3 * depth..4 * depth].fill(0xff);
        } else {
            match p {
                0 => black[depth - 1] = luma,
                1 | 2 => black[depth - 1] = 128,
                _ => black[..depth].fill(0xff),
            }
        }
        let (from, to) = (frame.stride(p), out.stride(p));
        let src = frame.data(p);
        let dst = out.data_mut(p);
        // A line of it once, and copied: a pixel at a time over the whole
        // frame, the bars cost more than the turn did.
        let line: Vec<u8> = black[..bpp].iter().copied().cycle().take(w as usize * bpp).collect();
        for y in 0..h as usize {
            let row = &mut dst[y * to..y * to + line.len()];
            if let Some(sy) = y.checked_sub(top).filter(|&sy| sy < fh) {
                let (a, b) = (left * bpp, (left + fw) * bpp);
                row[..a].copy_from_slice(&line[..a]);
                row[a..b].copy_from_slice(&src[sy * from..sy * from + fw * bpp]);
                row[b..].copy_from_slice(&line[b..]);
            } else {
                row.copy_from_slice(&line);
            }
        }
    }
    out.set_color_range(frame.color_range());
    unsafe {
        (*out.as_mut_ptr()).colorspace = (*frame.as_ptr()).colorspace;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(fill: [u8; 3]) -> ff::frame::Video {
        let mut f = ff::frame::Video::new(ff::format::Pixel::YUV420P, 16, 8);
        for (nth, &value) in fill.iter().enumerate() {
            let stride = f.stride(nth);
            let h = if nth == 0 { 8 } else { 4 };
            let w = if nth == 0 { 16 } else { 8 };
            let data = f.data_mut(nth);
            for y in 0..h {
                for x in 0..w {
                    data[y * stride + x] = value;
                }
            }
        }
        f
    }

    fn sample(f: &ff::frame::Video, nth: usize, x: usize, y: usize) -> u8 {
        f.data(nth)[y * f.stride(nth) + x]
    }

    /// A wipe made in the stored pictures of a turned file, shown turned, is
    /// the wipe that was asked for: all eight turns, every side.
    #[test]
    fn a_wipe_in_a_turned_file_comes_from_the_side_asked_for() {
        use crate::transition::Crossing;
        crate::init().unwrap();
        let grey = |level: u8| {
            let mut f = ff::frame::Video::new(ff::format::Pixel::YUV444P, 8, 8);
            for p in 0..3 {
                f.data_mut(p).fill(if p == 0 { level } else { 128 });
            }
            f
        };
        let (old, new) = (grey(20), grey(200));
        let wiped = |kind: Crossing| {
            let Crossing::Wipe(side) = kind else { panic!("not a wipe") };
            let mut out = ff::frame::Video::new(ff::format::Pixel::YUV444P, 8, 8);
            wipe(&old, &new, &mut out, side, 0.25, false).unwrap();
            out
        };
        for n in 0..8 {
            let file = Turn { swap: n & 1 != 0, flip_x: n & 2 != 0, flip_y: n & 4 != 0 };
            for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
                let want = wiped(Crossing::Wipe(side));
                let got = turned(&wiped(file.stored(Crossing::Wipe(side))), file).unwrap();
                for (y, x) in (0..8).flat_map(|y| (0..8).map(move |x| (y, x))) {
                    assert_eq!(sample(&got, 0, x, y), sample(&want, 0, x, y), "{file} {side:?} at {x},{y}");
                }
            }
        }
        assert_eq!(Turn::quarter(1).stored(Crossing::Dissolve), Crossing::Dissolve);
    }

    /// A reel turned into a file of another turn and shown as that file is
    /// shown stands as it does on its own, for all eight turns against all
    /// eight.
    #[test]
    fn a_turned_reel_stands_in_a_turned_file() {
        crate::init().unwrap();
        let mut f = ff::frame::Video::new(ff::format::Pixel::YUV444P, 6, 4);
        for p in 0..3 {
            let stride = f.stride(p);
            let data = f.data_mut(p);
            for y in 0..4 {
                for x in 0..6 {
                    data[y * stride + x] = (40 + 30 * p + 6 * y + x) as u8;
                }
            }
        }
        let bytes = |f: &ff::frame::Video| {
            let (w, h) = (f.width() as usize, f.height() as usize);
            let all: Vec<u8> = (0..3)
                .flat_map(|p| (0..h).flat_map(move |y| (0..w).map(move |x| (p, x, y))))
                .map(|(p, x, y)| sample(f, p, x, y))
                .collect();
            (w, h, all)
        };
        let all = (0..8).map(|n| Turn { swap: n & 1 != 0, flip_x: n & 2 != 0, flip_y: n & 4 != 0 });
        for reel in all.clone() {
            for file in all.clone() {
                let stored = match reel.within(file) {
                    Some(t) => turned(&f, t).unwrap(),
                    None => f.clone(),
                };
                assert_eq!(
                    bytes(&turned(&stored, file).unwrap()),
                    bytes(&turned(&f, reel).unwrap()),
                    "{reel} in {file}"
                );
            }
        }
        assert_eq!(Turn::quarter(1).within(Turn::quarter(1)), None);
        assert_eq!(Turn::quarter(3).within(Turn::quarter(1)), Some(Turn::quarter(2)));
    }

    /// An upright picture in a sideways frame has studio black either side
    /// and keeps its own shape; a half turn has none.
    #[test]
    fn an_upright_picture_is_given_bars() {
        crate::init().unwrap();
        let f = frame([200, 90, 150]);
        let out = stood(&f, Turn::quarter(1), 2.0).unwrap();
        assert_eq!((out.width(), out.height()), (32, 16));
        assert_eq!(sample(&out, 0, 11, 8), 16);
        assert_eq!(sample(&out, 1, 11, 8), 128);
        assert_eq!(sample(&out, 0, 12, 8), 200);
        assert_eq!(sample(&out, 1, 19, 8), 90);
        assert_eq!(sample(&out, 0, 20, 8), 16);
        let out = stood(&f, Turn::quarter(2), 2.0).unwrap();
        assert_eq!((out.width(), out.height()), (16, 8));
    }

    /// Black is studio black, not nought: the pictures around a fade were
    /// coded in the same range, and a frame darker than they can reach is a
    /// frame that flashes.
    #[test]
    fn a_full_fade_lands_on_studio_black() {
        let mut f = frame([200, 90, 150]);
        tint(&mut f, Shade::Black, 1.0).unwrap();
        assert_eq!(sample(&f, 0, 0, 0), 16);
        assert_eq!(sample(&f, 1, 0, 0), 128);
        assert_eq!(sample(&f, 2, 0, 0), 128);
    }

    /// A full-range picture copied into a fresh frame still fades to its own
    /// black, which is nought: the cutter tints the copy, not the original.
    #[test]
    fn a_copy_keeps_the_range_a_fade_is_read_in() {
        let mut from = frame([200, 90, 150]);
        from.set_color_range(ff::util::color::Range::JPEG);
        let mut out = ff::frame::Video::new(ff::format::Pixel::YUV420P, 16, 8);
        copy_into(&from, &mut out).unwrap();
        tint(&mut out, Shade::Black, 1.0).unwrap();
        assert_eq!(sample(&out, 0, 0, 0), 0);
    }

    /// And a fade that has not started leaves every sample where it was.
    #[test]
    fn no_fade_changes_nothing() {
        let mut f = frame([200, 90, 150]);
        tint(&mut f, Shade::White, 0.0).unwrap();
        assert_eq!(
            (sample(&f, 0, 0, 0), sample(&f, 1, 0, 0), sample(&f, 2, 0, 0)),
            (200, 90, 150)
        );
    }

    /// Halfway through a dissolve every sample is halfway between.
    #[test]
    fn a_dissolve_meets_in_the_middle() {
        let (a, b) = (frame([100, 100, 100]), frame([200, 200, 200]));
        let mut out = frame([0, 0, 0]);
        dissolve(&a, &b, &mut out, 0.5).unwrap();
        for nth in 0..3 {
            assert_eq!(sample(&out, nth, 0, 0), 150);
        }
        dissolve(&a, &b, &mut out, 0.0).unwrap();
        assert_eq!(sample(&out, 0, 0, 0), 100);
        dissolve(&a, &b, &mut out, 1.0).unwrap();
        assert_eq!(sample(&out, 0, 0, 0), 200);
    }

    /// A wipe from the left has the arriving picture on the left of the
    /// edge and the departing one on its right, and the edge is where the
    /// fraction says -- in the chroma plane as well as the luma one.
    #[test]
    fn a_wipe_puts_the_edge_where_it_says() {
        let (a, b) = (frame([100, 100, 100]), frame([200, 200, 200]));
        let mut out = frame([0, 0, 0]);
        wipe(&a, &b, &mut out, Side::Left, 0.5, false).unwrap();
        assert_eq!(sample(&out, 0, 0, 0), 200);
        assert_eq!(sample(&out, 0, 7, 0), 200);
        assert_eq!(sample(&out, 0, 8, 0), 100);
        assert_eq!(sample(&out, 0, 15, 0), 100);
        // Chroma is half as wide, so its edge is at 4.
        assert_eq!(sample(&out, 1, 3, 0), 200);
        assert_eq!(sample(&out, 1, 4, 0), 100);
    }

    /// Both ends of every wipe are the whole of one picture. A transition
    /// that showed a sliver of the other at its ends would be a step at the
    /// join, which is the thing it exists to remove.
    #[test]
    fn a_wipe_ends_on_one_picture_or_the_other() {
        let (a, b) = (frame([100, 100, 100]), frame([200, 200, 200]));
        let mut out = frame([0, 0, 0]);
        for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
            for moving in [false, true] {
                wipe(&a, &b, &mut out, side, 0.0, moving).unwrap();
                assert_eq!(sample(&out, 0, 0, 0), 100, "{side:?} {moving} at 0");
                assert_eq!(sample(&out, 0, 15, 7), 100, "{side:?} {moving} at 0");
                wipe(&a, &b, &mut out, side, 1.0, moving).unwrap();
                assert_eq!(sample(&out, 0, 0, 0), 200, "{side:?} {moving} at 1");
                assert_eq!(sample(&out, 0, 15, 7), 200, "{side:?} {moving} at 1");
            }
        }
    }

    fn scaled(
        from: &ff::frame::Video,
        full_in: bool,
        to: ff::format::Pixel,
        full: bool,
    ) -> ff::frame::Video {
        let mut out = ff::frame::Video::new(to, 16, 8);
        Scaler::new((16, 8, from.format(), full_in), (16, 8, to, full))
            .unwrap()
            .run(from, &mut out)
            .unwrap();
        out
    }

    /// The scaler converts the levels wherever the two ranges differ, and
    /// leaves them alone where they agree -- the same size and format
    /// included, which the ordinary scaler copies as they are.
    #[test]
    fn the_scaler_converts_between_ranges() {
        use ff::format::Pixel::{RGB24, YUV420P, YUVJ420P};
        let mut full_black = frame([0, 128, 128]);
        full_black.set_color_range(ff::util::color::Range::JPEG);
        assert_eq!(sample(&scaled(&full_black, true, YUV420P, false), 0, 0, 0), 16);
        assert_eq!(sample(&scaled(&full_black, true, YUV420P, true), 0, 0, 0), 0);
        assert_eq!(sample(&scaled(&full_black, true, YUVJ420P, true), 0, 0, 0), 0);
        let studio_black = frame([16, 128, 128]);
        assert_eq!(sample(&scaled(&studio_black, false, YUV420P, true), 0, 0, 0), 0);
        assert_eq!(sample(&scaled(&studio_black, false, YUVJ420P, true), 0, 0, 0), 0);
        let mut j = ff::frame::Video::new(YUVJ420P, 16, 8);
        for nth in 0..3 {
            let v = if nth == 0 { 0 } else { 128 };
            j.data_mut(nth).iter_mut().for_each(|b| *b = v);
        }
        assert_eq!(sample(&scaled(&j, true, YUV420P, true), 0, 0, 0), 0);
        assert_eq!(sample(&scaled(&j, true, YUV420P, false), 0, 0, 0), 16);
        // An RGB image, which is what an overlay usually is, however its
        // decoder labelled the range.
        let mut rgb = ff::frame::Video::new(RGB24, 16, 8);
        rgb.data_mut(0).iter_mut().for_each(|b| *b = 0);
        for tag in [ff::util::color::Range::Unspecified, ff::util::color::Range::JPEG] {
            rgb.set_color_range(tag);
            let full_in = full_range_frame(&rgb);
            assert_eq!(sample(&scaled(&rgb, full_in, YUV420P, false), 0, 0, 0), 16, "{tag:?}");
            assert_eq!(sample(&scaled(&rgb, full_in, YUV420P, true), 0, 0, 0), 0, "{tag:?}");
        }
    }

    /// A packed or RGB frame is refused rather than written nonsense into.
    #[test]
    fn a_format_that_is_not_planar_yuv_is_refused() {
        assert!(shape_of(ff::format::Pixel::RGB24).is_err());
        assert!(shape_of(ff::format::Pixel::YUYV422).is_err());
        let ten = shape_of(ff::format::Pixel::YUV420P10LE).unwrap();
        assert_eq!((ten.depth, ten.step, ten.log2_w, ten.log2_h), (10, 2, 1, 1));
    }

    fn packed(fill: [u8; 3]) -> ff::frame::Video {
        let mut f = ff::frame::Video::new(ff::format::Pixel::RGB24, 16, 8);
        let stride = f.stride(0);
        let data = f.data_mut(0);
        for y in 0..8 {
            for x in 0..16 {
                data[y * stride + x * 3..y * stride + x * 3 + 3].copy_from_slice(&fill);
            }
        }
        f
    }

    fn rgb_at(f: &ff::frame::Video, x: usize, y: usize) -> [u8; 3] {
        let at = y * f.stride(0) + x * 3;
        [f.data(0)[at], f.data(0)[at + 1], f.data(0)[at + 2]]
    }

    /// A packed RGB master (QuickTime Animation) takes a transition too:
    /// blended in planes and put back, its black nought and its white full.
    #[test]
    fn packed_rgb_is_blended_in_planes() {
        let mut f = packed([200, 90, 150]);
        tint(&mut f, Shade::Black, 1.0).unwrap();
        assert_eq!(rgb_at(&f, 3, 2), [0, 0, 0]);
        let mut f = packed([200, 90, 150]);
        tint(&mut f, Shade::White, 1.0).unwrap();
        assert_eq!(rgb_at(&f, 15, 7), [255, 255, 255]);
        let mut f = packed([200, 90, 150]);
        tint(&mut f, Shade::White, 0.0).unwrap();
        assert_eq!(rgb_at(&f, 0, 0), [200, 90, 150]);
        let (a, b) = (packed([100, 0, 200]), packed([200, 100, 0]));
        let mut out = packed([0, 0, 0]);
        dissolve(&a, &b, &mut out, 0.5).unwrap();
        assert_eq!(rgb_at(&out, 5, 5), [150, 50, 100]);
        wipe(&a, &b, &mut out, Side::Left, 0.5, false).unwrap();
        assert_eq!((rgb_at(&out, 0, 0), rgb_at(&out, 15, 0)), ([200, 100, 0], [100, 0, 200]));
    }

    /// A picture whose rows run up the memory is the picture it is the other
    /// way about: its palette looked up, and its planes put the right way.
    #[test]
    fn rows_that_run_up_the_memory_are_read() {
        use ff::format::Pixel as P;
        for format in [P::PAL8, P::BGR24, P::BGRA] {
            let step = match format { P::PAL8 => 1, P::BGR24 => 3, _ => 4 };
            let mut f = ff::frame::Video::new(format, 5, 3);
            let stride = f.stride(0);
            for y in 0..3 {
                for x in 0..5 * step {
                    f.data_mut(0)[y * stride + x] = (x + 20 * y) as u8;
                }
            }
            if format == P::PAL8 {
                let table = unsafe { std::slice::from_raw_parts_mut((*f.as_mut_ptr()).data[1], 1024) };
                table.iter_mut().enumerate().for_each(|(i, b)| *b = (i / 4) as u8);
            }
            assert!(rows_down(&f).is_none());
            // The same memory, read from its last row up.
            unsafe {
                let p = f.as_mut_ptr();
                (*p).data[0] = (*p).data[0].add(2 * stride);
                (*p).linesize[0] = -(stride as i32);
            }
            let down = rows_down(&f).unwrap();
            let looked = palette_as_rgba(&f);
            assert_eq!(looked.is_some(), format == P::PAL8);
            for (y, x) in (0..3).flat_map(|y| (0..5).map(move |x| (y, x))) {
                let was = (x * step + 20 * (2 - y)) as u8;
                assert_eq!(down.data(0)[y * down.stride(0) + x * step], was, "{format:?}");
                if let Some(rgba) = &looked {
                    assert_eq!(rgba.data(0)[y * rgba.stride(0) + 4 * x], was);
                }
            }
        }
    }

    /// A palette picture's colours come out as its palette has them, alpha
    /// and all, with the frame's own details carried across.
    #[test]
    fn palette_is_looked_up() {
        use ff::format::Pixel as P;
        let mut f = ff::frame::Video::new(P::PAL8, 5, 3);
        let stride = f.stride(0);
        for y in 0..3 {
            for x in 0..5 {
                f.data_mut(0)[y * stride + x] = (x + 5 * y) as u8;
            }
        }
        unsafe {
            let table = std::slice::from_raw_parts_mut((*f.as_mut_ptr()).data[1], 1024);
            for i in 0..256u32 {
                let p = (i << 24) | ((255 - i) << 16) | (i << 8) | (i / 2);
                table[4 * i as usize..4 * i as usize + 4].copy_from_slice(&p.to_ne_bytes());
            }
        }
        f.set_pts(Some(77));
        let out = palette_as_rgba(&f).unwrap();
        assert_eq!((out.format(), out.width(), out.height(), out.pts()), (P::RGBA, 5, 3, Some(77)));
        for y in 0..3 {
            for x in 0..5 {
                let i = (x + 5 * y) as u8;
                let at = y * out.stride(0) + 4 * x;
                assert_eq!(&out.data(0)[at..at + 4], &[255 - i, i, i / 2, i]);
            }
        }
        assert!(palette_as_rgba(&ff::frame::Video::new(P::RGBA, 4, 4)).is_none());
    }

    /// Packed RGB whose samples would not come back exact is not taken.
    #[test]
    fn packed_rgb_that_would_not_come_back_is_refused() {
        use ff::format::Pixel as P;
        for format in [P::RGB565LE, P::RGB555BE, P::X2RGB10LE, P::PAL8, P::RGBAF16LE, P::RGBF32LE] {
            assert!(working(format).is_none(), "{format:?}");
        }
        // Nor floating point in planes, whose samples are no integers.
        for format in [P::GBRPF32LE, P::GBRAPF32LE] {
            assert!(shape_of(format).is_err(), "{format:?}");
        }
        assert_eq!(working(P::RGB48BE), Some(P::GBRP16LE));
        assert_eq!(working(P::BGRZ), Some(P::GBRP));
        assert_eq!(working(P::ARGB), Some(P::GBRAP));
    }

    /// What a packed RGB picture is blended in comes back as it went in, for
    /// every packed RGB a decoder hands over: a fade that has not started
    /// goes through the planes and back, and must change no sample.
    #[test]
    fn packed_rgb_goes_back_as_it_came() {
        use ff::format::Pixel as P;
        let mut bad = Vec::new();
        for format in [
            P::RGB24, P::BGR24, P::ARGB, P::RGBA, P::ABGR, P::BGRA, P::ZRGB, P::RGBZ,
            P::ZBGR, P::BGRZ, P::RGB48BE, P::RGB48LE, P::BGR48LE, P::RGBA64BE,
            P::RGBA64LE, P::BGRA64LE,
        ] {
            let mut f = ff::frame::Video::new(format, 17, 9);
            let stride = f.stride(0);
            let bytes = unsafe {
                let d = &*ff::ffi::av_pix_fmt_desc_get(format.into());
                // Bytes from one pixel to the next, times the width.
                usize::from(d.comp[0].step as u16) * 17
            };
            let mut seed = 12345u32;
            for y in 0..9 {
                for b in &mut f.data_mut(0)[y * stride..y * stride + bytes] {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                    *b = (seed >> 16) as u8;
                }
            }
            let padded = matches!(format, P::ZRGB | P::RGBZ | P::ZBGR | P::BGRZ);
            let was = f.data(0).to_vec();
            tint(&mut f, Shade::White, 0.0).unwrap();
            for y in 0..9 {
                for x in 0..bytes {
                    let at = y * stride + x;
                    // The unused byte of a padded format is not a sample.
                    let pad = padded
                        && matches!((format, x % 4), (P::ZRGB | P::ZBGR, 0) | (P::RGBZ | P::BGRZ, 3));
                    if !pad && f.data(0)[at] != was[at] {
                        bad.push(format!("{format:?} byte {x} row {y}: {} -> {}", was[at], f.data(0)[at]));
                    }
                }
            }
        }
        assert!(bad.is_empty(), "{} samples changed: {:?}", bad.len(), &bad[..bad.len().min(8)]);
    }
}
