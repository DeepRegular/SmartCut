//! Finding the stretches where the picture is flat black or flat white.
//!
//! A junction is usually laid over one: a programme fades to black before the
//! commercials, a station fades out of them, and a flash to white is what a
//! title sequence cuts on. Unlike the silences those stretches say nothing
//! about *whether* a break is there -- a fade to black happens inside a
//! programme too -- so nothing here is ranked or grouped. What comes out is
//! the stretches themselves, for a person to look at.
//!
//! **Every picture is decoded, not only the intra ones.** Every other video
//! pass here reads entry pictures alone, which on broadcast material is one
//! every half second; the stretches being looked for are shorter than that.
//! Measured on a 30-minute 1080i MPEG-2 recording off BS, this pass finds
//! four black stretches and three white ones, and five of the seven run four
//! pictures or fewer -- 0.07 s and 0.13 s. Read at the entry pictures they
//! would have fallen between two samples and been missed altogether.
//!
//! What that costs is a full decode, and what that comes to is whatever the
//! recording can be read at. On a local disc the pass ran at 103 times real
//! time -- 50 seconds of 1920x1080 MPEG-2 in half a second on sixteen cores --
//! and the same pass over the same material on a NAS share ran at 24, at which
//! point it is the network being measured and not the decoder. So half an hour
//! of broadcast is between twenty seconds and a minute and a quarter, which is
//! the same order as the logo's two passes over the entry pictures and is why
//! this is asked for rather than run with them.

use anyhow::{anyhow, Result};
use ffmpeg_next as ff;
use crate::input::ReadPackets;

use crate::Source;

/// Which way the picture is flat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shade {
    Black,
    White,
}

impl Shade {
    pub fn as_str(self) -> &'static str {
        match self {
            Shade::Black => "black",
            Shade::White => "white",
        }
    }
}

/// One stretch of flat picture.
#[derive(Debug, Clone, Copy)]
pub struct Run {
    pub shade: Shade,
    pub start: f64,
    /// Where the picture comes back: the time of the first picture that is no
    /// longer flat, rather than the last flat one.
    ///
    /// So the two ends of a run are both places a cut belongs -- the end of
    /// what came before, and the start of what comes after -- and neither of
    /// them is a picture the viewer would miss.
    pub end: f64,
    /// The last picture that is still flat, which is the one before
    /// [`Run::end`].
    ///
    /// Both are reported because the two answer different questions and the
    /// reference tool answers the other one. Cut at `end` and the flat
    /// stretch is gone exactly; stand on `last` and the picture on screen is
    /// the final frame of black. A reading held up against another tool's is
    /// otherwise a frame out at every stretch, which is what was reported.
    pub last: f64,
    /// How many pictures the run holds. Counted, not worked out from the
    /// length: a broadcast recording does not space its pictures evenly, and
    /// a stretch that repeats a field runs half a picture longer than
    /// `end - start` over `fps` says it does.
    pub pictures: usize,
}

impl Run {
    pub fn duration(&self) -> f64 {
        self.end - self.start
    }
}

pub struct BlankOptions {
    /// Luma at or below which a pixel counts as black, as a fraction of the
    /// way from the recording's black up to its white -- see [`Luma::span`].
    /// Nought is black itself, 16 in an 8-bit broadcast.
    ///
    /// Measured from black, and not from nought, because nought is a level a
    /// broadcast never uses. Taken as a fraction of 0..255 the bottom six
    /// percent of the scale was under 16 and found nothing in a recording
    /// that is black at 16 -- which was reported: 6% found no black at all
    /// and 7%, one code above black, found stretches. This is also what
    /// ffmpeg's `blackdetect` means by its own `pix_th`.
    ///
    /// Not "black itself" either, which is where nothing in a recording
    /// actually stays: noise, dither and the tail of a fade all sit above it.
    /// Measured across 12 to 40 out of 255 on the recording in the module
    /// note, the *number* of stretches found does not change -- the same four
    /// either way. What changes is only how much of a fade is called black:
    /// the one long stretch began a quarter of a second earlier at 40 than at
    /// 12, while the instant the picture came back was the same picture at
    /// every threshold.
    ///
    /// So one end of a fade is soft and the other is exact, which is why both
    /// ends are reported and neither is called the junction. 0.04 is 24 out
    /// of 255, the nearest whole percent under the 25 that 0.10 of 0..255
    /// came to before the level was measured from black.
    pub black_level: f64,
    /// ...and the luma at or above which it counts as white, on the same
    /// span. Higher than the black level is low, because a white frame is a
    /// deliberate flash rather than the end of a fade and is written at the
    /// top of the scale: 0.99 is 232 of the 235 that white is.
    pub white_level: f64,
    /// How much of the picture has to be that dark, or that bright, 0..1. A
    /// channel bug or a scrap of burnt-in text is a percent or two of the
    /// frame and must not keep a black frame from being one.
    ///
    /// **Raising it does not always find fewer stretches.** It finds fewer
    /// black pictures -- that much only ever goes down -- but pictures that
    /// stop counting in the middle of a long stretch cut it in two, and both
    /// halves may still be over the minimum length. Credits on black are the
    /// usual case: while a card is up its text covers two or three percent of
    /// the frame, so on a two-hour film off a movie channel a 51-second
    /// opening at 95% came apart at 96% into 10 and 26 seconds, with the
    /// seconds of a card between them, and the count went up by one.
    /// Reported from the other side as 12 stretches at 94% and 23 at 97%.
    pub coverage: f64,
    /// A border to leave out of the judgement, as a fraction of each side.
    ///
    /// Broadcast pictures carry a line or two of rubbish down the edges --
    /// half a macroblock of grey, the last column of an upscale -- and on a
    /// white frame that is enough to put the coverage under any useful
    /// threshold. It costs nothing on black, where the edge is dark anyway.
    pub inset: f64,
    /// Shortest run worth reporting, in seconds. Zero to say nothing about
    /// the length in seconds.
    pub min_seconds: f64,
    /// ...and in pictures, which is the other way somebody says the same
    /// thing. Both are applied, so a run has to satisfy whichever of them
    /// has been set.
    pub min_pictures: usize,
    /// Whether a stretch of black is wanted, and whether a stretch of white
    /// is.
    ///
    /// Both, out of the box. They are told apart here because they are not
    /// equally useful to everybody: black is where a junction is laid on
    /// broadcast, while a flash to white belongs to whatever was being
    /// watched -- a title sequence cuts on one, and so does a camera flash in
    /// a news item, which on some material is dozens of stretches nobody
    /// asked about. Turning one off is not a filter over the answer: the
    /// pictures are never called that shade in the first place, so what is
    /// written down is the question that was asked.
    pub black: bool,
    pub white: bool,
    /// How many cores the decode may have. Zero, the default, is all of them.
    pub threads: usize,
}

impl Default for BlankOptions {
    fn default() -> Self {
        Self {
            black_level: 0.04,
            white_level: 0.99,
            coverage: 0.98,
            inset: 0.02,
            min_seconds: 0.0,
            min_pictures: 2,
            black: true,
            white: true,
            threads: 0,
        }
    }
}

/// How many samples a picture is judged on, across and down.
///
/// The decode is the cost of this pass, not the counting, so the grid is
/// about being able to say "98% of the picture" with a straight face rather
/// than about speed: 128 by 72 is nine thousand pixels, and a percent of the
/// picture is ninety of them.
const GRID_X: usize = 128;
const GRID_Y: usize = 72;

/// What one picture came to.
#[derive(Debug, Clone, Copy)]
struct Look {
    time: f64,
    shade: Option<Shade>,
}

/// Where the luma plane is, and how wide a sample of it is.
///
/// Read from the format rather than assumed. 4K off a recorder is 10-bit
/// HEVC, and reading its luma as bytes finds half a sample in every one:
/// noise, and never black. The colour planes are not touched at all -- a
/// picture this pass calls black may be any colour, and a flat blue frame is
/// not what anybody is looking for -- so a semi-planar format needs no
/// special case either, its luma being plane 0 like everything else's.
struct Luma {
    /// Bits per sample, from the format's own descriptor.
    depth: u32,
    big_endian: bool,
    /// Bytes from one sample to the next along a row, the first one's
    /// offset into the row, and how far up its bits sit: one, nought and
    /// nought for the planar formats every decoder here hands over, but two
    /// and one for a packed UYVY off an uncompressed recording, and a shift
    /// of six for P010. Read as planar, those gave the chroma, or every
    /// sample 64 times too large, and never a black picture.
    step: usize,
    offset: usize,
    shift: u32,
}

impl Luma {
    fn of(format: ff::format::Pixel) -> Result<Self> {
        // SAFETY: `av_pix_fmt_desc_get` takes a format and returns a pointer
        // into libavutil's own static table, or null for a format it does not
        // know. Nothing is owned and nothing is freed.
        let desc = unsafe { ff::ffi::av_pix_fmt_desc_get(format.into()) };
        if desc.is_null() {
            return Err(anyhow!("unknown pixel format {format:?}"));
        }
        let desc = unsafe { &*desc };
        if desc.flags & (ff::ffi::AV_PIX_FMT_FLAG_RGB as u64) != 0 {
            // No luma plane to read. Nothing that decodes a recording lands
            // here; a still image fed in by hand could.
            return Err(anyhow!("{format:?} has no luma plane"));
        }
        if desc.flags & (ff::ffi::AV_PIX_FMT_FLAG_PAL as u64) != 0 {
            return Err(anyhow!("{format:?} is palettised"));
        }
        let depth = desc.comp[0].depth as u32;
        if depth == 0 || depth > 16 {
            return Err(anyhow!("{format:?} carries {depth}-bit luma"));
        }
        let c = &desc.comp[0];
        let wide = if depth > 8 { 2 } else { 1 };
        if desc.flags & (ff::ffi::AV_PIX_FMT_FLAG_BITSTREAM as u64) != 0
            || (c.step as usize) < wide
            || c.shift as u32 + depth > 8 * wide as u32
        {
            // A bitstream format counts its step in bits, not bytes, and a
            // row of one is an eighth of the width read here.
            return Err(anyhow!("{format:?} does not lay its luma out in bytes"));
        }
        Ok(Self {
            depth,
            big_endian: desc.flags & (ff::ffi::AV_PIX_FMT_FLAG_BE as u64) != 0,
            step: c.step as usize,
            offset: c.offset as usize,
            shift: c.shift as u32,
        })
    }

    /// Where black and white are at this depth: the two ends a level is a
    /// fraction of the way between.
    ///
    /// **Shifted, not scaled to the largest sample.** The same picture at two
    /// depths is the same code values shifted up -- white is 235 at 8 bits
    /// and 940 at 10, which is 235 times four -- while the largest sample
    /// goes 255 to 1023, which is not 255 times four. Taking the fraction of
    /// that would make every level a shade stricter the deeper the recording
    /// is written, and a 10-bit flash to white in a 4K recording off a
    /// recorder was missed that way.
    ///
    /// **Studio levels whatever range the picture says it is in**, the ones a
    /// fade is written with (`transition::Shade::yuv`). A full-range picture's
    /// black is under the bottom of this span and its white over the top, so
    /// both are still found, and a level means the same luma on a phone's
    /// recording as on a broadcast one. Measured from nought and full scale
    /// there instead, the defaults came to 10 and 252 on full-range material,
    /// where 0.8.5 had looked for 25 and 234 -- a phone's noisy fade to black
    /// and its JPEG-soft flash to white were both missed.
    fn span(&self) -> (f64, f64) {
        if self.depth < 8 {
            return (0.0, ((1u32 << self.depth) - 1) as f64);
        }
        let black = crate::transition::Shade::Black.yuv(self.depth).0;
        let white = crate::transition::Shade::White.yuv(self.depth).0;
        (black as f64, white as f64)
    }

    /// The sample a level comes to.
    ///
    /// The fraction is dropped, with a hair of slack under a whole sample: a
    /// level typed as a luma value in 環境設定 is carried as the percent it
    /// comes to, and 17 out of 16..235 comes back as 16.9999... on the way
    /// here, which is not the 17 that was typed.
    fn level(&self, fraction: f64) -> u32 {
        let (black, white) = self.span();
        (black + fraction.clamp(0.0, 1.0) * (white - black) + 1e-6) as u32
    }

    /// One sample out of the plane's bytes.
    fn at(&self, row: &[u8], x: usize) -> u32 {
        let i = self.offset + x * self.step;
        let v = if self.depth <= 8 {
            row[i] as u32
        } else {
            let (a, b) = (row[i], row[i + 1]);
            if self.big_endian {
                u16::from_be_bytes([a, b]) as u32
            } else {
                u16::from_le_bytes([a, b]) as u32
            }
        };
        // Masked to the depth: in a packed 10-bit format the two bytes read
        // carry the next component's low bits above the luma's (XV30's V,
        // V30X's), and left in they put every sample past white.
        (v >> self.shift) & ((1u32 << self.depth) - 1)
    }
}

/// Is this picture flat, and which way?
fn look_at(frame: &ff::frame::Video, luma: &Luma, opts: &BlankOptions) -> Option<Shade> {
    let (w, h) = (frame.width() as usize, frame.height() as usize);
    if w == 0 || h == 0 {
        return None;
    }
    let inset = opts.inset.clamp(0.0, 0.4);
    let (x0, x1) = ((w as f64 * inset) as usize, w - (w as f64 * inset) as usize);
    let (y0, y1) = ((h as f64 * inset) as usize, h - (h as f64 * inset) as usize);
    let (iw, ih) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
    if iw == 0 || ih == 0 {
        return None;
    }
    let dark = luma.level(opts.black_level);
    let bright = luma.level(opts.white_level);
    // The plane as every other pass takes it, which is where a picture stored
    // from the bottom up -- a raw `.avi` can be -- is turned over: its stride
    // is negative, and read as a count of bytes it left no row to look at and
    // the picture was never black or white. See [`crate::Luma8`].
    let plane = crate::Luma8::of(frame);
    let (data, stride) = (plane.data, plane.stride);
    let cols = GRID_X.min(iw);
    let rows = GRID_Y.min(ih);
    // The furthest sample a row is read at has to be inside the row. A format
    // whose luma step is wider than its share of the row -- packed 4:1:1,
    // which a raw AVI can declare, puts four bytes a sample in a row one and
    // a half bytes a pixel wide -- indexed past it, which is a panic.
    let x_last = x0 + (cols - 1) * iw / cols;
    let wide = if luma.depth > 8 { 2 } else { 1 };
    let reach = luma.offset + x_last * luma.step + wide;
    if reach > stride {
        return None;
    }
    let mut seen = 0usize;
    let mut black = 0usize;
    let mut white = 0usize;
    for j in 0..rows {
        let y = y0 + j * ih / rows;
        let from = plane.upward.map_or(y, |last| last - y) * stride;
        let Some(row) = data.get(from..from + reach) else {
            // A plane shorter than its own stride says the frame was not
            // decoded whole. Judging it would be judging whatever is in the
            // buffer.
            return None;
        };
        for i in 0..cols {
            let x = x0 + i * iw / cols;
            let v = luma.at(row, x);
            seen += 1;
            if opts.black && v <= dark {
                black += 1;
            } else if opts.white && v >= bright {
                white += 1;
            }
        }
    }
    if seen == 0 {
        return None;
    }
    let need = opts.coverage.clamp(0.0, 1.0) * seen as f64;
    if opts.black && (black as f64) >= need {
        Some(Shade::Black)
    } else if opts.white && (white as f64) >= need {
        Some(Shade::White)
    } else {
        None
    }
}

/// Turn what each picture came to into the runs worth reporting.
///
/// `tail` is where the last picture ends, so that a recording finishing on
/// black still says where that black stopped.
fn runs_from(looks: &[Look], tail: f64, opts: &BlankOptions) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::new();
    // The shade, where the run began, how many pictures it holds, and the
    // last of them.
    let mut open: Option<(Shade, f64, usize, f64)> = None;
    let close = |out: &mut Vec<Run>, open: Option<(Shade, f64, usize, f64)>, end: f64| {
        if let Some((shade, start, pictures, last)) = open {
            out.push(Run {
                shade,
                start,
                end,
                last,
                pictures,
            });
        }
    };
    for look in looks {
        match (open, look.shade) {
            (Some((shade, start, n, _)), Some(now)) if shade == now => {
                open = Some((shade, start, n + 1, look.time));
            }
            (held, now) => {
                close(&mut out, held, look.time);
                open = now.map(|shade| (shade, look.time, 1, look.time));
            }
        }
    }
    close(&mut out, open, tail);
    // With the hair of slack the saved answer is filtered with (the GUI's
    // `flat_keep`): a run of exactly the minimum -- three seconds of black at
    // 60 fps -- comes out of `end - start` as 2.9999999999999996 at some
    // positions on an mp4's clock. Without it the run was dropped by a fresh
    // pass and kept when a pass at a shorter minimum was served from its cache.
    out.retain(|r| {
        r.pictures >= opts.min_pictures.max(1) && r.duration() + 1e-9 >= opts.min_seconds
    });
    out
}

/// What the decode has seen so far.
struct Walk {
    /// Where the luma is, and the format it was worked out from. Worked out
    /// again whenever a picture arrives in another format: a decoder
    /// re-initialised mid-stream -- a Main10 stream that goes to Main, or two
    /// recordings run together -- hands over 8-bit pictures after 10-bit
    /// ones, and reading those by the 10-bit rule indexed two bytes a sample
    /// into a row one byte a sample wide, which is a panic past its middle.
    luma: Option<(ff::format::Pixel, Luma)>,
    looks: Vec<Look>,
    /// The last time taken, so that a picture out of order can be passed over.
    last: f64,
    /// The time taken before that one, for telling a picture out of order
    /// from a picture after one that was: see [`Walk::after_a_stray`].
    before: f64,
    /// The gap before it; see where this is set up.
    gap: f64,
    /// How long the container says that last picture is up, where it says.
    length: Option<f64>,
    /// A frame of the recording's picture rate, for
    /// [`crate::index::stray_shown_at`].
    fd: f64,
}

/// Where a decoded picture stands, by the decoder's best guess where it has
/// no time of its own: an `.avi` with B pictures times its packets by decode
/// order alone, and two in three of an Xvid one's pictures came out with none
/// -- a second of black was found as six pictures and started 0.4 s late.
fn shown_at(frame: &ff::frame::Video, src: &Source) -> Option<f64> {
    let pts = frame.pts().or_else(|| frame.timestamp())?;
    Some(pts as f64 * src.video.time_base - src.start_time)
}

impl Walk {
    fn take(&mut self, t: f64, frame: &ff::frame::Video, src: &Source, opts: &BlankOptions) -> Result<()> {
        // Out of order, which a recording off air manages at a discontinuity.
        // Taken as it stands it would put a run's two ends the wrong way
        // round.
        if t <= self.last && !self.after_a_stray(t) {
            return Ok(());
        }
        if self.last.is_finite() {
            self.gap = t - self.last;
        }
        self.before = self.last;
        self.last = t;
        let own = frame.packet().duration;
        self.length = (own > 0).then_some(own as f64 * src.video.time_base);
        let format = frame.format();
        if self.luma.as_ref().is_none_or(|(was, _)| *was != format) {
            self.luma = Some((format, Luma::of(format)?));
        }
        let (_, luma) = self.luma.as_ref().expect("just set");
        self.looks.push(Look {
            time: t,
            shade: look_at(frame, luma, opts),
        });
        Ok(())
    }
}

impl Walk {
    /// Whether the picture before this one, `t`, was the one out of place,
    /// and is now taken back.
    ///
    /// **Reception damage that hits only an I or P picture's shown time**
    /// puts that one picture minutes ahead of the pictures around it, and the
    /// walk throws its time away (`strays` in [`crate::index`]). Here it was
    /// taken as the latest time, every picture after it was passed over as
    /// out of order, and the flat stretches of the rest of the recording were
    /// never looked for: one I picture of a broadcast recording hit that way
    /// 30 s in, and the six black stretches after it were not found. A
    /// picture shown more than [`crate::index::STRAY`] after both the one before it and the
    /// one after it, which is shown between the two, is that damage; a long
    /// hold has the pictures after it shown after it.
    fn after_a_stray(&mut self, t: f64) -> bool {
        // In the order the pictures are shown, by the rule the proxy and the
        // seam window read them with ([`crate::index::stray_shown_at`]):
        // within a minute, only where the two either side of it are on one
        // clock. Two screen recordings joined with `cat`, the first ending
        // on one picture after a still of 30 s, had that picture taken for
        // damage by the bare five seconds, where the walk and 0.9.0 keep it.
        let judged = self.fd.is_finite()
            && self.fd > 0.0
            && crate::index::stray_shown_at(self.last, self.before, t, self.fd).is_some();
        if !(self.before.is_finite() && t > self.before && judged) {
            return false;
        }
        self.looks.pop();
        self.last = self.before;
        self.before = f64::NEG_INFINITY;
        true
    }
}

/// Walk the pictures and note every flat stretch.
pub fn find_runs(src: &Source, opts: &BlankOptions) -> Result<Vec<Run>> {
    find_runs_with(src, opts, None)
}

/// As [`find_runs`], reporting how far through the recording it has read.
pub fn find_runs_with(
    src: &Source,
    opts: &BlankOptions,
    mut progress: Option<Box<dyn FnMut(f64) + Send>>,
) -> Result<Vec<Run>> {
    crate::init()?;
    let mut ictx = crate::input::demux(&src.input.url)?;
    // From the head as the cut and the film strip read it, sought only where
    // the open has lost some of it: a Matroska file with a WebVTT block
    // libavformat cannot parse threw its first two seconds of pictures away
    // while it looked ahead, and a second of black at the head was reported
    // as two, running on over the picture that came back.
    // See [`crate::sound::sought_at_head`].
    if crate::sound::sought_at_head(&ictx, &src.input.url) {
        let target = crate::input::head_seek(&ictx);
        let _ = ictx.seek(target, ..target);
    }
    let idx = src.video.stream_index;
    // Only the pictures are read. See [`crate::input::keep_only`].
    crate::input::keep_only(&mut ictx, &[idx]);
    let params = ictx
        .stream(idx)
        .ok_or_else(|| anyhow!("video stream vanished"))?
        .parameters();
    let mut decoder = crate::video_decoder_with(params, opts.threads)?;

    let mut walk = Walk {
        luma: None,
        looks: Vec::new(),
        last: f64::NEG_INFINITY,
        before: f64::NEG_INFINITY,
        // Uneven, so it is measured rather than taken from the frame rate: a
        // broadcast recording does not space its pictures evenly. Only the
        // last picture's end is wanted from it, and the gap before it is the
        // best guess at that.
        gap: 1.0 / src.video.frame_rate.max(1.0),
        length: None,
        fd: src.video.frame_duration(),
    };
    let mut frame = ff::frame::Video::empty();
    let mut told = -1.0;
    // An H.264 `.mpg` holds pictures whose packets carry no time, and a
    // picture with none was passed over here: a second of black in one
    // `ffmpeg -f mpeg` made with B pictures was not found at all, where the
    // walk, the editor and the cut place them. Placed by the same rule. See
    // [`crate::preview::Untimed`].
    let mut untimed = crate::preview::Untimed::new(&src.video);

    // In the order they are shown over a hole in the recording: the last
    // picture before one comes out of an MPEG-2 decoder behind the first ones
    // past it, and was passed over as out of order -- a black stretch that
    // ended or began on it was a picture out. See [`crate::preview::ShownOrder`].
    let mut order = crate::preview::ShownOrder::of(src);

    let mut reading = untimed.paired(ictx.read_packets(), idx);
    while let Some((stream, mut packet, doubted)) = reading.read() {
        if stream.index() != idx {
            continue;
        }
        untimed.place(&mut packet, doubted);
        if decoder.send_packet(&packet).is_err() {
            continue;
        }
        while decoder.receive_frame(&mut frame).is_ok() {
            let Some(t) = shown_at(&frame, src) else { continue };
            let picture = std::mem::replace(&mut frame, ff::frame::Video::empty());
            for (t, shown) in order.ready(t, picture) {
                walk.take(t, &shown, src, opts)?;
            }
        }
        if let Some(f) = progress.as_mut() {
            // From the picture taken before the last: a last one minutes
            // ahead may be damage that the next picture takes back (see
            // [`Walk::after_a_stray`]), and read as it stood it said the
            // whole recording was done and the bar stood still at the end
            // from there on.
            let done = (walk.before.max(0.0) / src.duration.max(1e-9)).clamp(0.0, 1.0);
            if done - told >= 0.02 {
                told = done;
                f(done);
            }
        }
    }
    // The pictures a decoder is still holding are the end of the recording,
    // which is exactly where a fade to black tends to be.
    if decoder.send_eof().is_ok() {
        while decoder.receive_frame(&mut frame).is_ok() {
            let Some(t) = shown_at(&frame, src) else { continue };
            let picture = std::mem::replace(&mut frame, ff::frame::Video::empty());
            for (t, shown) in order.ready(t, picture) {
                walk.take(t, &shown, src, opts)?;
            }
        }
    }
    for (t, shown) in order.rest() {
        walk.take(t, &shown, src, opts)?;
    }
    if let Some(f) = progress.as_mut() {
        f(1.0);
    }
    // Not the earlier copy of an overlap two joined recordings both hold,
    // which no cut writes and the editor does not show: its stretches were
    // found a second time there, and one that ran on into the recording after
    // the join was two, with a mark at the join. Read on the clock the kept
    // pictures run on end to end and put back. See [`crate::logo::dropped`].
    let holes = crate::logo::dropped(src);
    if holes.is_empty() {
        return Ok(runs_from(&walk.looks, tail_of(&walk, src.duration), opts));
    }
    let looks: Vec<Look> = walk
        .looks
        .iter()
        .filter_map(|l| {
            crate::logo::folded(&holes, l.time).map(|time| Look { time, shade: l.shade })
        })
        .collect();
    let tail = crate::logo::folded(&holes, tail_of(&walk, src.duration)).unwrap_or_else(|| {
        looks.last().map_or(0.0, |l| l.time)
    });
    let mut runs = runs_from(&looks, tail, opts);
    for r in &mut runs {
        r.start = crate::logo::unfolded(&holes, r.start);
        r.end = crate::logo::unfolded(&holes, r.end);
        r.last = crate::logo::unfolded(&holes, r.last);
    }
    Ok(runs)
}

/// Where the last picture read stops being on screen.
///
/// The gap before it, as a broadcast recording is measured -- **except where
/// that gap is many of the picture's own length.** A screen recording holds a
/// picture for as long as nothing moves, and one that ended on black held it
/// three seconds and then sent one more picture of a sixtieth: taken as up
/// for the three seconds before it, the black ran three seconds past the end
/// of the recording, and was that much longer for the minimum it is held to.
/// Four times, so that a broadcast picture is measured as it always was:
/// its gap is its frame, or a field more where one is repeated, and a
/// field-coded one is stated as the half of it its first field's packet is.
///
/// **And where the picture is held for many of the gap before it**, up to the
/// recording's own end (`end`): one that closes on a black still of five
/// seconds states it as that long, and measured by the gap it was black for a
/// thirtieth of a second, under any minimum.
fn tail_of(walk: &Walk, end: f64) -> f64 {
    match walk.length {
        Some(own) if walk.gap > 4.0 * own => walk.last + own,
        Some(own) if own > 4.0 * walk.gap => {
            (walk.last + own).min(end.max(walk.last + walk.gap))
        }
        _ => walk.last + walk.gap,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn looks(spec: &[(f64, Option<Shade>)]) -> Vec<Look> {
        spec.iter()
            .map(|&(time, shade)| Look { time, shade })
            .collect()
    }

    const B: Option<Shade> = Some(Shade::Black);
    const W: Option<Shade> = Some(Shade::White);
    const N: Option<Shade> = None;

    #[test]
    fn a_run_ends_where_the_picture_comes_back() {
        let opts = BlankOptions {
            min_pictures: 1,
            ..Default::default()
        };
        let runs = runs_from(
            &looks(&[(0.0, N), (0.1, B), (0.2, B), (0.3, N), (0.4, N)]),
            0.5,
            &opts,
        );
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].shade, Shade::Black);
        assert_eq!(runs[0].start, 0.1);
        // 0.3 -- the first picture that is not black -- and not 0.2.
        assert_eq!(runs[0].end, 0.3);
        // ...and 0.2 is the last one that is, which the other tool reports
        // and 環境設定 can ask for.
        assert_eq!(runs[0].last, 0.2);
        assert_eq!(runs[0].pictures, 2);
    }

    #[test]
    fn black_next_to_white_is_two_runs() {
        let opts = BlankOptions {
            min_pictures: 1,
            ..Default::default()
        };
        let runs = runs_from(&looks(&[(0.0, B), (0.1, W), (0.2, N)]), 0.3, &opts);
        assert_eq!(runs.len(), 2);
        assert_eq!((runs[0].shade, runs[0].end), (Shade::Black, 0.1));
        assert_eq!((runs[1].shade, runs[1].end), (Shade::White, 0.2));
    }

    #[test]
    fn a_recording_that_ends_black_ends_its_run() {
        let opts = BlankOptions {
            min_pictures: 1,
            ..Default::default()
        };
        let runs = runs_from(&looks(&[(0.0, N), (0.1, B), (0.2, B)]), 0.3, &opts);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].end, 0.3);
        assert_eq!(runs[0].last, 0.2);
    }

    #[test]
    fn both_minimums_are_applied() {
        let spec = [(0.0, N), (0.1, B), (0.2, B), (0.3, N)];
        let by_pictures = runs_from(
            &looks(&spec),
            0.4,
            &BlankOptions {
                min_pictures: 3,
                ..Default::default()
            },
        );
        assert!(by_pictures.is_empty(), "two pictures is not three");
        let by_seconds = runs_from(
            &looks(&spec),
            0.4,
            &BlankOptions {
                min_pictures: 1,
                min_seconds: 0.5,
                ..Default::default()
            },
        );
        assert!(by_seconds.is_empty(), "0.2 s is not half a second");
        let both = runs_from(
            &looks(&spec),
            0.4,
            &BlankOptions {
                min_pictures: 2,
                min_seconds: 0.15,
                ..Default::default()
            },
        );
        assert_eq!(both.len(), 1);
    }

    /// A run of exactly the minimum is kept even where the clock's rounding
    /// makes it a hair short, as the saved answer's filter keeps it.
    #[test]
    fn a_run_of_exactly_the_minimum_is_kept() {
        let tb = 1.0 / 15360.0;
        let a = (0..15360 * 600)
            .step_by(256)
            .find(|&a| ((a + 46080) as f64 * tb) - (a as f64 * tb) < 3.0)
            .expect("a position where 3 s rounds short");
        let (s, e) = (a as f64 * tb, (a + 46080) as f64 * tb);
        let runs = runs_from(
            &looks(&[(s - 0.1, N), (s, B), (e - 0.1, B), (e, N)]),
            e + 0.1,
            &BlankOptions {
                min_pictures: 1,
                min_seconds: 3.0,
                ..Default::default()
            },
        );
        assert_eq!(runs.len(), 1);
    }

    /// A recording that ends on a held picture ends where its last picture
    /// does, not a hold past it; a broadcast one is measured by its gaps.
    #[test]
    fn the_last_picture_is_not_taken_for_the_hold_before_it() {
        let walk = |gap: f64, length: Option<f64>| Walk {
            luma: None,
            looks: Vec::new(),
            last: 27.983,
            before: f64::NEG_INFINITY,
            gap,
            length,
            fd: 1.0 / 60.0,
        };
        assert!((tail_of(&walk(2.983, Some(1.0 / 60.0)), 28.0) - 28.0).abs() < 1e-3);
        // A repeated field, a frame and a half before it: as it was.
        assert_eq!(tail_of(&walk(0.05, Some(1.0 / 30.0)), 28.0), 27.983 + 0.05);
        // ...and where nothing says how long it is.
        assert_eq!(tail_of(&walk(2.983, None), 28.0), 27.983 + 2.983);
        // One held for five seconds is up for them, but not past the end of
        // the recording, whatever is stated of it.
        assert_eq!(tail_of(&walk(0.05, Some(5.0)), 33.5), 27.983 + 5.0);
        assert_eq!(tail_of(&walk(0.05, Some(5000.0)), 32.983), 32.983);
        assert_eq!(tail_of(&walk(0.05, Some(5.0)), 0.0), 27.983 + 0.05);
    }

    /// A picture whose time alone was hit, minutes ahead of the pictures
    /// around it, is taken back when the next one comes, and the pictures
    /// after it are looked at; a picture out of order is still passed over,
    /// and a long hold is not taken for damage.
    #[test]
    fn a_picture_minutes_ahead_does_not_end_the_walk() {
        let mut walk = Walk {
            luma: None,
            looks: Vec::new(),
            last: f64::NEG_INFINITY,
            before: f64::NEG_INFINITY,
            gap: 0.04,
            length: None,
            fd: 0.5,
        };
        // As `take` does with each picture's time.
        let admit = |walk: &mut Walk, t: f64| {
            if t <= walk.last && !walk.after_a_stray(t) {
                return;
            }
            walk.before = walk.last;
            walk.last = t;
            walk.looks.push(Look { time: t, shade: None });
        };
        // A picture shown a little before the one ahead of it (less than
        // `STRAY`) after a long hold is passed over as out of order.
        for t in [0.0, 0.5, 1.0, 4445.0, 1.5, 2.0, 1.9, 2.5, 80.0, 77.0, 81.0] {
            admit(&mut walk, t);
        }
        let times: Vec<f64> = walk.looks.iter().map(|l| l.time).collect();
        assert_eq!(times, vec![0.0, 0.5, 1.0, 1.5, 2.0, 2.5, 80.0, 81.0]);
        // A bit of the time hit 23.3 s on is taken back too; the last
        // picture after a still of 30 s, followed by a recording joined
        // with `cat` whose clock went back, is not.
        for (fd, seq, want) in [
            (0.5, vec![0.0, 0.5, 1.0, 24.8, 2.0, 2.5], vec![0.0, 0.5, 1.0, 2.0, 2.5]),
            (
                1.0 / 30.0,
                vec![3.4, 3.433, 33.466, 11.433, 21.433, 21.466],
                vec![3.4, 3.433, 33.466],
            ),
        ] {
            walk.fd = fd;
            walk.looks.clear();
            walk.last = f64::NEG_INFINITY;
            walk.before = f64::NEG_INFINITY;
            for t in seq {
                admit(&mut walk, t);
            }
            let times: Vec<f64> = walk.looks.iter().map(|l| l.time).collect();
            assert_eq!(times, want);
        }
    }

    /// A level is a fraction of the same span the samples are shifted on,
    /// so the same picture reads the same whether its luma is 8-bit or
    /// 10-bit.
    #[test]
    fn depth_is_read_from_the_format() {
        let eight = Luma::of(ff::format::Pixel::YUV420P).unwrap();
        assert_eq!((eight.depth, eight.span()), (8, (16.0, 235.0)));
        let ten = Luma::of(ff::format::Pixel::YUV420P10LE).unwrap();
        assert_eq!((ten.depth, ten.span()), (10, (64.0, 940.0)));
        assert!(!ten.big_endian);
        assert_eq!(ten.at(&[0x40, 0x00], 0), 64);
        assert_eq!(eight.at(&[16], 0), 16);
    }

    /// A picture of one flat shade, for [`look_at`] to judge.
    fn flat(value: u8) -> ff::frame::Video {
        let mut frame = ff::frame::Video::new(ff::format::Pixel::YUV420P, 64, 64);
        frame.data_mut(0).fill(value);
        frame
    }

    /// A picture stored from the bottom up is judged like any other, and the
    /// row it is judged by is the one at that height.
    #[test]
    fn a_picture_stored_upwards_is_judged() {
        let luma = Luma::of(ff::format::Pixel::YUV420P).unwrap();
        for height in [16u32, 40] {
            let mut frame = ff::frame::Video::new(ff::format::Pixel::YUV420P, 64, height);
            let stride = frame.stride(0);
            frame.data_mut(0).fill(16);
            // White rubbish in the picture's top row, which is last in memory.
            let top = (height as usize - 1) * stride;
            frame.data_mut(0)[top..].fill(235);
            // SAFETY: the pointer stays in the plane, on its last row; the
            // buffer is held by the frame's own reference, not by `data`.
            unsafe {
                let f = frame.as_mut_ptr();
                (*f).data[0] = (*f).data[0].add(top);
                (*f).linesize[0] = -(*f).linesize[0];
            }
            let look = |inset| look_at(&frame, &luma, &BlankOptions { inset, ..Default::default() });
            // Inside the border left out it is black; with none left out the
            // white row is seen, one in sixteen or one in forty.
            assert_eq!(look(0.1), Some(Shade::Black), "{height}");
            assert_eq!(look(0.0), None, "{height}");
            // ...and that row is the top one, not the bottom one.
            assert_eq!(luma.at(&crate::Luma8::of(&frame).data[top..], 0), 235);
        }
    }

    /// A shade that has been turned off is not looked for, rather than found
    /// and dropped afterwards: what goes on disc is the question that was
    /// asked, so a detection for black alone never says the word white.
    #[test]
    fn a_shade_turned_off_is_not_reported() {
        let luma = Luma::of(ff::format::Pixel::YUV420P).unwrap();
        let both = BlankOptions::default();
        assert_eq!(look_at(&flat(16), &luma, &both), Some(Shade::Black));
        assert_eq!(look_at(&flat(235), &luma, &both), Some(Shade::White));

        let dark_only = BlankOptions {
            white: false,
            ..Default::default()
        };
        assert_eq!(look_at(&flat(16), &luma, &dark_only), Some(Shade::Black));
        assert_eq!(look_at(&flat(235), &luma, &dark_only), None);

        let pale_only = BlankOptions {
            black: false,
            ..Default::default()
        };
        assert_eq!(look_at(&flat(16), &luma, &pale_only), None);
        assert_eq!(look_at(&flat(235), &luma, &pale_only), Some(Shade::White));
    }

    /// Broadcast white is 235 at 8 bits and 940 at 10, and the default level
    /// has to call both of them white. Taken against the largest sample the
    /// depth holds it called the 10-bit one grey, and a flash to white in a
    /// 4K recording off a recorder was never reported.
    #[test]
    fn white_reads_the_same_at_either_depth() {
        let level = BlankOptions::default().white_level;
        let eight = Luma::of(ff::format::Pixel::YUV420P).unwrap();
        let ten = Luma::of(ff::format::Pixel::YUV420P10LE).unwrap();
        assert!(235 >= eight.level(level));
        assert!(940 >= ten.level(level));
        // ...and black, which is 16 and 64, stays under the other end.
        let dark = BlankOptions::default().black_level;
        assert!(16 <= eight.level(dark));
        assert!(64 <= ten.level(dark));
    }

    /// A luma value typed in 環境設定 is carried as the percent it comes to,
    /// `(v - 16) * 100 / 219`, and has to come back as that value -- at
    /// either depth -- and not as the one under it.
    #[test]
    fn a_typed_value_comes_back_whole() {
        let eight = Luma::of(ff::format::Pixel::YUV420P).unwrap();
        let ten = Luma::of(ff::format::Pixel::YUV420P10LE).unwrap();
        for v in 16..=235u32 {
            let fraction = ((v as f64 - 16.0) * 100.0 / 219.0) / 100.0;
            assert_eq!(eight.level(fraction), v, "{v}");
            assert_eq!(ten.level(fraction), v << 2, "{v}");
        }
    }

    /// Nought is black itself, so every level on the scale finds a picture
    /// written at broadcast black. Measured against 0..255 the bottom six
    /// percent was under 16, and a black frame was not black at any of them.
    #[test]
    fn the_bottom_of_the_scale_is_black() {
        let luma = Luma::of(ff::format::Pixel::YUV420P).unwrap();
        for percent in 0..=10 {
            let opts = BlankOptions {
                black_level: percent as f64 / 100.0,
                ..Default::default()
            };
            assert_eq!(look_at(&flat(16), &luma, &opts), Some(Shade::Black), "{percent}%");
        }
        // One step above black is not black at nought...
        let none = BlankOptions {
            black_level: 0.0,
            ..Default::default()
        };
        assert_eq!(look_at(&flat(17), &luma, &none), None);
        // ...and a full-range picture is judged on the same span: its black,
        // nought, is under the bottom of it, and its white over the top.
        let full = Luma::of(ff::format::Pixel::YUVJ420P).unwrap();
        assert_eq!(full.span(), (16.0, 235.0));
        assert_eq!(look_at(&flat(0), &full, &none), Some(Shade::Black));
        assert_eq!(look_at(&flat(255), &full, &none), Some(Shade::White));
    }

    /// Luma that is not one plane of bytes or of low-aligned words is read
    /// where it is: a packed UYVY's second byte, and P010's top ten bits.
    #[test]
    fn luma_is_read_where_the_format_puts_it() {
        let uyvy = Luma::of(ff::format::Pixel::UYVY422).unwrap();
        assert_eq!(uyvy.at(&[128, 16, 128, 235], 0), 16);
        assert_eq!(uyvy.at(&[128, 16, 128, 235], 1), 235);
        let p010 = Luma::of(ff::format::Pixel::P010LE).unwrap();
        assert_eq!(p010.at(&(64u16 << 6).to_le_bytes(), 0), 64);
        assert!(p010.at(&(64u16 << 6).to_le_bytes(), 0) <= p010.level(0.04));
        // XV30: U, Y and V in ten bits each of one word, Y read from its
        // second byte with V's low bits above it.
        let xv30 = Luma::of(ff::format::Pixel::XV30LE).unwrap();
        let word: u32 = 512 | (64 << 10) | (1023 << 20);
        assert_eq!(xv30.at(&word.to_le_bytes(), 0), 64);
        assert!(Luma::of(ff::format::Pixel::MonoBlack).is_err());
    }

    /// A format whose luma step runs past its own row is not judged rather
    /// than read out of bounds.
    #[test]
    fn a_luma_step_wider_than_the_row_is_not_read() {
        let format = ff::format::Pixel::UYYVYY411;
        let luma = Luma::of(format).unwrap();
        let mut frame = ff::frame::Video::new(format, 64, 64);
        frame.data_mut(0).fill(16);
        // ...which it would be: the last column sampled lies past the row.
        assert!(luma.offset + 62 * luma.step >= frame.stride(0));
        assert_eq!(look_at(&frame, &luma, &BlankOptions::default()), None);
    }
}
