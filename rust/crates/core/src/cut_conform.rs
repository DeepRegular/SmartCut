//! Writing pictures afresh: into another reel's shape, and through a
//! transition.
//!
//! A submodule of [`crate::cut`] rather than a module of its own, because
//! everything it works on is that file's: the writer, the segment context,
//! the per-stream take-ups. What is here is only the one path that
//! [`reencode_segment`] cannot take.
//!
//! **It is not the same job as a seam.** A seam re-encodes a partial GOP to
//! stand among the recording's own copied pictures: same size, same rate,
//! same codec, and the only question is how to make the few frames it writes
//! indistinguishable from the ones on either side. This writes a whole range
//! of a recording that has none of those in common with the file it is going
//! into, and the questions are the other ones -- how to get a picture from
//! one size to another, and what to do when the two recordings do not agree
//! on how often a picture arrives.
//!
//! ## The pictures are placed on the master's grid, not their own
//!
//! [`reencode_segment`] places each decoded picture at its own instant, and
//! that is right where the pictures around it came at the same rate. Here
//! they did not. A 25 fps clip placed by its own instants into a 29.97 file
//! lands between the frames of every second one, and what comes out is a
//! stream whose pictures are neither one rate nor the other -- playable, but
//! not the single shape the file was supposed to have.
//!
//! So the output's own frame instants are counted off from the range's
//! start, and each is given **whichever source picture was on screen at that
//! moment**. Slower in than out and a picture is written twice; faster and
//! one is passed over. That is what the rate conversion is, and it is the
//! one a smart renderer can honestly offer: nothing here invents a picture
//! that was never taken.

use super::*;

/// The shape a reel is being written into: the master's.
pub(super) struct Shaped<'a> {
    pub video: &'a crate::VideoInfo,
    /// The master's own video stream parameters, which is what the encoder
    /// is opened against and what the output stream was declared as.
    pub params: &'a ff::codec::Parameters,
    /// How the file says its pictures are turned: the master's turn, or none
    /// where the container has no way to state one.
    pub turn: crate::blend::Turn,
    /// What the master's pictures cost per second, so the ones written here
    /// are worth about what the file's others are.
    pub bit_rate: usize,
}

impl Shaped<'_> {
    /// What `src`'s pictures are turned by to stand in the file. One turned
    /// as the master is lies as the master's copied pictures do, whatever
    /// the file can say about it.
    fn turn_of(&self, src: &Source) -> Option<crate::blend::Turn> {
        let turn = src.video.shape.turn;
        (turn != self.video.shape.turn).then(|| turn.within(self.turn)).flatten()
    }
}

/// A picture on its way from one shape to the other.
///
/// The scaler is rebuilt whenever the decoder starts handing over a
/// different shape of picture, which is not the paranoia it looks like: a
/// broadcast recording can change frame size mid-file where the station
/// switched feeds, and a scaler built for the first shape silently refuses
/// the second. See [`crate::proxy`], where the same thing is done for the
/// same reason.
struct Rescale {
    /// Size and format of what it was built for, and whether that was full
    /// range: a range to convert is as much a reason to rebuild as a size.
    was: (u32, u32, ff::format::Pixel, bool),
    /// The matrices it converts between, picture's and master's; see
    /// [`matrices`].
    matrices: Option<(i32, i32)>,
    ctx: crate::blend::Scaler,
}

/// The YUV matrix a picture's samples were made with and the one the
/// master's are read with, where the two differ; `None` where they agree or
/// either is not a YUV matrix this can convert between.
///
/// **A picture of one size scaled to another keeps the matrix it was made
/// with, and is read back with the master's.** libswscale converts between
/// matrices only when told both: left to itself, a standard-definition reel
/// (BT.601) scaled into a high-definition master (BT.709) went out with its
/// samples as they were and was shown through the other matrix -- the
/// green of a test card a seventh darker, reds turned orange -- and a DVD or
/// SD broadcast joined to an HD recording played with its colours wrong.
/// Unstated is read by size, as a player reads it: high definition BT.709,
/// standard BT.601. High definition is 1280 across or more than 576 lines,
/// mpv's rule -- a 720p film cropped to 1280x536 is HD material, and by line
/// count alone it was taken for SD and converted as if it were. Numbers are
/// `AVColorSpace`'s, which `sws_getCoefficients` takes.
///
/// `master` is the recording whose shape the output is written in; the
/// seam window asks the same of it for its preview (see
/// [`crate::crossview`]), so the two show a reel in the same colours.
pub(crate) fn matrices(frame: &ff::frame::Video, master: &crate::VideoInfo) -> Option<(i32, i32)> {
    use ff::ffi::AVColorSpace as S;
    let read = |space: i32, width: u32, height: u32| -> Option<i32> {
        match space {
            x if x == S::AVCOL_SPC_BT709 as i32 => Some(S::AVCOL_SPC_BT709 as i32),
            x if x == S::AVCOL_SPC_BT470BG as i32 || x == S::AVCOL_SPC_SMPTE170M as i32 => {
                Some(S::AVCOL_SPC_SMPTE170M as i32)
            }
            x if x == S::AVCOL_SPC_BT2020_NCL as i32 || x == S::AVCOL_SPC_BT2020_CL as i32 => {
                Some(S::AVCOL_SPC_BT2020_NCL as i32)
            }
            x if x == S::AVCOL_SPC_FCC as i32 || x == S::AVCOL_SPC_SMPTE240M as i32 => Some(x),
            x if x == S::AVCOL_SPC_UNSPECIFIED as i32 => Some(if width >= 1280 || height > 576 {
                S::AVCOL_SPC_BT709 as i32
            } else {
                S::AVCOL_SPC_SMPTE170M as i32
            }),
            // RGB, YCgCo, ICtCp and the like: not a matrix to swap.
            _ => None,
        }
    };
    let flags = |p: ff::format::Pixel| unsafe {
        let d = ff::ffi::av_pix_fmt_desc_get(p.into());
        (!d.is_null() && (*d).nb_components >= 3).then(|| (*d).flags)
    };
    let rgb = |f: u64| f & (ff::ffi::AV_PIX_FMT_FLAG_RGB as u64) != 0;
    let want = pixels_of(master).unwrap_or(frame.format());
    let (Some(have), Some(wanted)) = (flags(frame.format()), flags(want)) else {
        return None;
    };
    let bt601 = S::AVCOL_SPC_SMPTE170M as i32;
    // **RGB has no matrix, and the YUV on the other side of it has one.** A
    // QuickTime Animation or PNG reel (RGB) joined onto a high-definition
    // master went into its YUV through libswscale's BT.601 and was shown
    // through BT.709 -- a pure green a sixth darker, red 255,25,0 -- and a
    // high-definition reel went into an RGB master through BT.601 the same
    // way. Both sides are given the YUV side's matrix (libswscale reads the
    // one it needs); BT.601 is its own default and is left to it.
    match (rgb(have), rgb(wanted)) {
        (true, true) => None,
        (true, false) => {
            let to = read(master.shape.matrix, master.width, master.height)?;
            (to != bt601).then_some((to, to))
        }
        (false, true) => {
            let space = unsafe { (*frame.as_ptr()).colorspace as i32 };
            let from = read(space, frame.width(), frame.height())?;
            (from != bt601).then_some((from, from))
        }
        (false, false) => {
            let space = unsafe { (*frame.as_ptr()).colorspace as i32 };
            let from = read(space, frame.width(), frame.height())?;
            let to = read(master.shape.matrix, master.width, master.height)?;
            (from != to).then_some((from, to))
        }
    }
}

/// Tell a scaler both matrices of [`matrices`], and both ranges, as
/// `-vf scale=in_color_matrix=..:out_color_matrix=..` tells it: unity gain,
/// no brightness. libswscale then goes through RGB on the way.
pub(crate) fn convert_matrices(
    ctx: &mut crate::blend::Scaler,
    (from, to): (i32, i32),
    full_in: bool,
    full_out: bool,
) {
    unsafe {
        let c = match ctx {
            crate::blend::Scaler::Plain(s) => s.as_mut_ptr(),
            crate::blend::Scaler::Ranged(c) => *c,
        };
        ff::ffi::sws_setColorspaceDetails(
            c,
            ff::ffi::sws_getCoefficients(from),
            i32::from(full_in),
            ff::ffi::sws_getCoefficients(to),
            i32::from(full_out),
            0,
            1 << 16,
            1 << 16,
        );
    }
}

/// Write one range of a reel that does not match the master.
///
/// The whole range: a clip being written afresh has no copied pictures for a
/// partial GOP to be spliced onto, so there is nothing for the planner to
/// divide and [`crate::plan::reencode_range`] hands over one segment.
pub(super) fn conform_segment(
    src: &Source,
    seg: &Segment,
    ctx: &SegmentCtx,
    opts: &CutOptions,
    into: &Shaped,
    writer: &mut Writer,
) -> Result<Span> {
    pictures_afresh(src, None, seg, None, None, ctx, opts, into, writer)
}

/// Write one range's worth of a transition.
///
/// `next` is the reel that follows, which an overlapping crossing reads
/// alongside this one and a fade does not read at all.
#[allow(clippy::too_many_arguments)]
pub(super) fn crossing_segment(
    src: &Source,
    next: Option<&Source>,
    seg: &Segment,
    retouch: &crate::plan::Retouch,
    overlay: Option<&str>,
    ctx: &SegmentCtx,
    opts: &CutOptions,
    into: &Shaped,
    writer: &mut Writer,
) -> Result<Span> {
    let laid = overlay.map(|path| read_overlay(path, into)).transpose()?;
    pictures_afresh(
        src,
        next,
        seg,
        Some(*retouch),
        laid.as_ref(),
        ctx,
        opts,
        into,
        writer,
    )
}

#[allow(clippy::too_many_arguments)]
fn pictures_afresh(
    src: &Source,
    next: Option<&Source>,
    seg: &Segment,
    retouch: Option<crate::plan::Retouch>,
    laid: Option<&crate::blend::Laid>,
    ctx: &SegmentCtx,
    opts: &CutOptions,
    into: &Shaped,
    writer: &mut Writer,
) -> Result<Span> {
    // See [`super::Mpeg4Delay`].
    writer.next_segment();
    let first_segment = ctx.first;
    let (mut ictx, ist_index) = open_input(&src.input.url)?;
    let stream = ictx
        .stream(ist_index)
        .ok_or_else(|| anyhow!("no video stream in {}", src.path))?;
    let in_tb = f64::from(stream.time_base());
    let params = stream.parameters();
    // The sets in force where the read opens, for a key picture that carries
    // none: the reel's range may lie in the second of two encodes spliced
    // together, past the IDR that restated its sets, and read by the
    // record's -- the first encode's -- it was decoded to grey (a conformed
    // join, 182 packets "damaged"). See [`crate::preview::InForce`]; the
    // cut's own re-encode asks the same ([`reencode_segment`]).
    let mut in_force = crate::preview::InForce::single(&params, &src.video);
    // And the MPEG-4 Part 2 VOL in force: a reel's range inside the second of
    // two joined Xvid encodes, read by the record's -- the first encode's --
    // VOL, was conformed from wrong pictures. See
    // [`crate::preview::VolInForce`]; the cut's own head decoder is given the
    // same ([`reencode_segment`]).
    let mut vols = crate::preview::VolInForce::single(&params);
    // Where a picture whose packet carries no time is shown; see below.
    // Knowing the record's sets, as the read opens at a seek: see
    // [`crate::preview::Untimed::knowing`].
    let mut untimed = crate::preview::Untimed::knowing(&src.video, &params);
    // See [`crate::cut::Mpeg4LeadingB`].
    let mut leading_b = crate::cut::Mpeg4LeadingB::new(&params);
    // **No Dolby Vision for pictures that bring no RPU.** A transition's are
    // made here, and a reel of another shape is scaled or converted into a
    // frame of its own; neither carries the metadata a Dolby Vision encoder
    // wants with every picture, and the cut stopped at the first of them. A
    // reel of the master's own size and format that declares Dolby Vision
    // hands its pictures over as they were decoded, RPUs and all, and is
    // written as it always was. See [`without_dovi`].
    //
    // Nor a reel whose matrix, range or turn is not the master's: [`reshape`]
    // converts every one of its pictures into a frame of its own as well. A
    // profile 5 or 8.2 reel joined onto an iPhone's 8.4 at the same size
    // stopped the cut there, as the transition did. The matrix as
    // [`matrices`] reads it for `reshape` (an unstated one by the picture's
    // size, BT.2020's two as one): compared as numbers, a reel stating none
    // beside a master stating the one that size reads as lost its RPUs with
    // its pictures passed through unchanged.
    let plain;
    let signalling = if ctx.signalling.dovi
        && (retouch.is_some()
            || !declares_dovi(&params)
            || unsafe { (*params.as_ptr()).format != (*into.params.as_ptr()).format }
            || (src.video.width, src.video.height) != (into.video.width, into.video.height)
            || crate::conform::read_matrix(src.video.shape.matrix, src.video.width, src.video.height)
                != crate::conform::read_matrix(into.video.shape.matrix, into.video.width, into.video.height)
            || src.video.shape.full_range() != into.video.shape.full_range()
            || into.turn_of(src).is_some())
    {
        plain = without_dovi(ctx.signalling);
        say_without_dovi(&src.path);
        &plain
    } else {
        ctx.signalling
    };

    let codec = params.id();
    let mut decoder = crate::video_decoder(params)?;
    // Which masters lay a reel's pictures at their own instants; see below.
    let own_instants = own_instants(into.video) && retouch.is_none();
    // **Told the rate the reel's pictures come at, where they are laid at
    // their own instants.** An encoder spends its bit rate a picture at a
    // time, a second's worth over as many pictures as it was told come in a
    // second -- the master's average, nine a second for a screen recording
    // that holds what is on its screen. A broadcast reel written at its own
    // thirty into such a master came out at 3.98 Mbit/s against the
    // master's 1.01. Not for MPEG-1 or MPEG-2, which write the rate into
    // every sequence header the reel's stretch would carry.
    let at_own_rate = (own_instants
        && !matches!(into.video.codec.as_str(), "mpeg1video" | "mpeg2video"))
    .then(|| crate::VideoInfo {
        frame_rate: src.video.frame_rate,
        ..into.video.clone()
    });
    let mut encoder = Pictures::open_into(
        at_own_rate.as_ref().unwrap_or(into.video),
        into.bit_rate,
        into.params,
        opts,
        signalling,
    )?;
    // A master whose container reported the field order of a first picture
    // that happened to be film is encoded progressive, and libavcodec then
    // writes `progressive_sequence=1` among the master's own pictures saying
    // 0 -- at every transition of such a recording. Put back the way
    // [`reencode_segment`] puts it back; each picture here is a whole frame
    // shown for two fields, top first. See [`Mpeg2Display`].
    let shown = (into.video.codec == "mpeg2video" && !into.video.interlaced())
        .then(|| stated_sequence(into.params))
        .flatten()
        .filter(|&interlaced| interlaced)
        .map(|_| Mpeg2Display {
            interlaced_sequence: true,
            top_first: Default::default(),
        });

    // The output's own frame, in the units the writer counts in. Two for an
    // ordinary recording, more where the master's timeline is divided
    // finely; see `Grid`.
    let field = ctx.grid.unit();
    // A transition's frames: see [`crossing_step`].
    let step = if retouch.is_some() {
        crossing_step(into.video)
    } else {
        into.video.frame_duration()
    };
    let per_frame = ((step / field).round() as i64).max(1);
    let slack = far_slack(crate::plan::on_its_own_clock(src).time_base, step);
    // **Laid at their own instants, a reel's pictures are never held to
    // more than a third of their own frame.** There the master's frame is
    // its average, and a slide show that holds a picture for a minute
    // averages one a minute: a thousandth of that is 64 ms, more than a
    // 30 fps reel's pictures are apart, so no picture of the reel was laid
    // before the next one replaced it -- a broadcast joined onto such a
    // slide show ended "no pictures decoded", and a phone clip kept 23 of
    // its 875 pictures, the ones before a dropped one, with nothing said.
    // Where the slack is already under that -- on a master averaging more
    // than a picture every ten seconds or so -- it stays as it was.
    let own_step = src.video.frame_duration();
    let slack = if own_instants && own_step.is_finite() && own_step > 0.0 {
        slack.min(own_step / 3.0)
    } else {
        slack
    };
    // The clip's own field order, where its lines reach the output as they
    // are: an interlaced clip of the master's height is scaled across only,
    // so its two fields are still its two fields -- and stated in the
    // master's order, a bottom-first clip joined onto a top-first master
    // showed every pair of fields in reverse, the motion stepping back
    // between each two. Each picture states its own order, as a copied one
    // does (see [`crate::conform::What::costs_pictures`]). A clip scaled in
    // height has had its fields mixed by the scaler and is left in the
    // master's order, and so is a crossing, which has two clips in it.
    let own_order = (into.video.interlaced()
        && src.video.interlaced()
        && src.video.height == into.video.height
        && src.video.top_field_first() != into.video.top_field_first()
        && !matches!(retouch, Some(crate::plan::Retouch::Cross { .. })))
    .then(|| src.video.top_field_first());

    seek_into(&mut ictx, src, seg.seek_from, None)?;
    // After the seek, for the reason [`crate::input::keep_only`] gives.
    let keep = segment_streams(&ictx, ctx, ist_index);
    crate::input::keep_only(&mut ictx, &keep);

    let mut audio_done = vec![false; ctx.audio.len()];
    let mut caption_done = vec![false; ctx.captions.len()];
    // A track with no stream to read (a DVD's subtitles being converted) is
    // done before it begins, as in [`reencode_segment`].
    let mut graphics_done = graphics_read(ctx);
    // Per stream: see [`crate::cut::SubsOwed`].
    let mut subs_owed = SubsOwed::new(ctx.subpictures, src, writer);
    let mut sub_done = subs_owed.done();

    // How many output frames the whole segment comes to, which is what a
    // transition's own progress is counted against. At least one: a
    // transition shorter than a frame still has the frame it lands on.
    let of_them = (((seg.end - seg.start) / step).round() as i64).max(1);
    // The clip on the far side of an overlapping crossing, opened here and
    // stepped alongside the near one. A fade has none: there is nothing on
    // the other side of it but the colour.
    let mut far = match retouch {
        Some(crate::plan::Retouch::Cross { theirs, .. }) => {
            let Some(other) = next else {
                bail!(
                    "{}: a crossing was asked for where there is no clip to cross to",
                    src.path
                );
            };
            Some(FarSide::open(other, theirs)?)
        }
        _ => None,
    };
    let mut rescale: Option<Rescale> = None;
    // The picture on screen, already in the master's shape, and the instant
    // the recording put it there. Held rather than written at once: what
    // decides how many times it is written is when the *next* one arrives.
    let mut held: Option<ff::frame::Video> = None;
    // Where this range's first picture landed, which every output instant is
    // counted off from.
    let mut anchor: Option<f64> = None;
    // How many output frames have been written, and what the encoder was
    // told about each.
    let mut made = 0i64;
    let mut placed: std::collections::HashMap<i64, (i64, i64)> = Default::default();
    let mut fed = 0i64;
    let mut span = Span::default();
    let mut damaged = 0usize;
    // The segment's own pictures, handed over and come out, as in the cut's
    // own. See [`Unshown`].
    let mut unshown = Unshown::default();
    // Whether the decoder has taken a key picture of this read yet; see
    // where `damaged` is counted.
    let mut keyed = false;
    // See [`RunUp`].
    let mut run_up = RunUp::new(seg.seek_from);
    let mut past_end = false;
    // Whether the decoder has handed back any picture at all, the run-up's
    // included. See [`NOTHING_SHOWN`].
    let mut shown_any = false;
    // The instant the range stops asking for pictures. A range may be asked
    // for past where the recording stops, and a last picture written out to
    // an hour is an hour of nothing.
    let until = if src.duration > 0.0 {
        seg.end.min(src.duration)
    } else {
        seg.end
    };

    // **A master whose pictures vary has no frame to count off.** Its
    // `frame_rate` is the average, and a screen recording that sends thirty
    // a second while something moves and holds a picture for seconds while
    // nothing does averages nine: a broadcast reel conformed into it was
    // written at nine a second, 207 of its 682 pictures, and a second screen
    // recording joined onto it lost the pictures of every stretch where its
    // screen moved. The timeline there is divided finely (see `Grid`), so
    // each picture is written once at its own instant instead, as
    // [`reencode_segment`] places them, and lasts until the next one. Not
    // through a transition, whose progress is counted in the master's
    // frames on both sides of it. Which masters: see [`own_instants`],
    // asked above where the encoder is opened.
    // Where the picture held is next written (where it arrived, until it
    // has been), and the first place on the timeline a picture may still
    // take.
    let mut held_at = f64::NAN;
    let mut next_free = 0i64;

    // **A fade on a reel whose pictures vary is fitted to the stretch it
    // has.** Its frames are counted off in the master's, but the stretch
    // runs between two of the reel's own pictures -- where the body before
    // it ends, where the body after it opens -- and on a recording whose
    // pictures vary that is not a whole number of frames. The last frame
    // laid ran up to a frame past it, and the pictures after it were written
    // after that frame. On the side coming in, the sound, cut against the
    // range's start, was not: a phone clip faded in from black after another
    // showed every picture of the rest of it 30-38 ms behind its sound, and
    // a screen recording averaging 1.2 a second 575 ms. On the side going
    // out the next reel was pushed along with its sound, which then opened
    // that much before its range (the same recording: 0.54 s of what was
    // cut away). So there the fade's frames, as many as ever and each the
    // picture it was, share out the stretch it really has, on a master whose
    // timeline is divided finely enough to state it (see `Grid`). Worked out
    // once, where the first picture lands: `(frames, units)`.
    //
    // And a reel of any rate where the master's frame is only its average: a
    // 30p clip faded in and out of a screen recording averaging 18 had its
    // pictures 43 ms behind its sound after the one and 78 more by the end of
    // the other.
    let fitted_fade = matches!(retouch, Some(crate::plan::Retouch::Tint { .. }))
        && (src.video.variable_rate || self::own_instants(into.video))
        && per_frame > 2;
    let mut fitted: Option<Option<(i64, i64)>> = None;
    // **On a constant-rate master of stills the last frame stops where the
    // stretch does.** Its frame is seconds and its timeline a field of it
    // (see `Grid`), so a stretch that is not a whole number of frames -- a
    // transition, a reel's tail -- ran up to a frame past its end, and every
    // picture after it ran that much behind its sound: an `ffmpeg -framerate
    // 1/5` slide show cut to 32.5 s and joined to another with a dissolve put
    // the second's slides 2.5 s after their sound, a 12.4 s clip joined after
    // one put the clip after it 2.6 s late. See [`crate::cut::comes_as_stills`];
    // a master laid at its own instants already counts its crossings finer
    // ([`crossing_step`]), and every other one is counted off as it was.
    let stills_master = crate::cut::comes_as_stills(into.video) && !self::own_instants(into.video);

    // Write the held picture at every output instant up to `before`.
    macro_rules! lay {
        ($before:expr) => {{
            let before = $before;
            if let (Some(a), Some(frame)) = (anchor, held.as_mut()) {
                loop {
                    // Written as `<` and not as `>=` against a NaN, which
                    // stops the laying as it always did.
                    let due = |at: f64| at < before - slack;
                    let (offset, length) = if own_instants {
                        let at = held_at.max(a);
                        if !due(at) {
                            break;
                        }
                        // Written again after a second of standing: an MP4
                        // states each step in 32 bits of a timescale that is
                        // held only to the master's own length (see
                        // `Grid::held_within`), and a reel can hold a
                        // picture for longer than that.
                        let end = before.min(at + LONGEST_HELD);
                        held_at = end;
                        let from = ((at - a) / field).round() as i64;
                        let to = ((end - a) / field).round() as i64;
                        if from < next_free {
                            // Closer to the picture before than the
                            // timeline can tell apart.
                            continue;
                        }
                        next_free = from + 1;
                        (from, (to - from).max(1))
                    } else {
                        if !due(a + made as f64 * step) {
                            break;
                        }
                        let fit = *fitted.get_or_insert_with(|| {
                            if !fitted_fade {
                                return None;
                            }
                            let mut frames = 0i64;
                            while a + frames as f64 * step < until - slack {
                                frames += 1;
                            }
                            let units = ((until - a) / field).round() as i64;
                            let over = frames as f64 * step - (until - a);
                            (frames > 0 && units >= frames && frames * per_frame > units && over > slack)
                                .then_some((frames, units))
                        });
                        match fit {
                            Some((frames, units)) if made < frames => {
                                let from = made * units / frames;
                                let to = (made + 1) * units / frames;
                                (from, (to - from).max(1))
                            }
                            _ if stills_master => {
                                let from = made * per_frame;
                                let end = ((until - a) / field).round() as i64;
                                (from, per_frame.min(end - from).max(1))
                            }
                            _ => (made * per_frame, per_frame),
                        }
                    };
                    let display = ctx.display_base + offset;
                    placed.insert(fed, (display, length));
                    span.fields = span.fields.max(display - ctx.display_base + length);
                    span.pictures += 1;
                    // How far through the transition this frame is, if
                    // this stretch is one.
                    let through = made as f64 / of_them as f64;
                    let elapsed = made as f64 * step;
                    made += 1;
                    let mut own;
                    let picture: &mut ff::frame::Video = match retouch {
                        None => frame,
                        Some(what) => {
                            // Where this segment sits in the whole crossing.
                            // A fade is written as two of them -- the clip
                            // before going down and the clip after coming
                            // up -- and an image over it has to be one image
                            // over the pair.
                            let across = match what {
                                crate::plan::Retouch::Tint { going_in: true, .. } => {
                                    through / 2.0
                                }
                                crate::plan::Retouch::Tint { .. } => 0.5 + through / 2.0,
                                crate::plan::Retouch::Cross { .. } => through,
                            };
                            own = ff::frame::Video::new(
                                frame.format(),
                                frame.width(),
                                frame.height(),
                            );
                            retouched(
                                frame,
                                &mut own,
                                what,
                                through,
                                elapsed,
                                far.as_mut(),
                                into,
                            )?;
                            if let Some(laid) = laid {
                                crate::blend::over(
                                    &mut own,
                                    laid,
                                    crate::transition::showing(across),
                                )?;
                            }
                            &mut own
                        }
                    };
                    picture.set_pts(Some(fed));
                    fed += 1;
                    picture.set_kind(ff::picture::Type::None);
                    mark_interlacing(picture, into.video);
                    if let Some(top_first) = own_order {
                        unsafe {
                            let f = picture.as_mut_ptr();
                            if top_first {
                                (*f).flags |= ff::ffi::AV_FRAME_FLAG_TOP_FIELD_FIRST;
                            } else {
                                (*f).flags &= !ff::ffi::AV_FRAME_FLAG_TOP_FIELD_FIRST;
                            }
                        }
                    }
                    match &mut encoder {
                        Pictures::Libav(enc) => {
                            enc.send_frame(picture)?;
                            drain_encoder_shown(enc, ctx.reframe, &placed, shown.as_ref(), writer)?;
                        }
                        Pictures::Vc1(enc) => {
                            // In fields, as [`encode_vc1`] counts them: every
                            // frame here is one frame of the master's, shown
                            // for two. `per_frame` is in the timeline's
                            // units, which on a variable-rate master are a
                            // thirty-second of a field, and handed over as
                            // fields it said each picture was repeated three
                            // times over.
                            let packet = encode_vc1(enc, picture, 2)?;
                            writer.push(SegmentKind::Reencode, Emitted {
                                packet,
                                display,
                                fields: length,
                            })?;
                        }
                    }
                }
            }
        }};
    }

    // Over a hole in the reel the last picture before it comes after the
    // first B pictures past it: taken as it came, it was missing from the
    // hole, which the picture before it stood over, and was shown past it in
    // their place. As the cut's own re-encode: [`crate::preview::ShownOrder`].
    let mut shown_order = crate::preview::ShownOrder::new(codec, src.video.frame_duration());

    macro_rules! take_shown {
        ($ready:expr) => {
            for (t, frame) in $ready {
                if t >= until {
                    past_end = true;
                    break;
                }
                if t >= seg.start - slack {
                    unshown.came.push(t);
                }
                // Everything the picture already on screen still covers is
                // written before it is replaced.
                lay!(t);
                // Nothing before the range's own start is on screen in it --
                // but the picture that *was* on screen when it opened is,
                // and it may have arrived long before. So the last one to
                // arrive early is kept, and the anchor is not set until the
                // range begins.
                let shaped = reshape(&frame, src, into, &mut rescale)?;
                if anchor.is_none() {
                    anchor = Some(t.max(seg.start));
                }
                held = Some(shaped);
                held_at = t;
            }
        };
    }

    macro_rules! feed {
        () => {
            let mut frame = ff::frame::Video::empty();
            while !past_end && decoder.receive_frame(&mut frame).is_ok() {
                shown_any = true;
                let Some(pts) = frame.pts() else { continue };
                let t = pts as f64 * in_tb - src.start_time;
                let own = std::mem::replace(&mut frame, ff::frame::Video::empty());
                take_shown!(shown_order.ready(t, own));
            }
        };
    }

    // See [`crate::input::LateFrames`], as in the cut's own segments.
    let mut late = crate::input::LateFrames::new(&ictx, ctx.audio.len());
    let timed = crate::crawl::Timed::new(ictx.read_packets(), ist_index, segment_crawls(ctx));
    let mut packets = untimed.paired(timed, ist_index);
    // A picture whose time alone is damaged, placed as the cut's own
    // re-encode places it: see [`crate::cut::stray_place`].
    let fd = src.video.frame_duration();
    let mut ahead = std::collections::VecDeque::new();
    let mut recent: std::collections::VecDeque<f64> = std::collections::VecDeque::new();
    let mut last_dts: Option<f64> = None;
    // Sound stored far behind the pictures: see [`crate::cut::SoundRead`].
    let mut heard = crate::cut::SoundRead::new(ctx.audio.len(), src);
    while let Some((stream, mut packet, doubted)) = ahead.pop_front().or_else(|| packets.read()) {
        let index = stream.index();
        if index == ist_index {
            if let Some(p) = packet.dts().or(packet.pts()) {
                heard.seen(p as f64 * in_tb - src.start_time);
            }
        }
        if index != ist_index {
            if let Some(k) = ctx.audio.iter().position(|a| a.in_index == index) {
                if let Some(p) = packet.pts().or(packet.dts()) {
                    heard.heard(k, p as f64 * ctx.audio[k].in_tb - src.start_time);
                }
                if !audio_done[k] {
                    let mut done = false;
                    take_sound(
                        &ctx.audio[k],
                        src,
                        seg,
                        first_segment,
                        k,
                        packet,
                        &mut late,
                        &mut ahead,
                        &mut packets,
                        last_dts,
                        writer,
                        &mut done,
                    )?;
                    audio_done[k] = done;
                }
            } else if let Some(k) = ctx.captions.iter().position(|c| c.in_index == index) {
                if !caption_done[k] {
                    caption_done[k] =
                        take_caption(&ctx.captions[k], src, seg, first_segment, packet, writer)?;
                }
            } else if let Some(k) = ctx.graphics.iter().position(|g| g.in_index == index) {
                if !graphics_done[k] {
                    graphics_done[k] = take_graphics(&ctx.graphics[k], src, seg, packet, writer)?;
                }
            } else if !sub_done && stream.parameters().id() == ff::codec::Id::DVD_SUBTITLE {
                let id = stream.id();
                let tb = f64::from(stream.time_base());
                sub_done = subs_owed
                    .take(id, || take_subpicture(seg, ctx.offset, id, tb, src, &packet, writer));
            }
            continue;
        }
        in_force.see(&packet);
        // As in [`reencode_segment`]: a converted subtitle's stop is written
        // as the pictures pass it, not when the next unit is read. A DVD
        // master's stretch inside a long transition comes through here, and
        // a line's stop that waited for the end of the stretch sat behind
        // more pictures than the muxer holds for it. See
        // [`Writer::converted_due`].
        if !writer.converted.is_empty() {
            if let Some(t) = packet.pts().map(|p| p as f64 * in_tb - src.start_time) {
                if t >= seg.start && t < seg.end {
                    writer.converted_due(t + ctx.offset)?;
                }
            }
        }
        if past_end {
            if audio_done.iter().all(|&d| d)
                && caption_done.iter().all(|&d| d)
                && graphics_done.iter().all(|&d| d)
                && sub_done
            {
                break;
            }
            // By decode time first, as the cut's own re-encode.
            if packet
                .dts()
                .or(packet.pts())
                .map(|p| p as f64 * in_tb - src.start_time)
                .is_some_and(|at| at > seg.end + TRAIL && !heard.lags(&audio_done, at, seg.end))
            {
                break;
            }
            continue;
        }
        // As in [`reencode_segment`]: a decoder that has shown nothing ten
        // seconds past the range is not going to show it anything (see
        // [`NOTHING_SHOWN`]) -- an AVCHD reel, entered on I pictures it never
        // starts from, read the rest of the clip before "no pictures
        // decoded". Only the read stops; the decoder is drained below as at
        // the end of the file, so a picture it was still holding comes out.
        //
        // **By decode time only, never a presentation time in its place.**
        // Matroska states no decode time on the first packets after a seek or
        // the open; a P picture there is shown after the B pictures decoded
        // behind it, and on a recording that holds a picture -- a screencast
        // that stood still for 15 s -- it was shown long after a range the
        // B pictures are in: read by its presentation time, it stopped the
        // read before them, and a fade over the range showed the key picture
        // in place of the two after it. Decode times only climb, and the
        // pictures decoded after a packet are never shown before its.
        if !shown_any
            && packet
                .dts()
                .is_some_and(|p| p as f64 * in_tb - src.start_time > seg.end + NOTHING_SHOWN)
        {
            break;
        }
        // A picture whose packet carries no time is given the one its order
        // says, as the cut's own re-encode gives it ([`reencode_segment`]):
        // an H.264 `.mpg` reel conformed to another master lost both of its
        // pts-less pictures, the one before each held in its place. See
        // [`crate::preview::Untimed`].
        let own_pts = packet.pts();
        untimed.place(&mut packet, doubted);
        // **A picture whose time alone is damaged goes in at its place among
        // the pictures around it**, as the cut's own re-encode and copy put
        // it ([`crate::cut::stray_place`]). Decoded at its damaged time --
        // 4444 s on, in a broadcast recording whose PES header was hit -- it
        // came out past the range's end, and every picture after it in the
        // range was taken as past the end too: a reel conformed to another
        // master, or a crossing over it, froze on the picture before.
        if let Some(pts) = packet.pts() {
            let mut t = pts as f64 * in_tb - src.start_time;
            // Only a stated decode time of a picture whose shown time is its
            // own, as the copy takes it: see [`crate::cut::stray_place`].
            let dts = packet
                .dts()
                .filter(|_| own_pts == Some(pts))
                .map(|d| d as f64 * in_tb - src.start_time);
            if recent.front().is_none_or(|&before| crate::index::far_from(t, before)) {
                let walked = crate::cut::walked_place(src, &packet, t);
                if let Some(at) = crate::cut::stray_place(
                    t,
                    dts,
                    last_dts,
                    walked,
                    fd,
                    &recent,
                    &mut ahead,
                    &mut packets,
                    |p| {
                        (p.0.index() == ist_index)
                            .then(|| p.1.pts().map(|q| q as f64 * in_tb - src.start_time))
                            .flatten()
                            .map(|q| (q, p.1.dts().map_or(q, |d| d as f64 * in_tb - src.start_time)))
                    },
                ) {
                    packet.set_pts(Some(((at + src.start_time) / in_tb).round() as i64));
                    t = at;
                }
            }
            recent.push_front(t);
            recent.truncate(crate::index::REORDERED);
            last_dts = dts;
        }
        // A packet the decoder will not take is not a reason to stop; see
        // [`reencode_segment`], where the same is said at more length --
        // and counted on the same terms: a packet of the run-up the seek
        // lands in, before any key picture, can be refused only for naming
        // parameter sets that arrive with the key picture after it, and costs
        // this range nothing.
        if !run_up.passes(&packet, in_tb, src.start_time) {
            continue;
        }
        in_force.mend(&mut packet, &mut |at, record| {
            Some(crate::preview::sets_before(src, at, record))
        });
        vols.mend(&mut packet, src, in_tb);
        // An AVCHD reel entered on an I picture that is not IDR and carries
        // no recovery point, which the decoder never starts showing from: as
        // in [`reencode_segment`], where the rule is told at length. A
        // conformed AVCHD reel, or one under a transition, ended "no pictures
        // decoded" without it.
        if !keyed
            && !shown_any
            && !packet.is_key()
            && src.video.codec == "h264"
            && crate::bitstream::h264_unmarked_intra(packet.data().unwrap_or(&[]), src.video.framing)
        {
            unsafe {
                (*decoder.as_mut_ptr()).flags2 |= ff::ffi::AV_CODEC_FLAG2_SHOW_ALL;
            }
        }
        // And the B-VOPs that lead an interlaced MPEG-4 Part 2 read off a
        // seek, as there: see [`crate::cut::Mpeg4LeadingB`].
        if leading_b.skip(&packet) {
            continue;
        }
        let at = packet.pts().or(packet.dts()).map(|p| p as f64 * in_tb - src.start_time);
        if let Some(t) = at.filter(|&t| t >= seg.start - slack && t < until) {
            unshown.asked.push(t);
        }
        if decoder.send_packet(&packet).is_err() {
            unshown.timeless += usize::from(at.is_none());
            if keyed || at.is_none_or(|t| t >= seg.start - slack) {
                damaged += 1;
            }
            continue;
        }
        keyed |= packet.is_key();
        feed!();
    }
    for (k, packet) in late.rest() {
        if !audio_done[k] {
            audio_done[k] = take_audio(&ctx.audio[k], src, seg, first_segment, packet, None, writer)?;
        }
    }
    rest_of_the_sound(src, seg, ctx, &mut audio_done, writer)?;
    packets.inner().inner().finished()?;
    if !past_end {
        decoder.send_eof()?;
        // The last pictures the decoder was holding. Nothing reads
        // `past_end` after this -- the loop it belongs to is over -- so what
        // the macro sets here goes nowhere, and saying so keeps the macro
        // one macro rather than two.
        feed!();
        if !past_end {
            take_shown!(shown_order.rest());
        }
        let _ = (past_end, shown_any);
    }
    // And the last picture stands until the range's own end.
    lay!(until);
    if let Pictures::Libav(enc) = &mut encoder {
        enc.send_eof()?;
        drain_encoder_shown(enc, ctx.reframe, &placed, shown.as_ref(), writer)?;
    }

    if span.pictures == 0 {
        if damaged > 0 {
            bail!(
                "{}: {:.3}-{:.3} has no pictures that can be written into the file's own \
                 shape -- {damaged} packet(s) there are damaged",
                src.path,
                seg.start,
                seg.end
            );
        }
        bail!(
            "{}: no pictures decoded between {:.3} and {:.3}",
            src.path,
            seg.start,
            seg.end
        );
    }
    let missing = unshown.lost(src.video.least_gap()).min(damaged);
    if missing > 0 {
        crate::say!(
            "note: {missing} packet(s) between {:.3}s and {:.3}s of {} are damaged and could \
             not be decoded, so the pictures they carried are missing from the {} written \
             there.",
            seg.start,
            seg.end,
            src.path,
            span.pictures,
        );
    }
    Ok(span)
}

/// The longest a picture laid at its own instant stands before it is written
/// again; see [`pictures_afresh`].
const LONGEST_HELD: f64 = 1.0;

/// Whether a reel written afresh into this master keeps its pictures at
/// their own instants rather than being counted off at the master's frame;
/// see [`pictures_afresh`]. A master whose pictures vary and whose declared
/// rate is above its average -- held pictures, or a 2:3 pulldown stated as
/// its fields -- which is where `Grid` gives up the declared rate too and
/// divides the average finely. A variable master whose average is its rate
/// (a phone's, dropping a picture now and then) is counted off as before.
pub(crate) fn own_instants(master: &crate::VideoInfo) -> bool {
    master.off_the_average()
}

/// The frame a transition -- a fade or a crossing -- is counted off in: the
/// master's, which is where a stretch written afresh lands among the
/// master's own pictures.
///
/// **Not a minute, on a master laid at its own instants.** There the
/// master's frame is its average, and a slide show that holds a picture for
/// a minute averages one a minute. A one-second dissolve onto a phone clip
/// joined after it was one frame of 64 s, and the clip resumed after the
/// crossing 64 s in -- past its own end: none of its 875 pictures was
/// written. A fade from black into a broadcast laid its first tinted picture
/// for 64 s, over the broadcast's first minute, and the run then stopped at
/// "no pictures decoded".
/// So there the frame is halved until it is a second or less (a power of
/// two, which the timeline's fine division holds exactly; see `Grid`), as
/// the seam window counts such a master's crossings at a second
/// ([`crate::crossview`]). Every master averaging a picture a second or
/// more is counted off as it always was.
pub(crate) fn crossing_step(master: &crate::VideoInfo) -> f64 {
    let step = master.frame_duration();
    if !own_instants(master) {
        return step;
    }
    let mut parts = 1.0;
    while step / parts > 1.0 && parts < 64.0 {
        parts *= 2.0;
    }
    step / parts
}

/// How far after an output instant a picture may arrive and still be the one
/// on screen at it.
///
/// **A container that counts in milliseconds stores a picture up to half a
/// millisecond either side of where it was taken**, and a range bound on such
/// a clock sits a millisecond or three ahead of its picture on purpose (see
/// [`crate::plan::plan_on`]). Output instants are counted off exactly, so a
/// picture of a 29.97 Matroska clip stored at 0.067 for its true 0.0667 came
/// after the instant it belonged to: that instant was given the picture
/// before, and the picture itself was replaced before the next instant came.
/// Every clip written afresh from such a file -- a reel of another shape, any
/// transition -- showed one picture twice and dropped the next about every
/// third frame, and a range opening on a moved bound began on the picture
/// before it.
///
/// So the slack is three and a half ticks of the clip's own clock where that
/// clock is coarser than a thousandth of a frame, held well inside a frame.
/// `None` for a finer clock -- a transport stream's -- which is compared as
/// it always was.
fn on_screen_slack(in_tb: f64, step: f64) -> Option<f64> {
    let fine = step * 1e-3;
    (in_tb.is_finite() && in_tb > fine).then(|| (3.5 * in_tb).min(step / 3.0).max(fine))
}

/// The slack the clip on the far side of a crossing is read with: a picture
/// arriving that much after an instant is still the one on screen at it.
/// See [`FarSide::at`]; [`crate::cut`] works out where that clip resumes
/// after the crossing with the same one.
pub(crate) fn far_slack(in_tb: f64, step: f64) -> f64 {
    on_screen_slack(in_tb, step).unwrap_or(step * 1e-3)
}

/// How many pictures a stretch of `src` written afresh from `start` to `end`
/// comes to, as [`pictures_afresh`] lays them: one at every instant a frame
/// (`step`, the master's) apart from `start`, up to the stretch's end or the
/// recording's, whichever is first. Which is how far into the clip on the
/// far side a crossing over that stretch reads -- the instants
/// [`FarSide::at`] is asked for -- and so where that clip has to resume.
pub(crate) fn instants(src: &Source, step: f64, start: f64, end: f64) -> i64 {
    if !(step.is_finite() && step > 0.0 && start.is_finite() && end.is_finite()) {
        return 0;
    }
    let until = if src.duration > 0.0 { end.min(src.duration) } else { end };
    let slack = far_slack(crate::plan::on_its_own_clock(src).time_base, step);
    let mut made = 0i64;
    while start + made as f64 * step < until - slack {
        made += 1;
    }
    made
}

/// How long that stretch comes out into `master`, in seconds, for a file of
/// the join's sound alone ([`crate::sound`]): whole frames of the master,
/// the last of which, on a constant-rate master of stills, stops on a field
/// near the stretch's end (`stills_master` in [`pictures_afresh`]). Counted
/// whole there as well, a clip joined onto a slide show of 5 s a picture put
/// everything after each of its ranges up to 2.5 s late. `None` on a master
/// into which a reel's pictures go at their own instants.
pub(crate) fn afresh_secs(src: &Source, master: &Source, start: f64, end: f64) -> Option<f64> {
    if own_instants(&master.video) {
        return None;
    }
    let step = master.video.frame_duration();
    let frames = instants(src, step, start, end);
    if frames < 1 || !crate::cut::comes_as_stills(&master.video) {
        return Some(frames as f64 * step);
    }
    let field = Grid::of(master).unit();
    let until = if src.duration > 0.0 { end.min(src.duration) } else { end };
    let before = (frames - 1) as f64 * step;
    let last = ((until - start) / field).round() * field - before;
    Some(before + last.min(step).max(field))
}

/// The master's pixel format, where its parameters state one.
///
/// **Not every recording does.** A Blu-ray's VC-1 can be probed without a
/// picture being decoded, and its parameters then say `AV_PIX_FMT_NONE`:
/// handed to the scaler as the format to make, that is an assertion inside
/// libswscale and the whole program aborted -- every transition and every
/// reel written afresh into such a master. `None` then, and the caller
/// keeps the format the pictures decode to.
fn master_pixels(into: &Shaped) -> Option<ff::format::Pixel> {
    pixels_of(into.video)
}

/// As [`master_pixels`], of any recording.
fn pixels_of(video: &crate::VideoInfo) -> Option<ff::format::Pixel> {
    if video.shape.pix_fmt < 0 {
        return None;
    }
    let raw = unsafe {
        std::mem::transmute::<i32, ff::ffi::AVPixelFormat>(video.shape.pix_fmt)
    };
    Some(ff::format::Pixel::from(raw))
}

/// One decoded picture in the master's size and pixel format.
///
/// A picture that is already the right shape is handed back as it is: the
/// reel whose sound alone had to be written afresh decodes and re-encodes
/// its pictures for nothing otherwise, and a scaler that is not needed is a
/// pass over every pixel that buys nothing.
///
/// `src` is the reel the picture is of, which says how it is turned: a clip
/// taken upright goes into a file stating a sideways master's turn standing
/// up, between bars. See [`crate::blend::stood`].
fn reshape(
    frame: &ff::frame::Video,
    src: &Source,
    into: &Shaped,
    rescale: &mut Option<Rescale>,
) -> Result<ff::frame::Video> {
    // A palette reel's colours looked up first, and on as an RGB reel: see
    // [`crate::blend::palette_as_rgba`]. Into a palette master it cannot go
    // whichever it is, as before.
    let looked_up = match master_pixels(into) {
        Some(p) if p != ff::format::Pixel::PAL8 => crate::blend::palette_as_rgba(frame),
        _ => None,
    };
    let frame = looked_up.as_ref().unwrap_or(frame);
    let want = master_pixels(into).unwrap_or(frame.format());
    let stood = into
        .turn_of(src)
        .map(|turn| {
            let sar = into.video.sample_aspect_ratio;
            let shown = f64::from(into.video.width) * if sar > 0.0 { sar } else { 1.0 }
                / f64::from(into.video.height.max(1));
            crate::blend::stood(frame, turn, shown)
        })
        .transpose()?;
    let frame = stood.as_ref().unwrap_or(frame);
    // Whether the samples are full range, the picture's and the master's.
    // A clip on the other side from the master is converted on the way
    // through: `conform` calls that a colour difference, and the reel is
    // written afresh for it rather than copied with its black read wrong.
    let full_in = crate::blend::full_range_frame(frame);
    let full_out = into.video.shape.full_range();
    let have = (frame.width(), frame.height(), frame.format(), full_in);
    let swap = matrices(frame, into.video);
    if swap.is_none() && have == (into.video.width, into.video.height, want, full_out) {
        return Ok(crate::blend::rows_down(frame).unwrap_or_else(|| frame.clone()));
    }
    if rescale.as_ref().is_none_or(|r| r.was != have || r.matrices != swap) {
        // libswscale makes no palette: said so, rather than "cannot convert
        // ... to PAL8 ... between ranges".
        if want == ff::format::Pixel::PAL8 {
            bail!(
                "pictures cannot be written afresh into a palette (PAL8) master such as \
                 this one: join onto a recording in another pixel format"
            );
        }
        let mut ctx = crate::blend::Scaler::new(
            (have.0, have.1, have.2, full_in),
            (into.video.width, into.video.height, want, full_out),
        )?;
        if let Some(swap) = swap {
            convert_matrices(&mut ctx, swap, full_in, full_out);
        }
        *rescale = Some(Rescale {
            was: have,
            matrices: swap,
            ctx,
        });
    }
    let mut out = ff::frame::Video::new(want, into.video.width, into.video.height);
    rescale
        .as_mut()
        .expect("just built")
        .ctx
        .run(frame, &mut out)?;
    // Carried across rather than left at nothing: an encoder writes what a
    // frame says about itself, and a frame the scaler made says nothing.
    out.set_pts(frame.pts());
    unsafe {
        let o = out.as_mut_ptr();
        let f = frame.as_ptr();
        (*o).sample_aspect_ratio = (*f).sample_aspect_ratio;
        // The range these samples are written out as, which is the master's:
        // the encoder is opened against its parameters. Left at nothing, a
        // fade over a scaled clip in a full-range master read the picture as
        // studio-range and went down to a grey, the fault
        // [`crate::blend::copy_into`] carries the range across for.
        (*o).color_range = (*into.params.as_ptr()).color_range;
    }
    Ok(out)
}

/// One output picture, with whatever the transition does to it.
///
/// Written into a frame of its own rather than over the one the decoder
/// handed back. The decoded picture stands for as many output instants as
/// the two rates come to, so retouching it in place would apply the ramp
/// again to the picture the next instant is about to read -- and the
/// encoder is still holding the frame from the instant before. See
/// [`crate::blend::copy_into`].
#[allow(clippy::too_many_arguments)]
fn retouched(
    from: &ff::frame::Video,
    out: &mut ff::frame::Video,
    what: crate::plan::Retouch,
    through: f64,
    elapsed: f64,
    far: Option<&mut FarSide<'_>>,
    into: &Shaped,
) -> Result<()> {
    use crate::transition::Crossing;
    match what {
        crate::plan::Retouch::Tint {
            shade,
            going_in,
            easing,
        } => {
            crate::blend::copy_into(from, out)?;
            let a = easing.at(through);
            crate::blend::tint(out, shade, if going_in { a } else { 1.0 - a })
        }
        crate::plan::Retouch::Cross { kind, easing, .. } => {
            let a = easing.at(through);
            let Some(far) = far else {
                return crate::blend::copy_into(from, out);
            };
            let Some(theirs) = far.at(into, elapsed)? else {
                // The clip on the far side has run out of pictures before
                // the crossing has run out of time. Nothing is invented for
                // it: what is on screen is the clip this side, which is
                // what would have been there with no transition at all.
                return crate::blend::copy_into(from, out);
            };
            match into.turn.stored(kind) {
                Crossing::Dissolve => crate::blend::dissolve(from, theirs, out, a),
                Crossing::Wipe(side) => crate::blend::wipe(from, theirs, out, side, a, false),
                Crossing::Slide(side) => crate::blend::wipe(from, theirs, out, side, a, true),
                // A fade never reaches here -- it has no far side -- and
                // neither does `None`, which is not a transition.
                _ => crate::blend::copy_into(from, out),
            }
        }
    }
}

/// The clip on the far side of a crossing, read alongside the near one.
///
/// **Read forwards and one picture ahead, never seeked.** A crossing asks
/// for the far clip at the same instants the near one is being written at,
/// and those instants march forwards -- so what is needed is the picture
/// that was on screen at each of them, which is exactly what reading
/// forwards and holding the last one gives. The one read ahead is what says
/// when the held one stops being the answer.
struct FarSide<'s> {
    /// The clip, for what is in force where it is read (`in_force`).
    src: &'s Source,
    ictx: crate::input::Demux,
    ist: usize,
    decoder: ff::decoder::Video,
    in_tb: f64,
    /// The tick its pictures' times were kept in, which is coarser where
    /// they were remuxed out of a Matroska: [`crate::plan::on_its_own_clock`].
    kept_in: f64,
    start_time: f64,
    /// Where the clip's own pictures start, on its own clock.
    from: f64,
    /// The picture on screen, already in the master's shape.
    held: Option<ff::frame::Video>,
    /// The next one, and when it arrives.
    ahead: Option<(f64, ff::frame::Video)>,
    rescale: Option<Rescale>,
    /// Set when the clip has no more pictures at all. The held one then
    /// stands for the rest of the crossing.
    spent: bool,
    /// The pictures read before the first key one, which are not decoded;
    /// see [`RunUp`].
    run_up: RunUp,
    /// Set once the reader has run out of packets and the decoder has been
    /// told so.
    ///
    /// Not the same as [`Self::spent`], and the two were one field until a
    /// crossing that ran to the end of the far clip froze several frames
    /// early: a decoder handed the end of the stream still has every
    /// reordered picture it was holding, and stopping at the first of them
    /// leaves the rest unread.
    drained: bool,
    /// The H.264 sets in force where the clip is read, for a key picture
    /// that carries none. See [`crate::preview::InForce`].
    in_force: crate::preview::InForce,
    /// The MPEG-4 Part 2 VOL in force where the clip is read, for a key
    /// picture that states none. See [`crate::preview::VolInForce`].
    vols: crate::preview::VolInForce,
    /// Where a picture whose packet carries no time is shown. See
    /// [`crate::preview::Untimed`].
    untimed: crate::preview::Untimed,
    /// Whether a key picture has gone in, and whether the decoder has handed
    /// any picture back: when an AVCHD entry is decoded showing all. See
    /// [`pictures_afresh`].
    keyed: bool,
    shown: bool,
    /// See [`crate::cut::Mpeg4LeadingB`].
    leading_b: crate::cut::Mpeg4LeadingB,
    /// A picture whose time alone is damaged, placed as in
    /// [`pictures_afresh`]: the packets read ahead to judge it (read next),
    /// the pictures' times read before it (the last first), and the last
    /// one's decode time.
    queue: std::collections::VecDeque<ff::Packet>,
    /// The picture before a hole goes before the ones past it, as in
    /// [`pictures_afresh`]; and the pictures so put in order, still to go on.
    shown_order: crate::preview::ShownOrder,
    ready: std::collections::VecDeque<(f64, ff::frame::Video)>,
    recent: std::collections::VecDeque<f64>,
    last_dts: Option<f64>,
}

impl<'s> FarSide<'s> {
    fn open(src: &'s Source, from: f64) -> Result<FarSide<'s>> {
        let (mut ictx, ist) = open_input(&src.input.url)?;
        let stream = ictx
            .stream(ist)
            .ok_or_else(|| anyhow!("no video stream in {}", src.path))?;
        let in_tb = f64::from(stream.time_base());
        let params = stream.parameters();
        let in_force = crate::preview::InForce::single(&params, &src.video);
        let vols = crate::preview::VolInForce::single(&params);
        // Knowing the record's sets, as the read opens at a seek: see
        // [`crate::preview::Untimed::knowing`].
        let untimed = crate::preview::Untimed::knowing(&src.video, &params);
        let leading_b = crate::cut::Mpeg4LeadingB::new(&params);
        let shown_order = crate::preview::ShownOrder::new(params.id(), src.video.frame_duration());
        let decoder = crate::video_decoder(params)?;
        // Back a little, because the picture wanted at the crossing's first
        // instant is the one standing there, and it may have been coded
        // before the range opens.
        seek_to(&mut ictx, src, (from - src.seek_margin).max(0.0))?;
        crate::input::keep_only(&mut ictx, &[ist]);
        Ok(FarSide {
            src,
            ictx,
            ist,
            decoder,
            in_tb,
            kept_in: crate::plan::on_its_own_clock(src).time_base,
            start_time: src.start_time,
            from,
            // Aimed at the clip's last entry point at or before `from`,
            // where the pictures needed there are decoded from.
            run_up: RunUp::new(
                src.points
                    .iter()
                    .rev()
                    .find(|p| p.time <= from + 1e-6)
                    .map_or(0.0, |p| p.time),
            ),
            held: None,
            ahead: None,
            rescale: None,
            spent: false,
            drained: false,
            in_force,
            vols,
            untimed,
            keyed: false,
            shown: false,
            leading_b,
            queue: Default::default(),
            shown_order,
            ready: Default::default(),
            recent: Default::default(),
            last_dts: None,
        })
    }

    /// Where a picture read at `t` really belongs, where its time is damage
    /// rather than the clip's: [`crate::cut::stray_place`]'s question,
    /// asked of this reader, which reads one packet at a time and keeps what
    /// it reads ahead in `queue`.
    fn stray(&mut self, packet: &ff::Packet, t: f64, dts: Option<f64>) -> Result<Option<f64>> {
        use crate::index::REORDERED;
        if let Some(at) = crate::cut::walked_place(self.src, packet, t) {
            return Ok(Some(at));
        }
        if self.recent.is_empty() {
            return Ok(None);
        }
        let of = |p: &ff::Packet, in_tb: f64, start: f64| {
            p.pts().map(|q| {
                let q = q as f64 * in_tb - start;
                (q, p.dts().map_or(q, |d| d as f64 * in_tb - start))
            })
        };
        let (in_tb, start) = (self.in_tb, self.start_time);
        let mut after: Vec<(f64, f64)> = self.queue.iter().filter_map(|p| of(p, in_tb, start)).collect();
        let mut read = self.queue.len();
        while after.len() < REORDERED && read < 64 * REORDERED {
            if after.first().is_some_and(|&(a, _)| !crate::index::far_from(t, a)) {
                return Ok(None);
            }
            let (next, ended) = {
                let mut packets = self.ictx.read_packets();
                let next = packets.next().map(|(stream, packet)| (stream.index(), packet));
                (next, packets.finished())
            };
            match next {
                Some((index, p)) if index == self.ist => {
                    if let Some(a) = of(&p, in_tb, start) {
                        after.push(a);
                    }
                    self.queue.push_back(p);
                }
                Some(_) => {}
                None => {
                    ended?;
                    break;
                }
            }
            read += 1;
        }
        let in_place = crate::index::decoded_in_place(self.last_dts, dts, after.first().map(|a| a.1));
        let recent: Vec<f64> = self.recent.iter().copied().collect();
        let times: Vec<f64> = after.iter().map(|a| a.0).collect();
        Ok(crate::index::stray_at(t, dts, in_place, self.src.video.frame_duration(), &recent, &times))
    }

    /// The picture this clip has on screen `elapsed` seconds into the
    /// crossing.
    fn at(&mut self, into: &Shaped, elapsed: f64) -> Result<Option<&ff::frame::Video>> {
        let want = self.from + elapsed;
        // The clip's own clock may be too coarse to put a picture exactly on
        // the instant it belongs to; see [`on_screen_slack`].
        let slack = far_slack(self.kept_in, crossing_step(into.video));
        loop {
            match self.ahead.take() {
                Some((t, frame)) if t <= want + slack => self.held = Some(frame),
                Some(pair) => {
                    self.ahead = Some(pair);
                    break;
                }
                None if self.spent => break,
                None => {
                    self.ahead = self.pull(into)?;
                    if self.ahead.is_none() {
                        self.spent = true;
                    }
                }
            }
        }
        Ok(self.held.as_ref())
    }

    /// The next picture the clip has, in the master's shape.
    fn pull(&mut self, into: &Shaped) -> Result<Option<(f64, ff::frame::Video)>> {
        let mut frame = ff::frame::Video::empty();
        loop {
            if let Some((t, frame)) = self.ready.pop_front() {
                return Ok(Some((t, reshape(&frame, self.src, into, &mut self.rescale)?)));
            }
            if self.decoder.receive_frame(&mut frame).is_ok() {
                self.shown = true;
                let Some(pts) = frame.pts() else { continue };
                let t = pts as f64 * self.in_tb - self.start_time;
                let own = std::mem::replace(&mut frame, ff::frame::Video::empty());
                self.ready.extend(self.shown_order.ready(t, own));
                continue;
            }
            let (read, ended) = match self.queue.pop_front() {
                Some(packet) => (Some((self.ist, packet)), Ok(())),
                None => {
                    let mut packets = self.ictx.read_packets();
                    let read = packets.next().map(|(stream, packet)| (stream.index(), packet));
                    (read, packets.finished())
                }
            };
            // One picture behind the read, so that it can be told whether the
            // next has its time: see [`crate::preview::Untimed::hold`].
            let held = match read {
                Some((index, _)) if index != self.ist => continue,
                Some((_, packet)) => match self.untimed.hold(packet) {
                    Some(held) => Some(held),
                    None => continue,
                },
                None => self.untimed.release(),
            };
            let Some((mut packet, doubted)) = held else {
                // A read that failed is not the end of the clip: taken for
                // one, the crossing froze on the last picture it had and the
                // cut said it had succeeded. See [`crate::input::Packets`].
                ended?;
                // Nothing left to read. Whatever the decoder is still
                // holding comes out now, and after that there is nothing.
                if !self.drained {
                    self.drained = true;
                    self.decoder.send_eof()?;
                    continue;
                }
                self.ready.extend(self.shown_order.rest());
                if self.ready.is_empty() {
                    return Ok(None);
                }
                continue;
            };
            self.in_force.see(&packet);
            // As in [`pictures_afresh`].
            let own_pts = packet.pts();
            self.untimed.place(&mut packet, doubted);
            // And a picture whose time alone is damaged, as there: the
            // crossing froze on the picture before it.
            if let Some(pts) = packet.pts() {
                let mut t = pts as f64 * self.in_tb - self.start_time;
                let dts = packet
                    .dts()
                    .filter(|_| own_pts == Some(pts))
                    .map(|d| d as f64 * self.in_tb - self.start_time);
                if self.recent.front().is_none_or(|&before| crate::index::far_from(t, before)) {
                    if let Some(at) = self.stray(&packet, t, dts)? {
                        packet.set_pts(Some(((at + self.start_time) / self.in_tb).round() as i64));
                        t = at;
                    }
                }
                self.recent.push_front(t);
                self.recent.truncate(crate::index::REORDERED);
                self.last_dts = dts;
            }
            // A packet the decoder will not take is not a reason to stop
            // the cut; see [`reencode_segment`].
            if !self.run_up.passes(&packet, self.in_tb, self.start_time) {
                continue;
            }
            let src = self.src;
            self.in_force.mend(&mut packet, &mut |at, record| {
                Some(crate::preview::sets_before(src, at, record))
            });
            self.vols.mend(&mut packet, src, self.in_tb);
            // As in [`pictures_afresh`]: an AVCHD entry that is not IDR and
            // has no recovery point, and an interlaced MPEG-4's leading
            // B-VOPs.
            if !self.keyed
                && !self.shown
                && !packet.is_key()
                && src.video.codec == "h264"
                && crate::bitstream::h264_unmarked_intra(packet.data().unwrap_or(&[]), src.video.framing)
            {
                unsafe {
                    (*self.decoder.as_mut_ptr()).flags2 |= ff::ffi::AV_CODEC_FLAG2_SHOW_ALL;
                }
            }
            if self.leading_b.skip(&packet) {
                continue;
            }
            if self.decoder.send_packet(&packet).is_ok() {
                self.keyed |= packet.is_key();
            }
        }
    }
}

/// The still laid over a transition, brought to the shape these frames are
/// in. The reading of it is in [`crate::blend`], where the window that sets
/// the transition reads it too.
fn read_overlay(path: &str, into: &Shaped) -> Result<crate::blend::Laid> {
    // A master that never stated its format is decoded as 4:2:0, which is
    // what every one met so far turned out to be; a picture that is not
    // meets [`crate::blend::over`]'s refusal rather than a scaler's abort.
    let want = master_pixels(into).unwrap_or(ff::format::Pixel::YUV420P);
    // Into the master's own matrix, as the seam window reads it
    // (`crossview::overlay_of`): an HD master that states BT.601 is not
    // BT.709 because of its size.
    crate::blend::read_laid_in(
        path,
        into.video.width,
        into.video.height,
        want,
        into.video.shape.full_range(),
        crate::conform::read_matrix(into.video.shape.matrix, into.video.width, into.video.height),
        into.turn,
    )
}
