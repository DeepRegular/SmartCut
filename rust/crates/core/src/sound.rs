//! The sound of a cut, written on its own.
//!
//! What this produces is the audio file the cut would have had, with the
//! ranges, the joins and the fades already in it and no pictures anywhere.
//! Somebody keeping a radio programme, or a drama they listen to rather than
//! watch, wants the sound and not a video file to extract it from later.
//!
//! **A writer of its own rather than a switch in [`crate::cut`].** That
//! writer is built around the pictures, and rightly: a range is chosen at an
//! entry point, a segment is copied or re-encoded by what the pictures need,
//! the progress is the writing head moving through them, and the output's
//! clock is a grid of fields. None of that has anything to say here. Asked to
//! write no pictures it would still read them, plan them, and spend the whole
//! of a run's time on material it then throws away -- a two hour recording is
//! ten gigabytes written to keep three hundred megabytes.
//!
//! What it does share is every decision. The track is planned by
//! [`crate::cut::plan_audio`], which is the one place that settles what a
//! track becomes; the frames at a boundary are prepared by
//! [`crate::audio::boundary_patches`], which is the one place that re-encodes
//! them; a whole-track re-encode goes through [`crate::audio::Reencoder`],
//! which is the one place that does that. The sound of an audio-only run and
//! the sound inside an ordinary cut are the same sound because they are made
//! by the same code.
//!
//! What it does not do yet is carry more than one track. A bilingual
//! recording has two, and an audio file with two tracks in it is a thing only
//! some containers hold; the first kept track is written and the run says so.

use anyhow::{anyhow, Result};
use ffmpeg_next as ff;
use crate::input::ReadPackets;

use crate::audio::{boundary_patches, fades_for, Patches, Reencoder};
use crate::cut::{AudioMode, CutOptions, Pass, Report};
use crate::{AudioInfo, Source};

/// One recording of an audio-only run, and what is kept of it.
///
/// The same shape [`crate::cut::Reel`] has, less the pictures: the ranges are
/// the kept stretches in the recording's own seconds, in the order they are
/// written, and `after` is the join that follows this piece -- which this
/// module reads for its two fade lengths and for how much of the next
/// piece's head an overlapping crossing takes.
pub struct Piece<'a> {
    pub src: &'a Source,
    pub ranges: &'a [(f64, f64)],
    pub after: crate::transition::Transition,
}

/// Write the sound of a cut, or of a list of them joined, as one file.
///
/// `master` is the piece the file takes its shape from -- its track, its
/// codec, its rate -- as [`crate::cut::join`] takes it; out of range is the
/// last.
pub fn write(pieces: &[Piece], master: usize, output: &str, opts: &CutOptions) -> Result<()> {
    write_with_progress(pieces, master, output, opts, None)
}

/// As [`write`], reporting how far along it is.
///
/// The fraction is ranges finished out of ranges asked for, which is a
/// coarser bar than the picture writer's and is the honest one here: there is
/// no writing head to follow, only a read of the sound of each range, and a
/// range is seconds rather than minutes.
pub fn write_with_progress(
    pieces: &[Piece],
    master: usize,
    output: &str,
    opts: &CutOptions,
    progress: Option<Report>,
) -> Result<()> {
    // See [`crate::input::Input::refuse_as_output`].
    crate::init()?;
    crate::input::refuse_url_output(output)?;
    for piece in pieces {
        piece.src.input.refuse_as_output(output)?;
    }
    let ours = !std::path::Path::new(output).exists();
    let done = run(pieces, master, output, opts, progress);
    if done.is_err() && ours {
        // The same bargain the picture writer makes: a run that failed leaves
        // nothing behind that reads as an answer.
        let _ = std::fs::remove_file(output);
    }
    done
}

/// The track the master supplies, which is its first that the caller has not
/// dropped.
fn track_of<'a>(src: &'a Source, opts: &CutOptions) -> Result<&'a AudioInfo> {
    src.audios
        .iter()
        .find(|a| !opts.drop_streams.contains(&a.stream_index))
        .ok_or_else(|| anyhow!("{} has no sound to write", src.path))
}

/// The track a piece supplies: the one in the master's track's place among
/// its sound tracks, as the picture writer pairs them (see `cut::Threads`).
///
/// Not the piece's own first undropped one. The streams dropped are the
/// master's numbers, and in another recording the same numbers can be a
/// data stream and the wrong language: an audio-only cut of a join wrote
/// the second recording's Japanese where the cut with pictures had its
/// English.
fn track_for<'a>(pieces: &[Piece<'a>], master: usize, n: usize, opts: &CutOptions) -> Result<&'a AudioInfo> {
    let shape = pieces[master].src;
    let chosen = track_of(shape, opts)?;
    if n == master {
        return Ok(chosen);
    }
    let src = pieces[n].src;
    shape
        .audios
        .iter()
        .position(|a| a.stream_index == chosen.stream_index)
        .and_then(|p| src.audios.get(p))
        .ok_or_else(|| anyhow!("{} has no sound to write", src.path))
}

/// How long the sound takes to leave and to come back at each range's two
/// ends: one pair per range, in the order they are written.
///
/// The same rule as `cut::fade_lengths` and for the same reasons -- a seam
/// inside one recording takes the run's own answer, a join between two takes
/// that join's two. Written twice rather than shared because the two walk
/// different lists: that one has plans, this one has ranges.
fn fade_lengths(pieces: &[Piece], opts: &CutOptions) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    for (n, piece) in pieces.iter().enumerate() {
        for k in 0..piece.ranges.len() {
            let head = if k == 0 && n > 0 {
                pieces[n - 1].after.fade_in
            } else {
                opts.audio_fade
            };
            let tail = if k + 1 == piece.ranges.len() && n + 1 < pieces.len() {
                piece.after.fade_out
            } else {
                opts.audio_fade
            };
            out.push((head, tail));
        }
    }
    out
}

/// The ranges as the sound of a joined cut plays them.
///
/// An overlapping crossing -- a dissolve, a wipe, a slide -- shows the first
/// seconds of the clip after it while the clip before is still sounding, so
/// the clip after starts that much later, sound and all, and the output is
/// that much shorter. The same arithmetic as `ranges_with_transitions` in
/// [`crate::cut`], which is what keeps this file as long as the video's own
/// sound: each end gives at most half its range, and the pair is held to the
/// smaller. A fade takes nothing from either side, and nothing follows the
/// last piece.
fn overlapped(pieces: &[Piece]) -> Vec<Vec<(f64, f64)>> {
    let mut out: Vec<Vec<(f64, f64)>> = pieces.iter().map(|p| p.ranges.to_vec()).collect();
    let room = |r: Option<&(f64, f64)>| r.map_or(0.0, |&(a, b)| ((b - a) / 2.0).max(0.0));
    for n in 0..pieces.len().saturating_sub(1) {
        let t = &pieces[n].after;
        if !t.kind.overlaps() {
            continue;
        }
        let take = t
            .takes()
            .1
            .min(room(pieces[n].ranges.last()))
            .min(room(pieces[n + 1].ranges.first()));
        if let Some(first) = out[n + 1].first_mut() {
            if take > 0.0 {
                first.0 += take;
            }
        }
    }
    out
}

/// The ranges less what no cut of the recording writes: the stretches at a
/// recorder's seams, from where the pictures before one stop to the first
/// entry point after it. See [`Source::unwritten`].
///
/// **The picture writer plans a range across a seam as two**
/// ([`crate::plan::plan_on`]), and its sound is cut against those two. Taken
/// whole here, an audio-only run kept what lies between: a recorder BD-RE
/// title kept across a seam whose clock runs on for 18.9 s with no picture
/// in it came out as a `.wav` 35.0 s long, 18.9 s of it silence laid in by
/// the re-encoder, where the cut with pictures is 16.1 s.
///
/// The piece after a hole is kept only where it is more than half a picture
/// long, as the planner keeps it only where an entry point lies inside it.
pub(crate) fn written(src: &Source, ranges: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let holes = src.unwritten();
    if holes.is_empty() {
        return ranges.to_vec();
    }
    less(ranges, &holes, src.video.frame_duration() / 2.0)
}

/// `ranges` with `holes` (in order) taken out of them. See [`written`].
fn less(ranges: &[(f64, f64)], holes: &[(f64, f64)], eps: f64) -> Vec<(f64, f64)> {
    let mut out = Vec::with_capacity(ranges.len() + holes.len());
    for &(a, b) in ranges {
        let mut at = a;
        let mut after_hole = false;
        for &(from, to) in holes {
            if to <= at || from >= b {
                continue;
            }
            if from > at {
                out.push((at, from));
            }
            at = at.max(to);
            after_hole = true;
            if at >= b {
                break;
            }
        }
        if at < b && (!after_hole || b - at > eps) {
            out.push((at, b));
        }
    }
    out
}

/// A range on the recording's own sample clock.
fn window(range: (f64, f64), rate: u32) -> (i64, i64) {
    (
        (range.0 * rate as f64).round() as i64,
        (range.1 * rate as f64).round() as i64,
    )
}

fn run(
    pieces: &[Piece],
    master: usize,
    output: &str,
    opts: &CutOptions,
    progress: Option<Report>,
) -> Result<()> {
    crate::init()?;
    if pieces.is_empty() {
        return Err(anyhow!("nothing to write"));
    }
    // The ranges as the picture writer cuts them at a recorder's seams, which
    // every count below -- ranges, fades, windows -- is then taken from. See
    // [`written`].
    let split: Vec<Vec<(f64, f64)>> = pieces.iter().map(|p| written(p.src, p.ranges)).collect();
    let pieces: Vec<Piece> = pieces
        .iter()
        .zip(&split)
        .map(|(p, ranges)| Piece { src: p.src, ranges, after: p.after.clone() })
        .collect();
    let pieces = &pieces[..];
    // The piece the file takes its shape from; the tracks it declares are
    // the master's, as the picture writer's are.
    let master = master.min(pieces.len() - 1);
    let shape = &pieces[master];
    let ranges_in_all: usize = pieces.iter().map(|p| p.ranges.len()).sum();
    if ranges_in_all == 0 {
        return Err(anyhow!("nothing is kept, so there is no sound to write"));
    }
    let kept = overlapped(pieces);
    // And what the cut makes of those crossings, from its own plans of the
    // ranges on either side of them. See [`crate::cut::crossed_sound`].
    // And how long it runs over a range next to a transition, on a slide show.
    // See [`crate::cut::stills_secs`].
    // And where it ends one that a fade leaves. See [`crate::cut::faded_ends`].
    let transition = |kind: crate::transition::Crossing| kind != crate::transition::Crossing::None;
    let (crossed, stills, faded) = if pieces.iter().any(|p| transition(p.after.kind)) {
        let plans: Vec<Vec<crate::RangePlan>> = pieces
            .iter()
            .map(|p| match p.ranges {
                [first, .., last] => crate::plan::plan_on(p.src, &[*first, *last], &opts.plan),
                all => crate::plan::plan_on(p.src, all, &opts.plan),
            })
            .collect();
        let reels: Vec<crate::cut::Reel> = pieces
            .iter()
            .zip(&plans)
            .map(|(p, plans)| crate::cut::Reel { src: p.src, plans, after: p.after.clone() })
            .collect();
        (
            crate::cut::crossed_sound(&reels, master, opts),
            crate::cut::stills_secs(&reels, master, opts),
            crate::cut::faded_ends(&reels, master, opts),
        )
    } else {
        (vec![None; pieces.len()], Vec::new(), vec![None; pieces.len()])
    };
    // What the cut runs for over range `k` of piece `n`, there.
    let on_stills = |n: usize, k: usize| {
        let &(first, last) = stills.get(n)?;
        if k + 1 == pieces[n].ranges.len() { last } else { first.filter(|_| k == 0) }
    };
    let info = track_of(shape.src, opts)?.clone();
    let tracks = shape
        .src
        .audios
        .iter()
        .filter(|a| !opts.drop_streams.contains(&a.stream_index))
        .count();
    let many = shape.src.audios.len() > 1;
    if tracks > 1 {
        crate::note_once(format!(
            "note: {} carries {tracks} sound tracks and an audio file is written with one. \
             The first is written; the rest are left out.",
            shape.src.path,
        ));
    }
    // What the track becomes. Settled by the picture writer's own planner, so
    // that an audio-only run and an ordinary one cannot disagree about it.
    let holds = |id: ff::codec::Id| file_holds(output, id);
    let rated = crate::cut::rated_for(
        &info,
        pieces
            .iter()
            .enumerate()
            .filter(|(n, _)| *n != master)
            .filter_map(|(n, _)| track_for(pieces, master, n, opts).ok()),
    );
    let mut setup = crate::cut::plan_audio(
        &shape.src.input.url,
        &rated,
        opts,
        false,
        shape.src.on_a_ts,
        many,
        Some(&crate::cut::SoundFile {
            pcm: file_pcm(output),
            holds: &holds,
            ts: crate::carry::family(output) == "ts",
        }),
        None,
    )?;
    // A recording joined on whose sound is written another way cannot be
    // copied into a stream declared as the master's. The picture writer
    // re-encodes just those reels to the master's shape; with one track and
    // no pictures, re-encoding the whole of it comes to the same file.
    //
    // Framed differently counts as well: a broadcast's ADTS frames and an
    // MP4's raw ones are the same AAC, and one stream cannot hold both.
    //
    // The tracks being written, not the recordings' first ones: with that
    // one dropped, the framing compared was a track that is not in the file.
    let framing = |src: &Source, track: &AudioInfo| {
        (info.codec == "aac")
            .then(|| crate::aac::of_track(src, track.stream_index).map(|f| f.as_str()))
    };
    let shape_framing = framing(shape.src, &info);
    // Lossless sound carried through as it is takes a recording of its own
    // codec in another shape -- a TrueHD 2.0 one joined onto a TrueHD 5.1
    // one, a DTS core onto DTS-HD Master Audio -- as the picture writer
    // takes it: frame for frame, those frames saying what they are. Counted
    // unlike, it was refused here while the cut with pictures wrote it, or
    // (before the refusal) DTS went through the encoder whole, the master's
    // own sound included, and TrueHD failed on an experimental encoder.
    let carried = setup.mode != AudioMode::Reencode && crate::audio::carried_whole(setup.target);
    let unlike = pieces.iter().enumerate().filter(|&(n, _)| n != master).any(|(n, p)| {
        track_for(pieces, master, n, opts).is_ok_and(|t| {
            t.codec != info.codec
                || (!carried
                    && (t.sample_rate != info.sample_rate
                        || t.channels != info.channels
                        || framing(p.src, t) != shape_framing
                        // Nor one whose codec's own record is another
                        // (Vorbis of another quality), as the cut asks it.
                        || crate::conform::sound_record_unlike(shape.src, &info, p.src, t).is_some()))
        })
    });
    // Unless the master's is lossless sound carried through as it is, which
    // nothing here re-encodes: the recording whose sound is another codec
    // would be silence. Refused as the picture writer refuses it, in its
    // words.
    if unlike && carried {
        let found = pieces.iter().enumerate().filter(|&(n, _)| n != master).find_map(|(n, p)| {
            let t = track_for(pieces, master, n, opts).ok()?;
            if t.codec == info.codec {
                return None;
            }
            let why = track_unlike(&info, t);
            (!why.is_empty()).then(|| (n, p.src, t.codec.clone(), why.join("; ")))
        });
        if let Some((n, reel, codec, why)) = found {
            return Err(crate::cut::lossless_master_refusal(
                &reel.path,
                n,
                &codec,
                &shape.src.path,
                setup.target,
                &why,
            ));
        }
    }
    if unlike && setup.mode != AudioMode::Reencode {
        // Nor is there anything to write it afresh with where no encoder
        // here writes the master's codec (WMA Pro, Monkey's Audio): said as
        // the picture writer says it, with the first clip that differs.
        if ff::encoder::find(crate::audio::encoder_for(setup.target)).is_none() {
            let found = pieces.iter().enumerate().filter(|&(n, _)| n != master).find_map(|(n, p)| {
                let t = track_for(pieces, master, n, opts).ok()?;
                let mut why = track_unlike(&info, t);
                if let Some((ours, theirs)) =
                    crate::conform::sound_record_unlike(shape.src, &info, p.src, t)
                {
                    why.push(format!("audio codec settings: {ours} vs {theirs}"));
                }
                (!why.is_empty()).then(|| (p.src, why.join("; ")))
            });
            if let Some((reel, why)) = found {
                return Err(crate::cut::no_encoder_refusal(
                    &reel.path,
                    &shape.src.path,
                    setup.target,
                    &why,
                ));
            }
        }
        setup.mode = AudioMode::Reencode;
        // Smart mode frames what it encodes so it can sit among the copied
        // frames; a whole re-encode has none to sit among, and into a file
        // that is not a transport stream it is written raw, as the picture
        // writer writes it. Left set, the ADTS muxer put a second header in
        // front of every frame.
        setup.frame_as = None;
    }
    let fades = fade_lengths(pieces, opts);
    // TrueHD (and MLP) frames are read against the last major sync, so a
    // range copied on from anywhere else is decoded against a header from
    // another part of the recording: noise, or frames thrown away. The
    // picture writer waits for a sync at the head of every range after the
    // first (`need_sync` in [`crate::cut`]); without the same wait here a
    // sound-only .mka of a Blu-ray's TrueHD failed to decode for a stretch
    // at every seam.
    let joins_at_sync = setup.mode != AudioMode::Reencode
        && matches!(setup.target, ff::codec::Id::TRUEHD | ff::codec::Id::MLP);

    // Not created yet: every refusal below comes before the file is touched,
    // which opened here was emptied first. See [`crate::cut::unopened`].
    let mut octx = crate::cut::unopened(output, None)?;
    // Which way round this container writes samples. `carriage` answers for
    // the containers a cut goes into, where big-endian PCM is what an MP4
    // has a box for; a `.wav` wants them the other way round and says
    // "Function not implemented" about anything else -- after the file has
    // been created, which is the worst moment to find out. Only PCM is
    // second-guessed here: every other codec is a codec, and a container
    // that cannot hold one is a question for `carriage`.
    let guess = octx
        .format()
        .codec(std::path::Path::new(output), ff::media::Type::Audio);
    if crate::audio::uncompressed(setup.target)
        && crate::audio::uncompressed(guess)
        && guess != setup.target
    {
        let wanted = pcm_in(guess, setup.target);
        // A different byte order is a different codec, and copied frames
        // are still in the old one: they have to go through the encoder,
        // which for PCM is a rearrangement and loses nothing. Declared the
        // new way with the old frames, the header write failed.
        if wanted != setup.target {
            setup.target = wanted;
            if setup.mode != AudioMode::Reencode {
                setup.mode = AudioMode::Reencode;
                setup.frame_as = None;
            }
        }
    }
    // Matroska holds floats in one byte order only, the little-endian one
    // (`A_PCM/FLOAT/IEEE`), where it holds integers either way round. A
    // QuickTime file's big-endian floats (`fl32`) asked for as an `.mka` were
    // refused with advice to name the file `.mka`; they are put the other way
    // round, as a `.wav` puts them, which loses nothing.
    if setup.target == ff::codec::Id::PCM_F32BE && octx.format().name() == "matroska" {
        setup.target = ff::codec::Id::PCM_F32LE;
        setup.mode = AudioMode::Reencode;
        setup.frame_as = None;
    }
    // A FLAC frame numbers its own first sample, and a `.flac` opens on the
    // stream's STREAMINFO, which states the recording's length and the
    // checksum of all its samples. Copied, ten seconds out of a forty second
    // recording were a file that said it was forty seconds long, began ten
    // seconds in and failed its own checksum. FLAC re-encoded loses nothing,
    // and the encoder numbers its frames from nought and states what it wrote.
    //
    // An Ogg file opens on the same STREAMINFO: a FLAC player read ten
    // seconds kept into an `.ogg` as forty, the recording's length.
    if setup.target == ff::codec::Id::FLAC
        && matches!(octx.format().name(), "flac" | "ogg" | "oga" | "ogv")
        && setup.mode != AudioMode::Reencode
    {
        setup.mode = AudioMode::Reencode;
        setup.frame_as = None;
    }

    // A container that has no box for the codec says so only as "Invalid
    // argument", once the header is being written. Asked first, so the run
    // can say which codec and which file.
    //
    // The codec the stream is declared as, which for a whole-track re-encode
    // is the encoder's: a 4K recording's LATM is re-encoded to raw AAC, and
    // asked about as LATM an .m4a was refused for a track it holds.
    let mut declared = if setup.mode == AudioMode::Reencode && setup.frame_as.is_none() {
        crate::audio::encoder_for(setup.target)
    } else {
        setup.target
    };
    let fmt = unsafe { (*octx.as_ptr()).oformat };
    let mut holds = answer(fmt, octx.format().name(), declared);
    // LATM is a framing and has no file of its own that anything plays:
    // a 4K recording's sound asked for as `.aac`, `.m4a` or `.mp4` -- the
    // names the window gives it -- was refused with advice to name the file
    // `.aac`, which is what it was already called. Where the container
    // holds plain AAC the track is re-encoded into it, as a join of unlike
    // tracks is above, and said. By [`answer`], not the muxer's bare word: a
    // `.flac`, `.opus` or `.ogg` "cannot say", and taken for a yes that ended
    // on "Invalid argument" at the header.
    if holds == 0
        && setup.target == ff::codec::Id::AAC_LATM
        && declared != ff::codec::Id::AAC
        && answer(fmt, octx.format().name(), ff::codec::Id::AAC) != 0
    {
        setup.mode = AudioMode::Reencode;
        setup.frame_as = None;
        declared = ff::codec::Id::AAC;
        holds = 1;
        crate::note_once(format!(
            "note: {output} cannot hold LATM-framed AAC as it stands, so the whole track is \
             re-encoded as plain AAC. A .mka keeps the recording's own frames."
        ));
    }
    // And the one container that does not answer: a transport stream takes
    // any codec and declares the ones it has no type for as private data, so
    // linear PCM written into a `.ts` came out as `bin_data` that nothing
    // plays -- and was reported as written. The picture writer asks
    // [`crate::carry`] for the same reason.
    let family = crate::carry::family(output);
    if family == "ts" && !crate::carry::holds(family, &crate::carry::name_of(declared)) {
        return Err(anyhow!(
            "{output} cannot carry {:?} sound: a transport stream would declare it as private \
             data, which no player reads. Name the file for the codec, or .wav or .mka",
            declared
        ));
    }
    // TrueHD has a box in an MP4 that the muxer writes only when told the
    // file may be outside the standard, and then only from one of the
    // stream's own sync points. The picture writer does both (see `outside`
    // and `need_sync` in [`crate::cut`]); this one does neither, and the
    // run ended on the muxer's "Experimental feature" (a .mov on "truehd
    // only supported in MP4").
    if declared == ff::codec::Id::TRUEHD && matches!(family, "mp4" | "mov") {
        return Err(anyhow!(
            "{output}: TrueHD sound on its own goes into a .mka (or a bare .thd), not an MP4 \
             or a QuickTime file"
        ));
    }
    // Nor does a program stream answer for AAC and its like, or for linear PCM
    // that is not its own, or a QuickTime file for the two its muxer writes
    // into an MP4 alone: the muxer's bare "Invalid argument" at the header was
    // all that was said.
    let no_place = match family {
        "ps" if crate::audio::uncompressed(declared) => {
            !matches!(declared, ff::codec::Id::PCM_S16BE | ff::codec::Id::PCM_DVD)
        }
        "ps" => !crate::carry::holds(family, &crate::carry::name_of(declared)),
        "mov" => matches!(declared, ff::codec::Id::FLAC | ff::codec::Id::OPUS),
        _ => false,
    };
    // AAC with no header on its frames, in a `.wav`: the frames written one
    // against the next with nothing to say where each begins, as in a Wave64
    // (see [`unreadable_in`]). Asked for by name it was reported as written,
    // and FFmpeg could not decode one frame of it. A broadcast's own frames
    // carry their headers, and are read back.
    let bare = octx.format().name() == "wav"
        && declared == ff::codec::Id::AAC
        && match setup.mode {
            AudioMode::Reencode => setup.frame_as.is_none(),
            _ => setup.source_framing.is_none(),
        };
    if holds == 0 || no_place || bare {
        // Signed eight bit samples are the one PCM a Matroska file turns
        // away, and the same samples at 24 bit are not.
        let wide = if declared == ff::codec::Id::PCM_S8 && octx.format().name() == "matroska" {
            ". --audio-bits 24 writes it as 24 bit PCM, which it holds"
        } else {
            ""
        };
        if bare || unreadable_in(octx.format().name(), declared) {
            return Err(anyhow!(
                "{output}: {declared:?} sound written into a .{} cannot be read back. Name the \
                 file {} or .mka, which keep it as it is, or write it as linear PCM with \
                 --audio-codec lpcm",
                octx.format().name(),
                match declared {
                    ff::codec::Id::FLAC => ".flac",
                    ff::codec::Id::AAC => ".m4a",
                    ff::codec::Id::VORBIS => ".ogg",
                    ff::codec::Id::SPEEX => ".spx",
                    ff::codec::Id::WMAV1 | ff::codec::Id::WMAV2 => ".wma",
                    ff::codec::Id::OPUS => ".opus",
                    _ => ".wav",
                }
            ));
        }
        // Linear PCM has no file named for it the way a codec has, and a
        // recording's PCM nobody asked to change is refused here with no
        // note before it (see `plan_audio`): the files that do hold it.
        if crate::audio::uncompressed(setup.target) && wide.is_empty() {
            return Err(anyhow!(
                "{output} cannot hold linear PCM ({:?}). Name the file .wav, .aiff or .mka \
                 for it, or ask for another codec with --audio-codec",
                setup.target
            ));
        }
        return Err(anyhow!(
            "{output} cannot hold {:?} sound. Name the file for that codec (.mp2, .ac3, \
             .aac and so on), or ask for another with --audio-codec{wide}",
            setup.target
        ));
    }

    let ictx = crate::input::demux(&shape.src.input.url)?;
    let params = ictx
        .stream(info.stream_index)
        .ok_or_else(|| anyhow!("audio stream {} vanished", info.stream_index))?
        .parameters();
    drop(ictx);

    let mut recoder = if setup.mode == AudioMode::Reencode {
        Some(Reencoder::new(
            // See [`crate::aac::decodable`].
            crate::aac::decodable(params.clone(), setup.source_framing, &shape.src.input.url, info.stream_index),
            setup.target,
            setup.like,
            &setup.info,
            setup.channels,
            setup.sample_rate,
            setup.bit_rate,
            setup.frame_as,
        )?)
    } else {
        None
    };
    MP3_SEAMS.with(|seams| {
        let copies = setup.mode == AudioMode::Smart && setup.target == ff::codec::Id::MP3 && recoder.is_none();
        *seams.borrow_mut() = copies.then(Default::default);
    });
    LAST_PAGE.with(|page| {
        let pages = setup.target == ff::codec::Id::VORBIS
            && recoder.is_none()
            && matches!(octx.format().name(), "ogg" | "ogv" | "oga");
        *page.borrow_mut() = pages.then(|| VorbisEnd::new(Some(params.clone())));
    });
    // The element a track that names its channels in a program config
    // element gives them in, for the file's first frame. See `opening_pce`
    // in [`crate::cut`].
    OPENING_PCE.with(|p| {
        *p.borrow_mut() = crate::cut::opening_pce(&setup, recoder.as_ref(), &shape.src.input.url);
    });

    {
        let mut ost = octx.add_stream(ff::encoder::find(ff::codec::Id::None))?;
        match recoder.as_ref() {
            Some(re) => ost.set_parameters(re.parameters()),
            None => ost.set_parameters(params.clone()),
        }
        // What the frames are rather than what the head of the recording
        // was, as the picture writer declares it: a broadcast that opens on
        // the mono bulletin before the programme is stereo from then on.
        // See `crate::audio::settled_shape`.
        unsafe {
            let p = ost.parameters().as_mut_ptr();
            // And linear PCM that names no channels the ordinary layout for its
            // count, as the picture writer gives it (`unnamed` in
            // [`crate::cut`]): a .mkv's into an .mp4 stopped on a bare
            // "Invalid argument".
            let unnamed = (*p).ch_layout.order == ff::ffi::AVChannelOrder::AV_CHANNEL_ORDER_UNSPEC
                && (crate::audio::uncompressed(setup.target)
                    || matches!(setup.target, ff::codec::Id::PCM_F64LE | ff::codec::Id::PCM_F64BE));
            if (*p).ch_layout.nb_channels != i32::from(setup.channels) || unnamed {
                ff::ffi::av_channel_layout_uninit(&mut (*p).ch_layout);
                ff::ffi::av_channel_layout_default(&mut (*p).ch_layout, i32::from(setup.channels));
            }
            if (*p).sample_rate != setup.sample_rate as i32 {
                (*p).sample_rate = setup.sample_rate as i32;
            }
        }
        // In three letters, as every muxer here wants it: a DVD's index
        // gives two. See [`crate::dvd::three_letters`].
        if let Some(lang) = setup.info.language.as_deref().and_then(crate::dvd::three_letters) {
            let mut meta = ff::Dictionary::new();
            meta.set("language", &lang);
            ost.set_metadata(meta);
        }
        // The muxer works the tag out for the container it is writing;
        // carrying the recording's own over means writing a transport
        // stream's idea of the codec into an MP4. Same as `write_audio_es`.
        unsafe {
            (*ost.parameters().as_mut_ptr()).codec_tag = 0;
        }
    }
    let mut muxer_opts = ff::Dictionary::new();
    // An ADTS header says which AAC it is framing, and a broadcast's is
    // MPEG-2. libavformat writes MPEG-4 unless it is told.
    if octx.format().name().contains("adts") && opts.aac == crate::AacVersion::Mpeg2 {
        muxer_opts.set("write_mpeg2", "1");
    }
    // A RIFF header counts its sizes in 32 bits, and uncompressed sound runs
    // past four gigabytes inside a film: 5.1 at 24 bits and 48 kHz does in
    // 83 minutes. The muxer's default is to leave the sizes unwritten there
    // and say the file is broken. `auto` reserves room for the RF64 sizes
    // and uses it only where they are needed, so everything shorter is the
    // plain WAV it always was.
    if octx.format().name() == "wav" {
        muxer_opts.set("rf64", "auto");
    }
    // Where the sound has reached, in seconds. Frames are laid end to end:
    // they are whole, so a range's worth of them is a whole number of frames
    // however the range was chosen, and end to end is the only arrangement
    // that neither overlaps nor drifts. The picture writer lays its sound the
    // same way. See `Writer::push_audio`.
    let mut written = 0.0f64;
    // Where the ranges written so far would have brought the sound had each
    // been laid to the sample: their lengths, end to end. See `drift` below.
    let mut laid = 0.0f64;
    // Where the ranges written so far end on the cut's own timeline: their
    // lengths end to end, each to where the cut ends it ([`shown_to`]).
    // What a re-encoded track is put back onto at a join, as the cut puts
    // its re-encoder there (`target_start` in [`crate::cut`]).
    let mut placed = 0.0f64;
    // Whether the track's first frame has been laid yet. Until it has,
    // nothing is owed: see `head_owed`.
    let mut opened = false;
    // Whether the sound of the range before broke off. See [`breaks_off`].
    let mut broke_off = false;
    let mut ranges_done = 0usize;
    // The holes inside ranges the file could not keep and closed up (see
    // [`Gap`]), in seconds over the whole file. See the note at the end.
    let mut closed = 0.0f64;
    // Whether the boundaries of a track carried whole have been asked about
    // yet. See `patches` below.
    let mut asked_whole = false;
    // Frames of another channel count, into a file that describes its track
    // once (an .m4a, an .mka): written again in the track's shape, or -- the
    // sound copied by request -- counted for the note. See
    // [`crate::audio::Mender`]. An .aac says it frame by frame, as a .ts does.
    let one_shape = {
        let format = octx.format();
        let name = format.name();
        !name.contains("adts") && !name.contains("mpegts")
    };
    let mends = one_shape
        && setup.mode == AudioMode::Smart
        && setup.target == ff::codec::Id::AAC
        && matches!(setup.source_framing, Some(crate::aac::Framing::Adts(_)));
    let mut mender = (mends
        || (one_shape
            && setup.mode == AudioMode::Copy
            && setup.target == ff::codec::Id::AAC
            && matches!(setup.source_framing, Some(crate::aac::Framing::Adts(_)))))
    .then(|| {
        crate::audio::Mender::new(
            &setup.info,
            setup.bit_rate,
            setup.frame_as.or(setup.source_framing),
            setup.mode == AudioMode::Smart,
        )
    })
    .flatten();
    // Whether the ranges' edges have found any of the track's own shape so
    // far. See `decided` in [`crate::audio::Mender`].
    let mut own_kept = false;
    let say = |done: usize| {
        if let Some(report) = progress.as_ref() {
            let share = done as f64 / ranges_in_all as f64;
            report(Pass::Writing, share, share);
        }
    };
    say(0);

    // Every piece's ranges, and the frames prepared for their edges, before
    // anything is written: whether the file keeps any of the track's own
    // shape is the whole job's answer, as it is the cut's (`own_kept` in
    // [`crate::cut`]). Learnt piece by piece, a join whose master's range is
    // wholly in the other shape took that shape and wrote the joined
    // recording's own frames again in it, where the cut with pictures wrote
    // the master's range in the track's. See `decided` in
    // [`crate::audio::Mender`].
    let mut prepared = Vec::with_capacity(pieces.len());
    for (n, piece) in pieces.iter().enumerate() {
        let Ok(track) = track_for(pieces, master, n, opts).cloned() else {
            prepared.push(None);
            continue;
        };
        let base = pieces[..n].iter().map(|p| p.ranges.len()).sum::<usize>();
        let mut ranges = kept[n].clone();
        // Each range's sound where its pictures start and end in the cut
        // with pictures, which is what that cut lays its sound from. See
        // [`on_its_pictures`].
        let afresh = n != master && written_afresh(shape.src, piece.src);
        let count = ranges.len();
        for (k, range) in ranges.iter_mut().enumerate() {
            // Not where an overlapping transition meets the range: the
            // crossing's own stretch is left as the picture writer leaves it,
            // and it has moved the range's start already. **A fade keeps the
            // bounds the cut's plan settled**, as a hard join does: left at
            // the ones asked for, `--keep 3.2-8.1` of a 25p recording, which
            // the cut ends on its picture at 8.085, put everything after the
            // fade a frame late. But on a slide show, whose stretches are
            // counted from the bounds as they are (`on_stills`), nor where the
            // pictures vary: the faded stretch is frames counted off from
            // wherever it begins, not the recording's own pictures.
            let touches = |after: &crate::transition::Transition| {
                after.kind.overlaps()
                    || (after.kind != crate::transition::Crossing::None
                        && (piece.src.video.variable_rate || on_stills(n, k).is_some()))
            };
            // The start as asked after a fade, though: the picture on screen
            // there is the first the fade shows, where a hard join opens on
            // the one after it.
            let entered = k == 0 && n > 0 && pieces[n - 1].after.kind != crate::transition::Crossing::None;
            let last = k + 1 == count && n + 1 < pieces.len();
            let leaves = last && touches(&piece.after);
            let followed = last && piece.after.kind != crate::transition::Crossing::None;
            let given = piece.ranges.get(k) == Some(&*range);
            // A recording joined on starts on its first picture, crossing or
            // not: an overlapping one takes its stretch from there. See
            // [`joined_lead`].
            let from = (k == 0 && n > 0).then(|| crossed[n - 1]).flatten().map(|c| c.0);
            if let Some(from) = from.filter(|&t| t < range.1) {
                range.0 = from;
                if let Some(&asked) = piece.ranges.first().filter(|_| !leaves) {
                    range.1 = on_its_pictures(piece.src, asked, afresh, &opts.plan).1;
                }
            } else if from.is_some() && (!followed || on_stills(n, k).is_some()) {
                // The crossing before showed the whole of it (it runs whole
                // frames of a slide show's): nothing of it is left to lay.
                // Nor where another transition follows, which has a stretch
                // of its own in the cut, with no sound of this clip.
                range.0 = range.1;
            } else if k == 0 && n > 0 {
                if let Some(&asked) = piece.ranges.first() {
                    let lead = joined_lead(piece.src, asked, afresh, &opts.plan);
                    if lead > 0.0 && range.0 + lead < range.1 {
                        range.0 += lead;
                    }
                }
            }
            if !given {
                continue;
            }
            let (from, to) = on_its_pictures(piece.src, *range, afresh, &opts.plan);
            if !entered {
                range.0 = from;
            }
            if !leaves {
                range.1 = to;
            }
        }
        if let Some(head) = ranges.first_mut() {
            head.0 = primed_from(piece.src, &track, *head, afresh, &opts.plan, setup.mode == AudioMode::Reencode)?;
        }
        let windows: Vec<(i64, i64)> = ranges
            .iter()
            .map(|&r| window(r, track.sample_rate))
            .collect();
        // The frames the boundaries fall inside, re-encoded with the far side
        // silenced and the fade ridden over the near one. Smart rendering,
        // and the same call the picture writer makes.
        //
        // Not asked again of a reel where the master's track is carried
        // whole: the answer is that nothing is patched (every reel is of the
        // master's codec, or the join was refused above), and asking printed
        // the note that says so once per recording of the join. A reel that
        // keeps no range is not an answer: the call returns before the note
        // when there are no windows, so it does not count as asked.
        let patches: Patches = if setup.mode == AudioMode::Smart
            && !(carried && asked_whole)
        {
            asked_whole = !windows.is_empty();
            boundary_patches(
                piece.src,
                &track,
                &windows,
                setup.bit_rate,
                setup.frame_as,
                &fades,
                base,
                ranges_in_all,
                mends,
                &mut own_kept,
            )?
        } else {
            Default::default()
        };
        prepared.push(Some((track, ranges, windows, patches)));
    }
    // What the mender is told below that the file's shape is, if anything.
    let mut settled: Option<u8> = None;
    // The shape most of what is kept is in, over every piece, as the cut
    // with pictures counts it over every reel. See
    // [`crate::audio::Mender::settle`].
    if let Some(m) = mender.as_mut().filter(|_| mends) {
        let mut tally = std::collections::HashMap::new();
        for (piece, prepared) in pieces.iter().zip(&prepared) {
            if let Some((track, _, windows, _)) = prepared {
                crate::audio::kept_shapes(piece.src, track, windows, &mut tally)?;
            }
        }
        if own_kept {
            m.keeps_own();
        }
        if let Some(config) =
            crate::audio::kept_majority(&tally, &setup.info).filter(|_| !tally.is_empty())
        {
            m.settle(config);
            settled = Some(config);
            // And the stream says it, before the header that states it (a
            // Matroska file's Channels): the mender's shape, where it is not
            // the track's own. See the same in [`crate::cut`].
            let channels = match config {
                _ if Some(config) == crate::adts::channel_config(setup.info.channels) => None,
                c @ 1..=6 => Some(i32::from(c)),
                7 => Some(8),
                _ => None,
            };
            if let (Some(channels), Some(ost)) = (channels, octx.stream_mut(0)) {
                unsafe {
                    let p = ost.parameters().as_mut_ptr();
                    if (*p).ch_layout.nb_channels != channels {
                        ff::ffi::av_channel_layout_uninit(&mut (*p).ch_layout);
                        ff::ffi::av_channel_layout_default(&mut (*p).ch_layout, channels);
                    }
                }
            }
        }
    }

    // Copied by request, the track is the shape of the first frame the file
    // keeps, as the cut with pictures has it. See
    // [`crate::audio::first_kept_shape`].
    if let Some(m) = mender.as_mut().filter(|_| !mends) {
        let first = pieces.iter().zip(&prepared).find_map(|(piece, prepared)| {
            let (track, _, windows, _) = prepared.as_ref()?;
            Some((piece, track, *windows.first()?))
        });
        if let Some((piece, track, window)) = first {
            if let Some(config) = crate::audio::first_kept_shape(piece.src, track, window)? {
                m.settle(config);
                settled = Some(config);
                let channels = match config {
                    _ if Some(config) == crate::adts::channel_config(setup.info.channels) => None,
                    c @ 1..=6 => Some(i32::from(c)),
                    7 => Some(8),
                    _ => None,
                };
                if let (Some(channels), Some(ost)) = (channels, octx.stream_mut(0)) {
                    unsafe {
                        let p = ost.parameters().as_mut_ptr();
                        if (*p).ch_layout.nb_channels != channels {
                            ff::ffi::av_channel_layout_uninit(&mut (*p).ch_layout);
                            ff::ffi::av_channel_layout_default(&mut (*p).ch_layout, channels);
                        }
                    }
                }
            }
        }
    }

    // Written once the track's shape is settled (above), by its number.
    let file_shape = settled.or(if mends { crate::adts::channel_config(setup.info.channels) } else { None });
    crate::cut::open_file(&mut octx, output)?;
    // The few pairs a muxer turns away only here (ADPCM in an `.avi`, FLAC in
    // an `.ismv`) said "Invalid argument" and nothing of which file or sound.
    octx.write_header_with(muxer_opts)
        .map_err(|e| anyhow!("{output} cannot be written with {:?} sound ({e}). Name the file .mka or .wav", setup.target))?;
    let out_tb = f64::from(
        octx.stream(0)
            .ok_or_else(|| anyhow!("no output stream"))?
            .time_base(),
    );
    // The rate a re-encoded packet's own clock counts in, which is the
    // encoder's last word rather than what was asked for.
    let out_rate = recoder.as_ref().map_or(setup.sample_rate, Reencoder::rate) as f64;
    // What a hole inside a range is laid as. See [`Gap`].
    let mut gap = Gap::of(&octx, recoder.is_some(), setup.target, &params, setup.bit_rate);
    // And the time in front of the file's first sound. See [`LateStart`].
    let mut late_start = LateStart::new(&octx, setup.target, &params, setup.bit_rate, setup.source_framing);
    late_start.shape = file_shape.filter(|_| mender.is_some());
    // How long the cut has run without any of the track yet: the ranges
    // before the first that holds some.
    let mut blank = 0.0f64;

    for (n, (piece, prepared)) in pieces.iter().zip(prepared).enumerate() {
        // A clip joined on with no sound has none to give, and failing the
        // whole file over it would lose every other clip's. Its ranges are
        // left out, which makes the file that much shorter than the cut
        // with pictures, and that is said.
        let Some((track, ranges, windows, patches)) = prepared else {
            let line =
                format!("note: {} has no sound, so its part of the join is left out of the audio file", piece.src.path);
            // And to the window.
            if let Some(Ok(mut notes)) = opts.notes.as_deref().map(|n| n.lock()) {
                if !notes.contains(&line) {
                    notes.push(line.clone());
                }
            }
            crate::note_once(line);
            ranges_done += piece.ranges.len();
            say(ranges_done);
            continue;
        };
        let base = pieces[..n].iter().map(|p| p.ranges.len()).sum::<usize>();
        let ranges = &ranges;
        // A reel of another recording is another stream: the decoder inside
        // the re-encoder has to be told, or it reads the next recording's
        // frames against the one before it. It was opened on the master's,
        // which need not be the first.
        if let Some(re) = recoder.as_mut() {
            if n > 0 || n != master {
                let probe = crate::input::demux(&piece.src.input.url)?;
                let theirs = probe
                    .stream(track.stream_index)
                    .ok_or_else(|| anyhow!("audio stream {} vanished", track.stream_index))?
                    .parameters();
                drop(probe);
                // See [`crate::aac::decodable`].
                let theirs =
                    crate::aac::decodable(theirs, setup.source_framing, &piece.src.input.url, track.stream_index);
                re.retune(theirs, &track)?;
            }
        }

        // A run of frames the mender holds is the recording before's.
        if let Some(m) = mender.as_mut() {
            let clock = Clock { tb: out_tb, rate: out_rate, frame_secs: setup.frame_secs };
            write_mended(&mut octx, m.close(), clock)?;
        }
        let mut prev: Option<i64> = None;
        // Whether this recording's pictures are written afresh on the
        // master's frames. See [`crate::cut::afresh_secs`].
        let afresh = n != master && written_afresh(shape.src, piece.src);
        // See `whole_adts`.
        let adts_in = gap.bare()
            && track.codec == "aac"
            && matches!(crate::aac::of_track(piece.src, track.stream_index), Some(crate::aac::Framing::Adts(_)));
        // See `headed` in [`take_range`]: HE-AAC, whose holes are closed up.
        let headed = !adts_in
            && gap.closes()
            && recoder.is_none()
            && track.codec == "aac"
            && octx.format().flags().contains(ff::format::Flags::NO_TIMESTAMPS)
            && matches!(crate::aac::of_track(piece.src, track.stream_index), Some(crate::aac::Framing::Adts(_)));
        for (k, &range) in ranges.iter().enumerate() {
            let at = base + k;
            // Nothing left of it by the crossing before; see above.
            if k == 0 && n > 0 && crossed[n - 1].is_some() && range.1 <= range.0 {
                // But the time of a transition after it, silent.
                let after = on_stills(n, k).unwrap_or(0.0);
                if opened {
                    laid += after;
                } else {
                    blank += after;
                }
                placed += after;
                ranges_done += 1;
                say(ranges_done);
                continue;
            }
            let win = windows[k];
            // How far the sound laid so far runs ahead of (or behind) where
            // this range belongs in the file, which is the ranges before it
            // end to end. Every range keeps a whole number of frames, so each
            // ends up to half a frame off; not carried, the errors added up
            // -- eleven ranges of an AC-3 track ended 129 ms late, where the
            // cut with pictures, which carries it (`pick_from` in
            // [`crate::cut`]), stays within half a frame. Carried, a range
            // opens a frame earlier or later to take it back. Nought for the
            // first range, which is where nothing has been laid yet.
            //
            // And started over where the sound is well behind, as the picture
            // writer starts over: a range whose track ran out before its end
            // (a broadcast's sound stops before its pictures do) is not owed
            // the next range's opening seconds, which is sound the cut took
            // away.
            //
            // Counted from the track's first frame, as the picture writer
            // counts where its sound has reached (`end`) from the first frame
            // it lays: ranges before it that held no sound owe nothing.
            if !opened {
                laid = 0.0;
            }
            // **But the silence it leaves is kept where the file can keep
            // it**, as a hole inside a range is (see [`Gap`]): the picture
            // writer puts this range's frames at their own instants, after
            // the silence. Closed up, everything after it was early by the
            // silence -- a recorder's stretch whose sound breaks off a
            // second before the seam, kept across it: the rest of the file
            // 1.05 s early against the cut. Laid in front of the range's
            // first frame, in its shape (see `take_range`).
            let short = if opened { laid - written } else { 0.0 };
            // Not where the file closes its holes up: nothing would stand in
            // for the sound missing, and what follows it would be early.
            //
            // Nor where the crossing before has shown this clip's first
            // seconds: what they sound like was not cut away, and the drift
            // reaches back for it. The same in [`crate::cut`].
            let shown = match piece.ranges.first() {
                Some(own) if k == 0 && n > 0 && crossed[n - 1].is_some() => (range.0 - own.0).max(0.0),
                _ => 0.0,
            };
            let back = reaches_back(short, shown);
            let broke = broke_off && opened && recoder.is_none() && !gap.closes() && short > back;
            // The silence is as much shorter as the drift reaches back.
            let (drift, owed) = if broke {
                laid = written + back;
                (-back, short - back)
            } else {
                let drift = drift_from(written, &mut laid);
                (drift, if drift == 0.0 && short > 0.5 { short } else { 0.0 })
            };
            let ramp = fades_for(
                fades.get(at).copied().unwrap_or((0.0, 0.0)),
                track.sample_rate,
                at,
                ranges_in_all,
                win,
            );
            // Where the cut ends this range, for what follows it. Not where
            // the next clip comes in over this one: an overlapping crossing
            // lays it from its own length, not from where this range's last
            // picture ends (a dissolve after `--keep 33.3-39.99` put the
            // joined recording 41 ms late against the cut, 19 before). Nor
            // where the range shows no picture (see [`shows_nothing`]).
            let crosses = k + 1 == ranges.len() && n + 1 < pieces.len() && piece.after.kind.overlaps();
            // **Nor by its own pictures where they are written afresh at
            // another rate**: the cut counts such a range off in the master's
            // frames, the last one whole, and lays the next range after it.
            // Counted by the range, a 29.97 recording joined onto one of 25
            // was half a frame early after each of its ranges on average, and
            // 243 ms by the twelfth.
            //
            // From the bounds as the cut's plan settles them: on a
            // millisecond clock one sits up to three ahead of its picture,
            // and counted from there a range a whole number of the master's
            // frames long came to one more, 40 ms for every range after it.
            // But where a crossing opened it, as the crossing left it.
            let entered = k == 0 && n > 0 && crossed[n - 1].is_some();
            let on_frames = || {
                let mut plans = crate::plan::plan_on(piece.src, &[range], &opts.plan);
                plans.retain(|p| !p.segments.is_empty());
                let first = plans.first_mut()?;
                if entered {
                    first.t_in = range.0;
                }
                plans.iter().map(|p| crate::cut::afresh_secs(piece.src, shape.src, p.t_in, p.t_out)).sum::<Option<f64>>()
            };
            let ends = if let Some(secs) = on_stills(n, k) {
                range.0 + secs
            } else if crosses {
                range.1 + crossed[n].map_or(0.0, |c| c.1)
            } else if shows_nothing(piece.src, range) {
                range.1
            } else if afresh {
                // To the range's own end on a master whose pictures vary,
                // where the last picture written stops there.
                on_frames().map_or(range.1, |secs| range.0 + secs)
            } else if let Some(end) =
                faded[n].filter(|&end| k + 1 == ranges.len() && n + 1 < pieces.len() && end > range.0)
            {
                end
            } else {
                shown_to(piece.src, range.0, range.1)
            };
            // **A recording joined on, re-encoded, opens where the cut opens
            // it.** Laid end to end, its sound came after the samples the
            // ranges before it held, and the cut, which lays it where its
            // pictures begin (and pads or skips more than 20 ms to get
            // there), had it elsewhere: a .ts joined with a .mkv whose AAC
            // differs, after `--keep 33.3-39.99`, was 31 ms early.
            //
            // **And a re-encoded range after another, where the one before
            // came out short.** The re-encoder fills a hole between two
            // frames of a window and at its head, but not after its last
            // frame: frames before a range's end that will not decode (a
            // lost TS packet breaks a whole LATM frame) left the window
            // short, and the next range, laid on from there, and everything
            // after it, came out that much early (58 ms after `--keep
            // 8-17.3`, three AAC frames, in a .wav), where the cut, which
            // puts its re-encoder at every range's place, was right. Put
            // where the windows before end, as there: the window's own
            // length is the sample count, so an ordinary range is where it
            // was to the sample and nothing moves (the re-encoder acts only
            // past 20 ms). Asked of the re-encoder's place and not of what was
            // written, which lacks the fade-out still held back: every range
            // after a hole straddling a range's end was 157 ms early with
            // `--audio-fade 0.6`.
            //
            // **However long the sound is short.** Past half a second it was
            // closed up, the track taken for one that had run out: a range
            // ending inside a dropout of 1.5 s put the rest of a .wav 1.5 s
            // early, where the cut, a copied file and a recording joined on
            // all keep the silence. A track that has run out for good has no
            // packet after it, and nothing is laid.
            //
            // **Where the cut puts it** (`placed`): where a range ends inside
            // a picture the cut shows whole (a soft-pulldown picture of three
            // fields, `shown_to`), the cut lays the next range after that
            // picture, and laid at the window's end it was up to 49 ms early
            // (`--keep 3-8.69` of a soft-telecine MPEG-2). Anywhere else that
            // is the window's end to well under a millisecond.
            //
            // **And where no range has held any sound yet**: that is the
            // track starting late, and the silence before it is the file's
            // however long (`--keep 0-2 --keep 5-10` of a
            // recording whose sound starts at 3 s was 2 s early in a .wav).
            // Less what the cut has nothing of (a range in front of the first
            // entry point), from there on, and whether or not anything is
            // blank: such a range alone before the first with sound was laid
            // as silence.
            if recoder.as_ref().is_some_and(|re| re.laid_secs() <= 0.0) {
                placed = blank;
            }
            let at_out = (at > 0 && recoder.is_some()).then_some(placed);
            let had = recoder.as_ref().map_or(0.0, |re| re.laid_secs());
            let opens = cut_opens(piece.src, range);
            late_start.arm((!opened).then_some((blank, opens)));
            let (reached, first, holes, kept, lost, broke) = take_range(
                piece.src,
                &track,
                range,
                win,
                ramp,
                &patches,
                &mut prev,
                recoder.as_mut(),
                &mut octx,
                Clock { tb: out_tb, rate: out_rate, frame_secs: setup.frame_secs },
                written,
                range.0 + drift,
                joins_at_sync && (at > 0 || gap.closes()),
                at_out,
                mender.as_mut(),
                &mut gap,
                owed,
                adts_in,
                headed,
                &mut late_start,
            )?;
            closed += lost;
            written = reached;
            // Still so after a range with none of the track in it.
            broke_off = broke || (broke_off && first.is_none());
            // The silence kept is where the ranges before put this one. And
            // where a copied range has no sound to lay it in front of (one
            // wholly inside a dropout, the range before it ending in the
            // same), it is still owed to the next that has: forgotten, that
            // one and all after it were early by the range before's.
            if kept || (first.is_none() && recoder.is_none()) {
                laid += owed;
            }
            if std::env::var("SMARTCUT_DEBUG").is_ok() {
                crate::say!(
                    "  sound range {:.4}-{:.4} laid={:.4} written={:.4} drift={:+.4} holes={:.4}",
                    range.0,
                    range.1,
                    laid,
                    written,
                    drift,
                    holes
                );
            }
            // Not only the first: a range whose own head has no sound (a hole
            // in the track mid-recording, a reel or a recorder stretch whose
            // sound starts after its pictures) is laid short by the hole as
            // well. The picture writer puts that range's frames at their own
            // instants and leaves out, as clashing, what the next range then
            // opens early on; laid end to end here it would be written -- a
            // fifth of a second of the sound the cut took away, in front of
            // the next range.
            //
            // **The track's very first frame is counted where it falls,
            // however near.** The picture writer puts it at its own instant
            // -- 8.7 ms after the first picture on an off-air recording --
            // and sums where its sound has reached (`end`) from there, so
            // the drift every later range opens against carries that
            // lateness. Taken here as the rounding of the opening rule, the
            // two counts differed by it from the second range on, and where
            // that crossed the middle of a frame a range opened on another
            // frame than the cut's: the third of five ranges a frame early on
            // a terrestrial recording. Counted alike (early as well as late:
            // a frame this file opens on up to half a frame before its
            // start, where the cut, which opens on none before its first
            // range, takes the next one, leaves the two at the same place
            // after it), every range opens on the cut's frame.
            if let Some((t, dur, before)) = first {
                laid += if opened {
                    head_owed(range.0 + drift, t, dur, before)
                } else if late_start.kept {
                    // The silence before it is in the file: counted on the
                    // cut's own time, as a range after another is.
                    blank - (opens.unwrap_or(range.0) - range.0)
                } else if joins_at_sync
                    && gap.closes()
                    && before.is_some()
                    && (t - (range.0 + drift)).abs() <= HALF_A_SYNC
                {
                    // Opened on the nearest sync (`by_sync` in [`take_range`]),
                    // with nothing in the file to say where: a drift, which the
                    // next range takes back.
                    0.0
                } else {
                    -(t - (range.0 + drift))
                };
                opened = true;
            }
            // And a hole further into the range that this file could not
            // keep (see [`Gap`]), for the same reason: the picture writer
            // leaves it as silence and the frames after it at their own
            // instants, so the next range's early frames clash and are left
            // out there. Counted as drift here, the next range opened that
            // much early on the sound the cut took away -- and, where a
            // recorder stretch's sound breaks off a moment before the seam
            // and resumes, on the stretch at the seam that no cut writes
            // (0.28 and 0.44 s on a BD-RE title kept across two). A hole the
            // file keeps is in `written` already, and is not counted again.
            if !opened && recoder.as_ref().is_none_or(|re| re.laid_secs() <= 0.0) {
                blank += opens.map_or(0.0, |from| (ends - from).max(0.0));
            }
            laid -= holes;
            // A range the cut has nothing of (in front of the recording's
            // first entry point) and with no sound in it either takes no
            // time: counted, a recording joined on that starts in the middle
            // of a GOP, its sound later still, had it laid as silence.
            let sounded = first.is_some() || recoder.as_ref().is_some_and(|re| re.laid_secs() > had);
            if opens.is_some() || sounded {
                laid += ends - range.0;
                placed += ends - range.0;
            }
            ranges_done += 1;
            say(ranges_done);
        }
    }

    if let Some(m) = mender.as_mut() {
        let clock = Clock { tb: out_tb, rate: out_rate, frame_secs: setup.frame_secs };
        write_mended(&mut octx, m.close(), clock)?;
        let named = crate::track_name(pieces[master].src.on_a_ts, setup.info.pid, setup.info.stream_index);
        crate::audio::mender_notes(m, &named, setup.info.channels);
    }
    if let Some(re) = recoder.as_mut() {
        let mut out = Vec::new();
        re.finish(&mut out)?;
        let clock = Clock { tb: out_tb, rate: out_rate, frame_secs: setup.frame_secs };
        for (packet, pts) in out {
            written = write_encoded(&mut octx, packet, pts, clock)?.max(written);
        }
    }
    if let Some(last) = LAST_PAGE.with(|page| page.borrow_mut().as_mut().and_then(VorbisEnd::last)) {
        last.write_interleaved(&mut octx)?;
    }
    if let Some(last) = MP3_SEAMS.with(|seams| seams.borrow_mut().take().and_then(|mut s| s.last())) {
        last.write_interleaved(&mut octx)?;
    }
    // AIFF counts its chunk sizes in 32 bits as RIFF does, and has no RF64 to
    // fall back on: past four gigabytes libavformat writes the sizes wrapped
    // and says nothing, and what is left is a file every reader takes to be a
    // few hundred megabytes long. Refused rather than written that way.
    if octx.format().name() == "aiff" {
        const SEEK_CUR: std::os::raw::c_int = 1;
        let size = unsafe { ff::ffi::avio_seek((*octx.as_ptr()).pb, 0, SEEK_CUR) };
        if size > i64::from(u32::MAX) {
            return Err(anyhow!(
                "{output} would be over 4 GB, which an AIFF file cannot state. Name it .wav \
                 (written as RF64 where it needs to be) or .caf instead"
            ));
        }
    }
    crate::cut::write_trailer(&mut octx)?;
    drop(octx);
    // See the same step in `crate::cut`.
    // The sound is all written by now, and a pass over its arrival times that
    // fails part way leaves every packet as it was: a note, not a failure
    // that removes the file.
    if crate::m2ts::standalone(output, opts.disc_clip) {
        crate::m2ts::restamp_or_say(output, opts.notes.as_deref());
    }
    // **Holes closed up, said.** Copied Opus or Vorbis into an `.ogg` /
    // `.opus` (whose granules count samples and cannot carry a gap), or a
    // codec with no silence of its own into a file with no clock: a track
    // with lost packets came out with the sound after every hole early by
    // the holes before it (0.7 s over 22 s of a web recording missing one
    // packet in 31), and the run said nothing, where a .mka or a re-encode
    // of the same ranges kept the length. The file is as it was; the run
    // says so. Not the silence a range ends on, its track having run out (see
    // `owed` above), nor holes that come to less than 15 ms over the file: a
    // frame of the pictures is longer, and a clean track's stamps can wander
    // that much (see `behind_by` in [`take_range`]).
    if closed >= 0.015 {
        let line = format!(
            "note: {output} cannot keep the gaps in the sound, so \
             {closed:.3}s of gaps inside the ranges were closed up and the sound after each runs \
             that much early. Written as .mka, or with the sound re-encoded, the file keeps them."
        );
        crate::say!("{line}");
        if let Some(Ok(mut notes)) = opts.notes.as_deref().map(|n| n.lock()) {
            notes.push(line);
        }
    }
    // **The time before the first sound, where no silence could be laid in
    // it.** See [`LateStart`].
    if let Some(line) = late_start.said(output) {
        crate::say!("{line}");
        if let Some(Ok(mut notes)) = opts.notes.as_deref().map(|n| n.lock()) {
            notes.push(line);
        }
    }
    // Damaged frames left out of a file with no clock (see `whole_adts`), for
    // the window, in the words `--audio-es` says it in: one line each for
    // the run, however many frames. The run's log has them one by one.
    if let (Gap::Silent { left: (filled, bare), .. }, Some(Ok(mut notes))) =
        (&gap, opts.notes.as_deref().map(|n| n.lock()))
    {
        if *filled > 0 {
            notes.push(format!(
                "note: {filled} damaged frame(s) of the cut's sound were left out of {output}; \
                 silence is in their place."
            ));
        }
        if *bare > 0 {
            notes.push(format!("note: {bare} damaged frame(s) of the cut's sound were left out of {output}."));
        }
    }
    // **Nothing of the track in any range** -- a recording whose sound
    // begins after the ranges kept: the file was written with no frame in it
    // and said "wrote" as any other (an `.aac` of no bytes at all).
    if !opened && written <= 0.0 {
        let line = format!("note: there is no sound in the ranges kept; {output} holds none");
        crate::say!("{line}");
        // And to the window, which otherwise said 完了 beside an empty file:
        // the notes it shows after a run (see `CutOptions::notes`).
        if let Some(Ok(mut notes)) = opts.notes.as_deref().map(|n| n.lock()) {
            notes.push(line);
        }
    }
    say(ranges_in_all);
    Ok(())
}

/// Where a range of a recording whose pictures vary ends in the cut: at `b`,
/// or with the frame of the picture `on` screen there where that is later,
/// and never past the `next` one. Instants of the pictures, not bounds ahead
/// of them: a picture that starts on the planned end is not in the range, and
/// one half a millisecond in front of it is, by the cutter's own slack.
fn last_shown_to(on: Option<f64>, b: f64, planned: f64, fd: f64, next: Option<f64>) -> f64 {
    let shown = on.filter(|&p| p < planned - fd * 1e-3).map_or(b, |p| b.max(p + fd));
    shown.min(next.unwrap_or(f64::INFINITY).max(b))
}

/// Where the cut with pictures lays a range's sound from and to: where the
/// range's pictures start and end. A range asked for between two pictures
/// opens on the picture after its start, and the cut starts its sound there
/// ([`crate::cut::sound_span`]); so does a range whose start is within half
/// a picture of an entry point, which the cut copies from that point. Read
/// off the plan the cut makes of the range, and moved only between pictures
/// of the recording's own: a bound on a picture (what the editor sends) and
/// a range from the head of the recording are kept as they are (the head is
/// [`primed_from`]'s).
///
/// Planned as the cut plans it ([`crate::plan::plan_on`], with the cut's own
/// options), which first settles a bound within two ticks of a picture on a
/// coarse clock as that picture's. Planned from the bound as given, an
/// editor's bound on a 29.97 Matroska whose head is not on a millisecond --
/// up to one past the picture's stored time -- read as one between two
/// pictures, and every range of the sound-only file opened a picture after
/// the cut's: 35 ms of sound lost at each head, 70 ms behind the cut by the
/// third range.
fn on_its_pictures(
    src: &Source,
    range: (f64, f64),
    afresh: bool,
    opts: &crate::plan::PlanOptions,
) -> (f64, f64) {
    let (a, b) = range;
    // **One plan per stretch where the range runs across a seam**
    // ([`crate::plan::plan_on`] splits it there: a recorder's, or one of
    // recordings joined end to end): its start is the first stretch's and
    // its end the last's. The last alone answered for the start as well.
    let mut plans = crate::plan::plan_on(src, &[range], opts);
    plans.retain(|p| !p.segments.is_empty());
    let (Some(head), Some(tail)) = (plans.first(), plans.last()) else {
        return range;
    };
    let (from, _) = crate::cut::sound_span(src, head, afresh);
    let (_, to) = crate::cut::sound_span(src, tail, afresh);
    let in_cut = (from, to);
    let slack = crate::cut::on_a_picture_slack(&src.video);
    let least = src.video.least_gap();
    let moved = |was: f64, now: f64| {
        let by = (now - was).abs();
        by > slack && by < least
    };
    // **Or a start moved on to the picture after it, however far that is.**
    // The cut starts a range there where the picture on screen at its start
    // is no longer than a held one ([`crate::cut::sound_span`]): a 2:3
    // pulldown's picture of three fields, the next one 46 ms after a start
    // of 95.0 on a 29.97 broadcast, past the closest two pictures come.
    // Taken from 95.0, that range's sound was 51 ms early against the cut.
    let onto_the_next = |was: f64, now: f64| {
        now > was + slack
            && crate::plan::picture_after(src, was, slack).is_some_and(|p| (p - now).abs() <= slack)
    };
    let first = src.points.first().map_or(0.0, |p| p.time);
    let from = if a > first + slack && (moved(a, from) || onto_the_next(a, from)) { from } else { a };
    // **Not the end on a recording whose pictures vary**: the cut holds its
    // last picture to the range's own end there, and lays the next range
    // from it. Taken to the next picture, every range came out up to one
    // too long, six of them 0.12 s and thirteen 0.38 s.
    //
    // **Nor to the next picture where such a recording states its real rate**
    // (a browser's .webm, a screen's with pictures dropped): there the cut
    // shows the last picture for its coded frame, or up to `b` where that is
    // later (`held_to_the_end` in [`crate::cut`]). Thirteen ranges each ending
    // inside a held picture were 0.3 s longer than the cut's.
    let fd = src.video.frame_duration();
    let seam = src.joins.iter().any(|s| s.ends.min(s.time) - 2.25 * fd < b && b < s.time + 2.0 * fd);
    // **On a clock of whole pictures (an .avi's), both on the pictures they
    // are nearest.** A bound counts as a picture's within `slack`, 12 ms at
    // 25p there, and was kept as typed, or as the plan's bound two ticks
    // ahead of the picture, beside an end moved to a picture's own instant:
    // every range typed in seconds came out up to that much too short or too
    // long, and it added up, twenty of them 47 ms off the cut and a dozen of
    // one with a picture dropped 104 ms. An end typed 11 ms into a picture,
    // which the plan leaves out, had that picture's whole length counted here.
    // The bounds the editor sends are all ahead by the same, and stay as they
    // are.
    let coarse = 3.0 * src.video.time_base >= fd && !afresh && !seam && !crate::cut::comes_as_stills(&src.video);
    let on = |t: f64| crate::plan::picture_after(src, t - slack, 0.0).filter(|p| (p - t).abs() <= slack);
    let sent = |t: f64| on(t).is_some_and(|p| (p - t).abs() < 1e-6);
    let head = a <= first + slack;
    let typed = coarse && !((head || sent(a)) && sent(b));
    let settled = |from: f64, to: f64| {
        if !typed {
            return (from, to);
        }
        let own = |t: f64, asked: f64, cut: f64| {
            let t = if (cut - asked).abs() <= slack { cut } else { t };
            on(t).map_or(t, |p| p + fd / 6.0)
        };
        let (from, to) = (if head { from } else { own(from, a, in_cut.0) }, own(to, b, in_cut.1));
        if to > from { (from, to) } else { range }
    };
    if src.video.variable_rate && !afresh && !seam && to >= b && !crate::cut::comes_as_stills(&src.video) {
        // The two answer with a bound, two ticks ahead of the picture on a
        // coarse clock, as [`crate::cut::sound_span`] has it.
        let tick = src.video.time_base.min(fd / 12.0);
        let ahead = if tick > fd * 0.01 { 2.0 * tick } else { 0.0 };
        let shown = (!crate::cut::coded_length_unbounded(&src.video))
            .then(|| crate::plan::picture_on_screen(src, b))
            .flatten()
            .map(|s| s + ahead);
        let next = crate::plan::picture_after(src, b, slack).map(|p| p + ahead);
        return settled(from, last_shown_to(shown, b, tail.t_out, fd, next));
    }
    let to = if moved(b, to) && to > from && !crate::cut::coded_length_unbounded(&src.video) { to } else { b };
    settled(from, to)
}

/// Where the cut with pictures puts the next range after one from `a` that
/// ends at `b`: `b`, unless `b` falls inside the recording's last picture,
/// which the cut shows whole.
///
/// **Or past its last picture, where the sound runs on: whole fields from
/// the range's first picture**, as the cut counts its pictures off
/// (`held_to_the_end` there). Counted to `b`, whole clips whose sound runs a
/// few milliseconds past their pictures, joined on end to end, went out by up
/// to a quarter of a frame each and all the same way: the twentieth of
/// twenty 25p clips 0.13 to 0.19 s off the cut.
///
/// (Not where a fade leaves the range, whose last stretch is whole frames:
/// see [`crate::cut::faded_ends`].)
///
/// **The cut lays what follows where its pictures end** (`target_start` in
/// [`crate::cut`]), and a range ending part of the way into the last
/// picture still writes that picture for its whole length. [`sound_span`]
/// moves such an end onto the next picture, and the last one has none
/// after it. Counted to `b`, a join after `--keep 33.3-40` of a 40 s .mkv
/// whose last picture ends at 40.021 laid the recording joined on 21 ms (an
/// AAC frame) ahead of where the cut has it, from the join to the end.
///
/// [`sound_span`]: crate::cut::sound_span
fn shown_to(src: &Source, a: f64, b: f64) -> f64 {
    let fd = src.video.frame_duration();
    if !(fd.is_finite() && fd > 0.0 && b.is_finite()) {
        return b;
    }
    let on_fields = || {
        let first = src.points.first().map_or(a, |p| p.time.max(a));
        let end = first + ((b - first) / (fd / 2.0)).round() * (fd / 2.0);
        if src.video.variable_rate || end <= first || (end - b).abs() < 1e-6 { b } else { end }
    };
    if b >= src.duration {
        // **Pictures past the stated length**: an `ffmpeg -c copy -t` file
        // ends on a P picture whose B pictures were left behind, and its
        // length counts pictures, not where the last one is shown. The cut
        // writes that picture and lays what follows after it; laid from the
        // length, a recording joined on was 69 ms early against the cut.
        let mut last = None;
        if !src.video.variable_rate && !crate::cut::comes_as_stills(&src.video) {
            let slack = crate::cut::on_a_picture_slack(&src.video);
            while let Some(p) = crate::plan::picture_after(src, last.unwrap_or(b), slack) {
                last = Some(p);
            }
        }
        return last.map_or_else(on_fields, |p| p + fd);
    }
    // Not on a recording whose pictures vary: there the cut holds the last
    // picture to the range's end, not for an average frame past its start
    // (a phone-style mp4 cut `--keep 15-19.97` and joined on was laid 21 ms
    // late against the cut, which was exact before).
    // **Nor on a recording of stills**, whose last picture the cut ends
    // where the range does ([`crate::cut::comes_as_stills`]): a 0.1 fps
    // recording cut in two ranges laid the second one 5 s late.
    if src.video.variable_rate || crate::cut::comes_as_stills(&src.video) {
        return b;
    }
    let slack = crate::cut::on_a_picture_slack(&src.video);
    // Nor at a recorder's seam, which the cut's own end rule leaves alone
    // (`near_a_seam` in [`sound_span`]): the next picture there is the next
    // stretch's. From where the stretch before it stops (`ends`), which can
    // be most of a second ahead of `time`: a recorder's last picture there
    // is often a field on its own, which the cut ends after its own half
    // frame, and counted a whole frame from its start the range after it
    // was laid an AAC frame late against the cut (a BD-RE title `--keep
    // 1980-1988.41`, 18 ms ahead of its seam's `ends`, 0.8 s ahead of the
    // next stretch).
    if src.joins.iter().any(|s| s.ends.min(s.time) - 2.25 * fd < b && b < s.time + 2.0 * fd) {
        return b;
    }
    // Told by the pictures, not by the duration: a recording whose sound
    // runs on past its pictures (half a second of it after the last) is
    // longer than they are, and a range ending inside the last picture was
    // still laid to its own end, 10-20 ms off the cut after a join.
    let on = crate::plan::picture_on_screen(src, b).filter(|&s| s < b - slack);
    match (on, crate::plan::picture_after(src, b, slack)) {
        // **Inside a picture longer than any two come**, which
        // `on_its_pictures` leaves alone: the cut writes that picture for its
        // own length, past `b` (a 2:3 pulldown's picture of three fields, 50
        // ms of a 29.97 broadcast), and lays what follows there. Laid from
        // `b`, the next range of `--keep 84-95 --keep 100-120` -- 95.0 four
        // milliseconds into such a picture -- was 54 ms early against the
        // cut. Its own length is the next picture's start, up to three fields
        // where fields are repeated and a frame elsewhere; past that (a hole
        // in the pictures) the cut holds it to `b`, as here.
        (Some(s), Some(p)) => {
            let coded = if src.video.pulldown { 1.5 * fd } else { fd };
            b.max(p.min(s + coded))
        }
        // Anywhere else the next picture's start is the end, and
        // `on_its_pictures` has that already.
        (None, Some(_)) => b,
        // The last picture, which the cut shows whole.
        (Some(s), None) if s + fd > b + slack => (s + fd).min(src.duration),
        (_, None) => on_fields(),
    }
}

/// Whether no picture starts in a range: one lying wholly inside a picture
/// (`--keep 9.7-9.71`), for which the cut with pictures writes nothing.
/// Counted to that picture's end by [`shown_to`], it put every range after it
/// up to a picture late.
fn shows_nothing(src: &Source, range: (f64, f64)) -> bool {
    let slack = crate::cut::on_a_picture_slack(&src.video);
    let (a, b) = range;
    // A picture is shown for three fields at the most: nothing longer is
    // looked into.
    b - a < 1.6 * src.video.frame_duration()
        && crate::plan::picture_on_screen(src, a).is_some_and(|s| s < a - slack)
        && crate::plan::picture_after(src, a, slack).is_none_or(|p| p >= b - slack)
}

/// How much later than its range's start the cut with pictures starts the
/// sound of a recording joined on, where that range runs from before the
/// recording's first entry point: from there to its first picture. Nought
/// for any other range.
///
/// The cut starts that recording on its first picture, and laid in here the
/// sound it sends ahead of that picture went in at the join, on the end of
/// the recording before: 0.89 s of a satellite recording's lead, and a
/// join's fade-in spent on it so that the programme came in at full level.
/// (The first recording's head range is [`primed_from`]'s, which starts it
/// on the first picture as well.)
fn joined_lead(src: &Source, range: (f64, f64), afresh: bool, opts: &crate::plan::PlanOptions) -> f64 {
    let (a, b) = range;
    let slack = crate::cut::on_a_picture_slack(&src.video);
    let first = src.points.first().map_or(0.0, |p| p.time);
    if a > first + slack {
        return 0.0;
    }
    // The first stretch's plan, where the range runs across a seam and
    // [`crate::plan::plan_on`] plans it as several: the recording starts on
    // the first picture of the first. Taken from the last, a recording joined
    // on whose range ran across a seam of its own (recordings joined end to
    // end, a recorder BD-RE clip) lost everything before its last stretch:
    // 6 s of a sound-only join's 14 where the cut with pictures had them.
    let Some(plan) = crate::plan::plan_on(src, &[range], opts).into_iter().next() else {
        return 0.0;
    };
    if plan.segments.is_empty() {
        return 0.0;
    }
    let (from, _) = crate::cut::sound_span(src, &plan, afresh);
    if from > a + slack && from < b {
        from - a
    } else {
        0.0
    }
}

/// Where a range read from the head of a recording starts: where the cut
/// with pictures starts its sound, on the recording's first picture.
///
/// **The sound a recording sends ahead of its first picture.** A broadcast
/// sends half a second to a second of it, a recorder's BD-RE title a quarter
/// of a second and more, stamped after the recording's zero like all of it.
/// The cut with pictures starts a range that opens before the first picture
/// on that picture, and its sound with it ([`crate::cut::sound_span`]); read
/// from the range's own start, this writer kept that lead, and the whole of
/// a sound-only file of such a range ran that much late against the cut's
/// sound -- every range of it, 0.95 s on a terrestrial recording `--keep 0-10
/// --keep 60-70`, 0.26 s on a BD-RE title and 1.25 s on the same clip read
/// on its own. Started where the cut starts it, the ranges line up with the
/// cut's as every other range does. (Kept until 0.9.16, as the recording's
/// own; the cut never kept it.)
///
/// **An encoder's priming.** An `ffmpeg`-made .mkv stamps its AAC's first
/// frame -- the encoder's priming, 1024 samples of it -- at -0.021 s, ahead
/// of a first picture at 0 (a remux of an .mp4 shifts both, and the frame is
/// at 0 with the first picture a frame after it). The cut with pictures
/// starts the range on that picture and claims the frame nearest it
/// ([`crate::cut`]'s `take_audio`), so the priming frame is not in its
/// sound; read from the range's own start, this writer opened on it, and the
/// whole of a sound-only file of such a recording ran one frame (21 ms) late
/// against the cut's sound (282 frames for 281 in six seconds). Started
/// where the cut starts, it claims the same first frame, copied or
/// re-encoded, and lays its ranges against the same start.
///
/// **Less than half a frame ahead, the range is left as it is**: the frame
/// the track opens on is the one nearest the cut's start, which this file
/// opens on either way, and a re-encoded head keeps the few milliseconds it
/// always had (an .mp4 whose sound opens 8 ms before its pictures). A track
/// that opens after the cut's start starts on it too (see [`cut_start`]). Where
/// libavformat states no frame size for the track, the length is read from
/// its first frame (see [`first_length`]).
///
/// Not the cut's other rule at the head, that its first range opens on no
/// frame before its start (`min_start`): an AC-3 or Opus priming frame mostly
/// after the start is left out there and the cut's sound opens a frame in,
/// on a gap the container keeps. This file is laid from its first frame with
/// no gap to keep, so the same frame left out here would put the sound a
/// frame early; kept, it is within half a frame, as every range is.
///
/// Where the cut starts it is read off the cut's own plan of the range, its
/// first stretch where the range runs across a seam, as [`joined_lead`]
/// reads it; the first entry point where there is no plan. A range with no
/// picture in it, and a recording with no pictures at all, keep their start.
fn primed_from(
    src: &Source,
    track: &AudioInfo,
    range: (f64, f64),
    afresh: bool,
    opts: &crate::plan::PlanOptions,
    reencoded: bool,
) -> Result<f64> {
    let Some(first) = src.points.first().map(|p| p.time) else {
        return Ok(range.0);
    };
    if first <= range.0 {
        return Ok(range.0);
    }
    let mut plans = crate::plan::plan_on(src, &[range], opts);
    plans.retain(|p| !p.segments.is_empty());
    let planned = plans.first().map(|p| crate::cut::sound_span(src, p, afresh).0).filter(|t| t.is_finite());
    let cut_from = planned.unwrap_or(first).max(range.0);
    if cut_from <= range.0 || cut_from >= range.1 {
        return Ok(range.0);
    }
    let ictx = crate::input::demux(&src.input.url)?;
    let Some(stream) = ictx.stream(track.stream_index) else {
        return Ok(range.0);
    };
    let at = stream.start_time();
    if at == ff::ffi::AV_NOPTS_VALUE {
        return Ok(range.0);
    }
    // SAFETY: the stream and its parameters belong to a context still open.
    let (size, wraps) = unsafe { ((*stream.parameters().as_ptr()).frame_size, (*stream.as_ptr()).pts_wrap_bits < 63) };
    let frame = if size > 0 && track.sample_rate > 0 {
        f64::from(size) / f64::from(track.sample_rate)
    } else {
        first_length(ictx, track)
    };
    // Re-encoded, the range is cut to the sample and opens on no frame:
    // what is left of a lead is held to half an ordinary frame, not to half
    // of FLAC's 96 ms.
    let frame = match reencoded {
        true if frame > 0.0 => frame.min(LONGEST_USUAL_FRAME),
        true => LONGEST_USUAL_FRAME,
        false => frame,
    };
    // A 33-bit clock (a transport or program stream) is stamped before its
    // zero only where it wraps: a broadcast recorded in the last minute
    // before its clock turns over has every frame up to the turn stamped
    // negative by libavformat. That is not priming, and is not left out as
    // priming up to the zero; the sound ahead of the first picture is left
    // out up to the picture, as in any other recording.
    let raw = at as f64 * track.time_base;
    Ok(cut_start(range.0, cut_from, src.start_time, raw, frame, !wraps))
}

/// How long the first frame of a track lasts, read from the head of the
/// recording just opened: for a track libavformat states no frame size for
/// (AC-3, DTS, linear PCM, FLAC, Vorbis, Opus). Nought where none of its
/// first frames says.
///
/// Without it such a track was held to [`HALF_A_VARIED_FRAME`], and one that
/// opens less than that ahead of the first picture kept its lead: a
/// sound-only file of AC-3 sent 39 ms ahead ran 39 ms late against the cut
/// from end to end, where AAC sent as far ahead lined up.
///
/// Not of TrueHD and MLP, whose frames last under a millisecond and decode
/// only from a sync up to 0.1 s apart: started a few milliseconds in, the
/// file would lose its head up to the next one.
fn first_length(mut ictx: crate::input::Demux, track: &AudioInfo) -> f64 {
    let mut lengths = Lengths::new(ictx.stream(track.stream_index).map(|s| s.parameters()));
    let id = lengths.par.as_ref().map(|p| p.id());
    if matches!(id, Some(ff::codec::Id::TRUEHD | ff::codec::Id::MLP)) {
        return 0.0;
    }
    crate::input::keep_only(&mut ictx, &[track.stream_index]);
    let frames = ictx.read_packets();
    frames
        .filter(|(stream, _)| stream.index() == track.stream_index)
        .take(4)
        .map(|(_, p)| lengths.own(&p).unwrap_or(p.duration().max(0) as f64 * track.time_base))
        .find(|&secs| secs > 0.0)
        .unwrap_or(0.0)
}

/// The longest of the ordinary frames, in seconds: MP3's 1152 samples at
/// 44.1 kHz, and a little over. See [`primed_from`].
const LONGEST_USUAL_FRAME: f64 = 0.027;

/// What stands for half a frame where a track's frames say no length at all:
/// half the longest Opus frame, which is 120 ms. See [`primed_from`].
const HALF_A_VARIED_FRAME: f64 = 0.06;

/// The arithmetic of [`primed_from`]: `from` is the range's own start,
/// `cut_from` the cut's, `start_time` the recording's, `raw` where the track's
/// first frame is stamped (on the recording's own clock, before `start_time`
/// is taken off), `frame` how long one frame lasts (0 where none says) and
/// `primes` whether a stamp before the zero can be priming at all (not on a
/// 33-bit clock, where it is the clock wrapping).
fn cut_start(from: f64, cut_from: f64, start_time: f64, raw: f64, frame: f64, primes: bool) -> f64 {
    // Stamped before the recording's zero: an encoder's priming, left out up
    // to the zero (or the cut's start, where that comes first).
    let mut from = from;
    if primes && raw < 0.0 {
        from = from.max(cut_from.min(-start_time));
    }
    // And where what is left opens half a frame or more ahead of the cut's
    // start -- a frame the cut leaves out, or the sound a recording sends
    // ahead of its pictures -- from the cut's start.
    let opens = (raw - start_time).max(from);
    let ahead = cut_from - opens;
    let half = if frame > 0.0 { frame / 2.0 } else { HALF_A_VARIED_FRAME };
    // Or the track opens after it: there is no sound between the two, and the
    // silence a late start is given counts from where the cut starts. A
    // recording beginning in the middle of a long GOP had the seconds before
    // its first entry point laid as silence as well.
    if ahead >= half || ahead < 0.0 {
        from = cut_from;
    }
    from
}

/// Where the cut with pictures opens a range of a recording: its start, or
/// the first entry point where that comes later. `None` where the range is
/// wholly in front of it, and the cut has nothing of it.
fn cut_opens(src: &Source, range: (f64, f64)) -> Option<f64> {
    match src.points.first() {
        Some(p) if p.time >= range.1 => None,
        Some(p) => Some(range.0.max(p.time)),
        None => Some(range.0),
    }
}

/// How far the sound written (`written`) has drifted from where the ranges
/// before put the next one (`laid`), which is what the next range opens
/// against. Where it is more than half a second behind, the track had a hole
/// rather than a drift, and the count starts over from where the sound is.
/// The rule `pick_from` has in [`crate::cut`].
///
/// Where the sound of the range before broke off (see [`breaks_off`]) it is
/// not asked, however little is missing: see [`reaches_back`].
fn drift_from(written: f64, laid: &mut f64) -> f64 {
    let drift = written - *laid;
    if drift < -0.5 {
        *laid = written;
        return 0.0;
    }
    drift
}

/// How much of the sound missing in front of a range (`lack`), where the
/// range before broke off (see [`breaks_off`]), the range may open early to
/// fill: what a dissolve or a wipe has shown of it already (`shown`, nought
/// anywhere else), whose sound nobody cut away. The rest is silence.
///
/// All of the lack or none of it, a crossing of 0.2 s after sound that ends
/// 0.3 s early had no sound for the whole 0.3. Past half a second the track
/// ran out, as everywhere, and nothing is filled.
pub(crate) fn reaches_back(lack: f64, shown: f64) -> f64 {
    if lack > 0.5 { 0.0 } else { shown.min(lack).max(0.0) }
}

/// Whether a range's sound broke off before the range's end: its last frame
/// ended at `reached` (the range's start where it has none), more than a
/// frame (`dur`) in front of `end`.
///
/// **Whether or not the track goes on.** Asked only where a frame of it came
/// past the end, it missed a dropout of more than five seconds (the read is
/// over before the sound is back) and a clip whose sound stops before its
/// pictures: the next range, or the recording joined on, opened up to 0.47 s
/// early on sound the cut had taken away.
///
/// **A dropout is not a drift.** Ordinary frames run on to the range's end
/// and over it, and what the ranges come to in whole frames is taken back by
/// the next one opening early or late. Less than half a second of sound lost
/// at a range's end was taken for that as well: the next range opened that
/// much early, and up to 0.45 s of what the cut had taken away was heard at
/// the end of the range before.
///
/// Never less than 20 ms: frames shorter than that (TrueHD, a short block of
/// Vorbis) wander by more than one of them on a millisecond clock.
pub(crate) fn breaks_off(reached: f64, end: f64, dur: f64) -> bool {
    end - reached > dur.max(0.02) + 1e-3
}

/// Whether a file of the muxer `name` keeps a time for every frame.
pub(crate) fn keeps_times(name: &str) -> bool {
    name.split(',').any(|n| MP4S.contains(&n) || TIMED.contains(&n))
}

/// What a range is owed before its own length is counted (added to `laid`):
/// nothing, unless its sound starts later than the range does -- a file
/// whose sound begins a few tenths of a second after its pictures, kept from
/// the head, or a hole in the track at a range's head further on. The audio
/// file has no silence to put there, so the first frame goes where the sound
/// has reached; counted as owed, the next range read that lateness of the
/// sound the cut took away and laid it in front of its own start. The picture
/// writer places that frame at its own instant and leaves out what would
/// land on it, so it writes none of that sound either.
///
/// A frame opening up to half its length late is the ordinary rounding of
/// the opening rule and stays counted as such, and so is one the frame
/// before it runs on into (`before`, where that frame ended): frames of
/// Vorbis or Opus differ in length, and after a long one a short one can
/// open more than half its own length after the start with nothing missing.
///
/// `start` is the instant the range's first frame was chosen against.
///
/// Not asked about the track's very first frame, which is counted where it
/// falls, as the picture writer counts it (see `run`).
fn head_owed(start: f64, opened_at: f64, dur: f64, before: Option<f64>) -> f64 {
    let late = opened_at - start;
    let runs_on = before.is_some_and(|end| end >= opened_at - 2e-3);
    if late > dur / 2.0 + 1e-3 && !runs_on {
        -late
    } else {
        0.0
    }
}

/// How the output keeps time.
#[derive(Clone, Copy)]
struct Clock {
    /// The container's time base, which is its own business: MP4 happens to
    /// count in samples and MPEG-TS insists on 90 kHz.
    tb: f64,
    /// The rate a re-encoded packet's own timestamps count in.
    rate: f64,
    /// What one of the recording's frames is worth, for a track whose
    /// packets do not say. See `assumed_frame` in [`crate::cut`].
    frame_secs: Option<f64>,
}

/// Whether a read from the head of a recording just opened has to seek
/// there all the same rather than read on from the open.
///
/// **Only where the open has already lost something.** A Matroska file with a
/// WebVTT stream: the open's look ahead reads with every stream switched on,
/// and a WebVTT block libavformat cannot parse -- a video site's, see
/// [`crate::input::keep_only`] -- makes it drop the rest of the cluster the
/// block is in, sound and pictures alike: read from the open, a cut of such a
/// file from its head lost its first two seconds (527 pictures of 584 in
/// `tests/run_demux_tests.sh`, 826 of 915 frames of sound). Sought, the read
/// starts again with the subtitles switched off, and nothing is lost.
///
/// But the seek costs something too, so it is not made on every such file.
/// It flushes what libavformat knows of the timestamps, and a key picture's
/// open-GOP leading pictures in front of 0 -- which Matroska cannot state, so
/// libavformat works them out -- come back from it worked out wrong, behind
/// the key picture instead of before it: a remuxed recording with a WebVTT
/// track lost a picture from its head (143 of 144, 10 dB). So the open's
/// packets are checked against the sought read's, see [`open_lost`], and the
/// seek is made only where the open is missing some of them. Every other
/// recording is read on from the open, without looking.
///
/// The one rule for both writers: `seek_to` in [`crate::cut`] asks it as well,
/// and the two disagreeing put a different first frame at the head of the
/// sound-only file than at the head of the cut's.
pub(crate) fn sought_at_head(ictx: &ff::format::context::Input, url: &str) -> bool {
    // A check that cannot be made seeks, as every such file did before.
    // Asked once per file: [`crate::input::demux`] asks it as well, for the
    // clock.
    matroska_with_webvtt(ictx) && crate::input::lost_at_open(url).unwrap_or(true)
}

/// A Matroska file with a WebVTT stream: the files whose open can lose part
/// of their head. See [`sought_at_head`].
pub(crate) fn matroska_with_webvtt(ictx: &ff::format::context::Input) -> bool {
    let matroska = ictx.format().name().split(',').any(|n| n.trim() == "matroska");
    matroska
        && ictx.streams().any(|s| {
            let par = s.parameters();
            par.medium() == ff::media::Type::Subtitle && par.id() == ff::codec::Id::WEBVTT
        })
}

/// Make a recording just opened ready to read the sound track `track` from
/// its head: sought as the cut seeks it ([`sought_at_head`]), and from the
/// cluster where the sound starts where that is ahead of the first key
/// picture's and would be lost otherwise ([`seek_to_sound_head`]). Every
/// recording that is not a Matroska file with a WebVTT stream is left as it
/// was opened. Returns whether it was sought.
pub(crate) fn sound_from_head(
    ictx: &mut crate::input::Demux,
    url: &str,
    track: usize,
) -> Result<bool> {
    if sought_at_head(ictx, url) {
        let target = crate::input::head_seek(ictx);
        ictx.seek(target, ..target)?;
        // Sought to the first key picture: from the cluster before it, where
        // the sound starts ahead of it -- where the open lost that cluster,
        // as the open that lost nothing found it.
        let head = crate::input::head_unlost(url, ictx, track);
        if seek_to_sound_head(ictx, track, head) == SoundHead::Failed {
            *ictx = crate::input::demux(url)?;
            ictx.seek(target, ..target)?;
        }
        return Ok(true);
    }
    // Read on from the open, the sound ahead of the first key picture is
    // lost where the open lost it.
    if matroska_with_webvtt(ictx) && sound_lost(url, track).unwrap_or(false) {
        match seek_to_sound_head(ictx, track, None) {
            SoundHead::Sought => return Ok(true),
            SoundHead::Failed => *ictx = crate::input::demux(url)?,
            SoundHead::Same => {}
        }
    }
    Ok(false)
}

/// What [`seek_to_sound_head`] did.
#[derive(PartialEq)]
enum SoundHead {
    /// Nothing: the track does not start ahead of the pictures, in a cluster
    /// of its own or in theirs.
    Same,
    Sought,
    /// The seek was refused, and the read is wherever libavformat left it.
    Failed,
}

/// Seek a Matroska file to the first cluster its index knows the sound track
/// `track` in, where that comes before the first one it knows a picture in
/// (or is that one, with the sound starting ahead of the key picture).
///
/// **The sound a broadcast sends ahead of its first picture.** Copied into a
/// Matroska file (`ffmpeg -c copy` of a recording), its first 0.9 s of sound
/// sit in a cluster of their own, ahead of the first key picture's. A seek to
/// the head lands on that picture: libavformat's index of a Matroska file is
/// its Cues, which name key pictures only, so the cluster before is never
/// read. And an open that has lost that cluster's sound to a WebVTT block it
/// cannot parse (see [`sought_at_head`]) has nothing else to lose -- the
/// sought read of [`open_lost`] has no packet the open lacks, so the head was
/// read from the open: a sound-only file of such a recording lost 0.85 s of
/// its head, every frame after it early by as much, where the same file with
/// a readable WebVTT track kept it. libavformat does know where it saw the
/// sound first: it indexes each cluster it reads a sound frame in, the open's
/// look ahead included. Sought by the track, the read starts on that cluster
/// with the subtitles about to be switched off, and the cluster is read
/// whole.
///
/// `head` is where the track starts as an open that lost nothing read it
/// ([`crate::input::head_unlost`]): the cluster and the instant of its first
/// block. **Where the open lost the cluster the sound starts in**, a cue
/// opening the first cluster ahead of every sound and picture block of it
/// (the start [`crate::input::demux`] puts right), libavformat's index of
/// the track starts in the cluster after it, past the pictures' own; the
/// seek to the head skipped every sound block ahead of the key picture, and
/// a remux whose sound leads it by a third of a second lost 0.26 s of its
/// sound-only head (709 frames for the readable twin's 721). An earlier
/// `head` is put into the track's index and sought as the track's own first
/// entry would be.
fn seek_to_sound_head(
    ictx: &mut ff::format::context::Input,
    track: usize,
    head: Option<(i64, i64)>,
) -> SoundHead {
    // SAFETY: the streams belong to a context still open, and the entries
    // are read before anything else uses it.
    let first = |s: &ff::format::stream::Stream| unsafe {
        let st = s.as_ptr() as *mut ff::ffi::AVStream;
        if ff::ffi::avformat_index_get_entries_count(st) <= 0 {
            return None;
        }
        let e = ff::ffi::avformat_index_get_entry(st, 0);
        (!e.is_null()).then(|| ((*e).pos, (*e).timestamp))
    };
    let Some(sound) = ictx.stream(track) else {
        return SoundHead::Same;
    };
    let own = first(&sound);
    let (at, when, borrowed) = match (own, head) {
        (Some((a, w)), Some((p, t))) if p >= 0 && (p < a || (p == a && t < w)) => (p, t, true),
        (Some((a, w)), _) => (a, w, false),
        (None, Some((p, t))) if p >= 0 => (p, t, true),
        (None, _) => return SoundHead::Same,
    };
    let starts = when as f64 * f64::from(sound.time_base());
    // The cluster each picture stream is first indexed in, and the instant
    // of that first entry.
    let pictures = ictx
        .streams()
        .filter(|s| {
            s.parameters().medium() == ff::media::Type::Video
                && !s.disposition().contains(ff::format::stream::Disposition::ATTACHED_PIC)
        })
        .filter_map(|s| first(&s).map(|e| (e.0, e.1 as f64 * f64::from(s.time_base()))))
        .min_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    // In the pictures' own cluster too, where the sound starts ahead of the
    // key picture: a seek to the head skips every block before the key
    // picture's instant, and a WebVTT block between the two that the open
    // could not parse took the rest of them from the open as well -- a
    // remux whose sound leads by a third of a second lost its first 0.26 s
    // (709 frames for the readable twin's 721). Sought by the track, the
    // cluster is read from its sound's first block.
    if at < 0 || pictures.is_some_and(|(p, t)| at > p || (at == p && starts >= t)) {
        return SoundHead::Same;
    }
    let Ok(index) = std::os::raw::c_int::try_from(track) else {
        return SoundHead::Same;
    };
    if borrowed {
        // SAFETY: the stream belongs to the context, open and not being read.
        let added = unsafe {
            let st = sound.as_ptr() as *mut ff::ffi::AVStream;
            ff::ffi::av_add_index_entry(st, at, when, 0, 0, ff::ffi::AVINDEX_KEYFRAME as _)
        };
        if added < 0 {
            return SoundHead::Same;
        }
    }
    // SAFETY: the context is open and nothing else is reading it.
    let done = unsafe {
        ff::ffi::av_seek_frame(ictx.as_mut_ptr(), index, when, ff::ffi::AVSEEK_FLAG_BACKWARD)
    };
    if done >= 0 {
        SoundHead::Sought
    } else {
        SoundHead::Failed
    }
}

/// Whether the open of `url` hands over less of the sound track `track` from
/// the file's head than a read sought by [`seek_to_sound_head`] does: the
/// bytes and the bound as in [`open_lost`]. A check that cannot be made, or a
/// track that does not start ahead of the pictures, is `false`: the
/// head is read as it was.
fn sound_lost(url: &str, track: usize) -> Result<bool> {
    const PAST: usize = 64;
    const SEEK_CUR: std::os::raw::c_int = 1;
    let mut open = crate::input::demux_as_opened(url)?;
    // SAFETY: the context is open and its reader is only read here.
    let bound = unsafe {
        let pb = (*open.as_ptr()).pb;
        if pb.is_null() {
            return Ok(false);
        }
        ff::ffi::avio_seek(pb, 0, SEEK_CUR)
    };
    if bound <= 0 {
        return Ok(false);
    }
    crate::input::keep_only(&mut open, &[track]);
    let mut had = std::collections::HashSet::new();
    let mut past = 0;
    for (stream, packet) in open.read_packets() {
        if stream.index() != track {
            continue;
        }
        let at = packet.position() as i64;
        if at < 0 {
            return Ok(false);
        }
        if at >= bound {
            past += 1;
            if past > PAST {
                break;
            }
        } else {
            had.insert(at);
        }
    }
    drop(open);
    let mut sought = crate::input::demux_as_opened(url)?;
    if seek_to_sound_head(&mut sought, track, None) != SoundHead::Sought {
        return Ok(false);
    }
    crate::input::keep_only(&mut sought, &[track]);
    let mut past = 0;
    for (stream, packet) in sought.read_packets() {
        if stream.index() != track {
            continue;
        }
        let at = packet.position() as i64;
        if at < 0 {
            return Ok(false);
        }
        if at >= bound {
            past += 1;
            if past > PAST {
                break;
            }
        } else if !had.contains(&at) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether a fresh open of `url` hands over fewer of the head's pictures and
/// sound than a read sought to the head with the subtitles switched off.
///
/// What the open can lose, it loses while it looks ahead: once it is open the
/// readers switch the subtitles off, and a block of a stream switched off is
/// never parsed. So the loss lies inside the bytes the look ahead went
/// through, and where the demuxer stands just after the open bounds it.
/// Every packet of the sought read from before there has to be among the
/// open's, by stream and byte position -- both reads hand over the same
/// blocks of the same file, so they are named the same. A packet that does
/// not say where it was read is a check that cannot be made.
///
/// Both reads open as libavformat leaves the file
/// ([`crate::input::demux_as_opened`]): the clock [`crate::input::demux`]
/// puts right is worked out from this answer. Where the seek lands past a
/// cluster the open lost too, a third read tells -- see the end.
pub(crate) fn open_lost(url: &str) -> Result<bool> {
    // How far past the bound each read goes on: a parser can hand a packet
    // from before it over after one from beyond.
    const PAST: usize = 64;
    const SEEK_CUR: std::os::raw::c_int = 1;
    // Not a cover picture: an attachment Matroska shows as a picture stream
    // is one packet handed over at the open and again after every seek, and
    // never read from a block, so it says nowhere that it was read -- and a
    // video site's recording saved with its thumbnail and its subtitles was
    // sought for that alone, and lost the picture the seek costs (145
    // packets for 144, the copy failing its check).
    let carried = |ictx: &ff::format::context::Input| -> Vec<usize> {
        ictx.streams()
            .filter(|s| {
                matches!(s.parameters().medium(), ff::media::Type::Video | ff::media::Type::Audio)
                    && !s.disposition().contains(ff::format::stream::Disposition::ATTACHED_PIC)
            })
            .map(|s| s.index())
            .collect()
    };
    let mut open = crate::input::demux_as_opened(url)?;
    // SAFETY: the context is open and its reader is only read here.
    let bound = unsafe {
        let pb = (*open.as_ptr()).pb;
        if pb.is_null() {
            return Ok(true);
        }
        ff::ffi::avio_seek(pb, 0, SEEK_CUR)
    };
    if bound <= 0 {
        return Ok(true);
    }
    let keep = carried(&open);
    crate::input::keep_only(&mut open, &keep);
    let mut had = std::collections::HashSet::new();
    let mut past = 0;
    for (stream, packet) in open.read_packets() {
        if !keep.contains(&stream.index()) {
            continue;
        }
        let at = packet.position() as i64;
        if at < 0 {
            return Ok(true);
        }
        if at >= bound {
            past += 1;
            if past > PAST {
                break;
            }
        } else {
            had.insert((stream.index(), at));
        }
    }
    drop(open);
    let mut sought = crate::input::demux_as_opened(url)?;
    // As `seek_to` in [`crate::cut`] seeks to the head, before the discards.
    let target = crate::input::head_seek(&sought);
    sought.seek(target, ..target)?;
    crate::input::keep_only(&mut sought, &keep);
    let mut past = 0;
    for (stream, packet) in sought.read_packets() {
        if !keep.contains(&stream.index()) {
            continue;
        }
        let at = packet.position() as i64;
        if at < 0 {
            return Ok(true);
        }
        if at >= bound {
            past += 1;
            if past > PAST {
                break;
            }
        } else if !had.contains(&(stream.index(), at)) {
            return Ok(true);
        }
    }
    // SAFETY: the context is open; its streams' indexes are only read.
    let first_entry = |s: &ff::format::stream::Stream| unsafe {
        let st = s.as_ptr() as *mut ff::ffi::AVStream;
        if ff::ffi::avformat_index_get_entries_count(st) <= 0 {
            return None;
        }
        let e = ff::ffi::avformat_index_get_entry(st, 0);
        (!e.is_null() && (*e).pos >= 0).then(|| (*e).pos)
    };
    // The cluster of the first key picture and of the first cue, as the
    // Cues the seek read name them.
    let key = sought
        .streams()
        .filter(|s| keep.contains(&s.index()) && s.parameters().medium() == ff::media::Type::Video)
        .filter_map(|s| first_entry(&s))
        .min();
    let cue = sought
        .streams()
        .filter(|s| {
            let par = s.parameters();
            par.medium() == ff::media::Type::Subtitle && par.id() == ff::codec::Id::WEBVTT
        })
        .filter_map(|s| first_entry(&s))
        .min();
    let streams = sought.streams().count();
    drop(sought);
    // **A cluster the seek skips as well.** A cue opening a first cluster
    // that holds no key picture -- the sound a remux leads its pictures with
    // by half a second or more, alone in the cluster with the cue -- takes
    // the whole cluster from the open, and a seek to the head lands on the
    // key picture's cluster after it: both reads start there, so nothing
    // above told them apart, and the recording kept the zero of the cluster
    // after (1.231 s on a file whose twin with readable cues starts at 0),
    // and a sound-only file of it lost 1.15 s of its head. Where the Cues put
    // a cue in a cluster ahead of the key picture's and the open handed over
    // nothing ahead of that one, the open that switched the WebVTT off
    // before looking ahead is asked as well: a block of it from ahead of
    // everything the open handed over was lost. Every other file -- one
    // whose open read the first cluster, or whose first cue is in the key
    // picture's cluster -- costs no more opens than before.
    let (Some(key), Some(cue)) = (key, cue) else {
        return Ok(false);
    };
    let ahead = had.iter().map(|&(_, at)| at).min().unwrap_or(bound).min(bound);
    if cue >= key || ahead < key {
        return Ok(false);
    }
    // An open that fails is a check that could not be made, not an answer:
    // kept as "not lost", the file would stay on the late zero for as long as
    // the program runs ([`crate::input`] keeps only definite answers).
    let Some(mut whole) = crate::input::demux_unlost(url) else {
        return Err(anyhow!("{url}: the open without the WebVTT failed"));
    };
    if whole.streams().count() != streams {
        return Ok(false);
    }
    crate::input::keep_only(&mut whole, &keep);
    let mut past = 0;
    for (stream, packet) in whole.read_packets() {
        if !keep.contains(&stream.index()) {
            continue;
        }
        let at = packet.position() as i64;
        if at < 0 {
            return Ok(false);
        }
        if at < ahead {
            return Ok(true);
        }
        past += 1;
        if past > PAST {
            break;
        }
    }
    Ok(false)
}

/// The first frame a range laid: its instant (the range's start, for a
/// dropout's frame that began before it and is counted from there), its
/// length, and where the track's frame before it ended, where the read passed
/// one over.
type Opening = (f64, f64, Option<f64>);

/// Read one range's sound and write it.
///
/// `pick_from` is the instant the range's first frame is chosen against:
/// its start, moved by however far the sound before it has drifted.
///
/// Returns where the output has reached, in seconds, and the instant and
/// length of the first of the recording's frames the range laid (copied,
/// or left out waiting for a sync), where it laid one, with where the
/// track's frame before that one ended, where the read passed one over;
/// and how much of the range after that first frame the track had no sound
/// for (see `hole_before`) and the file could not keep (see [`Gap`]); and
/// last whether its sound broke off before its end ([`breaks_off`]).
#[allow(clippy::too_many_arguments)]
fn take_range(
    src: &Source,
    track: &AudioInfo,
    range: (f64, f64),
    win: (i64, i64),
    ramp: crate::audio::Fades,
    patches: &Patches,
    prev: &mut Option<i64>,
    mut recoder: Option<&mut Reencoder>,
    octx: &mut ff::format::context::Output,
    clock: Clock,
    mut written: f64,
    mut pick_from: f64,
    mut need_sync: bool,
    // Where on the output a re-encoded range's first sample belongs, where
    // that is decided (see `placed` in `run`).
    at_out: Option<f64>,
    // What writes frames of another channel count again. See `mender` in
    // `run`: where each goes, its length, and the packet's own.
    mut mender: Option<&mut crate::audio::Mender<(f64, f64, i64)>>,
    // What a hole between two of the range's frames is laid as.
    gap: &mut Gap,
    // Silence the range before ran out of sound for, laid (as `gap` lays a
    // hole) in front of this range's first frame; see `owed` in `run`.
    owed: f64,
    // Whether the track is ADTS-framed AAC going into a file with no clock,
    // where a broken frame is left out. See `whole_adts`.
    adts_in: bool,
    // Whether it is such a track whose holes are closed up (HE-AAC): there
    // only what has no ADTS header is left out, the rest of a frame whose
    // start was lost, which went into the file as bytes no player reads and
    // was counted as a frame of sound in the note of what was closed up. No
    // more than that: libavformat hands whole frames over in one packet after
    // a loss (1.2 s of them seen), and those play -- the ones behind such a
    // rest in the same packet too (see [`frames_behind`]): left out with it,
    // a tenth of the good sound went where one TS packet in fifty was lost.
    headed: bool,
    // The file's first sound, where nothing of the track is laid yet.
    late_start: &mut LateStart,
) -> Result<(f64, Option<Opening>, f64, bool, f64, bool)> {
    // **And once more by the sound's own clock, where the first read began
    // inside the range.** A seek is made by the pictures, and lands where
    // their decode times say: in a recording whose sound is not stored
    // beside the pictures it goes with, that is past the range's sound, or
    // past all of it. An `ffmpeg`-made slide show in a transport stream
    // (x264 holds a dozen pictures back to the end of the encode) carries
    // every frame of its sound ahead of its first picture, and a sound-only
    // file of it was written with nothing in it, where the cut with pictures
    // had all its sound. Sought by the track itself it lands on the frames
    // the range needs. Every recording whose first read reaches back to the
    // range's start is read as it always was.
    //
    // **And once more as the first time where the track's own seek lands
    // far before the range** (`tried`): a track that ends long before the
    // pictures do, or stops for minutes, has its last frame before the range
    // there, and the read by the track went through everything from that
    // frame on to the range (the preview's read 8 minutes after the end of a
    // transport stream's sound read those 8 minutes again). Sound stored ahead
    // of its pictures is found within a frame (or a cluster) of the range.
    let mut by_track = false;
    let mut tried = false;
    'read: loop {
        let mut ictx = crate::input::demux(&src.input.url)?;
        // Half a second before the range, so the frame it opens on has been
        // decoded up to rather than seeked into: a seek in a transport stream
        // lands where it can rather than where it was asked, and an AAC frame
        // decoded straight after one is missing half its window.
        //
        // A range that opens at the head is not seeked for at all: the file was
        // just opened and is standing at its first byte. Any seek lands on a
        // picture, and a broadcast's sound starts before its first one does --
        // half a second of it on an off-air recording, which a whole-recording
        // .wav had as silence and an .aac did not have at all.
        //
        // Except where the cut with pictures seeks at the head too: a Matroska
        // file with WebVTT in it whose open, read on, has already lost whole
        // clusters to a block libavformat cannot parse -- 826 of 915 frames of
        // sound, the first two seconds gone, where the cut with pictures had them
        // all. See [`sought_at_head`].
        //
        // **Two seconds for FLAC in Ogg.** libavformat stamps the packets after
        // an Ogg seek from where it was asked to land until the next page
        // tells it the granule (FFmpeg's pages are a second long): FLAC frames
        // stamped 3852 samples off for eleven frames. A range opening inside
        // that stretch was laid from those stamps, and every range after the
        // first of a sound-only file of an `.ogv` with FLAC in it came out
        // 28-45 ms late, where the cut with pictures had it right. Vorbis
        // and Opus are stamped from their own packets, and are read as ever.
        //
        // **A range the cut opens on the recording's first picture is read
        // from the head too**, though [`primed_from`] has moved its start
        // there, most of a second in on a broadcast: there is no picture
        // before it for a seek to land on.
        //
        // **And for MP3 that is decoded, what its frames point back over on
        // top of the half second.** See [`crate::mp3_seam::run_in`].
        let run_in = match recoder {
            Some(_) => crate::mp3_seam::run_in(&track.codec, track.sample_rate),
            None => 0.0,
        };
        let lead = if track.codec == "flac" && ictx.format().name() == "ogg" { 2.0 } else { 0.5 + run_in };
        let lead = lead + crate::audio::settling(&ictx, &track.codec, track.bit_rate);
        let slack = crate::cut::on_a_picture_slack(&src.video);
        let at_head = src.points.first().is_some_and(|p| range.0 <= p.time + slack);
        let landing = if at_head { 0.0 } else { (range.0 - lead).max(0.0) };
        if landing > 0.0 && by_track {
            let ts = ((landing + src.start_time) / track.time_base) as i64;
            let index = std::os::raw::c_int::try_from(track.stream_index).unwrap_or(-1);
            // SAFETY: the context is open and nothing else is reading it.
            let sought = index >= 0
                && unsafe { ff::ffi::av_seek_frame(ictx.as_mut_ptr(), index, ts, ff::ffi::AVSEEK_FLAG_BACKWARD) } >= 0;
            if !sought {
                // Read as the first time, which is what there is.
                crate::cut::seek_by_clock(&mut ictx, src, landing)?;
            }
        } else if landing > 0.0 {
            crate::cut::seek_by_clock(&mut ictx, src, landing)?;
        } else {
            sound_from_head(&mut ictx, &src.input.url, track.stream_index)?;
        }
        // Whether a frame of the track has been read yet: the first says
        // whether the read reached back far enough (see `by_track`).
        let mut met = false;
        // Where the last frame read ended. See [`knocked_together`].
        let mut came: Option<f64> = None;
        // **A bare `.thd` opens a range on the sync nearest its start**, on
        // either side, as any other track opens on the nearest frame: nothing
        // plays before a sync, and the file cannot say how long that was. A
        // wait for the next one (up to a tenth of a second) lost at every
        // range put twelve of them 0.5 s early, and at the first range, whose
        // frames in front of the sync went into the file for nothing, a
        // Blu-ray's was 93 ms early. Half that at most now, either way, and
        // it does not add up. A file with a clock keeps the wait as silence.
        let mut by_sync = need_sync && gap.closes();
        let again = landing > 0.0 && !tried;
        // After the seek, for the reason [`crate::input::keep_only`] gives, and
        // with the pictures, which say when the range is over where the track
        // has nothing in it. See [`crate::input::keep_with_pictures`].
        crate::input::keep_with_pictures(&mut ictx, &[track.stream_index]);

        let in_tb = track.time_base;
        let mut lengths = Lengths::new(ictx.stream(track.stream_index).map(|s| s.parameters()));
        let mut stated = crate::cut::Stated::default();
        // What tries each frame where broken ones are left out: see
        // `whole_adts` below.
        let tried_with = ictx.stream(track.stream_index).map(|s| s.parameters()).filter(|_| adts_in);
        let try_on = || {
            let params = tried_with.clone()?;
            ff::codec::context::Context::from_parameters(params).ok()?.decoder().audio().ok()
        };
        let mut tried_on = try_on();
        let mut tried_frame = ff::frame::Audio::empty();
        // Where a frame was left out as broken, until a frame of the range
        // after it says so. See `whole_adts` below.
        let mut left_out: Vec<f64> = Vec::new();
        // How long the last frame the range laid is, or the one that ended
        // a range with none. See [`breaks_off`].
        let mut last_dur = 0.0f64;
        let mut first: Option<Opening> = None;
        // Where the last of the track's frames passed over before the range
        // opens ended. See `head_owed`.
        let mut before: Option<f64> = None;
        // Whether that frame was a dropout's (see `dur` below).
        let mut dropped = false;
        // Where the last frame the range laid ended, where the latest of them
        // started, and the holes between its frames so far.
        let mut reached: Option<f64> = None;
        let mut latest: Option<f64> = None;
        // Where the last frame handed to the re-encoder reaches, which is
        // what a re-encoded range's frames are asked to carry on from at its
        // end (`reached` and `before` are the copy's). See `gapped` below.
        let mut fed_to: Option<f64> = None;
        let mut holes = 0.0f64;
        // **How far the sound laid has fallen behind the frames' stamps, for
        // the run's note** (see `closed` in [`run`]): where a file that cannot
        // keep a hole closes it up, the frames after it play early by it.
        // Measured, not summed from the holes: each frame's stamp against
        // the second frame's plus the lengths laid since -- each frame's own
        // (libavcodec's parser for Vorbis, `Lengths::own`), as the file plays
        // them -- and the range's answer is the middle of the last
        // `TRAIL` of those. A sum of the holes said 0.46 s on an Opus .webm
        // with nothing missing whose stamps wander 11-15 ms either way, and
        // 20-41 ms on clean Ogg Vorbis, which libavformat stamps from block
        // sizes it guesses: a frame after a long block and a short one 448
        // samples late and as that much shorter, or a page's first frame
        // late by two of those and frames after it early -- the frames' own
        // lengths make up for every one. A lost packet leaves the rest of the
        // range late by it; one with fewer than half of `TRAIL` frames after
        // it in the range is not counted (nor one whose stamps are put back
        // later in the range: the middle of the last `TRAIL` is from after
        // that). And never more than the holes closed up, less those of
        // just the slip (`closed_holes`): an .ogv whose Vorbis ffmpeg made
        // again at 48 kHz from another .ogv carries that one's slips in its
        // own stamps, 488 samples each, under a hole's size.
        let mut lay_from: Option<f64> = None;
        let mut laid_len = 0.0f64;
        let mut laid_any = false;
        let mut behind_by: std::collections::VecDeque<f64> = std::collections::VecDeque::new();
        // The holes closed up in the range, but for those of just a slip.
        let mut closed_holes = 0.0f64;
        // And the hole its head opens inside, where that is closed up.
        let mut closed_head = 0.0f64;
        let slip = vorbis_slip(ictx.stream(track.stream_index).map(|s| s.parameters()).as_ref());
        // Whether `owed` was laid.
        let mut kept_owed = false;
        // How much longer than itself the container says the frame laid last
        // lasts, in a file with no clock. See `longer` below.
        let mut longer = 0.0f64;
        // The frame `longer` belongs to, whose shape the silence is laid in
        // where no frame follows it in the range.
        let mut longer_shape: Vec<u8> = Vec::new();
        // The track's frames as the cut with pictures takes them: a frame of a
        // program stream one frame late on the next one's stamp is put back
        // where it belongs. See [`crate::input::LateFrames`]. What it hands on
        // waits in `due`; what it still holds when the read ends is taken last.
        let mut late = crate::input::LateFrames::new(&ictx, 1);
        // Where the pictures say the range is over. See [`TrackStop`].
        let mut ends = TrackStop { waits: true, ..Default::default() };
        let mut due = std::collections::VecDeque::new();
        let mut read_over = false;
        let mut packets = ictx.read_packets();
        loop {
            let packet = match due.pop_front() {
                Some(packet) => packet,
                None if read_over => break,
                None => {
                    read_on(&mut packets, &mut late, &mut due, &mut read_over, &mut ends, track.stream_index, src.start_time, range.1);
                    continue;
                }
            };
            let mut packet = packet;
            let Some(mut pts) = packet.pts() else { continue };
            // A sound packet of several frames stamped ahead, put back before
            // anything here goes by its times. See [`knocked_together`].
            if src.on_a_ts {
                let time = |p: &ff::Packet| {
                    p.pts().map(|q| (q as f64 * in_tb - src.start_time, p.duration() as f64 * in_tb))
                };
                let reach = came.unwrap_or(range.0);
                while let Some(here) = time(&packet).filter(|&(t, dur)| dur > 0.0 && t - reach > dur / 2.0 + 1e-3) {
                    let mut run = vec![here];
                    run.extend(due.iter().map_while(&time));
                    match knocked_together(came, &run) {
                        Knocked::Unknown if run.len() == due.len() + 1 && !read_over => {
                            read_on(&mut packets, &mut late, &mut due, &mut read_over, &mut ends, track.stream_index, src.start_time, range.1);
                        }
                        Knocked::Back(n, by) => {
                            if std::env::var("SMARTCUT_DEBUG").is_ok() {
                                crate::say!("  {n} sound frames at {:.4} stamped {by:.4} ahead together, put back", here.0);
                            }
                            std::iter::once(&mut packet).chain(due.iter_mut()).take(n).for_each(|p| put_back(p, by, in_tb));
                            break;
                        }
                        _ => break,
                    }
                }
                came = time(&packet).map(|(t, dur)| t + dur);
                pts = packet.pts().unwrap_or(pts);
            }
            let t = pts as f64 * in_tb - src.start_time;
            if !met {
                met = true;
                if again && t > range.0.min(pick_from) {
                    if std::env::var("SMARTCUT_DEBUG").is_ok() {
                        crate::say!("  sound read again by the track: first frame {t:.4} in range {:.4}-{:.4}", range.0, range.1);
                    }
                    by_track = true;
                    tried = true;
                    continue 'read;
                }
                if by_track && t < landing - crate::index::OUT_OF_PLACE {
                    if std::env::var("SMARTCUT_DEBUG").is_ok() {
                        crate::say!("  sound read as at first: the track's seek landed at {t:.4}, range {:.4}-{:.4}", range.0, range.1);
                    }
                    by_track = false;
                    continue 'read;
                }
            }
            if std::mem::take(&mut by_sync) {
                let sync = |p: &ff::Packet| {
                    p.pts().filter(|_| opens_on_sync(p.data())).map(|q| q as f64 * in_tb - src.start_time)
                };
                let mut nearest = sync(&packet);
                let mut n = 0;
                while nearest.is_none_or(|s| s < pick_from) {
                    let Some(p) = due.get(n) else {
                        if read_over {
                            break;
                        }
                        read_on(&mut packets, &mut late, &mut due, &mut read_over, &mut ends, track.stream_index, src.start_time, range.1);
                        continue;
                    };
                    n += 1;
                    if let Some(s) = sync(p) {
                        if nearest.is_none_or(|was| (s - pick_from).abs() < (was - pick_from).abs()) {
                            nearest = Some(s);
                        }
                        if s >= pick_from {
                            break;
                        }
                    }
                }
                // Not across a dropout: opened on the last sync in front of
                // one, a range began on half a second of removed sound.
                if let Some(s) = nearest.filter(|&s| s < range.1 && (s - pick_from).abs() <= HALF_A_SYNC) {
                    pick_from = s;
                }
            }
            // A frame that comes with no length at all, on a track whose
            // packets otherwise carry theirs: the first sound block of an
            // `ffmpeg -c copy` .mkv of a broadcast, read as the open read it.
            // Of no length it was passed over as sound before the range, the
            // range opened a frame late and every frame after went down 21 ms
            // early -- where the picture writer, which gives such a frame its
            // own length (`take_audio` in [`crate::cut`]), keeps it. Read once,
            // as there: Vorbis's parser keeps the block before, and asked twice
            // of one packet it answered the second time as if the packet had
            // followed itself.
            let dur = match (packet.duration(), clock.frame_secs) {
                (own, _) if own > 0 => lengths.of(&packet, in_tb, own as f64 * in_tb),
                (_, Some(frame)) if frame > 0.0 => lengths.of(&packet, in_tb, frame),
                _ => lengths.own(&packet).unwrap_or(0.0),
            };
            // What is left of a frame whose start was lost, off the front of
            // the whole ones behind it. See `headed`.
            if headed {
                if let Some(whole) = packet.data().and_then(frames_behind) {
                    packet = with_body(&packet, &whole);
                }
            }
            // As many frames as such a packet holds. See `headed`.
            let held = if headed { packet.data().map_or(1, adts_frames) as f64 } else { 1.0 };
            let dur = dur * held;
            // What the packets before this one were stated at.
            let before_it = stated;
            stated.saw(dur);
            // See `behind_by`. Where a Vorbis packet's own length was not
            // asked for above (a clock in samples, an Ogg file's: the stamps
            // are taken as they are), it is asked for now, once, so the parser
            // has every packet in order; what is laid is as it was.
            let vorbis_own = if track.codec == "vorbis" { lengths.block(&packet) } else { None };
            // See [`crate::cut::ON_THE_END`].
            if t >= range.1 - crate::cut::ON_THE_END {
                // **Not on a frame whose stamp alone is past the range**: one
                // frame of a recording knocked seconds ahead by a damaged
                // header, a gap after the frame before it and the frame after
                // it back where the sound goes on (see `stray` below). Taken
                // for the range's end, the rest of the range was left out (a
                // stamp 23 s ahead, five seconds into `--keep 19.5-30`: 3.5 s
                // of sound for 10.5 s). A frame that carries on from the one
                // before, or a gap followed by frames that carry on from the
                // frame after it, ends the range as it always did.
                //
                // **A re-encoded range as well**, against where the frames
                // handed to the encoder reach: asked only of the copy, a
                // frame stamped 23 s ahead at 22.5 s of `--keep 20-25
                // --audio-mode reencode` ended the range there, 2.5 s of its
                // sound lost, where the cut with pictures now goes on
                // (`fed_to` in [`crate::cut`]). And where nothing of the
                // track came before -- a range from the head of the file --
                // against the range's start, as the cut asks it: a frame
                // that carries on from no frame is gapped only if the frame
                // after it says it is out of place.
                let reach = if recoder.is_some() { fed_to } else { reached.or(before) }.unwrap_or(range.0);
                let gapped = t - reach > dur / 2.0 + 1e-3;
                if !gapped || !next_starts_before(&mut packets, &mut late, &mut due, &mut read_over, &mut ends, track, src, range.1, t + dur / 2.0) {
                    if reached.is_none() {
                        last_dur = dur;
                    }
                    break;
                }
                // Not handed to the encoder, which places by the stamp, and
                // not laid where no frame came before it to lay it after (the
                // head of the file): left out, a frame's hole, as the cut
                // leaves it. Laid there at its stamp, it opened the range
                // seconds late and every frame after it went as `behind` it.
                if recoder.is_some() || reached.or(before).is_none() {
                    continue;
                }
            }
            // **A dropout an MP4 keeps as the length of the frame before it,
            // running past the range's end.** A packet stated well past the
            // length of a frame ([`crate::cut::Stated`]) is that: one frame of
            // sound and the silence after it. Counted whole, the range reached
            // past its own end by the part of the dropout after it, that was taken for
            // drift, and the next range opened that much late -- kept sound
            // lost (an .mp4 whose sound drops out from 8.53 to 9.47 s, `--keep
            // 6.3-9.0 --keep 9.8-17.1`: 0.48 s at the second range's head).
            // Counted up to the range's end, never below its own length; a
            // dropout that ends inside the range is counted as it always was.
            // The rule the cut with pictures sums its sound's end by.
            //
            // From the range's start where the frame begins before it: the
            // range opens on it, so it is laid where the range begins, not
            // at its own instant. Counted from that, a range lying wholly
            // inside the dropout (`--keep 8.7-9.2` of one from 8.49 to 9.45)
            // still reached past its end by the part of the frame before the
            // range, and the next range opened that much late (0.23 s).
            // Whether the range takes the frame at all is asked of its own
            // length (`sounds`): asked of the stated one, a range opening in
            // the first half of a dropout began on the frame in front of it,
            // sound the cut took away, up to seconds from before the range.
            //
            // And up to where the dropout ends, where that is inside the
            // range: a range opening inside one (`--keep 8.7-12` of one from
            // 8.49 to 9.45) counted the whole of it from the range's start,
            // and every frame after it went down 0.21 s late against the
            // cut, which puts the first of them at its own instant -- the
            // rest of the file late by as much from a first range, the next
            // range opening that much late (kept sound lost) from a later
            // one. `at` is where the frame is counted from.
            let whole = dur;
            let own = lengths.again(&packet).filter(|&own| own > 0.0);
            // Of Vorbis by its own rule: see [`crate::cut::Stated`].
            let alone = match vorbis_own {
                Some(block) if packet.duration() > 0 => {
                    crate::cut::Stated::block_before_a_hole(dur, block, in_tb)
                }
                _ => own.and_then(|own| before_it.frame_before_a_hole(dur, own * held)),
            };
            let (dur, at, long, sounds) = match alone {
                Some(one) => {
                    let at = t.max(range.0);
                    (((t + dur).min(range.1) - at).max(one), at, true, one)
                }
                _ => (dur, t, false, dur),
            };
            // **What a file with no clock plays for it**, where the container
            // states it a little off: a recorder's sound clock drifting
            // against its pictures is an MP4's in each frame's stated length,
            // and counted so the drift was never taken back (200 ppm over ten
            // minutes and forty ranges: 35 ms early by the eleventh and
            // growing). Not a length half or twice the frame's, which is
            // libavcodec's guess at an HE-AAC track's; one longer by more than
            // half the frame is a hole (`longer`).
            let plays = match own.map(|own| own * held) {
                Some(own) if gap.bare() && dur - own > -own / 4.0 && dur - own <= own / 2.0 && (dur - own).abs() > 1e-7 => own,
                _ => dur,
            };
            if let Some(re) = recoder.as_deref_mut() {
                // The re-encoder is handed every frame the range touches and
                // trims to the sample: the window says where the range really
                // begins and ends, which is inside the frames at both of them.
                // From the frame before the one the range opens in: the decoder
                // needs it to decode that one whole, and the window drops it.
                // A frame of no stated length is taken whatever its time: its
                // length unknown, the one the range opens in looked like one
                // that ends where it begins, and the opening of every range was
                // left out -- a whole second of WavPack in a short .mkv. The
                // window trims what is early.
                //
                // Of MP3 as many frames more as one can point back over, as
                // `take_audio` in [`crate::cut`] takes them.
                if whole <= 0.0 || t + 2.0 * whole + run_in > range.0 {
                    if t < range.1 {
                        fed_to = Some(t + whole.max(0.0));
                    }
                    re.take(&packet, track, src.start_time, win, ramp, at_out)?;
                    let mut out = Vec::new();
                    re.drain(&mut out)?;
                    for (p, at) in out {
                        written = write_encoded(octx, p, at, clock)?.max(written);
                    }
                }
                continue;
            }
            // Open on whichever frame sits nearest the range's start, so the
            // error is at most half a frame either way rather than a whole frame
            // late -- the start as the sound so far has drifted from it, so the
            // errors do not add up. The picture writer's own rule; see
            // `take_audio` there, which records why being cleverer is not
            // available.
            if t + sounds / 2.0 <= pick_from {
                if whole > 0.0 {
                    before = Some(t + whole);
                    dropped = long;
                }
                continue;
            }
            if dur <= 0.0 {
                // A frame with no length is a frame there is nowhere to put:
                // what follows would land on top of it.
                continue;
            }
            // **A broken ADTS frame, into a file with no clock** (a `.aac`):
            // what a TS packet lost in the middle of a frame leaves, a frame
            // whose header is gone or whose stated length is not its own.
            // Written as it is, players resynced over it, often on a false
            // sync, and threw good frames away; it also took the lost frame's
            // place, so no silence went there, and the sound after every
            // such loss ran early, adding up (1.1 s over 28 s of a broadcast
            // with 26 TS packets of its sound lost). Left out, as the MP4 and
            // Matroska muxers leave it: the frame after it finds the hole,
            // which is laid as silence (see [`Gap`]).
            //
            // **And a frame that will not decode**: the frame the lost packet
            // was in, which runs on into the next one's bytes up to the
            // length its header states. Players throw it away, and in a file
            // with no clock its place went with it (a dozen such frames in
            // the same broadcast, 0.22 s early by its end).
            // A decoder that has met one is opened again: what a broken frame
            // set up in it (a program config element of another shape) failed
            // every frame after it.
            //
            // Not the head of the file, which opens on the tail of a frame
            // sent before the recording began: written as it always was.
            //
            // **Nor tried on the decoder, a frame that names its channels by
            // a program config element** (`channel_config` 0). One read
            // against an element sent before it (FFmpeg's encoder names a
            // 2.1, 4.0 or 5.1(side) layout in its first frame only): the
            // decoder here has not seen that element -- it is not fed the
            // frames before a range -- and fails every such frame; a
            // sound-only `.aac` of an `ffmpeg`-made `.ts` with 2.1 sound came
            // out with nothing in it. And one carrying its own: no silence
            // is laid in its hole (see [`Gap::lay`]), so left out it closed
            // up, and the sound after it ran a frame early for each one,
            // where written as it is, as up to 0.9.16, it keeps its place.
            // Its header is still checked.
            let mut broken = reached.or(before).is_some()
                && packet.data().is_some_and(|d| {
                    (adts_in && !whole_adts(d)) || (headed && crate::adts::AdtsFormat::parse(d).is_none())
                });
            let bare = packet.data().is_some_and(bare_adts);
            if adts_in && reached.or(before).is_some() && !broken && !bare {
                if let Some(dec) = tried_on.as_mut() {
                    broken = dec.send_packet(&packet).is_err() || dec.receive_frame(&mut tried_frame).is_err();
                    // Emptied: a damaged frame that decodes all the same can
                    // leave its rest inside, and the whole frame after it
                    // failed on that and was left out in its place. So did
                    // every third frame of several raw data blocks, which
                    // give sound one by one.
                    if !broken {
                        dec.flush();
                    }
                }
                if broken {
                    tried_on = try_on();
                }
            }
            // Said once a frame of the range comes after it, which is where
            // the silence goes in. Not of the last frame of a recording that
            // stops in the middle of one -- every broadcast recording, near
            // enough -- which is cut short and left out with nothing after
            // it: a whole recording's `.aac` said it had a damaged frame.
            //
            // Silence only where [`Gap::lay`] can make it in the shape of the
            // frame it goes in front of, the next whole one: not for a 2.1 or
            // 4.0 track (`channel_config` 0), whose hole is closed up and said
            // at the end, which the note contradicted.
            if broken {
                left_out.push(t);
                continue;
            }
            // The time before the file's first sound, where it is missing: see
            // [`LateStart`]. Not where a frame ran on up to this one (Vorbis
            // and Opus frames differ in length), but for a dropout's. Vorbis's
            // slip is no wait either: a clean .ogv said its sound started
            // 5 ms (16 at 16 kHz) after the pictures where a range opened on
            // such a frame.
            let ran_on = !dropped && before.is_some_and(|end| leads_into(end, t, slip));
            let own = lengths.again(&packet).filter(|&own| own > 0.0).map_or(dur, |own| own.min(dur));
            let late_by = late_start.by(t, ran_on).filter(|&by| first.is_none() && by > own / 2.0 + 1e-3);
            // The tail of a frame sent before the sound began is no frame to
            // open on after a silence: nothing plays it.
            if late_by.is_some() && late_start.adts && packet.data().is_some_and(|d| crate::adts::AdtsFormat::parse(d).is_none()) {
                continue;
            }
            // Nor at the opening of the file's first range, where nothing
            // goes before the frame that opens it, unless it opens late.
            let fills = packet.data().is_some_and(|d| gap.fills(d)) && (first.is_some() || written > 0.0 || late_by.is_some());
            for at in left_out.drain(..) {
                if let Gap::Silent { left, .. } = &mut *gap {
                    *(if fills { &mut left.0 } else { &mut left.1 }) += 1;
                }
                if fills {
                    crate::say!("note: a frame of the sound at {at:.3}s is damaged and was left out; silence is in its place.");
                } else {
                    crate::say!("note: a frame of the sound at {at:.3}s is damaged and was left out.");
                }
            }
            // **The range's opening frame stamped out of place**: more than
            // half a frame late after the frame passed over before it, with
            // the frame after it starting before its middle (the rule `stray`
            // below keeps inside a range). It is the frame that follows the
            // one passed over, wherever its stamp says. Where that instant is
            // before the range's opening it is passed over as that frame
            // would be, and the range opens on the frame after it, as an
            // undamaged recording's does; otherwise it opens the range there.
            // Taken at its stamp, every frame up to the stamp went as `behind`
            // it -- 91 ms of sound lost for a stamp 91 ms ahead, seconds for
            // seconds -- and the opening was counted that much late.
            //
            // In the output's first range too (nothing written yet): there a
            // stamp knocked past the range's end, let through by the end test
            // above, opened the range at that stamp, every frame after it
            // went as `behind` it, and the range's opening, counted seconds
            // late, was carried as drift into every later range (one frame
            // for `--keep 2-5 --keep 20-25` of a broadcast whose frame at
            // 2.005 s is stamped 23 s ahead).
            //
            // And where no frame was passed over before it -- a range from
            // the head of the file -- where the frame after it says: a whole
            // frame before that one, which starts at least half a frame
            // before this one's stamp (a repeated millisecond stamp, a
            // TrueHD unit's in Matroska, is not out of place). Taken at its
            // stamp, the first sound frame of a broadcast knocked 0.73 s
            // ahead lost the sound-only file the 0.73 s behind it, where the
            // cut with pictures has it.
            let mut head_stray = None;
            if first.is_none() && t - pick_from > dur / 2.0 + 1e-3 {
                let after_one = before.filter(|&b| t - b > whole / 2.0 + 1e-3);
                if after_one.is_some() || (before.is_none() && whole > 0.0) {
                    let laid = next_starts_before(&mut packets, &mut late, &mut due, &mut read_over, &mut ends, track, src, range.1, t + dur / 2.0);
                    let from_head = || {
                        let after = due.front()?.pts()? as f64 * in_tb - src.start_time;
                        (after <= t - whole / 2.0).then_some(after - whole)
                    };
                    // After the frame passed over, end to end -- unless the
                    // frame after it says a real hole comes first (the first
                    // frame after a dropout): then a whole frame before that
                    // one, as the cut lays it.
                    let past_a_hole = |b: f64| {
                        let after = due.front()?.pts()? as f64 * in_tb - src.start_time;
                        (after - whole - b > whole / 2.0 + 1e-3).then_some(after - whole)
                    };
                    let b = if laid {
                        match after_one {
                            Some(b) => Some(past_a_hole(b).unwrap_or(b)),
                            None => from_head(),
                        }
                    } else {
                        None
                    };
                    if let Some(b) = b {
                        if std::env::var("SMARTCUT_DEBUG").is_ok() {
                            crate::say!("  sound stamp {t:.4} out of place at the head of range {:.4}-{:.4}, belongs at {b:.4}", range.0, range.1);
                        }
                        if b + whole / 2.0 <= pick_from {
                            before = Some(b + whole);
                            dropped = false;
                            continue;
                        }
                        head_stray = Some(b);
                    }
                }
            }
            // Counted to where a frame stamped out of place belongs: laid from
            // there with nothing before it, a file whose first frame was
            // knocked ahead ran early by the whole of a late start.
            let late_by = match head_stray {
                Some(b) => late_start.by(b, false).filter(|&by| by > own / 2.0 + 1e-3),
                None => late_by,
            };
            if let Some(by) = late_by {
                written += late_start.lay(octx, by, packet.data().unwrap_or(&[]), track, own, clock)?;
            }
            if first.is_none() && owed > 0.0 {
                let next = packet.data().unwrap_or(&[]);
                let rewritten = mender.as_deref().is_some_and(|m| m.off_shape(next));
                if let Some(kept) = gap.lay(octx, owed, next, rewritten, track, written, clock)? {
                    written += kept;
                    kept_owed = true;
                }
            }
            // **The rest of a dropout the range opens inside**, passed over
            // above as starting more than half of itself before the range:
            // the frame after it is put at its own instant by the cut with
            // pictures, and here it went down where the range begins, the
            // rest of the range that much early (0.24 s, `--keep 9.2-12` of
            // an .mp4 whose sound drops out from 8.49 to 9.45 s) and the next
            // range opening as early on the sound the cut took away. Laid as
            // a hole at the range's head is where the file can keep one
            // (see [`Gap`]); counted as the dropout running on into this
            // frame (`head_owed`) either way, as it always was. Not at the
            // head of the file, whose first frame is counted where it falls
            // and laid with nothing before it (see `run`). Only where the
            // dropout runs on into this frame, as an MP4's does: one that
            // ends short of it is a hole `head_owed` takes off already, and
            // laid here as well it was counted twice.
            let runs_on = before.is_some_and(|end| end >= t - 2e-3);
            if first.is_none() && !late_start.waiting() && dropped && runs_on && written > 0.0 {
                let hole = t - pick_from;
                if hole > dur / 2.0 + 1e-3 {
                    let next = packet.data().unwrap_or(&[]);
                    let rewritten = mender.as_deref().is_some_and(|m| m.off_shape(next));
                    match gap.lay(octx, hole, next, rewritten, track, written, clock)? {
                        Some(kept) => written += kept,
                        None => closed_head += hole,
                    }
                }
            }
            // **And a dropout kept as a gap in the stamps**, which ends short
            // of this frame: an OBS .mkv whose microphone drops out, AC-3 or
            // E-AC-3 in an .mp4 (whose frames libavformat states at their
            // own length, the dropout left between them). The cut with
            // pictures puts this frame at its own instant, after the
            // silence; `head_owed` counted the silence off, so here the
            // frame went down where the range begins and the rest of the
            // file ran early by it (1.1 s, `--keep 2-5 --keep 6.4-10` of an
            // .mkv whose sound drops out from 6.0 to 7.5 s). Laid as a hole
            // where the file can keep one, and then not counted off: the
            // opening is told the frame before ran on into this one. Where
            // the file cannot keep it, closed up and counted as before. For a
            // recording joined on whose sound starts after its pictures as
            // well, and a gap longer than the read before the range; the
            // file's own first sound is [`LateStart`]'s. Not for a frame
            // whose stamp alone is out of place (the frame after it starts
            // before its middle: see `stray` below).
            let mut opening = match head_stray {
                Some(b) => (b, dur, Some(b)),
                None => (at, dur, before),
            };
            if first.is_none() && !late_start.waiting() && head_stray.is_none() && !runs_on && written > 0.0 {
                let hole = t - pick_from;
                if hole > dur / 2.0 + 1e-3 {
                    while due.is_empty() && !read_over {
                        read_on(&mut packets, &mut late, &mut due, &mut read_over, &mut ends, track.stream_index, src.start_time, range.1);
                    }
                    let stray = due
                        .front()
                        .and_then(|p| p.pts())
                        .is_some_and(|after| (after as f64 * in_tb - src.start_time) < t + dur / 2.0);
                    if !stray {
                        let next = packet.data().unwrap_or(&[]);
                        let rewritten = mender.as_deref().is_some_and(|m| m.off_shape(next));
                        // Not where nothing was laid: a hole shorter than half
                        // the silent frame a file with no clock is given (an
                        // E-AC-3 track of short frames into an `.eac3`) is
                        // closed up, and counted off as before.
                        let kept = gap.lay(octx, hole, next, rewritten, track, written, clock)?;
                        // Said of a real loss, not of stamps that wander
                        // (see `behind_by`).
                        if kept.is_none() && before.is_none_or(|end| t - end > (dur / 2.0).max(0.015)) {
                            closed_head += hole;
                        }
                        if let Some(kept) = kept.filter(|&k| k > 0.0) {
                            if std::env::var("SMARTCUT_DEBUG").is_ok() {
                                crate::say!("  sound head hole {:.4}-{:.4} in range {:.4}-{:.4} kept", pick_from, t, range.0, range.1);
                            }
                            written += kept;
                            opening.2 = Some(t);
                        }
                    }
                }
            }
            first.get_or_insert(opening);
            // A frame that starts before one the range has laid already: the
            // track's timestamps stepped back (a second or so before some
            // recorder seams, by a fifth or a third of a second), and what
            // follows is sound for instants already written. The picture writer
            // leaves it out as clashing with the last frame it wrote. Laid end to
            // end here, it put everything after it that much later -- and,
            // carried as drift, the next range opened that much late, on the
            // sound the cut kept. A millisecond's leeway for a clock that keeps
            // whole ones.
            if behind(latest, t) {
                if std::env::var("SMARTCUT_DEBUG").is_ok() {
                    crate::say!("  sound behind {:.4}-{:.4} in range {:.4}-{:.4}", t, t + dur, range.0, range.1);
                }
                continue;
            }
            let mut hole = hole_before(reached, t, dur);
            // Vorbis's slip, however short of half a frame: its blocks are
            // 512 and 1024 under 26 kHz, and it is an eighth of one there. Not
            // counted, the file stated 1 % less than it plays, and the next
            // range opened that much early (0.27 s after 30 s at 22.05 kHz).
            if let (Some(slip), Some(end)) = (slip, reached) {
                if hole <= 0.0 && (t - end - slip).abs() < 5e-4 {
                    hole = t - end;
                }
            }
            // **A hole that is only this frame's stamp.** One frame of a
            // damaged recording stamped ahead of where it belongs, by more than
            // half a frame or by seconds, with the frame after it stamped where
            // that one belongs: no sound is missing, and laid as a hole it put
            // the rest of the range that much late (silence for seconds in a
            // file with no clock), every frame up to the wild stamp passed over
            // as `behind` it. The frame after it starting before this one's
            // middle says so: then it goes down end to end, as it always did,
            // and its stamp is not counted. A real hole is followed by frames
            // that carry on from the frame after it.
            let mut stray = false;
            // Where the frame belongs, for `behind_by`: its stamp, or where
            // the frame after it says, where the stamp alone is out of place.
            let mut belongs = t;
            if hole > 0.0 {
                while due.is_empty() && !read_over {
                    read_on(&mut packets, &mut late, &mut due, &mut read_over, &mut ends, track.stream_index, src.start_time, range.1);
                }
                if let Some(after) = due.front().and_then(|p| p.pts()) {
                    let after = after as f64 * in_tb - src.start_time;
                    if after < t + dur / 2.0 {
                        if std::env::var("SMARTCUT_DEBUG").is_ok() {
                            crate::say!("  sound stamp {:.4} out of place in range {:.4}-{:.4}", t, range.0, range.1);
                        }
                        // A whole frame before the frame after it, as the cut
                        // lays it: end to end, unless the sound had a real
                        // hole before that (the first frame after a dropout
                        // or a recording's forward leap, its stamp knocked
                        // ahead), which stays a hole. End to end there, the
                        // frame went down before the hole, seconds early.
                        hole = hole_before(reached, after - dur, dur);
                        stray = true;
                        belongs = after - dur;
                    }
                }
            }
            // See `behind_by`: from the second frame laid, whose length the
            // Vorbis parser has from the frame before it. By where a frame
            // belongs: the second frame's stamp knocked 23 s ahead by a damaged
            // header (the rule above) put every frame after it 23 s behind its
            // own stamp, and a 2 s hole closed up in the range went unsaid.
            if laid_any {
                match lay_from {
                    Some(from) => {
                        if behind_by.len() == TRAIL {
                            behind_by.pop_front();
                        }
                        behind_by.push_back(belongs - from - laid_len);
                    }
                    None => lay_from = Some(belongs),
                }
                laid_len += vorbis_own.or_else(|| lengths.again(&packet)).filter(|&own| own > 0.0).map_or(dur, |own| own * held);
            }
            laid_any = true;
            if hole > 0.0 && std::env::var("SMARTCUT_DEBUG").is_ok() {
                crate::say!("  sound hole {:.4}-{:.4} in range {:.4}-{:.4}", t - hole, t, range.0, range.1);
            }
            // **The frames after a hole go where the recording has them, as
            // the picture writer puts them.** Laid end to end over it, the rest
            // of the range ran early by the hole: 62 ms after a broadcast's
            // switch from the programme before (three frames missing between
            // the two), against the cut with pictures and the recording alike.
            // Kept by the file's clock, or as silence where it has none; where
            // neither can be had, closed up and carried as before.
            //
            // **And a hole an MP4 keeps as the length of the frame before it.**
            // Its clock has no gaps, only lengths, so three frames missing are
            // one frame of 85 ms: no hole between the two, and a file with no
            // clock, which plays every frame for its own length, ran early by
            // the other 64 ms from there on (an `ffmpeg -c copy` .mp4 of a
            // broadcast, cut to an .aac). The frame went down for its own length
            // and the rest is laid with this frame's hole, once a frame
            // follows it -- or at the range's end, where none does (below).
            let owed = std::mem::take(&mut longer);
            if hole > 0.0 || owed > 0.0 {
                let next = packet.data().unwrap_or(&[]);
                let rewritten = mender.as_deref().is_some_and(|m| m.off_shape(next));
                match gap.lay(octx, hole + owed, next, rewritten, track, written - owed, clock)? {
                    Some(kept) => written += kept - owed,
                    // Just the slip (see `vorbis_slip`): no sound is missing,
                    // and the frame before was stated that much short of what
                    // it plays. Closed up, an `.ogg` of an `.ogv`'s Vorbis
                    // stated its pages earlier than the sound in them, by
                    // 1.3 s at the end of a minute.
                    None if slip.is_some_and(|s| (hole - s).abs() < 5e-4) => written += hole,
                    None => {
                        holes += hole;
                        closed_holes += hole;
                    }
                }
            }
            // **A hole an MP4 keeps as the length of the frame before it,
            // closed up**, for the run's note: Opus in an .mp4 whose sound
            // drops out (one packet stated two frames long, or seconds) went
            // into an .ogg as its own length, 0.37 s closed up over three
            // ranges and nothing said, where the same sound from an .mkv
            // said so. Not of AAC, whose length here is libavcodec's guess
            // from the track's (HE-AAC states its frames at either rate).
            if gap.closes() && track.codec != "aac" {
                if let Some(own) = lengths.again(&packet).filter(|&own| own > 0.0) {
                    if dur - own > own / 2.0 + 1e-3 {
                        closed_holes += dur - own;
                    }
                }
            }
            if gap.bare() {
                if let Some(own) = lengths.own(&packet) {
                    if dur - own > own / 2.0 + 1e-3 {
                        longer = dur - own;
                        longer_shape = packet.data().unwrap_or(&[]).to_vec();
                    }
                }
            }
            // A frame stamped half a frame or more before where the sound has
            // reached -- a damaged recording's repeated stamp, the frame before's
            // given again -- is not `behind` and goes down end to end like any
            // other: it reaches a frame on from there. Counted from its stamp it
            // reached nothing, the frame after it read as a hole of one frame
            // and went down a frame late, and the rest of the range with it: a
            // frame late more for every such stamp.
            reached = Some(match reached {
                Some(r) if stray => r + hole + dur,
                Some(r) if at <= r - dur / 2.0 => r + dur,
                Some(r) => r.max(at + dur),
                None => head_stray.unwrap_or(at) + dur,
            });
            last_dur = dur;
            if !stray && head_stray.is_none() {
                latest = Some(latest.map_or(t, |l| l.max(t)));
            }
            if need_sync {
                if !opens_on_sync(packet.data()) {
                    // Left out, but its instant is still spent, so what follows
                    // stays where the recording had it -- as the picture writer
                    // counts it.
                    //
                    // **Not in a file with no clock** (a bare `.thd`), which
                    // plays nothing for it: see `by_sync` above.
                    if matches!(gap, Gap::Timed) {
                        written += dur;
                    }
                    continue;
                }
                need_sync = false;
            }
            // The frame a boundary falls inside, re-encoded beforehand with the
            // material outside the range silenced and the fade ridden over what
            // is kept. A guard is only used when it is what came before it.
            let patch = patches
                .frames
                .get(&pts)
                .filter(|p| p.after.is_none() || p.after == *prev)
                .filter(|_| mender.as_deref().is_none_or(|m| m.fits_patch(packet.data().unwrap_or(&[]))));
            let patched = patch.is_some();
            let packet = match patch {
                Some(p) => {
                    let mut patched = ff::Packet::copy(&p.bytes);
                    patched.set_flags(ff::packet::Flags::KEY);
                    patched.set_duration(packet.duration());
                    patched
                }
                None => packet,
            };
            *prev = Some(pts);
            if let Some(m) = mender.as_deref_mut() {
                let data = packet.data().unwrap_or(&[]);
                if !patched && m.off_shape(data) {
                    let tag = (written, dur, packet.duration());
                    let ready = m.take(&src.input.url, track.stream_index, data, t, dur, tag);
                    write_mended(octx, ready, clock)?;
                    written += plays;
                    continue;
                }
                let ready = m.through(data, t, dur);
                write_mended(octx, ready, clock)?;
            }
            MP3_SEAMS.with(|seams| {
                if let Some(seams) = seams.borrow_mut().as_mut() {
                    let lean = patches.frames.get(&pts).and_then(|p| p.lean.as_ref());
                    seams.next_is(patches.owed.get(&pts).filter(|_| !patched), lean.filter(|_| patched));
                }
            });
            write_copied(octx, packet, written, dur, clock)?;
            written += plays;
        }
        // Nothing of the track at all after the seek: past all of it.
        if again && !met {
            if std::env::var("SMARTCUT_DEBUG").is_ok() {
                crate::say!("  sound read again by the track: none in range {:.4}-{:.4}", range.0, range.1);
            }
            by_track = true;
            tried = true;
            continue 'read;
        }
        packets.finished()?;
        // **The range's last frame stated longer than itself**, a dropout
        // running on to the range's end (see `dur` above): `written` counts
        // it, and a file with no clock plays nothing for it unless it is laid
        // -- the next range came that much early in an `.aac`. Laid as a hole
        // between two frames of the range is.
        if longer > 0.0 {
            let rewritten = mender.as_deref().is_some_and(|m| m.off_shape(&longer_shape));
            if let Some(kept) = gap.lay(octx, longer, &longer_shape, rewritten, track, written - longer, clock)? {
                written += kept - longer;
            }
        }
        // The middle of what was measured last, up to the holes closed up.
        let mut trail: Vec<f64> = behind_by.into_iter().collect();
        trail.sort_by(f64::total_cmp);
        // Or the holes themselves where the stamps are a transport stream's,
        // which do not wander: the middle left out what was lost in a range's
        // last second or so, 0.13 s said of 0.30.
        let lost = if headed {
            closed_holes
        } else {
            trail.get(trail.len() / 2).copied().unwrap_or(0.0).clamp(0.0, closed_holes)
        };
        // However the read ended: on a frame past the range, on the pictures
        // passing it with none (the track gone for more than five seconds),
        // or with the recording.
        let broke = breaks_off(reached.unwrap_or(range.0), range.1, last_dur);
        return Ok((written, first, holes, kept_owed, lost + closed_head, broke));
    }
}

/// Whether a frame ending at `end` runs on into the one stamped `t`: to within
/// the 2 ms a container rounds by, or short of it by just `slip` (see
/// [`vorbis_slip`]).
fn leads_into(end: f64, t: f64, slip: Option<f64>) -> bool {
    end >= t - 2e-3 || slip.is_some_and(|s| (t - end - s).abs() < 5e-4)
}

/// How far libavformat stamps a frame of Ogg Vorbis past where it begins at a
/// long block followed by a short one: (long - short) / 4 samples, 448 of
/// them (10 ms at 44.1 kHz) with libvorbis's 256 and 2048. Read as a hole,
/// but nothing is missing: the block before is stated as much too short, so
/// the slip is counted as time the file has, and not told to the run -- a
/// clean 44.1 kHz .ogv has one every few frames (0.76 s of them in 18 s). A
/// lost packet leaves short/2, (short + long)/4 or long/2 samples, never
/// this. `None` for any other track. See `behind_by` in [`take_range`].
fn vorbis_slip(par: Option<&ff::codec::Parameters>) -> Option<f64> {
    let par = par.filter(|p| p.id() == ff::codec::Id::VORBIS)?;
    // SAFETY: the extradata is read within its stated size.
    let (extra, rate) = unsafe {
        let p = par.as_ptr();
        let size = usize::try_from((*p).extradata_size).ok()?;
        if (*p).extradata.is_null() || size == 0 {
            return None;
        }
        (std::slice::from_raw_parts((*p).extradata, size), (*p).sample_rate)
    };
    // The identification header, wherever the headers' lacing puts it: its
    // block sizes are the byte 28 bytes in, as two powers of two.
    let at = extra.windows(7).position(|w| w == b"\x01vorbis")?;
    let sizes = *extra.get(at + 28)?;
    let (short, long) = (1u32 << (sizes & 0x0F), 1u32 << (sizes >> 4));
    (rate > 0 && long > short).then(|| f64::from((long - short) / 4) / f64::from(rate))
}

/// How many of a range's last frames [`take_range`] reads how far the sound
/// has fallen behind from (`behind_by`): about a second of AAC, Opus or
/// Vorbis.
const TRAIL: usize = 64;

/// One step of [`take_range`]'s read: the next packet read, a frame of the
/// track handed to `due` (through `late`), the read over where the pictures
/// have passed the range's `end` by enough or the file ends.
#[allow(clippy::too_many_arguments)]
fn read_on(
    packets: &mut crate::input::Packets<'_>,
    late: &mut crate::input::LateFrames,
    due: &mut std::collections::VecDeque<ff::Packet>,
    read_over: &mut bool,
    ends: &mut TrackStop,
    stream_index: usize,
    start_time: f64,
    end: f64,
) {
    match packets.next() {
        Some((stream, packet)) if stream.index() != stream_index => {
            if ends.picture(crate::audio::read_reached(&stream, &packet, start_time), end) {
                *read_over = true;
                due.extend(late.rest().into_iter().map(|(_, p)| p));
            }
        }
        Some((stream, packet)) => {
            ends.sound(packet.pts().map(|p| p as f64 * f64::from(stream.time_base()) - start_time));
            due.extend(late.pass(0, packet).into_iter().flatten())
        }
        None => {
            *read_over = true;
            due.extend(late.rest().into_iter().map(|(_, p)| p));
        }
    }
}

/// Whether the track's next frame, read on to it, starts before `before` and
/// inside the range that ends at `end`: that the frame just read is stamped
/// out of place. See `stray` in [`take_range`].
#[allow(clippy::too_many_arguments)]
fn next_starts_before(
    packets: &mut crate::input::Packets<'_>,
    late: &mut crate::input::LateFrames,
    due: &mut std::collections::VecDeque<ff::Packet>,
    read_over: &mut bool,
    ends: &mut TrackStop,
    track: &AudioInfo,
    src: &Source,
    end: f64,
    before: f64,
) -> bool {
    while due.is_empty() && !*read_over {
        read_on(packets, late, due, read_over, ends, track.stream_index, src.start_time, end);
    }
    due.front().and_then(|p| p.pts()).is_some_and(|after| {
        let after = after as f64 * track.time_base - src.start_time;
        after < before && after < end
    })
}

/// In what a clip's track differs from the master's, as far as the two say it
/// on their face, in [`crate::conform::Mismatch::describe`]'s words.
fn track_unlike(ours: &AudioInfo, theirs: &AudioInfo) -> Vec<String> {
    [
        (theirs.codec != ours.codec)
            .then(|| format!("audio codec: {} vs {}", ours.codec, theirs.codec)),
        (theirs.sample_rate != ours.sample_rate)
            .then(|| format!("sample rate: {} Hz vs {} Hz", ours.sample_rate, theirs.sample_rate)),
        (theirs.channels != ours.channels)
            .then(|| format!("channels: {} vs {}", ours.channels, theirs.channels)),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Half the longest a TrueHD or MLP stream goes between two major syncs, in
/// seconds, and a little: 128 access units of 40 samples at 44.1 kHz are
/// 0.116 s. See `by_sync` in [`take_range`].
const HALF_A_SYNC: f64 = 0.06;

/// The longest a run of frames stamped ahead together can be, in seconds:
/// what one packet of a transport stream carries. Broadcasts put up to six
/// frames of AAC in one (0.13 s); FFmpeg's muxer closes one after 0.35 s.
const ONE_PES: f64 = 0.5;

/// What [`knocked_together`] makes of a run of frames.
#[derive(Debug, PartialEq)]
pub(crate) enum Knocked {
    /// The frames given do not say yet: ask again with the next one.
    Unknown,
    No,
    /// The first so many are stamped this many seconds ahead.
    Back(usize, f64),
}

/// **Whether the first frames of `run` were stamped ahead together**: the
/// (start, length) of a frame that does not carry on from the one before it,
/// which ended at `reached`, and of the frames after it.
///
/// A transport stream states one time for a whole packet of sound, and
/// several stations put six frames in each. One bit of it wrong, and all six
/// are stamped ahead, each carrying on from the one before; the frame after
/// them is where it belongs. Taken as they came, six frames past the range's
/// end ended it (up to a whole range silent), and inside it every frame up
/// to that time was left out as already written. The frame that steps back
/// says where they belong: end to end up to it.
///
/// Not a clock that really leaps, or a dropout: nothing steps back there
/// within [`ONE_PES`]. Nor one that steps back over sound already read. Nor a
/// frame on its own, which `stray` in [`take_range`], and the cut's
/// `take_audio`, know what to do with.
pub(crate) fn knocked_together(reached: Option<f64>, run: &[(f64, f64)]) -> Knocked {
    let (mut end, mut long) = (None::<f64>, 0.0);
    for (n, &(t, dur)) in run.iter().enumerate() {
        if dur <= 0.0 {
            return Knocked::No;
        }
        let leeway = dur / 2.0 + 1e-3;
        if let Some(end) = end {
            if end - t > leeway {
                let fits = reached.is_none_or(|r| t - long > r - leeway);
                return if n > 1 && fits { Knocked::Back(n, end - t) } else { Knocked::No };
            }
            if t - end > leeway {
                return Knocked::No;
            }
        }
        end = Some(t + dur);
        long += dur;
    }
    if long > ONE_PES { Knocked::No } else { Knocked::Unknown }
}

/// Take `by` seconds off a packet's times, in ticks of `tb`.
pub(crate) fn put_back(packet: &mut ff::Packet, by: f64, tb: f64) {
    let ticks = (by / tb).round() as i64;
    packet.set_pts(packet.pts().map(|p| p - ticks));
    packet.set_dts(packet.dts().map(|p| p - ticks));
}

/// When a read for a sound track's range is over by the pictures: once they
/// are shown well past the range's end with nothing more of the track come,
/// which is how a track with nothing after the range says so.
///
/// **Well past it by the pictures' own lead.** Five seconds was the leeway
/// for a transport stream's pictures carried a little ahead of their sound;
/// an encode that holds its pictures back (x264 with many B pictures at one
/// picture a second) has them stored most of half a minute ahead of it, and
/// the read ended there: a sound-only file of `--keep 10-30` was 18.4 s. So
/// the most the pictures have run ahead of the track's frames so far is
/// added, held to [`crate::index::OUT_OF_PLACE`].
///
/// **And past one picture whose time alone is damage**
/// ([`crate::index::PastStop`]): one key picture's decode time knocked 46.6 s
/// ahead by reception, ten seconds before the end of a range, ended the read
/// there, and the sound-only file was 19.1 s of the cut's 30.
///
/// **And for longer while a track met in this read is short of the end**, up
/// to [`GONE`] of pictures with none of it, as the cut with pictures reads on
/// (`STILL_ARRIVING` in [`crate::cut`]): a transport stream's reader hands a
/// packet of sound over when the next one begins, so the frames in the last
/// one before a dropout of more than five seconds had not been handed over
/// yet, and up to 0.17 s of kept sound in front of the dropout was left out.
/// At a few pictures a second the wait is counted in pictures
/// ([`crate::cut::GONE_QUIET`]), and a track not met yet is waited for as
/// well: see [`crate::cut::SoundRead`].
///
/// None of these moves where an ordinary read ends: it ends on the first frame
/// of the track past the range, long before the pictures are past it.
#[derive(Default)]
pub(crate) struct TrackStop {
    past: crate::index::PastStop,
    /// The latest picture time read that ended nothing.
    pictures: Option<f64>,
    /// How far the pictures have been read ahead of the track's frames.
    lead: f64,
    /// The track's last frame, and the pictures' time and count when it was
    /// read.
    heard: Option<(f64, f64, usize)>,
    /// The first picture's time, and how many have been read.
    first: Option<f64>,
    count: usize,
    /// Whether the read waits for a track gone quiet. The preview's do not:
    /// its meter asks many times a second.
    waits: bool,
}

/// How long a track met in a read is waited for past the range's end, in the
/// pictures' time since its last frame. See [`TrackStop`].
const GONE: f64 = 30.0;

impl TrackStop {
    /// A picture read at `t`: whether the read for a range ending at `end`
    /// is over.
    pub(crate) fn picture(&mut self, t: Option<f64>, end: f64) -> bool {
        let Some(t) = t else { return false };
        let first = *self.first.get_or_insert(t);
        self.count += 1;
        let stop = end + 5.0 + self.lead;
        if self.past.ends(t, stop, t >= stop) {
            // On to where the cut with pictures would give the track up.
            let near = t <= end + crate::cut::LAGGING;
            let slow = near && t - first >= crate::cut::SLOW * self.count as f64;
            let quiet = self.count <= crate::cut::GONE_QUIET;
            let waited = self.heard.map_or(slow && quiet, |(at, when, count)| {
                at < end
                    && (t - when <= GONE || (near && self.count - count <= crate::cut::GONE_QUIET))
            });
            return !(self.waits && waited);
        }
        if t < stop {
            self.pictures = Some(self.pictures.map_or(t, |p| p.max(t)));
        }
        false
    }

    /// A frame of the track read at `t`.
    pub(crate) fn sound(&mut self, t: Option<f64>) {
        if let (Some(p), Some(t)) = (self.pictures, t) {
            self.lead = self.lead.max((p - t).min(crate::index::OUT_OF_PLACE));
            self.heard = Some((t, p, self.count));
        }
    }
}

/// How much sound the track is missing just before a frame of a range,
/// after the frame before it in the same range ended at `reached`: nothing
/// where it runs on, within the rounding of a clock that keeps whole
/// milliseconds and of timestamps that wander a little; the gap where it is
/// more than half the frame (the bound `head_owed` keeps at a range's head).
fn hole_before(reached: Option<f64>, t: f64, dur: f64) -> f64 {
    match reached {
        Some(end) if t - end > dur / 2.0 + 1e-3 => t - end,
        _ => 0.0,
    }
}

/// A frame of silence and how long it lasts, in seconds.
type Silent = (Vec<u8>, f64);

/// The muxers whose files keep a time for every frame: libavformat's names
/// for an MP4 and its kin, and the others. A program stream times the first
/// frame that opens in each of its packets, and so a hole; the rest time every
/// frame. **Every one of them that a cut can be written as**: left off, a file
/// had the next range open on sound the cut had taken away after a range whose
/// sound stopped early (0.33 s of it in an .mpg, .vob, .wmv, .nut or .f4v,
/// none in the same cut's .mkv).
const MP4S: [&str; 8] = ["mp4", "mov", "ipod", "3gp", "3g2", "psp", "ismv", "f4v"];
const TIMED: [&str; 12] =
    ["matroska", "webm", "mpegts", "mpeg", "vob", "dvd", "svcd", "vcd", "nut", "asf", "asf_stream", "flv"];

/// What a hole between two frames of a range is laid as.
///
/// The picture writer puts every frame at its own instant, so a hole in the
/// track inside a range stays a hole: a gap in the stamps of an MP4, a
/// Matroska file or a transport stream. This file keeps it the same way
/// where its container keeps a time for every frame. A bare stream (`.aac`,
/// `.ac3`, `.mp2` ...) keeps none, and frames written one after another are
/// played one after another; the hole is laid there as frames of silence of
/// the codec's own, which is what a player of the cut's transport stream
/// gives for the gap. A file with no clock whose codec has no encoder here
/// to make silence with (and HE-AAC, whose frames a plain AAC one does not
/// sit among) closes the hole up, as every file used to.
enum Gap {
    Closed,
    Timed,
    /// Linear PCM in a `.mov` or `.mp4`: libavformat writes samples of one
    /// size end to end and passes over the stamps between them, so the hole
    /// is laid as samples of silence, as the cut with pictures lays it
    /// ([`crate::cut::Untimed`]). Left to the stamps it was closed up and
    /// everything after it played that much early: 6 s of pictures whose PCM
    /// ends at 5.4 s, joined to itself, by 0.6 s from there on.
    Samples(crate::cut::Untimed),
    Silent {
        id: ff::codec::Id,
        bit_rate: usize,
        /// The track's own arrangement of its channels, where it names one.
        keep: Option<ff::channel_layout::ChannelLayout>,
        /// The frame of silence for each shape, once it has been made, or
        /// that it cannot be: its bytes and how long it lasts.
        made: std::collections::HashMap<(u16, u32), Option<Silent>>,
        /// The damaged frames left out so far: those with silence in their
        /// place, and those with none. See `adts_in` in [`take_range`].
        left: (usize, usize),
    },
}

impl Gap {
    fn of(
        octx: &ff::format::context::Output,
        reencoded: bool,
        target: ff::codec::Id,
        params: &ff::codec::Parameters,
        bit_rate: usize,
    ) -> Self {
        use ff::codec::Id;
        // A re-encoded track has its holes filled by the re-encoder.
        if reencoded {
            return Gap::Closed;
        }
        let format = octx.format();
        if keeps_times(format.name()) {
            let written = octx.stream(0).map(|s| s.parameters());
            return written
                .and_then(|p| crate::cut::Untimed::of(format.name(), &p))
                .map_or(Gap::Timed, Gap::Samples);
        }
        let bare = format.flags().contains(ff::format::Flags::NO_TIMESTAMPS);
        // FF_PROFILE_AAC_HE and _HE_V2.
        let he = target == Id::AAC && matches!(unsafe { (*params.as_ptr()).profile }, 4 | 28);
        if bare && !he && matches!(target, Id::AAC | Id::AC3 | Id::EAC3 | Id::MP2 | Id::MP3) {
            let keep = crate::audio::layout_of(params);
            Gap::Silent { id: target, bit_rate, keep, made: Default::default(), left: (0, 0) }
        } else {
            Gap::Closed
        }
    }

    /// Whether holes are laid as frames of silence: a file with no clock.
    fn bare(&self) -> bool {
        matches!(self, Gap::Silent { .. })
    }

    /// Whether every hole is closed up.
    fn closes(&self) -> bool {
        matches!(self, Gap::Closed)
    }

    /// Whether a hole before the frame `next` is laid as silence, by the
    /// shape [`Gap::lay`] reads off an ADTS header (for what a note says).
    fn fills(&self, next: &[u8]) -> bool {
        match self {
            Gap::Closed => false,
            Gap::Timed | Gap::Samples(_) => true,
            Gap::Silent { id, .. } => {
                *id != ff::codec::Id::AAC
                    || crate::adts::AdtsFormat::parse(next)
                        .is_none_or(|f| f.profile == 1 && matches!(f.channel_config, 1..=7))
            }
        }
    }

    /// Lay a hole of `hole` seconds before the frame `next`, the sound
    /// having reached `at`. How much of it the file now holds, or `None`
    /// where it is closed up.
    ///
    /// `rewritten`: `next` is of another shape than the file's one, which
    /// the [`crate::audio::Mender`] writes such frames again in (a `.latm`).
    /// Silence in `next`'s shape would not be, and among the mended frames
    /// it did not decode (three frames of stereo in a 5.1 `.latm` at a
    /// broadcast's switch), so that hole is closed up as before.
    #[allow(clippy::too_many_arguments)]
    fn lay(
        &mut self,
        octx: &mut ff::format::context::Output,
        hole: f64,
        next: &[u8],
        rewritten: bool,
        track: &AudioInfo,
        at: f64,
        clock: Clock,
    ) -> Result<Option<f64>> {
        let (id, bit_rate, keep, made) = match self {
            Gap::Closed => return Ok(None),
            Gap::Timed => return Ok(Some(hole)),
            Gap::Samples(run) => {
                let mut left = (hole * run.rate).round().max(0.0) as usize;
                if std::env::var("SMARTCUT_DEBUG").is_ok() {
                    crate::say!("  sound hole of {hole:.4}s laid as {left} sample(s) of silence");
                }
                let mut from = at;
                while left > 0 {
                    let count = left.min(1024);
                    let secs = count as f64 / run.rate;
                    let mut packet = ff::Packet::copy(&vec![run.silence; count * run.sample]);
                    packet.set_flags(ff::packet::Flags::KEY);
                    write_copied(octx, packet, from, secs, clock)?;
                    from += secs;
                    left -= count;
                }
                return Ok(Some(hole));
            }
            Gap::Silent { .. } if rewritten => return Ok(None),
            Gap::Silent { id, bit_rate, keep, made, .. } => (*id, *bit_rate, *keep, made),
        };
        // An ADTS frame says its own shape, which at a switch between
        // programmes is not the track's; the silence is the next frame's,
        // under its header. LC only: see `of`.
        let adts = (id == ff::codec::Id::AAC).then(|| crate::adts::AdtsFormat::parse(next)).flatten();
        let shape = match adts {
            Some(f) if f.profile != 1 => return Ok(None),
            Some(f) => {
                let Some(channels) = aac_channels(f.channel_config) else { return Ok(None) };
                let Some(&rate) = AAC_RATES.get(usize::from(f.sampling_index)) else {
                    return Ok(None);
                };
                (channels, rate)
            }
            None => (track.channels, track.sample_rate),
        };
        let silent = made
            .entry(shape)
            .or_insert_with(|| silent_frame(id, shape.0, shape.1, bit_rate, keep, next.get(3).copied()))
            .clone();
        let Some((payload, secs)) = silent else { return Ok(None) };
        let count = (hole / secs).round() as usize;
        let bytes = match adts {
            Some(f) => f.wrap(&filled_aac(&payload, next.len().saturating_sub(crate::adts::HEADER_LEN))),
            None if id == ff::codec::Id::AAC => filled_aac(&payload, next.len()),
            None => payload,
        };
        for n in 0..count {
            let mut packet = ff::Packet::copy(&bytes);
            packet.set_flags(ff::packet::Flags::KEY);
            write_copied(octx, packet, at + n as f64 * secs, secs, clock)?;
        }
        if std::env::var("SMARTCUT_DEBUG").is_ok() {
            crate::say!("  sound hole of {hole:.4}s laid as {count} frame(s) of silence");
        }
        Ok(Some(count as f64 * secs))
    }
}

/// **The time before the file's first sound**, where the recording's sound
/// starts after the pictures the ranges keep: laid as silence, as a
/// re-encoded file has it, so that the file lines up with the cut. Copied
/// sound opened on its first frame, and all of it ran early by that much,
/// with nothing said (0.5 s of an .mp4 whose sound starts 0.5 s in).
///
/// As frames of silence, also in a file with a clock: a gap in front of the
/// first frame is no hole to a player, which starts a file of sound alone
/// where its sound does (and a `.ts`, whose clock starts anywhere, cannot
/// say there is one). Where no silent frame of the track's kind can be made
/// (see [`lays_silence_first`]) such a file still has its first frame
/// stamped where it belongs, any other is as it was, and either is said.
///
/// Up to half a frame late is the ordinary rounding of where frames fall,
/// and lays nothing.
struct LateStart {
    id: ff::codec::Id,
    bit_rate: usize,
    keep: Option<ff::channel_layout::ChannelLayout>,
    /// Channels and rate of AAC with no ADTS headers, where they are known.
    raw: Option<(u16, u32)>,
    /// Whether the track is ADTS-framed AAC.
    adts: bool,
    /// Whether silence can be laid at all, and whether the file has a clock.
    makes: bool,
    timed: bool,
    /// The channel configuration the file's frames are all written in, where
    /// it holds one alone (a `Mender`'s).
    shape: Option<u8>,
    /// While nothing of the track is laid: how long the cut has run before
    /// this range, and where it opens the range (`None`: it has none of it).
    wait: Option<(f64, Option<f64>)>,
    /// Whether the time is in the file.
    kept: bool,
    /// How much of it only the first frame's stamp says, and how much nothing.
    stamped: f64,
    lost: f64,
}

/// Whether a file of sound alone, of this codec in this container, is given
/// silence where its sound starts late ([`LateStart`]): asked by the check
/// after the run too, of the output's own track. Not HE-AAC, whose frames a
/// plain AAC one does not sit among, nor AAC naming its channels by a
/// program config element. Not E-AC-3 in an MP4, whose description is taken
/// from the first frame and would lose the recording's (Atmos).
pub(crate) fn lays_silence_first(mp4: bool, par: &ff::codec::Parameters) -> bool {
    use ff::codec::Id;
    // SAFETY: the parameters are only read.
    let (profile, channels) = unsafe { ((*par.as_ptr()).profile, (*par.as_ptr()).ch_layout.nb_channels) };
    match par.id() {
        Id::AAC => {
            !matches!(profile, 4 | 28) && (extradata(par).is_empty() || asc_shape(extradata(par)).is_some())
        }
        Id::AC3 | Id::MP2 | Id::MP3 => true,
        Id::EAC3 => !mp4,
        Id::OPUS => matches!(channels, 1 | 2),
        id => zeroed(id).is_some(),
    }
}

/// Bytes in a sample of the linear PCM whose silence is all noughts.
fn zeroed(id: ff::codec::Id) -> Option<usize> {
    use ff::codec::Id;
    match id {
        Id::PCM_S8 => Some(1),
        Id::PCM_S16LE | Id::PCM_S16BE => Some(2),
        Id::PCM_S24LE | Id::PCM_S24BE => Some(3),
        Id::PCM_S32LE | Id::PCM_S32BE | Id::PCM_F32LE | Id::PCM_F32BE => Some(4),
        Id::PCM_F64LE | Id::PCM_F64BE => Some(8),
        _ => None,
    }
}

fn extradata(par: &ff::codec::Parameters) -> &[u8] {
    // SAFETY: read within its stated size, and borrowed from the parameters.
    unsafe {
        let p = par.as_ptr();
        match usize::try_from((*p).extradata_size) {
            Ok(size) if size > 0 && !(*p).extradata.is_null() => std::slice::from_raw_parts((*p).extradata, size),
            _ => &[],
        }
    }
}

/// The rates an AAC header names by number.
const AAC_RATES: [u32; 13] =
    [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];

/// The channels an AAC `channel_config` names.
fn aac_channels(config: u8) -> Option<u16> {
    match config {
        c @ 1..=6 => Some(u16::from(c)),
        7 => Some(8),
        _ => None,
    }
}

/// Channels and rate of an AudioSpecificConfig, where a plain frame of 1024
/// samples sits among its frames: LC, its channels named by number, no SBR
/// said after it.
fn asc_shape(asc: &[u8]) -> Option<(u16, u32)> {
    let (&a, &b) = (asc.first()?, asc.get(1)?);
    let sbr = asc.get(2..5).is_some_and(|x| x[0] == 0x56 && x[1] == 0xE5 && x[2] & 0x80 != 0);
    if a >> 3 != 2 || b & 0x04 != 0 || sbr {
        return None;
    }
    let rate = *AAC_RATES.get(usize::from((a & 7) << 1 | b >> 7))?;
    Some((aac_channels((b >> 3) & 0x0F)?, rate))
}

impl LateStart {
    fn new(
        octx: &ff::format::context::Output,
        id: ff::codec::Id,
        params: &ff::codec::Parameters,
        bit_rate: usize,
        framing: Option<crate::aac::Framing>,
    ) -> Self {
        let format = octx.format();
        let any = |of: &[&str]| format.name().split(',').any(|n| of.contains(&n));
        let mp4 = any(&MP4S);
        LateStart {
            id,
            bit_rate,
            keep: crate::audio::layout_of(params),
            raw: asc_shape(extradata(params)),
            adts: id == ff::codec::Id::AAC && matches!(framing, Some(crate::aac::Framing::Adts(_))),
            makes: lays_silence_first(mp4, params),
            timed: mp4 || any(&TIMED),
            shape: None,
            wait: None,
            kept: false,
            stamped: 0.0,
            lost: 0.0,
        }
    }

    fn arm(&mut self, wait: Option<(f64, Option<f64>)>) {
        self.wait = wait;
        self.kept = false;
    }

    /// Whether the file's first sound is still to come.
    fn waiting(&self) -> bool {
        self.wait.is_some()
    }

    /// How long the cut has run without the track where its frame at `t` is
    /// the first. `ran_on`: the frame before it, passed over, ran on into it,
    /// and nothing is missing in this range.
    fn by(&self, t: f64, ran_on: bool) -> Option<f64> {
        let (blank, opens) = self.wait?;
        Some(blank + opens.filter(|_| !ran_on).map_or(0.0, |from| (t - from).max(0.0)))
    }

    /// The silent frame that goes before `next`, `secs` long as the track's
    /// are. `said`: the track's bit rate, where the recording states it.
    fn frame(&self, next: &[u8], (channels, rate): (u16, u32), secs: f64, said: Option<usize>) -> Option<Silent> {
        use ff::codec::Id;
        if !self.makes {
            return None;
        }
        if self.id == Id::OPUS {
            // 20 ms of silence as every Opus encoder's own reads: fullband,
            // mono or stereo.
            return Some((vec![if channels == 1 { 0xF8 } else { 0xFC }, 0xFF, 0xFE], 0.02));
        }
        if self.id != Id::AAC {
            return silent_frame(self.id, channels, rate, self.bit_rate, self.keep, next.get(3).copied());
        }
        let adts = if self.adts {
            let mut header = crate::adts::AdtsFormat::parse(next).filter(|f| f.profile == 1)?;
            header.channel_config = self.shape.unwrap_or(header.channel_config);
            Some(header)
        } else {
            None
        };
        let (channels, rate) = match adts {
            Some(f) => (aac_channels(f.channel_config)?, *AAC_RATES.get(usize::from(f.sampling_index))?),
            None => self.raw?,
        };
        let (bytes, long) = silent_frame(self.id, channels, rate, self.bit_rate, None, None)?;
        // HE-AAC its container does not say is: frames twice as long.
        if secs > long * 1.5 && secs < long * 2.5 {
            return None;
        }
        // In a file with no clock, of about the size the track's frames are:
        // see [`filled_aac`]. By the track's rate where it is stated, for a
        // track whose first frame is an encoder's near-empty one.
        let bytes = if self.timed {
            bytes
        } else {
            let head = if adts.is_some() { crate::adts::HEADER_LEN } else { 0 };
            let usual = said.map_or(0, |r| (r as f64 * long / 8.0) as usize).min(768 * usize::from(channels));
            filled_aac(&bytes, next.len().saturating_sub(head).max(usual))
        };
        Some((adts.map_or(bytes.clone(), |f| f.wrap(&bytes)), long))
    }

    /// Lay `by` seconds before the file's first frame, `next`. How far the
    /// file has reached.
    fn lay(
        &mut self,
        octx: &mut ff::format::context::Output,
        by: f64,
        next: &[u8],
        track: &AudioInfo,
        secs: f64,
        clock: Clock,
    ) -> Result<f64> {
        let mut silent: Vec<(Vec<u8>, f64)> = Vec::new();
        if let Some(sample) = zeroed(self.id).filter(|_| self.makes) {
            let rate = f64::from(track.sample_rate.max(1));
            let mut left = (by * rate).round() as usize;
            while left > 0 {
                let n = left.min(1024);
                silent.push((vec![0; n * sample * usize::from(track.channels)], n as f64 / rate));
                left -= n;
            }
        } else if let Some((bytes, long)) = self.frame(next, (track.channels, track.sample_rate), secs, track.bit_rate) {
            silent = vec![(bytes, long); (by / long).round() as usize];
        } else if self.timed {
            self.stamped = by;
            self.kept = true;
            return Ok(by);
        } else {
            self.lost = by;
            return Ok(0.0);
        }
        let mut at = 0.0;
        for (bytes, long) in &silent {
            let mut packet = ff::Packet::copy(bytes);
            packet.set_flags(ff::packet::Flags::KEY);
            write_copied(octx, packet, at, *long, clock)?;
            at += long;
        }
        if std::env::var("SMARTCUT_DEBUG").is_ok() {
            crate::say!("  sound starts {by:.4}s late: {} packet(s) of silence before it", silent.len());
        }
        self.kept = !silent.is_empty();
        Ok(at)
    }

    /// What the run says where no silence could be laid.
    fn said(&self, output: &str) -> Option<String> {
        if self.lost > 0.0 {
            return Some(format!(
                "note: the sound starts {:.3}s after the pictures, and no silence can be put before \
                 it in {output}, so it runs that much early. Written as .wav, the file keeps the time.",
                self.lost
            ));
        }
        (self.stamped > 0.0).then(|| {
            format!(
                "note: the sound starts {:.3}s after the pictures, and no silence can be put before \
                 it in {output}: its first frame is stamped that late, which a player may skip. \
                 Written as .wav, the file keeps the time.",
                self.stamped
            )
        })
    }
}

/// One frame of silence from `id`'s encoder in this shape, and how long it
/// lasts: taken from the middle of a few, past whatever the encoder opens
/// with. `None` where the encoder will not be opened so.
///
/// In the arrangement the frames around it have: `keep`, the track's own,
/// where it is of this many channels. Three channels are not one thing: an
/// AC-3 track of 3/0 or 2/2 got silence coded 2/0+LFE or 3/1, another
/// arrangement for those frames alone. And AAC's are the ones its
/// `channel_config` names, whatever `keep` says: three channels opened as
/// the 2.1 the count defaults to were coded with a program config element
/// of their own, under a header that said 3/0, and did not decode.
///
/// `theirs`: the fourth byte of the recording's MP3 frame it stands before,
/// whose bits it takes. FFmpeg's readers left out a bare .mp3's first frame
/// where that was one of ours saying otherwise, and the sound ran a frame
/// early: see [`crate::mp3_seam::says_as`].
fn silent_frame(
    id: ff::codec::Id,
    channels: u16,
    rate: u32,
    bit_rate: usize,
    keep: Option<ff::channel_layout::ChannelLayout>,
    theirs: Option<u8>,
) -> Option<Silent> {
    use ff::channel_layout::ChannelLayout;
    let codec = ff::encoder::find(id)?;
    let audio = codec.audio().ok()?;
    let format = audio.formats().and_then(|mut f| f.next())?;
    let want = match (id, channels) {
        (ff::codec::Id::AAC, 3) => ChannelLayout::SURROUND,
        (ff::codec::Id::AAC, _) => ChannelLayout::default(i32::from(channels)),
        _ => keep
            .filter(|l| l.channels() == i32::from(channels))
            .unwrap_or_else(|| ChannelLayout::default(i32::from(channels))),
    };
    let layout = match audio.channel_layouts().map(|l| l.collect::<Vec<_>>()) {
        Some(listed) if !listed.is_empty() && !listed.contains(&want) => {
            listed.into_iter().find(|l| l.channels() == i32::from(channels))?
        }
        _ => want,
    };
    let open = |bit_rate: usize| {
        let mut enc = ff::codec::context::Context::new_with_codec(codec).encoder().audio().ok()?;
        unsafe {
            (*enc.as_mut_ptr()).log_level_offset = ff::ffi::AV_LOG_ERROR;
        }
        enc.set_rate(rate as i32);
        enc.set_channel_layout(layout);
        enc.set_format(format);
        if bit_rate > 0 {
            enc.set_bit_rate(bit_rate);
        }
        enc.set_time_base(ff::Rational::new(1, rate as i32));
        let mut opts = ff::Dictionary::new();
        if id == ff::codec::Id::AAC {
            opts.set("aac_pns", "0");
        }
        // Each frame on its own, owing nothing to the frames before it.
        if id == ff::codec::Id::MP3 {
            opts.set("reservoir", "0");
            if theirs.is_some_and(|t| !crate::mp3_seam::joint(t)) {
                opts.set("joint_stereo", "0");
            }
        }
        enc.open_as_with(codec, opts).ok()
    };
    let mut enc = open(bit_rate).or_else(|| open(0))?;
    let size = usize::try_from(enc.frame_size()).ok().filter(|&s| s > 0)?;
    if enc.rate() != rate {
        return None;
    }
    let mut frame = ff::frame::Audio::new(format, size, layout);
    frame.set_rate(rate);
    unsafe {
        let f = frame.as_mut_ptr();
        ff::ffi::av_samples_set_silence(
            (*f).extended_data,
            0,
            size as i32,
            i32::from(channels),
            format.into(),
        );
    }
    let mut got = Vec::new();
    let mut packet = ff::Packet::empty();
    for n in 0..5 {
        frame.set_pts(Some((n * size) as i64));
        enc.send_frame(&frame).ok()?;
        while enc.receive_packet(&mut packet).is_ok() {
            got.extend(packet.data().filter(|d| !d.is_empty()).map(<[u8]>::to_vec));
        }
    }
    enc.send_eof().ok()?;
    while enc.receive_packet(&mut packet).is_ok() {
        got.extend(packet.data().filter(|d| !d.is_empty()).map(<[u8]>::to_vec));
    }
    let middle = got.len() / 2;
    got.into_iter().nth(middle).map(|mut bytes| {
        // Its spare bytes, which the recording's own next frame points back
        // into: see [`crate::audio::hush_mp3_spare`].
        if id == ff::codec::Id::MP3 {
            crate::audio::hush_mp3_spare(&mut bytes);
            // And as many of them as that frame may point back over.
            crate::audio::room_after_mp3(&mut bytes);
            if let Some(theirs) = theirs {
                crate::mp3_seam::says_as(&mut bytes, theirs);
            }
        }
        (bytes, size as f64 / f64::from(rate))
    })
}

/// `raw`, a raw AAC frame of ours, brought up to about `to` bytes (never
/// over) with fill elements, which decoders skip: `raw` itself where it is
/// that long already, or does not close as our encoder's frames do.
///
/// **For a file with no clock**, whose length FFmpeg's players reckon from
/// the bit rate at its head. A second of silent frames of a few bytes each
/// in front of ten minutes at 192 kbit/s had them say an hour and forty
/// minutes, and seek by that.
pub(crate) fn filled_aac(raw: &[u8], to: usize) -> Vec<u8> {
    // The frame closes on ID_END, three ones, and noughts up to the byte.
    let Some(&last) = raw.last().filter(|&&b| b != 0) else { return raw.to_vec() };
    let end = raw.len() * 8 - last.trailing_zeros() as usize;
    let bit = |n: usize| raw[n / 8] >> (7 - n % 8) & 1;
    if raw.len() + 2 > to || end < 3 || !(end - 3..end).all(|n| bit(n) == 1) {
        return raw.to_vec();
    }
    let mut bits: Vec<u8> = (0..end - 3).map(bit).collect();
    let mut put = |value: u32, n: u32| bits.extend((0..n).rev().map(|i| (value >> i & 1) as u8));
    let mut left = to - raw.len();
    while left >= 2 {
        // ID_FIL and its count: 4 bits, or 8 more from 15 on.
        let count = if left >= 17 { (left - 2).min(269) } else { (left - 1).min(14) };
        put(6, 3);
        if count >= 15 {
            put(15, 4);
            put(count as u32 - 14, 8);
            left -= count + 2;
        } else {
            put(count as u32, 4);
            left -= count + 1;
        }
        // EXT_FILL_DATA, as ISO 14496-3 spells it out.
        put(0x10, 8);
        (1..count).for_each(|_| put(0xA5, 8));
    }
    put(7, 3);
    bits.chunks(8).map(|c| c.iter().enumerate().fold(0, |b, (i, &v)| b | v << (7 - i))).collect()
}

/// Whether the cut writes the pictures of `reel` afresh to go in beside the
/// master's: by their shape, or because their codec's record is another. The
/// picture writer's own answer (`fits_of` in [`crate::cut`]).
fn written_afresh(master: &Source, reel: &Source) -> bool {
    crate::conform::fit(master, reel).video || crate::cut::record_unlike(master, reel).is_some()
}

/// Whether a frame of a range starts before the latest one the range laid
/// (`latest`) by more than a millisecond's rounding: a frame for instants
/// already written, which the picture writer leaves out as clashing. One
/// that starts after it is laid, as it is there, even where it overlaps.
/// TrueHD in Matroska hands frames over sharing a millisecond, or one
/// rounded a fraction of one before the frame ahead of it.
fn behind(latest: Option<f64>, t: f64) -> bool {
    latest.is_some_and(|l| t < l - 1e-3)
}

/// Whether a clock of `tb` seconds a tick counts every frame of sound at
/// `rate` in whole ticks: every codec's frame is a multiple of 8 samples. The
/// same rule as `whole_in_ticks` in [`crate::cut`].
fn whole_in_ticks(tb: f64, rate: i32) -> bool {
    let ticks = 8.0 / (tb * f64::from(rate));
    !ticks.is_finite() || (ticks - ticks.round()).abs() < 1e-6
}

/// A frame the container calls `said`, in whole ticks of `tb`, by its `own`
/// length or as many of it as the packet holds (HE-AAC's are two of the
/// core's); `said` where the two do not agree to a tick. The same rule as
/// `unrounded` in [`crate::cut`].
fn unrounded(said: f64, own: f64, tb: f64) -> f64 {
    let exact = own * (said / own).round();
    if own > 0.0 && (exact - said).abs() < tb { exact } else { said }
}

/// How long a frame really lasts, where the container's clock is too coarse
/// to say.
///
/// The frames are laid end to end by their lengths, so a length that is out
/// is out at every frame. Matroska keeps milliseconds: an AAC frame of 1024
/// samples at 48 kHz, 21.33 ms, comes back as 21, and a hundred seconds of
/// an .mkv's sound written as an .m4a said it was 98.4 -- every frame
/// stamped 1.6 % early, which is a track that runs ahead of any picture it
/// is put back beside. The codec knows the length from the frame itself; it
/// is taken where it rounds to what the container said, and only where the
/// container counts more coarsely than one sample, so a transport stream or
/// an MP4 is laid exactly as it was.
///
/// **Or in ticks a frame is no whole number of**, however fine: at 44.1 kHz
/// 1024 samples are 2089.8 of a transport stream's, handed over as 2089.
/// Summed, a range came out 9 microseconds a frame short, and every later
/// one opened that much earlier than the cut has it, 0.1 s for every five
/// minutes kept. The rule is `take_audio`'s in [`crate::cut`]. At 48 kHz
/// every frame is whole ticks, and nothing changes.
///
/// libavcodec answers for the codecs whose frames are all one length. FLAC,
/// Vorbis and Opus frames are not, and it answers nought for them: the
/// length is read from the frame here instead -- FLAC's header states its
/// block size, Opus's first byte its frame size and count, and a Vorbis
/// packet's mode names one of the two block sizes in the stream's setup
/// header, overlapped with the block before it. Without, an .mkv's FLAC came
/// out 0.5 % short of its samples, Vorbis 0.9 % and Opus in 2.5 ms frames a
/// fifth. DTS is read the same way, from its core header's block count and
/// rate: libavcodec answers nought for it too, and a DTS-HD Master Audio
/// track it states at 96 kHz carries 48 kHz core frames.
///
/// The picture writer asks the same question of the same frames -- see
/// `take_audio` in [`crate::cut`] -- and asks it here.
pub(crate) struct Lengths {
    par: Option<ff::codec::Parameters>,
    /// libavcodec's Vorbis parser, which keeps the size of the block before:
    /// fed every packet in order from wherever the read began.
    vorbis: *mut ff::ffi::AVVorbisParseContext,
    /// What that parser answered for the last packet it was fed, in seconds
    /// (nought where it could not say), until taken; `None` for any other
    /// track. See `behind_by` in [`take_range`].
    pub(crate) vorbis_last: Option<f64>,
}

impl Lengths {
    pub(crate) fn new(par: Option<ff::codec::Parameters>) -> Self {
        let vorbis = par
            .as_ref()
            .filter(|p| p.id() == ff::codec::Id::VORBIS)
            .map_or(std::ptr::null_mut(), |p| unsafe {
                let p = p.as_ptr();
                if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
                    std::ptr::null_mut()
                } else {
                    ff::ffi::av_vorbis_parse_init((*p).extradata, (*p).extradata_size)
                }
            });
        Lengths { par, vorbis, vorbis_last: None }
    }

    pub(crate) fn of(&mut self, packet: &ff::Packet, tb: f64, said: f64) -> f64 {
        let Some(par) = self.par.as_ref() else { return said };
        let (rate, id) = (unsafe { (*par.as_ptr()).sample_rate }, par.id());
        if rate <= 0 {
            return said;
        }
        if tb * f64::from(rate) <= 1.0 {
            use ff::codec::Id;
            // Not of the three [`Lengths::again`] leaves out.
            if whole_in_ticks(tb, rate) || matches!(id, Id::VORBIS | Id::TRUEHD | Id::MLP) {
                return said;
            }
            return self.own(packet).map_or(said, |own| unrounded(said, own, tb));
        }
        let Some(exact) = self.own(packet) else { return said };
        // A Matroska TrueHD frame comes with no length, and `said` is then
        // the spacing averaged over the track's first 256: a hole in the
        // sound within its first 0.2 s made that 10 ms of a frame of 0.83,
        // and a range of 3.7 s came out 47 s of sound.
        let guessed = packet.duration() <= 0
            && matches!(id, ff::codec::Id::TRUEHD | ff::codec::Id::MLP)
            && packet.data().is_some_and(one_mlp_frame);
        if guessed || (exact - said).abs() < tb {
            exact
        } else {
            said
        }
    }

    /// The frame's length as the frame itself has it, whatever the
    /// container says -- or does not: a packet that arrives with no length
    /// at all (the first sound block of an `ffmpeg -c copy` .mkv, handed
    /// over as the open read it) has one all the same. `None` where the
    /// frame does not say.
    pub(crate) fn own(&mut self, packet: &ff::Packet) -> Option<f64> {
        let par = self.par.as_ref()?;
        let (rate, id, fixed) = unsafe {
            let p = par.as_ptr() as *mut ff::ffi::AVCodecParameters;
            let size = i32::try_from(packet.size()).unwrap_or(0);
            ((*p).sample_rate, par.id(), ff::ffi::av_get_audio_frame_duration2(p, size))
        };
        if rate <= 0 {
            return None;
        }
        let data = packet.data().unwrap_or(&[]);
        // A DTS frame by its core, before anything libavcodec may know of the
        // track's frame size: that is counted at the rate the track states,
        // and a Master Audio track states its extension's. Opus counts its
        // frames at 48 kHz whatever rate the track states.
        let core = if id == ff::codec::Id::DTS { dts_core(data) } else { None };
        let (samples, rate) = match id {
            _ if core.is_some() => core.unwrap_or((0, rate)),
            _ if fixed > 0 => (i64::from(fixed), rate),
            ff::codec::Id::FLAC => (flac_block(data).unwrap_or(0), rate),
            ff::codec::Id::ALAC => (alac_frame(par).unwrap_or(0), rate),
            // ADTS frames in an MP4 that states no AAC config of its own
            // (`ffmpeg -c copy` of a broadcast whose first sound packet is
            // not a whole frame): libavcodec, with no frame size to go by,
            // answers nought, and a dropout in one was summed whole.
            ff::codec::Id::AAC => (adts_samples(data).unwrap_or(0), rate),
            // Matroska's milliseconds are whole for it at 48 and 32 kHz; at
            // 44.1 they hand 34.83 over as 34, and a minute of an .mkv's
            // looked 1.4 s short, laid as silence in an `.eac3`.
            ff::codec::Id::EAC3 => (eac3_samples(data).unwrap_or(0), rate),
            ff::codec::Id::OPUS => (opus_samples(data).unwrap_or(0), 48_000),
            ff::codec::Id::VORBIS if !self.vorbis.is_null() && !data.is_empty() => {
                let mut flags = 0;
                let n = unsafe {
                    ff::ffi::av_vorbis_parse_frame_flags(
                        self.vorbis,
                        data.as_ptr(),
                        i32::try_from(data.len()).unwrap_or(i32::MAX),
                        &mut flags,
                    )
                };
                self.vorbis_last = Some(f64::from(n.max(0)) / f64::from(rate));
                (i64::from(n), rate)
            }
            _ => (0, rate),
        };
        (samples > 0).then(|| samples as f64 / f64::from(rate))
    }
}

impl Lengths {
    /// The length of the Vorbis block in `packet`, asked once of each packet
    /// in order: what reading its length has already found, where it has.
    pub(crate) fn block(&mut self, packet: &ff::Packet) -> Option<f64> {
        if self.vorbis_last.is_none() {
            self.own(packet);
        }
        self.vorbis_last.take().filter(|&own| own > 0.0)
    }

    /// [`Lengths::own`] asked a second time of a packet: not of Vorbis, whose
    /// parser keeps the block before and would answer as if the packet had
    /// followed itself, nor of TrueHD and MLP, whose MP4 samples hold several
    /// frames (as [`crate::cut`] leaves the three out).
    fn again(&mut self, packet: &ff::Packet) -> Option<f64> {
        let id = self.par.as_ref().map(|p| p.id());
        if !self.vorbis.is_null()
            || matches!(id, Some(ff::codec::Id::VORBIS | ff::codec::Id::TRUEHD | ff::codec::Id::MLP))
        {
            return None;
        }
        self.own(packet)
    }
}

impl Drop for Lengths {
    fn drop(&mut self) {
        if !self.vorbis.is_null() {
            unsafe { ff::ffi::av_vorbis_parse_free(&mut self.vorbis) };
        }
    }
}

/// Whether a TrueHD or MLP packet holds one access unit and no more: its
/// first two bytes state the unit's length, in 16-bit words, below a check
/// nibble.
fn one_mlp_frame(data: &[u8]) -> bool {
    data.len() >= 2 && usize::from(u16::from_be_bytes([data[0], data[1]]) & 0x0fff) * 2 == data.len()
}

/// An ALAC track's frame length, from its magic cookie: libavformat leaves
/// the frame size at 0. The cookie's first field, after the `alac` atom
/// header an MP4 hands it over in. The last frame of a track may be shorter;
/// a length that does not match is left to the container's (see
/// [`Lengths::of`]).
fn alac_frame(par: &ff::codec::Parameters) -> Option<i64> {
    // SAFETY: the extradata is read within its stated size.
    let cookie = unsafe {
        let p = par.as_ptr();
        let size = usize::try_from((*p).extradata_size).ok()?;
        if (*p).extradata.is_null() || size == 0 {
            return None;
        }
        std::slice::from_raw_parts((*p).extradata, size)
    };
    let cookie = if cookie.get(4..8) == Some(b"alac") { cookie.get(12..)? } else { cookie };
    let n = i64::from(u32::from_be_bytes(cookie.get(..4)?.try_into().ok()?));
    (1..=1 << 20).contains(&n).then_some(n)
}

/// The samples in an ADTS frame: 1024 for each raw data block it says it
/// carries.
fn adts_samples(data: &[u8]) -> Option<i64> {
    crate::adts::AdtsFormat::parse(data)?;
    Some(1024 * (i64::from(data[6] & 0x03) + 1))
}

/// The samples in a FLAC frame, from its header's block size code.
fn flac_block(data: &[u8]) -> Option<i64> {
    // The sync code, fixed or variable blocking.
    if data.len() < 5 || data[0] != 0xFF || data[1] & 0xFE != 0xF8 {
        return None;
    }
    let code = data[2] >> 4;
    match code {
        1 => Some(192),
        2..=5 => Some(576 << (code - 2)),
        8..=15 => Some(256 << (code - 8)),
        6 | 7 => {
            // Stated after the frame (or sample) number, which is coded the
            // way UTF-8 codes a character, in one to seven bytes.
            let lead = data[4];
            let coded = match lead.leading_ones() {
                0 => 1,
                n @ 2..=7 => n as usize,
                _ => return None,
            };
            let at = 4 + coded;
            if code == 6 {
                data.get(at).map(|&b| i64::from(b) + 1)
            } else {
                let b = data.get(at..at + 2)?;
                Some(i64::from(u16::from_be_bytes([b[0], b[1]])) + 1)
            }
        }
        _ => None,
    }
}

/// The samples in a packet of E-AC-3: of every frame of its first programme
/// (independent, substream 0; six frames of one block each are one packet of
/// a Blu-ray's or an MP4's), the frames that only add channels left out. An
/// AC-3 frame in front of those is the whole of its packet.
fn eac3_samples(data: &[u8]) -> Option<i64> {
    let (mut at, mut samples) = (0usize, 0i64);
    while let Some(h) = data.get(at..at + 6) {
        if h[..2] != [0x0B, 0x77] {
            return None;
        }
        if h[5] >> 3 <= 10 {
            return (at == 0).then_some(1536);
        }
        if h[2] >> 6 != 1 && h[2] >> 3 & 7 == 0 {
            let blocks = if h[4] >> 6 == 3 { 6 } else { [1, 2, 3, 6][usize::from(h[4] >> 4 & 3)] };
            samples += 256 * blocks;
        }
        at += 2 * ((usize::from(h[2] & 7) << 8 | usize::from(h[3])) + 1);
    }
    (samples > 0).then_some(samples)
}

/// The samples in a DTS frame and the rate they are counted at, from its
/// core header: a block count of 32 samples each, and the core's own rate,
/// which is what the frame lasts by whatever an extension raises the rate
/// to. Only the ordinary 16-bit big-endian sync.
fn dts_core(data: &[u8]) -> Option<(i64, i32)> {
    if data.len() < 9 || data[..4] != [0x7F, 0xFE, 0x80, 0x01] {
        return None;
    }
    // FTYPE 1, SHORT 5, CPF 1, NBLKS 7, FSIZE 14, AMODE 6, SFREQ 4.
    let bits = u64::from_be_bytes([data[4], data[5], data[6], data[7], data[8], 0, 0, 0]);
    let nblks = (bits >> (64 - 14)) & 0x7F;
    let sfreq = (bits >> (64 - 38)) & 0x0F;
    let rate = [0, 8000, 16000, 32000, 0, 0, 11025, 22050, 44100, 0, 0, 12000, 24000, 48000, 0, 0]
        [sfreq as usize];
    // At least six blocks in a normal frame (5 is the least NBLKS allows).
    (nblks >= 5 && rate > 0).then_some(((nblks as i64 + 1) * 32, rate))
}

/// The samples in an Opus packet at 48 kHz, from its table-of-contents byte
/// (RFC 6716, 3.1).
fn opus_samples(data: &[u8]) -> Option<i64> {
    let toc = *data.first()?;
    let config = toc >> 3;
    let frame: i64 = match config {
        0..=11 => [480, 960, 1920, 2880][usize::from(config & 3)],
        12..=15 => [480, 960][usize::from(config & 1)],
        _ => [120, 240, 480, 960][usize::from(config & 3)],
    };
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => i64::from(*data.get(1)? & 0x3F),
    };
    // A packet holds at most 120 ms.
    (frames > 0 && frame * frames <= 5760).then_some(frame * frames)
}

/// Whether a TrueHD or MLP frame opens on a major sync, which a range may
/// open on. See `opens_a_truehd_track` in [`crate::cut`].
fn opens_on_sync(data: Option<&[u8]>) -> bool {
    data.is_some_and(|d| d.len() >= 8 && d[4..7] == [0xF8, 0x72, 0x6F] && matches!(d[7], 0xBA | 0xBB))
}

thread_local! {
    /// The program config element the first frame written to the file is
    /// to carry, until it has been written: see [`opening`].
    static OPENING_PCE: std::cell::RefCell<Option<Vec<u8>>> = const { std::cell::RefCell::new(None) };
    /// Copied Vorbis into an Ogg file, `None` for any other track or file.
    static LAST_PAGE: std::cell::RefCell<Option<VorbisEnd>> = const { std::cell::RefCell::new(None) };
    /// Copied MP3 whose frames at the seams are written again: `None` for any
    /// other. See [`crate::mp3_seam`].
    static MP3_SEAMS: std::cell::RefCell<Option<crate::mp3_seam::Seams>> = const { std::cell::RefCell::new(None) };
}

/// A frame (`written`) has been written to the file: once one that opens on
/// the element is, the ones after it go as they came. Not before -- a first
/// frame the muxer turns away (a damaged header, left out by
/// [`write_copied`]) is not written, and the frame after it, now the first,
/// needs the element as much: taken when the first was handed over, every
/// later frame of the track was turned away for the want of it. Nor after a
/// frame written without it: one [`opening`] could not put it in (several raw
/// blocks, which a damaged header can claim) went into an .aac or a .ts as it
/// came, and with the element given up there, no frame of the file could be
/// decoded. A frame with no ADTS header (the re-encoder's) never takes it
/// here: the element is in what the encoder states.
fn opened(written: Option<&[u8]>) {
    let done = |w: &[u8]| crate::adts::pce_of(w).is_some() || crate::adts::AdtsFormat::parse(w).is_none();
    if written.is_some_and(done) {
        OPENING_PCE.with(|p| p.borrow_mut().take());
    }
}

/// The file's first frame, given the program config element its track names
/// its channels in ([`OPENING_PCE`]) where it does not carry one itself: the
/// .m4a and .mka muxers turned every frame away without it. As
/// `AudioTrack::opening` in [`crate::cut`].
fn opening(packet: ff::Packet) -> ff::Packet {
    let Some(pce) = OPENING_PCE.with(|p| p.borrow().clone()) else { return packet };
    let Some(body) = packet.data().and_then(|d| crate::adts::with_pce(d, &pce)) else {
        return packet;
    };
    with_body(&packet, &body)
}

/// `packet` with `body` for its bytes.
fn with_body(packet: &ff::Packet, body: &[u8]) -> ff::Packet {
    let mut out = ff::Packet::copy(body);
    out.set_flags(packet.flags());
    out.set_stream(packet.stream());
    out.set_duration(packet.duration());
    out.set_pts(packet.pts());
    out.set_dts(packet.dts());
    out
}

/// Whether an ADTS-framed AAC packet is one whole frame: its header is
/// there and states the packet's own length. See `adts_in` in
/// [`take_range`].
fn whole_adts(data: &[u8]) -> bool {
    crate::adts::AdtsFormat::parse(data).is_some()
        && data.len() >= 7
        && ((usize::from(data[3] & 3) << 11) | (usize::from(data[4]) << 3) | (usize::from(data[5]) >> 5)) == data.len()
}

/// The whole ADTS frames of a packet that opens on something else, the rest
/// of a frame whose header was lost: each that ends on another header or with
/// the packet (two bytes of sound can read as a header), and one behind such a
/// frame that ends on neither, the frame after it having lost its own header --
/// unless a whole one begins inside it: then it is the one cut short, and is
/// left out. Every run of them, not the first alone: a packet is often broken
/// more than once, and up to 1.5 s of good sound went with the second break.
/// `None` where it opens on a header, or holds none. See `headed` in
/// [`take_range`].
fn frames_behind(data: &[u8]) -> Option<Vec<u8>> {
    if crate::adts::AdtsFormat::parse(data).is_some() {
        return None;
    }
    // On another header, or on nothing more than the first bytes of one.
    let ends = |rest: &[u8]| {
        crate::adts::AdtsFormat::parse(rest).is_some()
            || (rest.len() < 7 && rest.iter().zip([0xFF, 0xF0]).all(|(&b, sync)| b & sync == sync))
    };
    let whole = |at: usize| adts_size(&data[at..]).filter(|&size| ends(&data[at + size..]));
    let mut kept = Vec::new();
    let (mut at, mut follows) = (1, false);
    while at < data.len() {
        let size = whole(at).or_else(|| {
            let size = adts_size(&data[at..]).filter(|_| follows)?;
            // Runs on into a whole frame: it is the one that is cut short.
            (at + 1..at + size).all(|n| whole(n).is_none()).then_some(size)
        });
        follows = size.is_some();
        if let Some(size) = size {
            kept.extend_from_slice(&data[at..at + size]);
        }
        at += size.unwrap_or(1);
    }
    (!kept.is_empty()).then_some(kept)
}

/// The length of the whole ADTS frame `data` opens on, where it does.
fn adts_size(data: &[u8]) -> Option<usize> {
    crate::adts::AdtsFormat::parse(data)?;
    let size = (usize::from(data[3] & 3) << 11) | (usize::from(data[4]) << 3) | (usize::from(data[5]) >> 5);
    (7..=data.len()).contains(&size).then_some(size)
}

/// How many whole ADTS frames a packet holds, one where it says nothing: more
/// after a loss. See `headed` in [`take_range`].
fn adts_frames(data: &[u8]) -> usize {
    let (mut at, mut n) = (0, 0);
    while let Some(size) = adts_size(&data[at..]) {
        at += size;
        n += 1;
    }
    n.max(1)
}

/// Whether an ADTS-framed AAC packet names its channels by a program config
/// element, its own or one sent before it: `channel_config` 0. See `adts_in`
/// in [`take_range`].
fn bare_adts(data: &[u8]) -> bool {
    crate::adts::AdtsFormat::parse(data).is_some_and(|h| h.channel_config == 0)
}

/// Seconds of sound a page of Vorbis may hold: the Ogg muxer ends one at a
/// second, after the block that reaches it.
const VORBIS_PAGE: f64 = 1.2;

/// A Vorbis track's last page in an Ogg file, which may not end before its
/// last block begins. Kept by [`crate::cut`]'s writer for each track, and by
/// [`write_copied`] for its one ([`LAST_PAGE`]).
///
/// **Ogg states no block's time, only where each page ends**, and a reader
/// takes the last block for what is left of the last page once the blocks
/// before it are counted off by their lengths. Where a range opened a few
/// milliseconds before the sound had reached, the blocks come to that much
/// more than the stamps, and a file ending in blocks shorter than that (3 ms)
/// had less than nothing left: libavformat read 2^32 samples, a last block
/// 89478 s long. A block that falls so short is kept back: written as it is
/// once another follows, and as far as the blocks reach where it is the last.
///
/// The lengths are the reader's: each block overlapped with the one in front
/// of it in the output, which at a cut is not the recording's.
pub(crate) struct VorbisEnd {
    lengths: Lengths,
    /// The blocks the last page may hold, each as where it is said to end and
    /// how long it is.
    page: std::collections::VecDeque<(i64, i64)>,
    /// The block kept back.
    kept: Option<ff::Packet>,
}

impl VorbisEnd {
    /// For a track stated as `par` in the output.
    pub(crate) fn new(par: Option<ff::codec::Parameters>) -> Self {
        VorbisEnd { lengths: Lengths::new(par), page: Default::default(), kept: None }
    }

    /// The furthest a reader can count to, whichever of the blocks the last
    /// page began after.
    fn reach(&self) -> i64 {
        self.page.iter().fold(i64::MIN / 2, |reach, &(ends, length)| ends.max(reach + length))
    }

    /// What is to be written now that `packet` has come, stamped for a stream
    /// of `tb` seconds a tick: the block kept back, then `packet`, unless it
    /// is kept in its turn.
    pub(crate) fn take(&mut self, packet: ff::Packet, tb: f64) -> (Option<ff::Packet>, Option<ff::Packet>) {
        let before = self.kept.take();
        let ends = packet.pts().unwrap_or(0) + packet.duration();
        let short = !self.page.is_empty() && ends <= self.reach();
        let length = self.lengths.own(&packet).map_or(packet.duration(), |own| (own / tb).round() as i64);
        self.page.push_back((ends, length));
        while self.page.front().is_some_and(|&(first, _)| ((ends - first) as f64) * tb > VORBIS_PAGE) {
            self.page.pop_front();
        }
        if short {
            self.kept = Some(packet);
            return (before, None);
        }
        (before, Some(packet))
    }

    /// The block still kept back when the file ends.
    pub(crate) fn last(&mut self) -> Option<ff::Packet> {
        let mut last = self.kept.take()?;
        let reach = self.reach();
        last.set_duration(reach - last.pts().unwrap_or(reach));
        Some(last)
    }
}

/// Write one of the recording's own frames where the sound has reached.
fn write_copied(
    octx: &mut ff::format::context::Output,
    mut packet: ff::Packet,
    at: f64,
    dur: f64,
    clock: Clock,
) -> Result<()> {
    let pts = (at.max(0.0) / clock.tb).round() as i64;
    packet.set_stream(0);
    packet.set_pts(Some(pts));
    packet.set_dts(Some(pts));
    packet.set_duration((dur / clock.tb).round() as i64);
    packet.set_position(-1);
    let packet = opening(packet);
    let (kept, packet) = LAST_PAGE.with(|page| match page.borrow_mut().as_mut() {
        Some(page) => page.take(packet, clock.tb),
        None => (None, Some(packet)),
    });
    if let Some(kept) = kept {
        kept.write_interleaved(octx)?;
    }
    let Some(packet) = packet else { return Ok(()) };
    let Some(packet) = MP3_SEAMS.with(|seams| match seams.borrow_mut().as_mut() {
        Some(seams) => seams.pass(packet),
        None => Some(packet),
    }) else {
        return Ok(());
    };
    let packet = crate::cut::opus_for_a_ts(octx, packet);
    // What it was, for [`opened`]; copied only while the element is owed,
    // the muxer taking the packet's own bytes.
    let data = OPENING_PCE.with(|p| p.borrow().is_some()).then(|| packet.data().unwrap_or(&[]).to_vec());
    // **Or no ADTS header at all, into an MP4 or Matroska file that has
    // not been told the track's configuration yet**: the tail of a frame
    // sent before the recording began, which a broadcast's sound read from
    // its head opens on. aac_adtstoasc passes a frame without a header on as
    // it is. Matroska took it for the configuration and failed, "Invalid
    // argument", for it and every frame after it (a sound-only `.mka` from
    // the head of an off-air recording; `ffmpeg -c copy` fails the same
    // way). MP4 wrote it, and then every later frame with its ADTS header
    // still on and no configuration at all: an `.m4a` only FFmpeg plays.
    // Left out before the muxer sees it.
    // SAFETY: the stream's parameters are only read.
    let format = octx.format();
    let headless = (matches!(format.name(), "matroska" | "webm") || MP4S.contains(&format.name()))
        && octx.stream(0).is_some_and(|s| {
            s.parameters().id() == ff::codec::Id::AAC && unsafe { (*s.parameters().as_ptr()).extradata_size } <= 0
        })
        && packet.data().is_some_and(|d| crate::adts::AdtsFormat::parse(d).is_none());
    if headless {
        crate::say!("note: a frame of the sound at {at:.3}s has a damaged header and was left out.");
        return Ok(());
    }
    match packet.write_interleaved(octx) {
        // A frame whose ADTS header is damaged, which the MP4 and Matroska
        // muxers' aac_adtstoasc turns away. One such frame used to fail the
        // whole output; it is left out and the sound goes on after it.
        Err(ff::Error::PatchWelcome | ff::Error::InvalidData) => {
            crate::say!("note: a frame of the sound at {at:.3}s has a damaged header and was left out.");
            Ok(())
        }
        r => {
            r?;
            opened(data.as_deref());
            Ok(())
        }
    }
}

/// Frames the [`crate::audio::Mender`] gives back, each where the frame it
/// stands in for was to go.
fn write_mended(
    octx: &mut ff::format::context::Output,
    ready: Vec<(Vec<u8>, (f64, f64, i64))>,
    clock: Clock,
) -> Result<()> {
    for (bytes, (at, dur, duration)) in ready {
        let mut packet = ff::Packet::copy(&bytes);
        packet.set_flags(ff::packet::Flags::KEY);
        packet.set_duration(duration);
        write_copied(octx, packet, at, dur, clock)?;
    }
    Ok(())
}

/// ...and one the re-encoder made, which carries its own clock.
///
/// `at` counts the encoder's samples, because that is the clock it keeps.
/// The container keeps whatever time it likes: an MP4 counts in samples,
/// which hid this for a long time, and MPEG-TS insists on 90 kHz.
fn write_encoded(
    octx: &mut ff::format::context::Output,
    mut packet: ff::Packet,
    at: i64,
    clock: Clock,
) -> Result<f64> {
    let seconds = at as f64 / clock.rate.max(1.0);
    let pts = (seconds / clock.tb).round() as i64;
    packet.set_stream(0);
    packet.set_pts(Some(pts));
    packet.set_dts(Some(pts));
    // The length as well, which the encoder also counts in samples. Left
    // so, a Matroska file -- counting in milliseconds -- took its last frame
    // of 1024 samples to last 1.024 s, and stated the track a second longer
    // than it is.
    if packet.duration() > 0 {
        let secs = packet.duration() as f64 / clock.rate.max(1.0);
        packet.set_duration((secs / clock.tb).round() as i64);
    }
    packet.set_position(-1);
    let packet = crate::cut::opus_for_a_ts(octx, opening(packet));
    // What it was, for [`opened`]; copied only while the element is owed,
    // the muxer taking the packet's own bytes.
    let data = OPENING_PCE.with(|p| p.borrow().is_some()).then(|| packet.data().unwrap_or(&[]).to_vec());
    packet.write_interleaved(octx)?;
    opened(data.as_deref());
    Ok(seconds)
}

/// What a container writes linear PCM as, given the PCM settled for the
/// track: the byte order is the container's, the width the track's.
///
/// `file` is the muxer's own sixteen-bit default (what `av_guess_codec`
/// names); a track that is wider keeps its width and changes only its byte
/// order. Read by the writer below, which goes by it, and by
/// [`crate::cut::plan_audio`], so that its note names what the file holds.
pub(crate) fn pcm_in(file: ff::codec::Id, target: ff::codec::Id) -> ff::codec::Id {
    use ff::codec::Id;
    match (file, target) {
        (Id::PCM_S16LE, Id::PCM_S24BE | Id::PCM_S24LE) => Id::PCM_S24LE,
        (Id::PCM_S16LE, Id::PCM_S32BE | Id::PCM_S32LE) => Id::PCM_S32LE,
        // And the containers whose default is big-endian (.aiff, .au,
        // .caf): named sixteen bits, they took a 24-bit track down to 16.
        (Id::PCM_S16BE, Id::PCM_S24BE | Id::PCM_S24LE) => Id::PCM_S24BE,
        (Id::PCM_S16BE, Id::PCM_S32BE | Id::PCM_S32LE) => Id::PCM_S32BE,
        // And floats, which they hold as floats (AIFF-C's `fl32`): named
        // sixteen bits, a float track came out 16 bit even with 24 asked for.
        (Id::PCM_S16BE, Id::PCM_F32BE | Id::PCM_F32LE) => Id::PCM_F32BE,
        (Id::PCM_S16BE, Id::PCM_F64BE | Id::PCM_F64LE) => Id::PCM_F64BE,
        (Id::PCM_F32LE | Id::PCM_S16LE, Id::PCM_F32BE | Id::PCM_F32LE) => Id::PCM_F32LE,
        (Id::PCM_F64LE | Id::PCM_S16LE, Id::PCM_F64BE | Id::PCM_F64LE) => Id::PCM_F64LE,
        _ => file,
    }
}

/// Whether the container `fmt` (named `name`) takes a track declared as
/// `id`: above nought it does, nought it does not, below nought it cannot
/// say.
///
/// A muxer with no table of its own answers "cannot say" (below nought)
/// for anything but its own codec, and the FLAC and Opus ones then turn
/// the rest away at the header as "Invalid argument" -- AC-3 asked for as
/// `.flac` or AAC as `.opus` ended on that and nothing else. They take
/// their own codec and only that. `.ogg`, `.oga`, `.ogv` and `.spx` answer the
/// same and take Vorbis, Speex, FLAC and Opus alike (libavformat's
/// `ogg_init`), and turned MP2 or AAC away just as bare; the LATM muxer
/// takes AAC either way it is framed, and AMR's its two kinds.
fn answer(fmt: *const ff::ffi::AVOutputFormat, name: &str, id: ff::codec::Id) -> i32 {
    use ff::codec::Id;
    if unreadable_in(name, id) {
        return 0;
    }
    let holds =
        unsafe { ff::ffi::avformat_query_codec(fmt, id.into(), ff::ffi::FF_COMPLIANCE_NORMAL) };
    if holds >= 0 {
        return holds;
    }
    let own = unsafe { (*fmt).audio_codec };
    let takes: Option<&[Id]> = match name {
        "flac" | "opus" => Some(&[]),
        "ogg" | "oga" | "ogv" | "spx" => Some(&[Id::VORBIS, Id::SPEEX, Id::FLAC, Id::OPUS]),
        "latm" => Some(&[Id::AAC, Id::AAC_LATM]),
        "amr" => Some(&[Id::AMR_NB, Id::AMR_WB]),
        _ => None,
    };
    match takes {
        Some(takes) => i32::from(Id::from(own) == id || takes.contains(&id)),
        None => holds,
    }
}

/// Whether the muxer `name` takes `id` and writes a file nothing reads.
///
/// libavformat's CAF muxer puts a frame length into the header that it never
/// worked out for Opus and FLAC: "wrote x.caf" was said of files FFmpeg would
/// not open again, and of others that stated a length of days or of a year.
/// AAC it turns away itself, with "Not yet implemented in FFmpeg".
///
/// And AAC in a Wave64 is raw frames with nothing between them to say where
/// each begins: four seconds were written and one could be decoded. Vorbis has
/// no place there for its headers either, and not one of its packets could;
/// Speex lost all but the first second of five. A `.nut` drops the block
/// length that WMA and the ADPCM of an `.avi` cannot be decoded without.
fn unreadable_in(name: &str, id: ff::codec::Id) -> bool {
    use ff::codec::Id;
    match name {
        "caf" => matches!(id, Id::OPUS | Id::FLAC | Id::AAC),
        "w64" => matches!(id, Id::AAC | Id::VORBIS | Id::SPEEX),
        "nut" => matches!(id, Id::WMAV1 | Id::WMAV2 | Id::ADPCM_IMA_WAV | Id::ADPCM_MS),
        _ => false,
    }
}

/// Whether the file named `output` can hold a track written as `id`, asked
/// of its name before it is created: the container [`run`] opens for it
/// (`av_guess_format`, as `avformat_alloc_output_context2` picks it), and
/// the two refusals [`run`] makes of a codec it has no box for -- the
/// container's own answer and a transport stream's private data. Where the
/// name settles nothing, yes: [`run`] says what is wrong when it opens it.
fn file_holds(output: &str, id: ff::codec::Id) -> bool {
    let Ok(named) = std::ffi::CString::new(crate::input::as_output(output).as_bytes()) else {
        return true;
    };
    let fmt = unsafe { ff::ffi::av_guess_format(std::ptr::null(), named.as_ptr(), std::ptr::null()) };
    if fmt.is_null() {
        return true;
    }
    let name = unsafe { std::ffi::CStr::from_ptr((*fmt).name) }.to_str().unwrap_or("");
    let family = crate::carry::family(output);
    answer(fmt, name, id) != 0
        && !(family == "ts" && !crate::carry::holds(family, &crate::carry::name_of(id)))
}

/// The linear PCM the output's container names for itself, asked of its
/// name alone and before the file is created: the same two questions the
/// writer asks of the opened file (`av_guess_format`, then
/// `av_guess_codec`). `None` where the container's answer is not PCM.
fn file_pcm(output: &str) -> Option<ff::codec::Id> {
    let named = std::ffi::CString::new(crate::input::as_output(output).as_bytes()).ok()?;
    let plain = std::ffi::CString::new(output).ok()?;
    let id = unsafe {
        let fmt = ff::ffi::av_guess_format(std::ptr::null(), named.as_ptr(), std::ptr::null());
        if fmt.is_null() {
            return None;
        }
        ff::codec::Id::from(ff::ffi::av_guess_codec(
            fmt,
            std::ptr::null(),
            plain.as_ptr(),
            std::ptr::null(),
            ff::ffi::AVMediaType::AVMEDIA_TYPE_AUDIO,
        ))
    };
    crate::audio::uncompressed(id).then_some(id)
}

#[cfg(test)]
mod tests {
    use super::{
        adts_samples, asc_shape, bare_adts, behind, breaks_off, cut_start, drift_from, dts_core, flac_block, head_owed,
        hole_before, keeps_times, last_shown_to, leads_into, lays_silence_first, less, opus_samples, silent_frame, whole_adts, Gap,
        LateStart,
    };

    /// A container that "cannot say" what it takes is answered for: LATM
    /// sound asked for as one of these is refused by name, not re-encoded as
    /// AAC and then turned away at the header.
    #[test]
    fn a_container_of_its_own_codec_does_not_hold_aac() {
        use ffmpeg_next::codec::Id;
        let _ = ffmpeg_next::init();
        for name in ["x.flac", "x.opus", "x.ogg", "x.amr", "x.caf", "x.w64"] {
            assert!(!super::file_holds(name, Id::AAC), "{name}");
        }
        for id in [Id::OPUS, Id::FLAC] {
            assert!(!super::file_holds("x.caf", id) && super::file_holds("x.mka", id));
        }
        assert!(!super::file_holds("x.nut", Id::WMAV2) && super::file_holds("x.nut", Id::AC3));
        assert!(super::file_holds("x.caf", Id::AC3) && super::file_holds("x.caf", Id::PCM_S16BE));
        assert!(!super::file_holds("x.w64", Id::VORBIS) && super::file_holds("x.w64", Id::AC3));
        for name in ["x.aac", "x.m4a", "x.mp4", "x.mka"] {
            assert!(super::file_holds(name, Id::AAC), "{name}");
        }
    }

    /// A TrueHD frame a Matroska file hands over with no length is as long
    /// as it says it is, whatever the spacing measured over a hole came to;
    /// a packet of several units keeps what was measured.
    #[test]
    fn a_truehd_frame_of_no_length_is_not_the_measured_average() {
        use ffmpeg_next as ff;
        crate::init().unwrap();
        let mut par = ff::codec::Parameters::new();
        // SAFETY: plain fields of parameters this test owns.
        unsafe {
            let p = par.as_mut_ptr();
            (*p).codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_AUDIO;
            (*p).codec_id = ff::ffi::AVCodecID::AV_CODEC_ID_TRUEHD;
            (*p).sample_rate = 48_000;
            (*p).frame_size = 40;
        }
        let mut lengths = super::Lengths::new(Some(par));
        let one = ff::Packet::copy(&[0xa0, 0x04, 0, 0, 0, 0, 0, 0]);
        assert!((lengths.of(&one, 0.001, 0.0107) - 40.0 / 48_000.0).abs() < 1e-12);
        let two = ff::Packet::copy(&[0xa0, 0x02, 0, 0, 0xa0, 0x02, 0, 0]);
        assert_eq!(lengths.of(&two, 0.001, 0.0107), 0.0107);
        let mut said = one.clone();
        said.set_duration(10);
        assert_eq!(lengths.of(&said, 0.001, 0.010), 0.010);
    }

    #[test]
    fn a_silent_frame_filled_to_size_decodes() {
        use ffmpeg_next::codec::{context::Context, Id};
        crate::init().unwrap();
        for (channels, config) in [(1u16, 1u8), (2, 2), (3, 3), (6, 6)] {
            let (raw, _) = silent_frame(Id::AAC, channels, 48_000, 0, None, None).unwrap();
            let format = crate::adts::AdtsFormat {
                mpeg2: true,
                profile: 1,
                sampling_index: 3,
                channel_config: config,
                private: false,
                original: false,
                home: false,
            };
            for to in (0..60).chain([270, 285, 286, 287, 290, 512, 700, 1500]) {
                let filled = super::filled_aac(&raw, to);
                assert!(filled.len() <= to.max(raw.len()) && filled.len() + 3 >= to, "{channels} {to} {}", filled.len());
                let mut dec = Context::new_with_codec(ffmpeg_next::decoder::find(Id::AAC).unwrap()).decoder().audio().unwrap();
                // SAFETY: set before the first packet.
                unsafe { (*dec.as_mut_ptr()).err_recognition = ffmpeg_next::ffi::AV_EF_EXPLODE };
                dec.send_packet(&ffmpeg_next::Packet::copy(&format.wrap(&filled))).unwrap();
                let mut out = ffmpeg_next::frame::Audio::empty();
                dec.receive_frame(&mut out).unwrap();
                assert_eq!((out.samples(), out.channels()), (1024, channels));
                assert!(out.plane::<f32>(0).iter().all(|v| v.abs() < 1e-4));
            }
        }
    }

    #[test]
    fn a_track_gone_quiet_is_waited_for() {
        // Sound up to 9.6 s, gone past the end of a range at 10.
        let ended = |waits: bool, last: f64| {
            let mut stop = super::TrackStop { waits, ..Default::default() };
            stop.sound(Some(0.0));
            for n in 0..2000 {
                let t = f64::from(n) / 25.0;
                if stop.picture(Some(t), 10.0) {
                    return t;
                }
                if t <= last {
                    stop.sound(Some(t));
                }
            }
            f64::INFINITY
        };
        assert!((15.0..15.1).contains(&ended(false, 9.6)));
        assert!((39.6..39.7).contains(&ended(true, 9.6)));
        // Not where its sound has come past the end, nor for a track that is
        // nowhere near.
        assert!((15.0..15.1).contains(&ended(true, 10.0)));
        assert!((15.0..15.1).contains(&ended(true, -1.0)));
    }

    #[test]
    fn frames_stamped_ahead_together() {
        use super::{knocked_together, Knocked};
        let d = 1024.0 / 48e3;
        let run = |from: f64, n: usize| (0..n).map(move |k| (from + k as f64 * d, d));
        let then = |a: f64, n: usize, b: f64| run(a, n).chain(run(b, 1)).collect::<Vec<_>>();
        // Six frames 2.9 s ahead, the seventh where it belongs.
        let six = then(12.9, 6, 10.0 + 6.0 * d);
        let Knocked::Back(6, by) = knocked_together(Some(10.0), &six) else { panic!() };
        assert!((by - 2.9).abs() < 1e-9);
        assert!((0..6).all(|n| knocked_together(Some(10.0), &six[..=n]) == Knocked::Unknown));
        // With nothing read before them, and after frames that were lost.
        assert!(matches!(knocked_together(None, &six), Knocked::Back(6, _)));
        assert!(matches!(knocked_together(Some(9.8), &six), Knocked::Back(6, _)));
        // A leap that stays, one frame alone, one that goes back over sound
        // already read, and one that leaps again.
        assert_eq!(knocked_together(Some(10.0), &run(12.9, 40).collect::<Vec<_>>()), Knocked::No);
        assert_eq!(knocked_together(Some(10.0), &then(12.9, 1, 10.0 + d)), Knocked::No);
        assert_eq!(knocked_together(Some(10.0), &then(12.9, 6, 10.0)), Knocked::No);
        assert_eq!(knocked_together(Some(10.0), &then(12.9, 6, 14.0)), Knocked::No);
    }

    #[test]
    fn a_frame_of_no_whole_number_of_ticks() {
        use super::{unrounded, whole_in_ticks};
        let tb = 1.0 / 90_000.0;
        assert!([48_000, 24_000, 16_000, 8_000].iter().all(|&r| whole_in_ticks(tb, r)));
        assert!(whole_in_ticks(1.0 / 44_100.0, 44_100));
        assert!([44_100, 22_050, 11_025].iter().all(|&r| !whole_in_ticks(tb, r)));
        let own = 1024.0 / 44_100.0;
        assert_eq!(unrounded(2089.0 * tb, own, tb), own);
        assert_eq!(unrounded(4179.0 * tb, own, tb), 2.0 * own);
        // 960 samples, and a frame that holds a dropout.
        assert_eq!(unrounded(1959.0 * tb, own, tb), 1959.0 * tb);
        assert_eq!(unrounded(90_000.0 * tb, own, tb), 1.0);
    }

    #[test]
    fn ranges_lose_the_unwritten_stretches() {
        let holes = [(10.0, 12.0), (20.0, 20.5)];
        let eps = 0.0167;
        // Across both, as the planner cuts it: up to each, on from its end.
        assert_eq!(less(&[(5.0, 25.0)], &holes, eps), vec![(5.0, 10.0), (12.0, 20.0), (20.5, 25.0)]);
        // Opening or ending inside one; wholly inside one.
        assert_eq!(less(&[(11.0, 15.0)], &holes, eps), vec![(12.0, 15.0)]);
        assert_eq!(less(&[(8.0, 11.0)], &holes, eps), vec![(8.0, 10.0)]);
        assert_eq!(less(&[(10.5, 11.5)], &holes, eps), Vec::<(f64, f64)>::new());
        // Less than half a picture past one is not a piece.
        assert_eq!(less(&[(8.0, 12.01)], &holes, eps), vec![(8.0, 10.0)]);
        // Clear of them, however short.
        assert_eq!(less(&[(1.0, 1.01), (13.0, 19.0)], &holes, eps), vec![(1.0, 1.01), (13.0, 19.0)]);
    }

    #[test]
    fn a_late_sound_owes_nothing_at_the_head() {
        // Within half a frame of the start: the opening rule's own rounding.
        assert_eq!(head_owed(0.0, 0.0107, 0.0213, None), 0.0);
        assert_eq!(head_owed(5.0, 4.99, 0.032, Some(4.99)), 0.0);
        // The track has nothing there: the lateness is not owed.
        assert!((head_owed(0.0, 0.278, 0.0213, None) + 0.278).abs() < 1e-9);
        assert!((head_owed(1.0, 1.0485, 0.0213, None) + 0.0485).abs() < 1e-9);
        // A hole mid-track: the frame before ends well short of this one.
        assert!((head_owed(10.1, 10.3253, 0.0213, Some(10.0267)) + 0.2253).abs() < 1e-9);
        // A short Vorbis frame after a long one, on a millisecond clock:
        // more than half its own length late, but nothing is missing.
        assert_eq!(head_owed(3.0, 3.0105, 0.012, Some(3.0098)), 0.0);
    }

    #[test]
    fn a_hole_inside_a_range_is_not_drift() {
        // The range's first frame, and frames that run on: within a
        // millisecond clock's rounding, either way.
        assert_eq!(hole_before(None, 10.0, 0.0213), 0.0);
        assert_eq!(hole_before(Some(10.0213), 10.0213, 0.0213), 0.0);
        assert_eq!(hole_before(Some(10.0213), 10.022, 0.0213), 0.0);
        assert_eq!(hole_before(Some(10.0213), 10.020, 0.0213), 0.0);
        assert_eq!(hole_before(Some(3.0103), 3.012, 0.0027), 0.0);
        // A frame missing, and a stretch of them.
        assert!((hole_before(Some(10.0213), 10.0426, 0.0213) - 0.0213).abs() < 1e-9);
        assert!((hole_before(Some(10.0267), 10.3253, 0.0213) - 0.2986).abs() < 1e-9);
    }

    #[test]
    fn a_frame_behind_what_was_laid_is_left_out() {
        // Running on, overlapping by a millisecond clock's rounding (TrueHD
        // frames sharing a timestamp), or by part of a frame: laid.
        assert!(!behind(None, 10.0));
        assert!(!behind(Some(10.0), 10.0213));
        assert!(!behind(Some(10.002), 10.002));
        assert!(!behind(Some(10.002), 10.0018));
        // Short frames starting inside a long one: laid, as the picture
        // writer lays them.
        assert!(!behind(Some(18.005), 18.012));
        // Timestamps stepped back by a fifth of a second: left out until
        // they pass the latest frame laid.
        assert!(behind(Some(11.384), 11.2193));
        assert!(behind(Some(11.384), 11.3687));
        assert!(!behind(Some(11.384), 11.39));
    }

    #[test]
    fn the_drift_is_carried_and_a_hole_starts_over() {
        let mut laid = 0.0;
        assert_eq!(drift_from(0.0, &mut laid), 0.0);
        laid = 1.0;
        assert!((drift_from(1.0107, &mut laid) - 0.0107).abs() < 1e-9);
        assert!((drift_from(0.7, &mut laid) + 0.3).abs() < 1e-9);
        assert_eq!(laid, 1.0);
        assert_eq!(drift_from(0.4, &mut laid), 0.0);
        assert_eq!(laid, 0.4);
    }

    #[test]
    fn a_lack_is_filled_from_what_a_crossing_has_shown() {
        use super::reaches_back;
        // No crossing in front: silence, all of it.
        assert_eq!(reaches_back(0.3, 0.0), 0.0);
        // All of it where the crossing is as long, its length where not.
        assert_eq!(reaches_back(0.1, 1.0), 0.1);
        assert_eq!(reaches_back(0.3, 0.2), 0.2);
        // The track ran out; and sound running ahead lacks nothing.
        assert_eq!(reaches_back(0.7, 1.0), 0.0);
        assert_eq!(reaches_back(-0.01, 1.0), 0.0);
    }

    #[test]
    fn a_varying_range_ends_with_the_picture_the_cut_ends_on() {
        let fd = 1.0 / 30.0;
        let near = |a: f64, b: f64| assert!((a - b).abs() < 1e-9, "{a} {b}");
        // Shown for its frame past the end, and no further than the next.
        near(last_shown_to(Some(5.51), 5.52, 5.52, fd, None), 5.51 + fd);
        near(last_shown_to(Some(5.51), 5.52, 5.52, fd, Some(5.53)), 5.53);
        // Held long before the end: the range's own end.
        near(last_shown_to(Some(4.0), 5.52, 5.52, fd, Some(6.0)), 5.52);
        // Half a millisecond in front of the end is written; one that starts
        // on it is not.
        near(last_shown_to(Some(5.5195), 5.52, 5.52, fd, None), 5.5195 + fd);
        near(last_shown_to(Some(5.52), 5.52, 5.52, fd, Some(5.553)), 5.52);
        near(last_shown_to(None, 5.52, 5.52, fd, Some(5.53)), 5.52);
    }

    #[test]
    fn sound_breaks_off_more_than_a_frame_before_the_end() {
        let aac = 1024.0 / 48000.0;
        assert!(breaks_off(6.1, 6.5, aac));
        assert!(breaks_off(6.45, 6.5, aac));
        // Ordinary sound: its last frame runs over the end, or stops a
        // little short of it on stamps that wander.
        assert!(!breaks_off(6.51, 6.5, aac));
        assert!(!breaks_off(6.5 - aac, 6.5, aac));
        // Frames shorter than a millisecond clock can tell apart.
        assert!(!breaks_off(6.497, 6.5, 1.0 / 1200.0));
        // Half a second of WavPack a frame.
        assert!(!breaks_off(6.1, 6.5, 0.5));
        assert!(keeps_times("mov,mp4,m4a,3gp,3g2,mj2") && keeps_times("mpegts") && keeps_times("matroska"));
        for name in ["mpeg", "vob", "dvd", "svcd", "vcd", "f4v", "psp", "ismv", "nut", "asf", "flv"] {
            assert!(keeps_times(name), "{name}");
        }
        assert!(!keeps_times("avi") && !keeps_times("ogg") && !keeps_times("adts"));
    }

    #[test]
    fn the_head_starts_where_the_cut_does() {
        let aac = 1024.0 / 48000.0;
        // ffmpeg's .mkv: AAC priming at -0.021, the first picture at 0.
        assert!((cut_start(0.0, 0.021, -0.021, -0.021, aac, true) - 0.021).abs() < 1e-9);
        // The same remuxed from an .mp4: everything shifted, the frame at 0.
        let aac441 = 1024.0 / 44100.0;
        assert_eq!(cut_start(0.0, 0.023, 0.0, 0.0, aac441, true), 0.023);
        // A broadcast's sound half a second ahead of its pictures: from the
        // first picture, as the cut has it.
        assert_eq!(cut_start(0.0, 0.624, 1.4, 1.4, aac, true), 0.624);
        // A priming frame ahead of sound that runs on before the pictures:
        // the priming and the lead go.
        assert_eq!(cut_start(0.0, 1.323, -0.021, -0.021, aac, true), 1.323);
        // A lead of half a frame and of a frame and a half.
        assert_eq!(cut_start(0.0, aac / 2.0, 0.0, 0.0, aac, true), aac / 2.0);
        assert_eq!(cut_start(0.0, 1.5 * aac, 0.0, 0.0, aac, true), 1.5 * aac);
        // A first frame the cut claims (less than half of it ahead), or one
        // after a cut that starts at the range's own start: unchanged.
        assert_eq!(cut_start(0.0, 0.008, 0.0, 0.0, aac, true), 0.0);
        assert_eq!(cut_start(0.0, 0.0, 0.0, 0.004, aac, true), 0.0);
        // Sound that starts after a first entry point seconds in: the silence
        // before it counts from there, not from the recording's zero.
        assert_eq!(cut_start(0.0, 4.125, 0.0, 4.5, aac, true), 4.125);
        // A broadcast recorded just before its 33-bit clock wraps: the sound
        // ahead of its pictures is stamped before the zero, and goes up to
        // the first picture as in any other recording (not to the zero).
        assert_eq!(cut_start(0.0, 0.624, -0.3, -0.3, aac, false), 0.624);
        // Opus priming that the nearest-frame rule keeps: up to its zero.
        assert!((cut_start(0.0, 0.007, -0.007, -0.007, 0.0, true) - 0.007).abs() < 1e-9);
        // Frames of no known length (0): a lead of 30 ms is kept, one of 0.4 s goes.
        assert_eq!(cut_start(0.0, 0.03, 0.0, 0.0, 0.0, true), 0.0);
        assert_eq!(cut_start(0.0, 0.4, 0.0, 0.0, 0.0, true), 0.4);
        // A range that starts inside the lead: from the first picture too.
        assert_eq!(cut_start(0.3, 0.95, 0.0, 0.0, aac, true), 0.95);
    }

    /// The silence a late start is given decodes, in every shape the frames
    /// after it come in, and is refused where it would not sit among them.
    #[test]
    fn a_late_start_is_laid_as_the_tracks_own_frames() {
        use ffmpeg_next::codec::{Id, Parameters};
        crate::init().unwrap();
        let late = |id: Id, adts: bool, raw: Option<(u16, u32)>| LateStart {
            id,
            bit_rate: 192_000,
            keep: None,
            raw,
            adts,
            makes: true,
            timed: false,
            shape: None,
            wait: None,
            kept: false,
            stamped: 0.0,
            lost: 0.0,
        };
        let decoded = |id: Id, bytes: &[u8]| -> (i32, usize, f32) {
            let codec = ffmpeg_next::decoder::find(id).unwrap();
            let mut dec = ffmpeg_next::codec::context::Context::new_with_codec(codec).decoder().audio().unwrap();
            let (mut n, mut peak, mut channels) = (0, 0.0f32, 0);
            for _ in 0..3 {
                dec.send_packet(&ffmpeg_next::Packet::copy(bytes)).unwrap();
                let mut f = ffmpeg_next::frame::Audio::empty();
                while dec.receive_frame(&mut f).is_ok() {
                    n += f.samples();
                    channels = i32::from(f.channels());
                    if f.format() == ffmpeg_next::format::Sample::F32(ffmpeg_next::format::sample::Type::Planar) {
                        peak = f.plane::<f32>(0).iter().fold(peak, |m, s| m.max(s.abs()));
                    }
                }
            }
            (channels, n, peak)
        };
        let header = |config: u8, profile: u8| {
            crate::adts::AdtsFormat {
                mpeg2: true,
                profile,
                sampling_index: 3,
                channel_config: config,
                private: false,
                original: false,
                home: false,
            }
            .wrap(&[0; 8])
        };
        let secs = 1024.0 / 48e3;
        // AAC takes the shape of the frame it goes before, whatever the track says.
        for (config, channels) in [(1, 1), (2, 2), (3, 3), (6, 6), (7, 8)] {
            let (bytes, _) = late(Id::AAC, true, None).frame(&header(config, 1), (2, 48_000), secs, None).unwrap();
            assert_eq!(decoded(Id::AAC, &bytes), (channels, 3072, 0.0), "config {config}");
        }
        // Or of the file, where the frame is written again in it.
        let mut mended = late(Id::AAC, true, None);
        mended.shape = Some(6);
        assert_eq!(decoded(Id::AAC, &mended.frame(&header(2, 1), (6, 48_000), secs, None).unwrap().0).0, 6);
        // None for channels named by an element, another profile, frames of
        // twice the length, or raw AAC of a shape not known.
        let aac = late(Id::AAC, true, None);
        assert!(aac.frame(&header(0, 1), (2, 48_000), secs, None).is_none());
        assert!(aac.frame(&header(2, 0), (2, 48_000), secs, None).is_none());
        assert!(aac.frame(&header(2, 1), (2, 48_000), 2.0 * secs, None).is_none());
        assert!(late(Id::AAC, false, None).frame(&[0; 8], (2, 48_000), secs, None).is_none());
        assert!(late(Id::AAC, false, Some((2, 48_000))).frame(&[0; 8], (2, 48_000), secs, None).is_some());
        for (id, channels) in [(Id::AC3, 6), (Id::EAC3, 2), (Id::MP2, 2), (Id::MP3, 2)] {
            let (bytes, long) = late(id, false, None).frame(&[], (channels, 48_000), 0.0, None).unwrap();
            let (got, n, _) = decoded(id, &bytes);
            assert_eq!(got, i32::from(channels), "{id:?}");
            assert!(n >= 2 * (long * 48e3).round() as usize, "{id:?}");
        }
        let (bytes, long) = late(Id::OPUS, false, None).frame(&[], (2, 48_000), 0.0, None).unwrap();
        assert_eq!(opus_samples(&bytes), Some(960));
        assert_eq!(long, 0.02);
        // LC 48 kHz stereo; HE-AAC said after it; a program config element.
        assert_eq!(asc_shape(&[0x11, 0x90]), Some((2, 48_000)));
        assert_eq!(asc_shape(&[0x11, 0x90, 0x56, 0xE5, 0x80]), None);
        assert_eq!(asc_shape(&[0x11, 0x80]), None);
        assert!(!lays_silence_first(false, &Parameters::new()));
    }

    /// Vorbis's slip is not sound that starts late; a hole of any other
    /// length is.
    #[test]
    fn a_frame_short_by_the_vorbis_slip_runs_on() {
        let slip = Some(448.0 / 48000.0);
        assert!(leads_into(5.0, 5.0 + 448.0 / 48000.0, slip));
        assert!(!leads_into(5.0, 5.0 + 448.0 / 48000.0, None));
        assert!(!leads_into(5.0, 5.0 + 576.0 / 48000.0, slip));
        assert!(leads_into(5.0, 5.001, None));
        assert!(leads_into(5.0, 4.98, slip));
    }

    #[test]
    fn a_late_start_counts_from_where_the_cut_opens() {
        let mut late = LateStart {
            id: ffmpeg_next::codec::Id::DTS,
            bit_rate: 0,
            keep: None,
            raw: None,
            adts: false,
            makes: false,
            timed: false,
            shape: None,
            wait: None,
            kept: false,
            stamped: 0.0,
            lost: 0.0,
        };
        // Not asked once some of the track is laid.
        assert_eq!(late.by(5.0, false), None);
        late.arm(Some((0.0, Some(4.125))));
        assert_eq!(late.by(4.5, false), Some(0.375));
        assert_eq!(late.by(4.0, false), Some(0.0));
        // A range wholly in front of the first picture owes nothing; two
        // seconds of ranges with none of the track before one that runs on do.
        late.arm(Some((0.0, None)));
        assert_eq!(late.by(3.0, false), Some(0.0));
        late.arm(Some((2.0, Some(5.0))));
        assert_eq!(late.by(5.01, true), Some(2.0));
        // Never closed up without a word.
        assert_eq!(late.said("x.dts"), None);
        late.lost = 0.5;
        assert!(late.said("x.dts").unwrap().contains("0.500s"));
    }

    /// The silence a hole in a bare stream is laid as: one frame of the
    /// codec's own length, in the shape asked for, where there is one.
    #[test]
    fn a_frame_of_silence_per_codec() {
        use ffmpeg_next::codec::Id;
        for (id, channels, rate, samples) in [
            (Id::AAC, 2, 48_000, 1024),
            (Id::AAC, 6, 48_000, 1024),
            (Id::AAC, 1, 32_000, 1024),
            (Id::AAC, 3, 48_000, 1024),
            (Id::AC3, 6, 48_000, 1536),
            (Id::MP2, 2, 48_000, 1152),
        ] {
            let (bytes, secs) = silent_frame(id, channels, rate, 0, None, None).unwrap_or_else(|| panic!("{id:?} {channels}"));
            assert!(!bytes.is_empty());
            // An AAC frame opens on its first channel element, not on a
            // program config element (id 5) of its own.
            assert!(id != Id::AAC || bytes[0] >> 5 != 5, "{id:?} {channels}");
            assert!((secs - f64::from(samples) / f64::from(rate)).abs() < 1e-9, "{id:?}");
        }
        // MP2 has no 5.1.
        assert!(silent_frame(Id::MP2, 6, 48_000, 0, None, None).is_none());
    }

    /// Every bit FFmpeg compares between a bare .mp3's first two frames, as
    /// the recording's frame has it: plain, joint, dual channel, mono.
    #[test]
    fn mp3_silence_says_what_the_recordings_frames_do() {
        use ffmpeg_next::codec::Id;
        for (channels, theirs) in [(2, 0x00), (2, 0x04), (2, 0x6C), (2, 0x8D), (1, 0xC0), (1, 0xC4)] {
            let Some((bytes, _)) = silent_frame(Id::MP3, channels, 48_000, 0, None, Some(theirs)) else {
                return; // A build of FFmpeg without the encoder.
            };
            assert_eq!(bytes[3] & 0xCF, theirs & 0xCF, "{channels} {theirs:#x}");
        }
    }

    #[test]
    fn flac_block_sizes() {
        // 4096 (code 12), 44.1 kHz, frame number 0.
        assert_eq!(flac_block(&[0xFF, 0xF8, 0xC9, 0x18, 0x00, 0xC2]), Some(4096));
        // 1152 (code 3), variable blocking.
        assert_eq!(flac_block(&[0xFF, 0xF9, 0x39, 0x18, 0x00, 0x00]), Some(1152));
        assert_eq!(flac_block(&[0xFF, 0xF8, 0x19, 0x18, 0x00, 0x00]), Some(192));
        assert_eq!(flac_block(&[0xFF, 0xF8, 0x89, 0x18, 0x00, 0x00]), Some(256));
        // 8-bit size after a one-byte frame number: the short last block.
        assert_eq!(flac_block(&[0xFF, 0xF8, 0x69, 0x18, 0x05, 0x9F, 0x00]), Some(160));
        // 16-bit size after a two-byte frame number (0xC2 0x80 = 128).
        assert_eq!(flac_block(&[0xFF, 0xF8, 0x79, 0x18, 0xC2, 0x80, 0x0F, 0xFF, 0x00]), Some(4096));
        // Reserved size, no sync, too short, a stray continuation byte.
        assert_eq!(flac_block(&[0xFF, 0xF8, 0x09, 0x18, 0x00]), None);
        assert_eq!(flac_block(&[0xFF, 0xF0, 0xC9, 0x18, 0x00]), None);
        assert_eq!(flac_block(&[0xFF, 0xF8, 0xC9]), None);
        assert_eq!(flac_block(&[0xFF, 0xF8, 0x69, 0x18, 0x80, 0x00]), None);
        assert_eq!(flac_block(&[0xFF, 0xF8, 0x79, 0x18, 0x00, 0x01]), None);
    }

    #[test]
    fn a_whole_adts_frame_states_its_own_length() {
        // A broadcast's frame header stating 9 bytes, and two of payload.
        let frame = [0xFF, 0xF9, 0x4C, 0x80, 0x01, 0x3F, 0xFC, 0x21, 0x00];
        assert!(whole_adts(&frame));
        // Cut short, run on into the next frame, or with no header at all.
        assert!(!whole_adts(&frame[..8]));
        assert!(!whole_adts(&[&frame[..], &[0x00]].concat()));
        assert!(!whole_adts(&frame[2..]));
        // Stereo by its header, so not read against an element sent before.
        assert!(!bare_adts(&frame));
        // The same with `channel_config` 0 and no element of its own: an
        // FFmpeg-made 2.1 or 4.0 track after its first frame.
        let mut bare = frame;
        bare[3] &= 0x3F;
        assert!(whole_adts(&bare));
        // What `headed` keeps of a packet that opens on the rest of a frame.
        let glued = [&frame[2..], &frame[..], &frame[..]].concat();
        assert_eq!(super::frames_behind(&glued), Some([frame, frame].concat()));
        assert_eq!(super::frames_behind(&glued[..glued.len() - 1]), Some(frame.to_vec()));
        // Past a second break as well, the frame cut short there left out; and
        // the last frame before a rest with no header kept.
        let twice = [&glued[..glued.len() - 1], &frame[..], &frame[..]].concat();
        assert_eq!(super::frames_behind(&twice), Some([frame, frame, frame].concat()));
        let rest = [&glued[..], &frame[2..]].concat();
        assert_eq!(super::frames_behind(&rest), Some([frame, frame].concat()));
        assert_eq!(super::frames_behind(&frame), None);
        assert_eq!(super::frames_behind(&frame[2..]), None);
        assert!(bare_adts(&bare));
        // And with one of its own (id 5 first), whose hole is not laid as
        // silence either: written as it is, not tried on the decoder.
        let mut own = bare;
        own[7] = 0xA0;
        assert!(bare_adts(&own));
        // Silence can be made for the stereo frame, not for the bare one,
        // whose hole is closed up: what the note on a left-out frame says.
        let gap = Gap::Silent { id: ffmpeg_next::codec::Id::AAC, bit_rate: 0, keep: None, made: Default::default(), left: (0, 0) };
        assert!(gap.fills(&frame));
        assert!(!gap.fills(&bare));
        assert!(!Gap::Closed.fills(&frame));
    }

    #[test]
    fn adts_frame_samples() {
        // A broadcast's frame: MPEG-2 LC 48 kHz stereo, one raw data block.
        assert_eq!(adts_samples(&[0xFF, 0xF9, 0x4C, 0x80, 0x2E, 0x7F, 0xFC]), Some(1024));
        // Three blocks.
        assert_eq!(adts_samples(&[0xFF, 0xF1, 0x4C, 0x80, 0x2E, 0x7F, 0xFE]), Some(3072));
        // An MPEG audio frame's sync (a layer after it), a fragment, too short.
        assert_eq!(adts_samples(&[0xFF, 0xFD, 0x90, 0x64, 0x00, 0x00, 0x00]), None);
        assert_eq!(adts_samples(&[0x21, 0x1A, 0x4C, 0x80, 0x2E, 0x7F, 0xFC]), None);
        assert_eq!(adts_samples(&[0xFF, 0xF1, 0x4C]), None);
    }

    #[test]
    fn eac3_packet_samples() {
        use super::eac3_samples;
        // Four words a frame: type, substream, fscod, numblkscod, bsid.
        let frame = |kind: u8, sub: u8, fscod: u8, blocks: u8, bsid: u8| {
            [0x0B, 0x77, kind << 6 | sub << 3, 3, fscod << 6 | blocks << 4 | 0x04, bsid << 3, 0, 0]
        };
        assert_eq!(eac3_samples(&frame(0, 0, 1, 3, 16)), Some(1536));
        assert_eq!(eac3_samples(&frame(0, 0, 3, 0, 16)), Some(1536));
        assert_eq!(eac3_samples(&frame(0, 0, 0, 0, 16).repeat(6)), Some(1536));
        assert_eq!(eac3_samples(&[frame(0, 0, 0, 3, 16), frame(1, 0, 0, 3, 16)].concat()), Some(1536));
        assert_eq!(eac3_samples(&[frame(0, 0, 0, 3, 16), frame(0, 1, 0, 3, 16)].concat()), Some(1536));
        assert_eq!(eac3_samples(&[frame(0, 0, 0, 3, 6), frame(1, 0, 0, 3, 16)].concat()), Some(1536));
        assert_eq!(eac3_samples(&[0; 8]), None);
    }

    #[test]
    fn dts_core_frames() {
        // 512 samples (NBLKS 15) at 48 kHz (SFREQ 13): FTYPE 1, SHORT 31,
        // CPF 0, NBLKS 15, FSIZE 1023, AMODE 9, SFREQ 13.
        let head = |nblks: u64, sfreq: u64| {
            let bits: u64 = (1 << 63) | (31 << 58) | (nblks << 50) | (1023 << 36) | (9 << 30) | (sfreq << 26);
            let b = bits.to_be_bytes();
            vec![0x7F, 0xFE, 0x80, 0x01, b[0], b[1], b[2], b[3], b[4], 0]
        };
        assert_eq!(dts_core(&head(15, 13)), Some((512, 48000)));
        assert_eq!(dts_core(&head(15, 8)), Some((512, 44100)));
        assert_eq!(dts_core(&head(7, 13)), Some((256, 48000)));
        // A reserved rate, too few blocks, no sync, too short.
        assert_eq!(dts_core(&head(15, 4)), None);
        assert_eq!(dts_core(&head(4, 13)), None);
        assert_eq!(dts_core(&[0x7F, 0xFE, 0x80, 0x00, 0xFC, 0x3C, 0, 0, 0, 0]), None);
        assert_eq!(dts_core(&[0x7F, 0xFE, 0x80, 0x01, 0xFC]), None);
    }

    #[test]
    fn opus_packet_samples() {
        // CELT 20 ms, one frame.
        assert_eq!(opus_samples(&[31 << 3]), Some(960));
        // CELT 2.5 ms, one frame.
        assert_eq!(opus_samples(&[16 << 3]), Some(120));
        // SILK 60 ms, two frames is 120 ms: the most a packet holds.
        assert_eq!(opus_samples(&[(3 << 3) | 1]), Some(5760));
        // Hybrid 10 ms, code 3 with four frames.
        assert_eq!(opus_samples(&[(12 << 3) | 3, 4]), Some(1920));
        // Over 120 ms, no frames, nothing at all.
        assert_eq!(opus_samples(&[(3 << 3) | 3, 3]), None);
        assert_eq!(opus_samples(&[(31 << 3) | 3, 0]), None);
        assert_eq!(opus_samples(&[(31 << 3) | 3]), None);
        assert_eq!(opus_samples(&[]), None);
    }
}
