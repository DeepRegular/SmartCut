//! Which containers can hold which codecs.
//!
//! A cut copies the recording's own frames, so what comes out is written in
//! the codec that went in, and not every container has a box for every
//! codec. Three things can happen where one does not, and only two of them
//! are any use:
//!
//! - **The muxer refuses.** An `.mp4` asked for VP8, a `.mov` asked for
//!   TrueHD: the header is never written and the cut stops with an error.
//! - **The muxer writes it as private data.** This is MPEG-TS, and it is why
//!   this module exists. A transport stream declares every stream by a type
//!   in its programme map, and libavformat has one for each codec the format
//!   has a type for. For everything else it writes `0x06` -- private data of
//!   no stated kind -- and says nothing at all. The cut finishes, the file is
//!   the right size, and every player reads the pictures as `bin_data`:
//!   carried, declared, and unplayable. Measured with VP9, AV1 and VP8 into a
//!   `.ts`, and with FLAC and Vorbis; VP8 came out declared as MPEG-4 video,
//!   which is worse again, being a description that is not true.
//! - **It fits and is written.** Everything else.
//!
//! So the transport stream is answered from a list of what it *has* types
//! for, and the others from a list of what they are known to refuse. The
//! asymmetry is the point: a format whose stream types are enumerated by its
//! own standard can be asked what it holds, and a container that says no out
//! loud needs no list to be safe -- the list is only there so the window can
//! grey the answer out before somebody waits through a cut for it.
//!
//! The window asks the same questions through
//! [`crate::cut::holds`](holds), so that what is greyed on the output
//! settings screen and what the engine will write are one answer. See
//! `lockContainer` in `gui/src/app.js`.

use ffmpeg_next as ff;

/// The picture codecs a transport stream has a stream type for.
///
/// MPEG-2 and H.264 are what a broadcast is; HEVC is what a 4K one is; VC-1
/// and MPEG-4 are what a disc can be. Each of those five was cut into a
/// `.ts` and read back. VVC is here on the format's own account rather than
/// on a measurement -- it has a type, and nothing this program does would
/// reach it any other way.
const TS_VIDEO: &[&str] = &[
    "mpeg1video",
    "mpeg2video",
    "mpeg4",
    "h264",
    "hevc",
    "vvc",
    "vc1",
];

/// And the sound.
///
/// `pcm_bluray` is Blu-ray LPCM, which is the one linear PCM a transport
/// stream can declare -- a DVD's becomes it and so does anything this
/// program writes as LPCM into a `.ts`; see `carriage` in [`crate::cut`].
/// Opus is carried with a registration descriptor saying so, which is what
/// makes it readable back; FLAC and Vorbis have no type and are the ones
/// this list is keeping out.
///
/// `pcm_dvd` is a DVD's LPCM as it is read, and is here for the same reason
/// `pcm_bluray` is: a cut copying it into a `.ts` writes it as Blu-ray LPCM
/// (`carriage` again), so the transport stream holds it. Left out, the
/// window greyed `.ts` and `.m2ts` for every DVD with LPCM sound while the
/// cut into either was fine. Nothing that writes a stream declares it as
/// `pcm_dvd` -- the sound-only writer names what it declares, which is never
/// this -- so no stream reaches a transport stream under this name.
const TS_AUDIO: &[&str] = &[
    "aac",
    "aac_latm",
    "ac3",
    "eac3",
    "dts",
    "truehd",
    "mlp",
    "mp1",
    "mp2",
    "mp3",
    "opus",
    "pcm_bluray",
    "pcm_dvd",
];

/// What an MP4 refuses. VP9 and AV1 are written; TrueHD is written on this
/// program's own insistence, which it says out loud (see `outside` in
/// [`crate::cut`]).
///
/// A 4K broadcast's LATM AAC is the one a recording of this program's own
/// kind runs into: the muxer has no tag for it and the cut stopped with
/// "Invalid argument" after planning. Bare MLP and 8-bit PCM are turned away
/// the same way, "Could not find tag", whatever the compliance level -- the
/// unsigned kind a WAV holds and the signed kind (`twos`) an old QuickTime
/// file does alike.
///
/// And the intermediate and lossless picture codecs a camera, an editor or a
/// capture card writes into a `.mov` or a `.mkv`: ProRes, DNxHD, CineForm,
/// DV, HAP, FFV1, Ut Video, HuffYUV, v210, QuickTime Animation and
/// uncompressed pictures, and H.263, Sorenson Spark, the old Microsoft
/// MPEG-4s and Theora, which an MP4 has no tag for either. Each was cut out
/// of a `.mov` or `.mkv` into a `.mp4` with libavformat 61 and turned away
/// at the header, "Could not find tag for codec": the cut planned and then
/// stopped with a bare "Invalid argument". WavPack is among the sound's.
///
/// So are the rest of what a `.wmv`, an old `.avi` or a `.mkv` holds and an
/// MP4 has no tag for: Windows Media sound, TTA, Speex, G.711 and the
/// ADPCMs, and the older or rarer capture and lossless picture codecs. Each
/// but WMA Pro was cut with FFmpeg 7.1 and stopped the same bare way. So was
/// the telephone and toy sound at the end of the list.
const MP4_REFUSES: &[&str] = &[
    "vp8", "aac_latm", "mlp", "pcm_u8", "pcm_s8", "prores", "hap", "dnxhd", "cfhd", "dvvideo",
    "v210", "ffv1", "utvideo", "huffyuv", "qtrle", "rawvideo", "h263", "flv1", "msmpeg4v2",
    "msmpeg4v3", "wmv1", "wmv2", "theora", "wavpack", "wmav1", "wmav2", "wmapro", "tta", "speex",
    "pcm_alaw", "pcm_mulaw", "adpcm_ms", "adpcm_ima_wav", "adpcm_ima_qt", "adpcm_yamaha", "asv1",
    "cinepak", "ffvhuff", "magicyuv", "r210", "snow", "speedhq", "svq1", "v410", "zmbv",
    "adpcm_swf", "adpcm_g722", "adpcm_g726", "adpcm_g726le", "gsm", "gsm_ms", "g723_1",
    "nellymoser", "ra_144",
];

/// The sound a program stream holds, a `.mpg` or a `.vob`: MPEG audio, AC-3,
/// DTS and 16 bit big-endian linear PCM, the packs a DVD's own sound comes
/// in. The muxer turns anything else away at the header with "Invalid
/// argument" -- AAC, E-AC-3, Opus, Vorbis, FLAC and 24 bit PCM among them --
/// and a cut planned and stopped with that and nothing else.
const PS_AUDIO: &[&str] = &["mp1", "mp2", "mp3", "ac3", "dts", "pcm_s16be"];

/// And its pictures. The muxer turns none away: it writes whatever it is
/// given as a video stream and names no codec, and a reader tells what it is
/// by looking at the pictures, which it does for these five alone. Pictures
/// in 38 codecs, a Blu-ray's VC-1 among them, were cut into a `.mpg` and a
/// `.vob` with FFmpeg 7.1. These came back picture for picture; VP8, VP9, AV1,
/// MJPEG, H.263, the Microsoft MPEG-4s, FFV1, ProRes, DNxHD, JPEG 2000, VC-1
/// and the rest came back as a stream of no codec or none at all, while the
/// cut said it had written them.
const PS_VIDEO: &[&str] = &["mpeg1video", "mpeg2video", "mpeg4", "h264", "hevc"];

/// The sound a NUT file takes and drops the block length of, which it cannot
/// be decoded without: a cut to one said it was written, and not one frame
/// could be read. [`crate::sound`] refuses the same four.
const NUT_LOSES: &[&str] = &["wmav1", "wmav2", "adpcm_ima_wav", "adpcm_ms"];

/// What a Matroska file refuses, which is one thing: 8-bit PCM is stored the
/// way a WAV stores it, unsigned, and the muxer has no tag for the signed
/// kind an old QuickTime file carries. Asked for as 24 bit it is written
/// wide, which every container here holds.
///
/// And uncompressed pictures, which it keeps only under a fourcc naming their
/// layout. The copy goes out with none, and the muxer turns it away at the
/// header -- "Raw RGB is not supported Natively in Matroska" for every
/// layout, YUV ones included -- and the cut planned and stopped with a bare
/// "Invalid argument". QuickTime Animation is written, and loses the sample
/// depth its decoder needs: "Unsupported colorspace: 0 bits/sample" on every
/// picture, the same as `ffmpeg -c copy` makes of it.
///
/// And big-endian 64 bit floats, a QuickTime file's `fl64`: Matroska holds
/// floats little-endian only, and the 32 bit kind is turned round on the way
/// in (see where the cut plans its sound), but nothing here writes 64 bit
/// floats afresh, so the copy stopped at the header with "Invalid argument".
const MKV_REFUSES: &[&str] = &["pcm_s8", "rawvideo", "qtrle", "pcm_f64be"];

/// What a QuickTime file refuses. It takes the MP4 family's pictures except
/// the three WebM carries, and its sound stops at the lossless ones: "vp9
/// only supported in MP4", "VP8 muxing is currently not supported", and a
/// plain refusal of the header for TrueHD, FLAC, Opus and TTA.
///
/// Windows Media sound it writes, and without the block size and the record
/// its decoder opens on: the cut said it had succeeded and the sound was
/// "block_align is not set" to everything that read it back. Yamaha, Flash
/// and G.722 ADPCM it writes with every frame at the wrong time (6 s of sound
/// stated as 6 ms), and Microsoft's and IMA's kinds of a `.wav` and
/// RealAudio 1.0 stop it at the first packet or before it.
const MOV_REFUSES: &[&str] = &[
    "vp8", "vp9", "av1", "truehd", "mlp", "flac", "opus", "wavpack", "tta", "wmav1", "wmav2",
    "adpcm_yamaha", "adpcm_swf", "adpcm_g722", "adpcm_ms", "adpcm_ima_wav", "ra_144",
];

/// What a WebM holds, which is the shortest list of the lot and the reason
/// the window has had one container greyed out since before this module.
const WEBM: &[&str] = &["vp8", "vp9", "av1", "opus", "vorbis"];

/// What an Ogg file holds: the codecs libavformat's Ogg muxer has a mapping
/// for (`ogg_init`), whichever of its names it is written under -- `.ogg`,
/// `.oga`, `.ogv`, `.spx` or `.opus`. Anything else it turns away at the
/// header with "Unsupported codec id", once the output has been created:
/// AAC, AC-3, MP2, MP3 and linear PCM among the sound, H.264 and MPEG-2
/// among the pictures. Each was written with FFmpeg 7.1 into all of them.
const OGG: &[&str] = &["vorbis", "opus", "flac", "speex", "theora", "vp8"];

/// The sound an AVI has a WAVE tag for and cannot time. It has no stamps: a
/// reader works each frame's time out of the header's sample size and byte
/// rate, which these do not fit -- frames of no one size, or a header
/// libavformat writes with the wrong one. Each was cut into an `.avi` with
/// FFmpeg 7.1 and came back at the wrong times: 6 s of E-AC-3 and DTS in
/// 0.75 s, of Vorbis in 0.05, of G.722 in 3, and two thirds of Flash ADPCM
/// missing. Speex is timed by a bit rate its packets, padded to whole bytes,
/// run past: 20 s of it in one channel came back 0.26 s late at 8 kHz and
/// 0.14 at 16, more in stereo, and at 32 kHz in twice its length. Some
/// encodings of it come out even, and nothing in the header says which.
/// `ffmpeg -c copy` writes the same files. FLAC and the other ADPCMs go wrong
/// only from some recordings: see [`avi_mistimes`].
const AVI_MISTIMES: &[&str] = &["eac3", "dts", "vorbis", "speex", "adpcm_g722", "adpcm_swf"];

/// Which container a cut is going into, by the name on the end of it.
///
/// The families rather than the extensions: a `.m2ts` is a transport stream
/// written in Blu-ray's framing, and what it can hold is what a `.ts` can.
/// An empty answer is a name this program does not write, which is nothing
/// to refuse on -- the muxer will have its own opinion and it is welcome to
/// it.
pub fn family(output: &str) -> &'static str {
    match extension(output).as_str() {
        "ts" | "m2ts" | "mts" | "m2t" => "ts",
        // An MP4 by another name, written by the MP4 muxer: see where the
        // cut opens its output.
        "mp4" | "m4v" => "mp4",
        "mov" => "mov",
        "mkv" => "mkv",
        "webm" => "webm",
        "mpg" | "mpeg" | "vob" | "dvd" => "ps",
        // Not offered by the window; a name the command line can be given.
        // Asked about by [`pictures_refused`], and [`holds`] for its sound.
        "avi" => "avi",
        // Nor these, the names libavformat writes an ASF file and an Ogg
        // file under: asked about by [`holds`] alone.
        "asf" | "wmv" | "wma" => "asf",
        "ogg" | "oga" | "ogv" | "spx" | "opus" => "ogg",
        "nut" => "nut",
        _ => "",
    }
}

/// The name's ending, lowercased: what follows the last dot of the file's
/// own name, or nothing where there is no dot.
///
/// The way libavformat picks a muxer by the name (`av_match_ext`), rather
/// than the way [`std::path::Path::extension`] reads one: a file named just
/// `.ts` has no extension to `Path`, which takes it for a hidden file's
/// stem, while libavformat writes it as a transport stream.
pub fn extension(output: &str) -> String {
    std::path::Path::new(output)
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.rsplit_once('.'))
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default()
}

/// Whether a container of this family can carry a stream in this codec.
///
/// The codec is libav's own name for it, lowercased, which is how every
/// stream this program has read names itself -- see `VideoInfo::codec` and
/// [`name_of`] for the one going the other way.
pub fn holds(family: &str, codec: &str) -> bool {
    match family {
        "ts" => TS_VIDEO.contains(&codec) || TS_AUDIO.contains(&codec),
        "mp4" => !MP4_REFUSES.contains(&codec),
        "ps" => PS_VIDEO.contains(&codec) || PS_AUDIO.contains(&codec),
        "mov" => !MOV_REFUSES.contains(&codec),
        "webm" => WEBM.contains(&codec),
        "mkv" => !MKV_REFUSES.contains(&codec),
        // The pictures by their fourcc (see [`pictures_refused`]), the sound
        // by its WAVE format tag, which an AVI names it by and has none for
        // ALAC, Opus or big-endian PCM: the muxer turned each away at the
        // header with a bare "Operation not permitted".
        "avi" => !is_sound(codec) || (riff_sound(codec) && !AVI_MISTIMES.contains(&codec)),
        // An ASF file names its sound the same way, from the same table, and
        // turns away one it has no tag for at the header with "Operation not
        // permitted" -- Opus, ALAC, TrueHD, MLP and big-endian PCM, measured
        // with FFmpeg 7.1. Its pictures it names by the same fourcc an AVI
        // does, and stopped at the header with "Invalid argument" for those
        // with none: HEVC, ProRes, DNxHD, HAP, GIF, QuickTime Animation and
        // uncompressed pictures.
        "asf" if is_sound(codec) => riff_sound(codec),
        "asf" => riff_pictures(codec),
        "ogg" => OGG.contains(&codec),
        "nut" => !NUT_LOSES.contains(&codec),
        // An unknown name is not this module's to refuse.
        _ => true,
    }
}

/// Why a container of this family cannot carry these particular pictures,
/// where the codec's name alone does not answer it: `None` where it can.
///
/// Two of them read the pictures by a fourcc, and what they are told is not
/// always what the recording was:
///
/// - **An AVI** names its pictures by the fourcc alone. A codec it has no
///   fourcc for (ProRes, DNxHD, HAP, HEVC, QuickTime Animation) is written
///   with none, and read back as uncompressed RGB: a file of the right size
///   and no pictures. Uncompressed pictures keep the recording's fourcc where
///   an AVI has it (see where the cut declares its video stream); with none,
///   an AVI reads 24, 32 and 16 bit samples as BGR, BGRA and 15-bit RGB, so
///   `rgb24` or `argb` came back with their colours swapped, and anything
///   else (48 bit RGB, grey from a QuickTime file) not at all.
/// - **A QuickTime file** has a layout for a short list of uncompressed
///   pictures. Anything else is written all the same, under the nearest
///   tag: a 4:2:0 AVI cut into a `.mov` was "Invalid pixel format" on every
///   picture, a 4:2:2 planar one read as 15-bit RGB, and an AVI's greys
///   (`Y800`) as a palette of no colours it had (`ffmpeg -c copy` the same).
///
/// `format` and `tag` are the recording's stream's, as libav read them.
pub fn pictures_refused(family: &str, id: ff::codec::Id, format: i32, tag: u32) -> Option<&'static str> {
    use ff::ffi::AVPixelFormat as F;
    let is = |list: &[F]| list.iter().any(|&f| f as i32 == format);
    let raw = id == ff::codec::Id::RAWVIDEO;
    // SAFETY: lookups in libavformat's static tag tables, ended by the null
    // pointer the call expects.
    let riff = |of_tag: Option<u32>| unsafe {
        let tables = [ff::ffi::avformat_get_riff_video_tags(), std::ptr::null()];
        match of_tag {
            Some(tag) => ff::ffi::av_codec_get_id(tables.as_ptr(), tag) == id.into(),
            None => ff::ffi::av_codec_get_tag(tables.as_ptr(), id.into()) != 0,
        }
    };
    match family {
        "avi" if raw => {
            // Kept as it is: the recording's own AVI fourcc, or an AVI's own
            // fourcc-less RGB (its palette in the stream's header).
            let kept = tag != 0 && riff(Some(tag));
            let bare = tag == 0 && is(&[F::AV_PIX_FMT_PAL8]);
            // What an AVI with no fourcc reads the samples as.
            let as_read = is(&[F::AV_PIX_FMT_BGR24, F::AV_PIX_FMT_BGRA, F::AV_PIX_FMT_RGB555LE]);
            (!(kept || bare || as_read)).then_some(
                "an AVI names the layout of uncompressed pictures by a fourcc, and has none for \
                 these, so they would be read back in another layout",
            )
        }
        // AV1 has a fourcc and the muxer still turns it away, with
        // "Operation not permitted".
        "avi" if !riff(None) || id == ff::codec::Id::AV1 => Some(
            "an AVI names its pictures by a fourcc and has none for these, so they would be read \
             back as uncompressed pictures",
        ),
        "mov" if raw
            && !is(&[
                F::AV_PIX_FMT_YUYV422,
                F::AV_PIX_FMT_UYVY422,
                F::AV_PIX_FMT_RGB555BE,
                F::AV_PIX_FMT_RGB555LE,
                F::AV_PIX_FMT_RGB565LE,
                F::AV_PIX_FMT_RGB565BE,
                F::AV_PIX_FMT_GRAY16BE,
                F::AV_PIX_FMT_RGB24,
                F::AV_PIX_FMT_BGR24,
                F::AV_PIX_FMT_ARGB,
                F::AV_PIX_FMT_BGRA,
                F::AV_PIX_FMT_RGBA,
                F::AV_PIX_FMT_ABGR,
                F::AV_PIX_FMT_RGB48BE,
                F::AV_PIX_FMT_PAL8,
                F::AV_PIX_FMT_MONOWHITE,
            ]) =>
        {
            Some(
                "a QuickTime file has no layout for uncompressed pictures of this kind, so they \
                 would be read back in another one",
            )
        }
        _ => None,
    }
}

/// [`pictures_refused`] asked of a recording the asker knows only by its
/// path: the output settings screen, which greys a container the cut would
/// refuse. The recording's main pictures, as the open picks them (see
/// [`crate::input::main_pictures`]), with the layout and fourcc libav read for them --
/// what the cut asks about. `None` where the file cannot be opened: nothing
/// to refuse on here, and the cut will say what is wrong.
pub fn pictures_refused_at(path: &str, family: &str) -> Option<&'static str> {
    let ictx = crate::input::open_local(path).ok()?;
    let st = crate::input::main_pictures(&ictx)?;
    let par = st.parameters();
    // SAFETY: the parameters belong to the stream of the open context.
    let (format, tag) = unsafe { ((*par.as_ptr()).format, (*par.as_ptr()).codec_tag) };
    pictures_refused(family, par.id(), format, tag)
}

/// Whether an AVI has a WAVE tag for this sound and would still time it
/// wrongly: by its codec, or by what the recording is.
///
/// - **FLAC** declared as an AVI or an ASF file had it: both state a block
///   size, which the next AVI is timed by, and 34 s of sound came back over
///   318. Declared as a `.mkv`, an `.mp4` or a `.nut` has it, or as an
///   encoder does, which state none, a chunk is a frame, at its right time,
///   an AVI's own frames joined on behind included -- while the block
///   libavformat then states, a sample of every channel, is no more than four
///   bytes. Past that it is read back by its bytes: 34 s of 24-bit stereo in
///   6 to 29, and six channels in 13 of 17.
/// - **ADPCM**, by the byte rate it states. An AVI times it by that rate, and
///   a recording that states another than its blocks come to (libavformat's
///   own `.avi` and `.mkv` do) lost two thirds of its sound; one that states
///   the right rate is cut as it should be.
///
/// `channels` is what is written, and `par` the recording's own statement of
/// the track, where its own frames are what goes in: of a join, the
/// recording's that the file is declared by.
pub fn avi_mistimes(codec: &str, channels: u16, par: Option<&ff::codec::Parameters>) -> bool {
    if AVI_MISTIMES.contains(&codec) {
        return true;
    }
    if codec == "flac" {
        // SAFETY: a valid codec parameters struct, read.
        let (block, bits) = par.map_or((0, 0), |p| unsafe {
            ((*p.as_ptr()).block_align, (*p.as_ptr()).bits_per_coded_sample)
        });
        // 16 is what libavformat writes for a width nobody stated, as an
        // encoder here does not.
        let bits = if bits > 0 { bits } else { 16 };
        return block > 0 || i32::from(channels) * bits / 8 > 4;
    }
    let Some(par) = par.filter(|_| codec.starts_with("adpcm_")) else {
        return false;
    };
    // SAFETY: a valid codec parameters struct, read, and handed to a function
    // of libavcodec that only reads it.
    let (block, rate, bits, samples) = unsafe {
        let p = par.as_ptr() as *mut ff::ffi::AVCodecParameters;
        let samples = ff::ffi::av_get_audio_frame_duration2(p, (*p).block_align);
        ((*p).block_align, (*p).sample_rate, (*p).bit_rate, samples)
    };
    if block <= 0 || rate <= 0 || samples <= 0 {
        return false;
    }
    let due = f64::from(block) * 8.0 * f64::from(rate) / f64::from(samples);
    (bits as f64 - due).abs() > due * 0.02
}

/// Whether an AVI has a WAVE format tag for this sound codec.
fn riff_sound(codec: &str) -> bool {
    let Ok(name) = std::ffi::CString::new(codec) else { return false };
    // SAFETY: lookups in libavcodec's and libavformat's static tables, the
    // second ended by the null pointer the call expects.
    unsafe {
        let d = ff::ffi::avcodec_descriptor_get_by_name(name.as_ptr());
        if d.is_null() {
            return false;
        }
        let tables = [ff::ffi::avformat_get_riff_audio_tags(), std::ptr::null()];
        ff::ffi::av_codec_get_tag(tables.as_ptr(), (*d).id) != 0
    }
}

/// Whether an ASF file or an AVI has a fourcc for these pictures; a name
/// libav does not know is not refused on.
fn riff_pictures(codec: &str) -> bool {
    let Ok(name) = std::ffi::CString::new(codec) else { return true };
    // SAFETY: as in [`riff_sound`].
    unsafe {
        let d = ff::ffi::avcodec_descriptor_get_by_name(name.as_ptr());
        let tables = [ff::ffi::avformat_get_riff_video_tags(), std::ptr::null()];
        d.is_null() || ff::ffi::av_codec_get_tag(tables.as_ptr(), (*d).id) != 0
    }
}

/// Whether libav knows this codec as one of sound.
fn is_sound(codec: &str) -> bool {
    let Ok(name) = std::ffi::CString::new(codec) else { return false };
    // SAFETY: a lookup in libavcodec's static table by a NUL-terminated
    // name; the answer is a pointer into that table or null.
    unsafe {
        let d = ff::ffi::avcodec_descriptor_get_by_name(name.as_ptr());
        !d.is_null() && (*d).type_ == ff::ffi::AVMediaType::AVMEDIA_TYPE_AUDIO
    }
}

/// The codecs a disc of recordings can describe.
///
/// A BDAV clip index names each stream by a coding type, and there are five
/// of them for pictures. What is not one of the five used to be written as
/// MPEG-2 -- the fallback in [`crate::bdav::video_coding`] -- which is a
/// disc whose index says one thing and whose stream is another.
pub fn disc_holds_video(codec: &str) -> bool {
    matches!(codec, "mpeg1video" | "mpeg2video" | "h264" | "hevc" | "vc1")
}

/// And the sound, where the fallback was AAC for the same reason.
pub fn disc_holds_audio(codec: &str) -> bool {
    matches!(
        codec,
        "aac" | "aac_latm" | "ac3" | "eac3" | "dts" | "truehd" | "mlp" | "pcm_bluray" | "mp1"
            | "mp2" | "mp3"
    )
}

/// The codec a kept sound track goes onto a disc as, for asking
/// [`disc_holds_audio`] before the cut rather than after it: the one asked
/// for (`""` or `"source"` for the recording's own), linear PCM being
/// Blu-ray's, and a DVD's LPCM copied being rewritten as Blu-ray's -- the
/// same rule as `carriage` in [`crate::cut`].
///
/// A transport stream holds Opus and a disc's index has no coding type for
/// it, so a cut onto a disc was refused only once it had been written --
/// and in the window, with every recording of the run after it.
pub fn on_a_disc_as<'a>(codec: &'a str, asked: &'a str) -> &'a str {
    match asked {
        "" | "source" if codec == "pcm_dvd" => "pcm_bluray",
        "" | "source" => codec,
        "lpcm" | "pcm" => "pcm_bluray",
        named => named,
    }
}

/// libav's name for a codec, spelled the way every stream this program has
/// read is spelled: the identifier, lowercased.
pub fn name_of(id: ff::codec::Id) -> String {
    format!("{id:?}").to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_transport_stream_holds_a_broadcast_and_not_a_webm() {
        // A DVD's LPCM as it is read: the cut writes it as Blu-ray's.
        for codec in ["mpeg2video", "h264", "hevc", "vc1", "aac", "ac3", "mp2", "pcm_dvd"] {
            assert!(holds("ts", codec), "{codec}");
        }
        for codec in ["vp8", "vp9", "av1", "flac", "vorbis"] {
            assert!(!holds("ts", codec), "{codec}");
        }
    }

    #[test]
    fn a_disc_stream_is_a_transport_stream() {
        assert_eq!(family("BDAV/STREAM/00001.m2ts"), "ts");
        assert_eq!(family("/tmp/CUT.TS"), "ts");
        assert_eq!(family("cut.mkv"), "mkv");
        assert_eq!(family("cut.wav"), "");
    }

    #[test]
    fn what_each_of_the_others_turns_away() {
        assert!(!holds("mp4", "vp8"));
        assert!(holds("mp4", "vp9"));
        assert!(holds("mp4", "truehd"));
        assert!(!holds("mp4", "aac_latm") && holds("mov", "aac_latm"));
        assert!(!holds("mov", "vp9"));
        assert!(!holds("mov", "opus"));
        assert!(holds("mov", "ac3"));
        // What a .wmv or an old .avi holds.
        for codec in ["wmav2", "pcm_alaw", "adpcm_ms", "cinepak"] {
            assert!(!holds("mp4", codec) && holds("mkv", codec) && holds("avi", codec), "{codec}");
        }
        assert!(!holds("mov", "wmav2") && holds("mov", "pcm_alaw"));
        assert!(!holds("mov", "adpcm_ms") && holds("mov", "adpcm_ima_qt") && holds("mov", "adpcm_g726"));
        assert!(!holds("mp4", "g723_1") && holds("mp4", "pcm_f64le") && holds("mov", "g723_1"));
        // Matroska, and a container this program does not write.
        assert!(holds("mkv", "vp8") && holds("mkv", "truehd"));
        // Signed 8-bit PCM has a tag only in QuickTime; unsigned is a WAV's
        // and Matroska's.
        assert!(!holds("mp4", "pcm_s8") && !holds("mkv", "pcm_s8") && holds("mov", "pcm_s8"));
        assert!(!holds("mp4", "pcm_u8") && holds("mkv", "pcm_u8"));
        // Matroska's floats are little-endian; the 32 bit kind is turned round.
        assert!(!holds("mkv", "pcm_f64be") && holds("mkv", "pcm_f64le") && holds("mov", "pcm_f64be"));
        assert!(holds("", "vp8"));
        // An AVI's sound by its WAVE tag.
        for codec in ["aac", "ac3", "mp2", "mp3", "wmav2", "flac", "adpcm_ima_wav", "pcm_s16le", "pcm_s24le", "pcm_f32le", "pcm_f64le"] {
            assert!(holds("avi", codec), "{codec}");
        }
        // The last five have a tag and come back at the wrong times.
        for codec in [
            "alac", "opus", "pcm_s16be", "pcm_s24be", "pcm_f32be", "eac3", "dts", "vorbis", "speex", "adpcm_g722",
        ] {
            assert!(!holds("avi", codec), "{codec}");
        }
        assert!(holds("avi", "h264") && holds("avi", "prores"));
    }

    #[test]
    fn adpcm_goes_into_an_avi_by_the_rate_it_states() {
        use ff::ffi::AVCodecID as I;
        let par = |id: I, block: i32, bits: i64| {
            let mut p = ff::codec::Parameters::new();
            // SAFETY: parameters of our own, filled in.
            unsafe {
                let c = p.as_mut_ptr();
                (*c).codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_AUDIO;
                (*c).codec_id = id;
                (*c).sample_rate = 48_000;
                (*c).block_align = block;
                (*c).bits_per_coded_sample = 4;
                (*c).bit_rate = bits;
                (*c).ch_layout.nb_channels = 2;
            }
            p
        };
        // 1024 bytes hold 1012 samples of Microsoft's and 1017 of IMA's.
        let wrong = |codec: &str, p: ff::codec::Parameters| avi_mistimes(codec, 2, Some(&p));
        assert!(!wrong("adpcm_ms", par(I::AV_CODEC_ID_ADPCM_MS, 1024, 1024 * 8 * 48_000 / 1012)));
        assert!(!wrong("adpcm_ima_wav", par(I::AV_CODEC_ID_ADPCM_IMA_WAV, 1024, 1024 * 8 * 48_000 / 1017)));
        assert!(wrong("adpcm_ms", par(I::AV_CODEC_ID_ADPCM_MS, 1024, 128_000)));
        assert!(wrong("adpcm_ima_wav", par(I::AV_CODEC_ID_ADPCM_IMA_WAV, 1024, 0)));
        let unstated = |codec: &str| avi_mistimes(codec, 2, None);
        assert!(unstated("dts") && !unstated("ac3") && !unstated("adpcm_ms"));
    }

    #[test]
    fn flac_goes_into_an_avi_by_the_recording() {
        let flac = |channels: u16, block: i32, bits: i32| {
            let mut p = ff::codec::Parameters::new();
            // SAFETY: parameters of our own, filled in.
            unsafe {
                (*p.as_mut_ptr()).block_align = block;
                (*p.as_mut_ptr()).bits_per_coded_sample = bits;
            }
            avi_mistimes("flac", channels, Some(&p))
        };
        assert!(!flac(2, 0, 16) && !flac(1, 0, 24) && !flac(2, 0, 0));
        // From an AVI or an ASF file, which state a block; wide.
        assert!(flac(2, 1, 16) && flac(2, 0, 24) && flac(6, 0, 16));
        // Encoded again, where the encoder states no width.
        assert!(!avi_mistimes("flac", 2, None) && avi_mistimes("flac", 6, None));
        assert!(!avi_mistimes("ac3", 2, None));
    }

    #[test]
    fn an_asf_and_an_ogg_file() {
        for name in ["x.wma", "x.WMV", "x.asf"] {
            assert_eq!(family(name), "asf", "{name}");
        }
        for name in ["x.ogg", "x.oga", "x.OGV", "x.spx", "x.opus"] {
            assert_eq!(family(name), "ogg", "{name}");
        }
        // What FFmpeg 7.1's ASF muxer wrote and what it turned away.
        for codec in ["aac", "ac3", "eac3", "mp2", "mp3", "vorbis", "flac", "dts", "speex", "wmav2", "pcm_s16le", "pcm_s24le", "pcm_f32le", "pcm_u8"] {
            assert!(holds("asf", codec), "{codec}");
        }
        for codec in ["opus", "alac", "truehd", "mlp", "pcm_s16be"] {
            assert!(!holds("asf", codec), "{codec}");
        }
        for codec in ["h264", "vp8", "vp9", "av1", "mpeg2video", "mpeg4", "theora", "ffv1", "wmv2"] {
            assert!(holds("asf", codec), "{codec}");
        }
        for codec in ["hevc", "prores", "dnxhd", "hap", "gif", "qtrle", "rawvideo"] {
            assert!(!holds("asf", codec), "{codec}");
        }
        // And its Ogg muxer.
        for codec in ["vorbis", "opus", "flac", "speex", "theora", "vp8"] {
            assert!(holds("ogg", codec), "{codec}");
        }
        for codec in ["aac", "ac3", "mp2", "mp3", "dts", "truehd", "pcm_s16le", "h264", "vp9", "av1", "mpeg2video"] {
            assert!(!holds("ogg", codec), "{codec}");
        }
        // And its NUT muxer.
        assert!(!holds(family("x.nut"), "wmav2") && !holds("nut", "adpcm_ms") && holds("nut", "aac"));
    }

    #[test]
    fn a_name_is_read_the_way_libav_reads_it() {
        assert_eq!(family("/out/.ts"), "ts");
        assert_eq!(family("/out/.M2TS"), "ts");
        assert_eq!(family("/out/ts"), "");
        assert_eq!(family("/out.d/cut"), "");
        assert_eq!(family("a.b.mkv"), "mkv");
        assert_eq!(extension("x/CUT.Mp4"), "mp4");
        assert_eq!(extension("x/cut"), "");
    }

    #[test]
    fn the_intermediate_codecs_and_the_program_stream() {
        for codec in ["prores", "dnxhd", "ffv1", "hap", "dvvideo", "cfhd", "wavpack"] {
            assert!(!holds("mp4", codec) && holds("mkv", codec), "{codec}");
        }
        assert!(holds("mp4", "mjpeg") && holds("mp4", "mpeg2video") && holds("mp4", "hevc"));
        assert!(holds("mov", "prores") && !holds("mov", "wavpack"));
        // A .m4v is written by the MP4 muxer.
        assert_eq!(family("x.m4v"), "mp4");
        // A program stream, its pictures and its sound by list.
        assert_eq!(family("x.VOB"), "ps");
        assert_eq!(family("x.mpg"), "ps");
        for codec in ["mpeg2video", "mpeg1video", "mpeg4", "h264", "hevc", "ac3", "mp2", "dts", "pcm_s16be"] {
            assert!(holds("ps", codec), "{codec}");
        }
        for codec in ["av1", "vp9", "vp8", "vc1", "wmv3", "mjpeg", "h263", "msmpeg4v3", "ffv1", "prores", "dnxhd"] {
            assert!(!holds("ps", codec), "{codec}");
        }
        for codec in ["aac", "eac3", "opus", "vorbis", "flac", "pcm_s24be", "pcm_s16le", "truehd"] {
            assert!(!holds("ps", codec), "{codec}");
        }
    }

    #[test]
    fn what_a_fourcc_decides() {
        use ff::codec::Id;
        use ff::ffi::AVPixelFormat as F;
        let tag = |t: &[u8; 4]| u32::from_le_bytes(*t);
        assert_eq!(family("x.AVI"), "avi");
        // An AVI: no fourcc for these codecs; one for these.
        for id in [Id::PRORES, Id::DNXHD, Id::HAP, Id::HEVC, Id::QTRLE, Id::AV1] {
            assert!(pictures_refused("avi", id, 0, 0).is_some(), "{id:?}");
        }
        for id in [Id::H264, Id::MPEG4, Id::MJPEG, Id::UTVIDEO, Id::FFV1, Id::DVVIDEO] {
            assert!(pictures_refused("avi", id, 0, 0).is_none(), "{id:?}");
        }
        // Uncompressed: kept under an AVI fourcc, or read back as it was.
        let raw = |fam, f: F, t| pictures_refused(fam, Id::RAWVIDEO, f as i32, t);
        assert!(raw("avi", F::AV_PIX_FMT_YUV420P, tag(b"I420")).is_none());
        assert!(raw("avi", F::AV_PIX_FMT_UYVY422, tag(b"2vuy")).is_none());
        assert!(raw("avi", F::AV_PIX_FMT_BGR24, tag(b"24BG")).is_none());
        assert!(raw("avi", F::AV_PIX_FMT_PAL8, 0).is_none());
        assert!(raw("avi", F::AV_PIX_FMT_RGB24, tag(b"raw ")).is_some());
        assert!(raw("avi", F::AV_PIX_FMT_PAL8, tag(b"raw ")).is_some());
        assert!(raw("mov", F::AV_PIX_FMT_RGB24, 0).is_none());
        assert!(raw("mov", F::AV_PIX_FMT_YUV420P, tag(b"I420")).is_some());
        assert!(raw("mov", F::AV_PIX_FMT_GRAY8, tag(b"Y800")).is_some());
        assert!(raw("mkv", F::AV_PIX_FMT_YUV420P, 0).is_none() && !holds("mkv", "rawvideo"));
        assert!(!holds("mkv", "qtrle") && holds("mov", "qtrle"));
    }

    #[test]
    fn a_disc_is_asked_about_the_sound_as_it_will_be_written() {
        // A DVD's LPCM copied, and anything asked for as linear PCM, is
        // Blu-ray's; Opus copied is not anything a disc can describe.
        assert!(disc_holds_audio(on_a_disc_as("pcm_dvd", "source")));
        assert!(disc_holds_audio(on_a_disc_as("opus", "lpcm")));
        assert!(disc_holds_audio(on_a_disc_as("opus", "aac")));
        assert!(!disc_holds_audio(on_a_disc_as("opus", "")));
        assert!(holds("ts", "opus"));
        assert!(disc_holds_audio(on_a_disc_as("aac_latm", "source")));
    }

    #[test]
    fn a_codec_is_named_the_way_a_read_stream_names_itself() {
        assert_eq!(name_of(ff::codec::Id::H264), "h264");
        assert_eq!(name_of(ff::codec::Id::PCM_BLURAY), "pcm_bluray");
        assert_eq!(name_of(ff::codec::Id::TRUEHD), "truehd");
    }
}
