use anyhow::{bail, Context, Result};
use smartcut_core::{index, plan_on, CutOptions, PlanOptions};

/// `println!`, and into the run's log where `--log` opened one. What the run
/// prints on standard output is most of what it has to say -- the plan, the
/// tracks, what was written -- and a log without it is a log of the notes.
macro_rules! tell {
    () => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout().lock());
        smartcut_core::log::write_only("");
    }};
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let line = format!($($arg)*);
        // Names off the disc or out of the file among them: no escape
        // sequence of theirs reaches the terminal. See `log::plain`. And not
        // `println!`, which panics once standard output has gone -- `| head`
        // took the run down mid-cut, its file half written.
        let _ = writeln!(std::io::stdout().lock(), "{}", smartcut_core::log::plain(&line));
        smartcut_core::log::write_only(&line);
    }};
}

/// HH:MM:SS.mmm.
///
/// Rounded to milliseconds once, and every field read back out of that
/// count. Field by field the seconds were rounded on their own while the
/// hours and minutes were floored, so a time a hair under a minute came out
/// as `00:00:60.000` -- a reading no clock has.
fn fmt_hms(t: f64) -> String {
    let sign = if t < 0.0 { "-" } else { "" };
    let ms = (t.abs() * 1000.0).round() as i64;
    format!(
        "{sign}{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        (ms / 60_000) % 60,
        (ms / 1000) % 60,
        ms % 1000
    )
}

/// [`fmt_hms`] of a picture's own time, printed to be typed back as a bound:
/// never after the picture it names.
///
/// To the nearest millisecond, half of them read up to half of one after it,
/// and a bound there is inside that picture: a commercial break typed into
/// `--keep` as `--detect-cm` printed it kept the commercial's first picture,
/// or lost the programme's. The microsecond is for a time that is a whole
/// number of milliseconds and stands a hair under it in binary.
fn fmt_mark(t: f64) -> String {
    fmt_hms((t * 1000.0 + 1e-3).floor() / 1000.0)
}

/// [`fmt_mark`] of where a stretch stops, in a recording `whole` seconds long.
///
/// The recording's own end has no picture after it to keep out, and printed
/// short of itself it left a last range of under a millisecond when typed
/// into `--cut`: `--audio-fade` faded that one out, and not the programme.
fn fmt_stop(t: f64, whole: f64) -> String {
    if whole > 0.0 && t >= whole - 1e-6 {
        return fmt_hms((t * 1000.0 - 1e-3).ceil() / 1000.0);
    }
    fmt_mark(t)
}

/// [`fmt_mark`] for the lines that print a time in seconds: to the nearest
/// millisecond, or the one below where that is after the time by more than a
/// tick of the 90 kHz clock. A mark or an entry point is commonly a picture's
/// time, and half of them typed back named the picture after it.
fn mark_secs(t: f64) -> f64 {
    let near = (t * 1000.0).round() / 1000.0;
    if near > t + 1.2e-5 { (t * 1000.0).floor() / 1000.0 } else { near }
}

/// A time on the recording's clock, in seconds or as 1:23:45.6.
///
/// Every field a number of seconds, minutes or hours at or past nought.
/// `f64`'s own parser also takes `nan`, `inf` and a sign, and each of them
/// used to go through: `--preview nan` wrote a JPEG "asked NaNs", and
/// `--cut-near -5` answered with a picture five seconds before the recording.
fn parse_time(s: &str) -> Result<f64> {
    // Hours, minutes and seconds at most: `1:2:3:4` was 62 hours.
    if s.trim().split(':').count() > 3 {
        bail!("bad timestamp {s:?}: a time is seconds, or as 1:23:45.6 at most");
    }
    let mut total = 0.0;
    for part in s.trim().split(':') {
        let v: f64 = part
            .parse()
            .with_context(|| format!("bad timestamp {s:?}"))?;
        if !v.is_finite() || v.is_sign_negative() {
            bail!("bad timestamp {s:?}: a time is a number of seconds from nought");
        }
        total = total * 60.0 + v;
    }
    if !total.is_finite() {
        bail!("bad timestamp {s:?}: a time is a number of seconds from nought");
    }
    Ok(total)
}

/// A range, checked for being one.
///
/// A start at or after the end is not a short range, it is a mistake -- and
/// one that used to be carried all the way through to a nought-byte file
/// reported as written, because nothing between here and the muxer had
/// anything to say about a range that selects nothing.
fn parse_range(s: &str) -> Result<(f64, f64)> {
    let (a, b) = s
        .split_once('-')
        .with_context(|| format!("bad range {s:?}, want START-END"))?;
    let (start, end) = (parse_time(a)?, parse_time(b)?);
    if start.is_nan() || end.is_nan() || end <= start {
        bail!(
            "range {s:?}: {} does not come before {}",
            fmt_hms(start),
            fmt_hms(end)
        );
    }
    Ok((start, end))
}

/// Sort the kept ranges and join any that touch or overlap.
///
/// Two ranges that overlap describe one stretch of the recording, and asking
/// for both wrote the shared part twice -- once per range, spliced to itself.
/// `--cut` has always been normalised, by [`complement`] having to work out
/// what is left; this is the same courtesy for the ranges given directly.
fn merge_ranges(mut keeps: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    keeps.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut out: Vec<(f64, f64)> = Vec::with_capacity(keeps.len());
    for (start, end) in keeps {
        match out.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => out.push((start, end)),
        }
    }
    out
}

/// Keep-ranges are the complement of the cut-ranges over the whole file.
fn complement(cuts: &mut [(f64, f64)], duration: f64) -> Vec<(f64, f64)> {
    cuts.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap());
    let mut keeps = Vec::new();
    let mut pos = 0.0f64;
    for &(a, b) in cuts.iter() {
        if a > pos {
            keeps.push((pos, a.min(duration)));
        }
        pos = pos.max(b);
    }
    if pos < duration {
        keeps.push((pos, duration));
    }
    keeps.into_iter().filter(|(a, b)| b - a > 1e-6).collect()
}

/// The recordings on `input`, when it is a disc rather than a recording.
///
/// A directory of `.ts` files is not a disc and a `.iso` that holds no BDAV
/// or BDMV is not one either; both are simply not this, and the caller
/// carries on with what it was given.
fn on_a_disc(input: &str) -> Result<Option<smartcut_core::disc::Disc>> {
    let at = std::path::Path::new(input);
    if !smartcut_core::disc::looks_like_disc(at) {
        return Ok(None);
    }
    smartcut_core::disc::read(at).map(Some)
}

/// The recording `--title` names: its number in the list, or a piece of the
/// programme's name.
///
/// A number is a number: `--title 7` on a disc of three is a mistake, not a
/// search for the digit 7 in the names.
fn pick<'a>(
    entries: &'a [smartcut_core::disc::Entry],
    want: Option<&str>,
) -> Result<Option<&'a smartcut_core::disc::Entry>> {
    let Some(want) = want else { return Ok(None) };
    // Every name contains the empty one, so `--title ""` -- a script's
    // variable that came out empty -- opened the first recording on the disc.
    if want.trim().is_empty() {
        bail!("--title needs a number or a name, and was given nothing");
    }
    if let Ok(n) = want.parse::<usize>() {
        return match entries.get(n.wrapping_sub(1)).filter(|_| n >= 1) {
            Some(e) => Ok(Some(e)),
            None => bail!(
                "--title {n}: this disc holds {} recording(s)",
                entries.len()
            ),
        };
    }
    entries
        .iter()
        .find(|e| e.label.contains(want) || e.path.contains(want))
        .map(Some)
        .ok_or_else(|| {
            anyhow::anyhow!("--title {want:?}: no recording on this disc is called that")
        })
}

/// A disc named, or a size in bytes.
///
/// `bd25` and the rest are the discs; a plain number is bytes, which is what
/// somebody writing onto something else -- a card, a share, half a disc --
/// has. Sizes are the disc's own, which are not powers of two: a "25GB"
/// Blu-ray holds 25,025,314,816 bytes, i.e. 23.3 of what a file manager calls
/// a gigabyte.
fn disc_size(v: &str) -> Result<u64> {
    let lower = v.trim().to_ascii_lowercase();
    // The dash only after `bd`, as in `bd-25`. Taken off a plain number it
    // read `-30000000000` as thirty gigabytes.
    let key = match lower.strip_prefix("bd") {
        Some(rest) => rest.strip_prefix('-').unwrap_or(rest),
        None => lower.as_str(),
    };
    if let Some(d) = smartcut_core::fit::DISCS
        .iter()
        .find(|d| (d.bytes / 1_000_000_000).to_string() == key)
    {
        return Ok(d.bytes);
    }
    // **`bd30` is a disc that was misremembered, not a size of thirty bytes.**
    // Anything named like one of the discs is answered as a disc, or the
    // message sends somebody looking for what is wrong with their number.
    let discs = || {
        smartcut_core::fit::DISCS
            .iter()
            .map(|d| format!("bd{}", d.bytes / 1_000_000_000))
            .collect::<Vec<_>>()
            .join(", ")
    };
    if lower.starts_with("bd") {
        bail!("--fit {v:?}: no such disc. The discs are {}", discs());
    }
    let n: u64 = key
        .parse()
        .with_context(|| format!("--fit wants {} or a size in bytes, got {v:?}", discs()))?;
    if n < 1_000_000 {
        bail!("--fit {v:?}: that is not a size anything can be written onto");
    }
    Ok(n)
}

/// A name read out of a disc or a broadcast, safe to print.
///
/// Those names are the file's, not the user's: a disc's playlist or a
/// programme listing can carry an escape sequence, and printed as it stood
/// it was the terminal that obeyed it -- retitling the window, moving the
/// cursor over the lines above, or worse on a terminal that answers queries.
/// Every control character is shown as the replacement character instead.
fn shown(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
        .collect()
}

fn list_disc(input: &str, disc: &smartcut_core::disc::Disc) {
    tell!("disc  : {input}");
    tell!("        {} -- {}", disc.shape.as_str(), shown(&disc.label));
    tell!("        {} recording(s)", disc.entries.len());
    // Said here because the rows below are readable and what they name is
    // not: the index files a recorder writes are in the clear and every
    // stream beside them is encrypted, so a disc like this lists itself
    // perfectly and opens nothing.
    if disc.protected {
        tell!("        AACS -- the streams are encrypted; only the index is readable");
    }
    tell!();
    // What a pressed disc mostly holds is not the film, so the ones worth a
    // look are pointed at rather than left to be found by their length. A
    // disc of recordings is all worth a look, and a column of stars beside
    // every row would be a column saying nothing.
    let some = disc.entries.iter().any(|e| !e.wanted);
    for (i, e) in disc.entries.iter().enumerate() {
        let marks = if e.marks.is_empty() {
            String::new()
        } else {
            format!("  {} mark(s)", e.marks.len())
        };
        let tick = match (some, e.wanted) {
            (true, true) => "*",
            (true, false) => " ",
            (false, _) => "",
        };
        tell!(
            "{tick}{:3}  {}  {}{marks}",
            i + 1,
            fmt_hms(e.duration),
            shown(&e.label)
        );
        // Only where there is a choice to make. A clip with one sound track
        // and nothing else is a clip the list has already described.
        if e.tracks.iter().filter(|t| t.kind != "video").count() > 1 {
            for t in &e.tracks {
                if t.kind == "video" {
                    continue;
                }
                let lang = t
                    .language
                    .as_deref()
                    .map(|l| format!(" {}", shown(l)))
                    .unwrap_or_default();
                let gone = if t.carried {
                    ""
                } else {
                    " -- a cut cannot carry this"
                };
                tell!("       0x{:04x}  {}{lang}{gone}", t.pid, shown(&t.detail));
            }
        }
    }
    tell!("\nname one with --title N to open it");
}

/// Read the written cut back and say what came of it. A cut that does not
/// match ends the run in an error, so a script can tell. `after[n]` is what
/// follows piece `n`, and `places` where the output's sound tracks sit among
/// the master's. See `verify::check_placed`.
fn check_output_placed(
    out: &str,
    pieces: &[smartcut_core::verify::Piece],
    after: &[smartcut_core::transition::Transition],
    places: Option<&[usize]>,
    compare: smartcut_core::verify::Compare,
) -> Result<()> {
    let never = std::sync::atomic::AtomicBool::new(false);
    let report = smartcut_core::verify::check_placed(out, pieces, after, places, compare, None, &never)
        .with_context(|| format!("cannot read {out} back to check it"))?;
    for line in report.lines() {
        smartcut_core::say!("verify: {line}");
    }
    if !report.pictures_ok() {
        bail!("verify: {out} does not match what was asked for");
    }
    if !report.sound_off().is_empty() {
        smartcut_core::say!("verify: the sound and the pictures do not run the same length; check it");
    } else {
        smartcut_core::say!("verify: OK");
    }
    Ok(())
}

/// How to call this, for a run with no recording named. `--help` puts the
/// options under it; see [`help`].
fn usage() -> String {
    "usage: smartcut <input> [options] -o OUTPUT\n       \
     smartcut <input> [options] --bdav FOLDER\n\
     <input> is a recording, or a disc (a BDAV, BDMV or VIDEO_TS folder, or an .iso\n\
     of one), whose recordings are listed when no --title is given.\n\
     smartcut --help lists every option; smartcut --version prints the version."
        .to_string()
}

/// The options, grouped as `docs/user-guide/cli.md` groups them, one to a
/// line and wrapped to a terminal's eighty columns. What used to be here was
/// the same material as paragraphs, and came out as fourteen lines of up to
/// nine hundred characters each.
const HELP: &[(&str, &[(&str, &str)])] = &[
    (
        "Where to cut",
        &[
            ("--keep START-END", "A range to keep, in seconds or as 1:23:45.6. Repeatable"),
            ("--cut START-END", "A range to drop. Repeatable. Not with --keep"),
            ("--no-open-gop", "Never start a copy at an open GOP"),
            (
                "--clean-joins",
                "Re-encode up to 2 s at the start of each range, so that no picture \
                 is decoded out of order",
            ),
        ],
    ),
    (
        "Where the output goes",
        &[
            (
                "-o, --output OUTPUT",
                "The output file; its extension picks the container. Not the recording \
                 being read, and not a URL",
            ),
            ("--drop-stream INDEX", "Leave one of the recording's streams out. Repeatable"),
            ("--title N|NAME", "Which recording on a disc. Left out, the disc's recordings are listed"),
            (
                "--verify",
                "Read the output back and check it against the recording, frame by frame",
            ),
            ("--log FILE", "Also write what the run says into FILE"),
        ],
    ),
    (
        "Joining recordings",
        &[
            ("--join RECORDING", "Another recording, written after this one, whole. Repeatable"),
            ("--master N", "Which of them the output takes its shape from, counting from 1"),
            (
                "--transition KIND",
                "none, fade-black, fade-white, dissolve, wipe-left|right|top|bottom, \
                 slide-left|right|top|bottom. At every join",
            ),
            ("--transition-seconds S", "How long it runs, up to 30. Default 1"),
            ("--transition-easing C[:M]", "The curve, and in|out|in-out|out-in"),
            ("--transition-image FILE", "A still laid over each crossing"),
            ("--join-fade-out S", "Fade the sound out at the end of each clip (0-10)"),
            ("--join-fade-in S", "...and in at the start of the next one (0-10)"),
        ],
    ),
    (
        "Audio",
        &[
            (
                "--audio-mode MODE",
                "smart (default): rebuild only the frames a boundary falls inside; \
                 copy; reencode",
            ),
            ("--audio-codec CODEC", "source (default), aac, lpcm, ac3 or dts"),
            ("--audio-channels N", "1 to 8. Fewer than the recording's is a downmix"),
            ("--audio-samplerate RATE", "48k or 48000, and so on"),
            ("--audio-bits 16|24", "Sample width, for linear PCM"),
            ("--audio-bitrate RATE", "192k or 192000, and so on, when re-encoding"),
            ("--aac auto|mpeg2|mpeg4", "Which AAC the frames written announce themselves as"),
            ("--audio-fade S", "Fade the sound into and out of every seam (0-10)"),
            ("--audio-es", "Also write the AAC beside the output, as a bare stream"),
            (
                "--poster TIME",
                "Carry the picture at TIME (seconds or 1:23:45.6) into the recording as \
                 the file's cover (.mp4, .m4v and .mkv)",
            ),
            (
                "--no-chapters",
                "Leave the chapter list out of an .mp4, .m4v, .mov, .mkv or .webm (otherwise \
                 one where each kept range begins, and the recording's own)",
            ),
            (
                "--sound-only",
                "Write one sound track and no pictures: .aac, .ac3, .eac3, .mp2, \
                 .mp3, .dts, .m4a, .mka, .wav or .aiff -- and .flac, .opus or .thd \
                 for a recording's own FLAC, Opus or TrueHD",
            ),
        ],
    ),
    (
        "Writing a broadcast .ts",
        &[
            (
                "--tables KIND",
                "broadcast (default for .ts), partial (default for .m2ts), or muxer",
            ),
            (
                "--no-data-broadcast",
                "Leave out the data broadcast (the d button's pages), which a .ts otherwise carries",
            ),
            ("--data-broadcast", "Ask for it outright: a cut that cannot carry it says so"),
        ],
    ),
    (
        "Writing a disc (BDAV)",
        &[
            ("--bdav FOLDER", "Write the cut onto a disc of recordings in FOLDER, instead of -o"),
            (
                "--fit SIZE",
                "bd25, bd50, bd100, bd128 or bytes: shrink the pictures to fit. MPEG-2 only",
            ),
            ("--video-share 0.35..1", "The share to shrink the pictures to, named outright"),
            ("--iso 2.50|2.60", "Wrap the finished disc in a UDF image, FOLDER.iso"),
            ("--iso-access ACCESS", "read-only (default) or overwritable, for a recorder"),
            ("--iso-only", "Take the folder away once the image holds it"),
            ("--disc-title NAME", "What the disc is called"),
            ("--programme NAME", "What this recording is called on the disc"),
            ("--channel NAME[,N]", "The channel, and its number"),
            ("--about TEXT", "What the programme was"),
            ("--made \"Y-M-D H:M:S\"", "When it was recorded"),
        ],
    ),
    (
        "Looking before writing",
        &[
            ("--analyze", "Print the plan and write no cut"),
            ("--detect-cm", "Look for the commercial breaks"),
            ("--logo", "Use the station logo in that as well"),
            ("--inserts", "And report a channel's own few-second idents"),
            ("--scenes", "List the scene changes"),
            ("--preview TIME", "Save the picture at TIME as a JPEG (or -o)"),
            (
                "--still TIME",
                "Save the frame at TIME at the size it was recorded, as the PNG, JPEG or \
                 BMP -o names (still.png when it names none)",
            ),
            ("--cut-near TIME", "Where the nearest picture change to TIME is"),
        ],
    ),
    (
        "Index and proxy",
        &[
            ("--seek-index PATH", "Keep the seek index here, and read it back next time"),
            ("--index KIND", "auto (default), disc, scan or container"),
            ("--proxy", "Build the editing proxy and stop (.proxy.mp4 or -o)"),
            ("--as-proxy", "Treat the input as a proxy"),
        ],
    ),
    (
        "Subtitles and VC-1 discs",
        &[
            ("--subtitles WHERE", "pgs (default, in the cut), beside (.idx/.sub), sup"),
            ("--drop-subpicture ID", "Leave out one of a DVD's subtitle streams, as 0x20"),
            ("--vc1-quant 3..31", "How finely VC-1 join pictures are written. Default 4"),
        ],
    ),
];

/// Everything, for `--help`.
fn help() -> String {
    const WIDTH: usize = 80;
    const FLAG: usize = 27;
    let mut out = usage();
    out.push('\n');
    for (group, options) in HELP {
        out.push('\n');
        out.push_str(group);
        out.push_str(":\n");
        for (flag, says) in options.iter() {
            let words: Vec<&str> = says.split_whitespace().collect();
            let mut line = format!("  {flag}");
            // A flag too long for its column has its words start on the line
            // below, where the column is.
            if line.chars().count() >= FLAG {
                out.push_str(&line);
                out.push('\n');
                line = String::new();
            }
            let mut first = true;
            for word in words {
                let room = line.chars().count().max(FLAG);
                if !first && room + 1 + word.chars().count() > WIDTH {
                    out.push_str(&line);
                    out.push('\n');
                    line = String::new();
                    first = true;
                }
                if first {
                    let pad = FLAG - line.chars().count().min(FLAG);
                    line.push_str(&" ".repeat(pad));
                } else {
                    line.push(' ');
                }
                line.push_str(word);
                first = false;
            }
            out.push_str(&line);
            out.push('\n');
        }
    }
    out.push_str("\nEvery option, with what it costs and why: docs/user-guide/cli.md\n");
    out
}

fn main() -> Result<()> {
    // A panic is a failure too, and the exit code a script reads is 0 or 1
    // (docs/technical/compatibility.md): left to the runtime it was 101. The
    // runtime's own hook has said what it was by then; the log is told here.
    let run = match std::panic::catch_unwind(run) {
        Ok(run) => run,
        Err(_) => {
            smartcut_core::log::write_only("Error: the run stopped on an internal error (a panic)");
            std::process::exit(1);
        }
    };
    // What ended the run goes where everything else it said went: printed
    // on its way out by the runtime, it reached the terminal and not the
    // log, and a log of a run that failed did not say why.
    if let Err(e) = &run {
        let said = format!("Error: {e:?}");
        smartcut_core::log::write_only(&said);
        // Printed here, as the runtime would have, but as every other line
        // is: an error names the recording, and an escape sequence in its
        // name is not for the terminal (see `log::plain`).
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr().lock(), "{}", smartcut_core::log::plain(&said));
        std::process::exit(1);
    }
    run
}

fn run() -> Result<()> {
    // `env::args` panics on an argument that is not valid Unicode -- a
    // recording on a share whose name was written in Shift_JIS or Latin-1 --
    // and the run died with a panic instead of saying which argument.
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| {
            a.into_string().map_err(|a| {
                anyhow::anyhow!(
                    "{:?} is not valid UTF-8, which is all a name given here can be: rename it",
                    a.to_string_lossy()
                )
            })
        })
        .collect::<Result<_>>()?;
    let mut input = None;
    let mut keeps: Vec<(f64, f64)> = Vec::new();
    let mut cuts: Vec<(f64, f64)> = Vec::new();
    // Recordings written into the same output after the first, in the order
    // they are named. See `smartcut_core::cut::Reel`.
    let mut joined: Vec<String> = Vec::new();
    // Which of them the file takes its shape from, counted from nought here
    // and from one on the command line.
    let mut master = 0usize;
    // What happens at every join between two of them. One setting for the
    // whole list rather than one per join: a command line naming a
    // transition per clip would be a project file with a worse syntax.
    let mut crossing = smartcut_core::transition::Crossing::None;
    let mut crossing_secs = 1.0f64;
    let mut easing = smartcut_core::transition::Easing::default();
    let mut crossing_image: Option<String> = None;
    // How long the sound takes to leave at the end of a clip and to come
    // back at the start of the next. Nought, like the fade at a cut: what a
    // fade fades is the programme.
    let mut join_fade_out = 0.0f64;
    let mut join_fade_in = 0.0f64;
    // The first option given that only a join reads, whatever it said:
    // `--transition-seconds 1` is the default spelled out, and without
    // `--join` it is ignored all the same.
    let mut join_only: Option<&'static str> = None;
    let mut allow_open_gop = true;
    let mut clean_join = false;
    let mut output: Option<String> = None;
    let mut analyze = false;
    let mut index_kind = "auto".to_string();
    let mut seek_index: Option<String> = None;
    let mut preview_at: Option<f64> = None;
    let mut still_at: Option<f64> = None;
    let mut make_proxy = false;
    // Which recording on a disc. Nothing else takes one.
    let mut title: Option<String> = None;
    let mut as_proxy = false;
    let mut detect_cm = false;
    let mut scenes = false;
    let mut audio_es = false;
    // Write the sound and no pictures. See `smartcut_core::sound`.
    let mut sound_only = false;
    let mut cut_near: Option<f64> = None;
    let mut find_inserts = false;
    let mut use_logo = false;
    // Whatever the engine has as its default, which is smart rendering.
    let mut audio_mode = smartcut_core::AudioMode::default();
    // And the recording's own codec, which is what every mode but a
    // whole-track re-encode can offer.
    let mut audio_codec = smartcut_core::AudioCodec::default();
    let mut aac = smartcut_core::AacVersion::Auto;
    // All of these follow the recording unless they are asked not to.
    let mut audio_channels: Option<u16> = None;
    let mut audio_bit_rate: Option<usize> = None;
    let mut vc1_quant: Option<u8> = None;
    let mut audio_fade = 0.0f64;
    let mut poster_at: Option<f64> = None;
    let mut audio_sample_rate: Option<u32> = None;
    let mut audio_bits: Option<u8> = None;
    // Everything the recording carries is written unless it is named here.
    let mut drop_streams: Vec<usize> = Vec::new();
    let mut drop_subpictures: Vec<i32> = Vec::new();
    let mut subtitles = smartcut_core::cut::Subtitles::default();
    let mut subtitles_given = false;
    // Unsaid, the shape follows where the cut is going: a `.ts` carries the
    // broadcast's own tables and a Blu-ray clip is a partial transport
    // stream. See `smartcut_core::tables_for`.
    let mut tables: Option<smartcut_core::si::Tables> = None;
    // Whether the recording's data broadcast travels with the cut. Nothing
    // said leaves it to the engine, which carries it wherever it can be
    // carried -- a cut is meant to be the recording, shorter, and that was
    // in the recording. `--no-data-broadcast` is how to say no: a carousel
    // is between a hundredth and a fifth of what a multiplex spends. See
    // `smartcut_core::carousel`.
    let mut data_broadcast: Option<bool> = None;
    // Whether an MP4 or a Matroska file gets a chapter list: one where each
    // kept range begins, and the disc's own where it came off one. A disc's
    // playlist gets its chapters whatever this says -- it is where a
    // recorder looks for them, and the reason a recording was put on one.
    let mut chapters_wanted = true;
    // What the output has to fit, and what that comes to for the pictures.
    // See `smartcut_core::fit` and `CutOptions::video_share`.
    let mut fit: Option<u64> = None;
    let mut video_share: Option<f64> = None;
    // Where a disc of recordings is being built, and what to call it and the
    // recording going onto it. See `smartcut_core::bdav`.
    let mut bdav: Option<String> = None;
    let mut disc_title: Option<String> = None;
    let mut iso: Option<smartcut_core::udfw::Revision> = None;
    // And whether the folder goes once the image has been made of it.
    let mut iso_only = false;
    // What the image says may be done to the disc it is burned onto; see
    // `smartcut_core::udfw::Access`.
    let mut iso_access = smartcut_core::udfw::Access::default();
    let mut iso_access_given = false;
    let mut programme: Option<String> = None;
    let mut given_channel: Option<String> = None;
    let mut given_number: Option<u16> = None;
    let mut about: Option<String> = None;
    let mut given_made: Option<smartcut_core::si::Began> = None;
    // Whether the finished file is read back and lined up against the
    // recording. See `smartcut_core::verify`.
    let mut verify = false;
    // A file to write down what the run says, as well as saying it.
    let mut log_to: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            // Asked for rather than stumbled into, so it goes to stdout and
            // the run ends well. Before everything else: somebody who types
            // this wants the text, not an argument three places later being
            // held against them.
            "--help" | "-h" => {
                // Not `print!`, which panics once standard output has gone.
                use std::io::Write as _;
                let _ = write!(std::io::stdout().lock(), "{}", help());
                return Ok(());
            }
            // For a script that has to know which version it is driving. One
            // line, `smartcut X.Y.Z` and nothing else, so it can be compared
            // as it stands;
            // what the rest of this program prints is for a person and is
            // not kept from one version to the next.
            "--version" | "-V" => {
                use std::io::Write as _;
                let _ = writeln!(std::io::stdout().lock(), "smartcut {}", smartcut_core::VERSION);
                return Ok(());
            }
            "--keep" => {
                i += 1;
                keeps.push(parse_range(args.get(i).context("--keep needs a range")?)?);
            }
            "--cut" => {
                i += 1;
                cuts.push(parse_range(args.get(i).context("--cut needs a range")?)?);
            }
            "--join" => {
                i += 1;
                let v = args.get(i).context("--join needs a recording")?;
                // An empty name -- a script's variable that came out empty --
                // was planned past and then failed with "cannot open : No
                // such file or directory", and `--analyze` let it through.
                if v.is_empty() {
                    bail!("--join needs a recording");
                }
                joined.push(v.clone());
            }
            "--master" => {
                i += 1;
                let v = args.get(i).context("--master needs a number")?;
                master = v
                    .parse::<usize>()
                    .ok()
                    .filter(|&n| n >= 1)
                    .with_context(|| format!("--master counts from 1, got {v:?}"))?
                    - 1;
            }
            "--transition" => {
                join_only.get_or_insert("--transition");
                i += 1;
                let v = args.get(i).context("--transition needs a name")?;
                crossing = smartcut_core::transition::Crossing::parse(v)
                    .with_context(|| format!("--transition does not know {v:?}"))?;
            }
            "--transition-seconds" => {
                join_only.get_or_insert("--transition-seconds");
                i += 1;
                let v = args.get(i).context("--transition-seconds needs a number")?;
                crossing_secs = v
                    .parse::<f64>()
                    .ok()
                    .filter(|s| *s > 0.0 && *s <= smartcut_core::transition::LONGEST)
                    .with_context(|| {
                        format!(
                            "--transition-seconds wants more than 0 and up to {}, got {v:?}",
                            smartcut_core::transition::LONGEST
                        )
                    })?;
            }
            "--join-fade-out" | "--join-fade-in" => {
                join_only.get_or_insert(if args[i] == "--join-fade-out" {
                    "--join-fade-out"
                } else {
                    "--join-fade-in"
                });
                let which = args[i].clone();
                i += 1;
                let v = args.get(i).with_context(|| format!("{which} needs a length"))?;
                let secs = v
                    .parse::<f64>()
                    .ok()
                    .filter(|s| (0.0..=10.0).contains(s))
                    .with_context(|| format!("{which} wants 0..10 seconds, got {v:?}"))?;
                if which.ends_with("out") {
                    join_fade_out = secs;
                } else {
                    join_fade_in = secs;
                }
            }
            "--transition-image" => {
                join_only.get_or_insert("--transition-image");
                i += 1;
                crossing_image =
                    Some(args.get(i).context("--transition-image needs a file")?.clone());
            }
            "--transition-easing" => {
                join_only.get_or_insert("--transition-easing");
                i += 1;
                let v = args.get(i).context("--transition-easing needs a curve")?;
                let (curve, mode) = v.split_once(':').unwrap_or((v.as_str(), "in"));
                easing = smartcut_core::transition::Easing::try_parse(curve, mode)
                    .with_context(|| {
                        format!(
                            "--transition-easing does not know {v:?}: a curve (none, back, \
                             bounce, circle, elastic, exponential, power, sine, quadratic, \
                             cubic, quartic, quintic) and :in, :out, :in-out or :out-in"
                        )
                    })?;
            }
            "--no-open-gop" => allow_open_gop = false,
            "--clean-joins" => clean_join = true,
            "--detect-cm" => detect_cm = true,
            "--scenes" => scenes = true,
            "--audio-es" => audio_es = true,
            "--sound-only" => sound_only = true,
            "--cut-near" => {
                i += 1;
                cut_near = Some(parse_time(args.get(i).context("--cut-near needs a time")?)?);
            }
            "--logo" => use_logo = true,
            "--inserts" => find_inserts = true,
            "--title" => {
                i += 1;
                title = Some(
                    args.get(i)
                        .context("--title needs a number or a name")?
                        .clone(),
                );
            }
            "--audio-mode" => {
                i += 1;
                audio_mode = match args.get(i).map(String::as_str) {
                    Some("copy") => smartcut_core::AudioMode::Copy,
                    Some("smart") => smartcut_core::AudioMode::Smart,
                    Some("reencode") => smartcut_core::AudioMode::Reencode,
                    Some(other) => bail!("--audio-mode wants copy, smart or reencode, got {other:?}"),
                    None => bail!("--audio-mode needs copy, smart or reencode"),
                };
            }
            "--audio-codec" => {
                i += 1;
                let v = args.get(i).context("--audio-codec needs a name")?;
                audio_codec = smartcut_core::AudioCodec::parse(v).with_context(|| {
                    format!("--audio-codec wants source, aac, lpcm, ac3 or dts, got {v:?}")
                })?;
            }
            "--audio-channels" => {
                i += 1;
                let v = args.get(i).context("--audio-channels needs a count")?;
                audio_channels = Some(
                    v.parse::<u16>()
                        .ok()
                        .filter(|c| (1..=8).contains(c))
                        .with_context(|| format!("--audio-channels wants 1..8, got {v:?}"))?,
                );
            }
            "--audio-fade" => {
                i += 1;
                let v = args
                    .get(i)
                    .context("--audio-fade needs a length in seconds")?;
                audio_fade = v
                    .parse::<f64>()
                    .ok()
                    .filter(|s| (0.0..=10.0).contains(s))
                    .with_context(|| format!("--audio-fade wants 0..10 seconds, got {v:?}"))?;
            }
            "--poster" => {
                i += 1;
                // A time as every other one here is written, 1:02:03 too.
                poster_at = Some(parse_time(args.get(i).context("--poster needs a time")?)?);
            }
            "--vc1-quant" => {
                i += 1;
                let v = args.get(i).context("--vc1-quant needs a step")?;
                vc1_quant = Some(
                    v.parse::<u8>()
                        .ok()
                        .filter(|&q| (3..=31).contains(&q))
                        .with_context(|| format!("--vc1-quant wants 3..31, got {v:?}"))?,
                );
            }
            "--audio-bitrate" => {
                i += 1;
                let v = args.get(i).context("--audio-bitrate needs a rate")?;
                // Written either way round -- 192k as it is spoken, or the
                // bits per second the engine actually takes.
                let bits = match v.strip_suffix(['k', 'K']) {
                    Some(n) => n.parse::<f64>().map(|n| n * 1000.0),
                    None => v.parse::<f64>(),
                };
                audio_bit_rate = Some(
                    bits.ok()
                        .filter(|b| (8000.0..=2_000_000.0).contains(b))
                        .map(|b| b as usize)
                        .with_context(|| format!("--audio-bitrate wants 8k..2000k, got {v:?}"))?,
                );
            }
            "--audio-samplerate" => {
                i += 1;
                let v = args.get(i).context("--audio-samplerate needs a rate")?;
                // Written either way round -- 48k as it is spoken, or the
                // samples per second the engine actually takes.
                let hz = match v.strip_suffix(['k', 'K']) {
                    Some(n) => n.parse::<f64>().map(|n| n * 1000.0),
                    None => v.parse::<f64>(),
                };
                audio_sample_rate = Some(
                    hz.ok()
                        .filter(|r| (8000.0..=192_000.0).contains(r))
                        .map(|r| r as u32)
                        .with_context(|| {
                            format!("--audio-samplerate wants 8000..192000, got {v:?}")
                        })?,
                );
            }
            "--audio-bits" => {
                i += 1;
                let v = args.get(i).context("--audio-bits needs a width")?;
                audio_bits = Some(
                    v.parse::<u8>()
                        .ok()
                        .filter(|b| matches!(b, 16 | 24))
                        .with_context(|| format!("--audio-bits wants 16 or 24, got {v:?}"))?,
                );
            }
            "--aac" => {
                i += 1;
                aac = match args.get(i).map(String::as_str) {
                    Some("auto") => smartcut_core::AacVersion::Auto,
                    Some("mpeg2") => smartcut_core::AacVersion::Mpeg2,
                    Some("mpeg4") => smartcut_core::AacVersion::Mpeg4,
                    Some(other) => bail!("--aac wants auto, mpeg2 or mpeg4, got {other:?}"),
                    None => bail!("--aac needs auto, mpeg2 or mpeg4"),
                };
            }
            "--preview" => {
                i += 1;
                preview_at = Some(parse_time(args.get(i).context("--preview needs a time")?)?);
            }
            "--still" => {
                i += 1;
                still_at = Some(parse_time(args.get(i).context("--still needs a time")?)?);
            }
            "--index" => {
                i += 1;
                index_kind = args
                    .get(i)
                    .context("--index needs auto|disc|scan|container")?
                    .clone();
                // Here rather than where the index is chosen: a run that ends
                // before then -- a disc listed for want of `--title` -- took
                // a misspelling and said nothing.
                if !matches!(index_kind.as_str(), "auto" | "disc" | "scan" | "container") {
                    bail!("unknown --index {index_kind}; want auto, disc, scan or container");
                }
            }
            "--seek-index" => {
                i += 1;
                let v = args.get(i).context("--seek-index needs a path")?;
                // An empty name -- a script's variable that came out empty --
                // walked the whole recording and then failed to write a file
                // called nothing, with only "No such file or directory".
                if v.is_empty() {
                    bail!("--seek-index needs a path");
                }
                seek_index = Some(v.clone());
            }
            "--drop-stream" => {
                i += 1;
                let v = args.get(i).context("--drop-stream needs a stream index")?;
                drop_streams.push(
                    v.parse::<usize>()
                        .with_context(|| format!("--drop-stream wants a number, got {v:?}"))?,
                );
            }
            "--subtitles" => {
                i += 1;
                let v = args
                    .get(i)
                    .context("--subtitles needs pgs, beside or sup")?;
                subtitles_given = true;
                subtitles = match v.as_str() {
                    "beside" => smartcut_core::cut::Subtitles::Beside,
                    "pgs" => smartcut_core::cut::Subtitles::Pgs,
                    "sup" => smartcut_core::cut::Subtitles::Sup,
                    other => bail!("--subtitles wants pgs, beside or sup, got {other:?}"),
                };
            }
            "--drop-subpicture" => {
                i += 1;
                let v = args
                    .get(i)
                    .context("--drop-subpicture needs a substream id, as 0x20")?;
                let n = v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")).unwrap_or(v);
                // A byte, as the disc numbers them: `i32` took `-20` and
                // refused it later as "0xffffffe0".
                drop_subpictures.push(
                    u8::from_str_radix(n, 16)
                        .map(i32::from)
                        .with_context(|| format!("--drop-subpicture wants an id, got {v:?}"))?,
                );
            }
            "--tables" => {
                i += 1;
                let v = args
                    .get(i)
                    .context("--tables needs partial, broadcast or muxer")?;
                tables = Some(match v.as_str() {
                    "partial" => smartcut_core::si::Tables::Partial,
                    "broadcast" => smartcut_core::si::Tables::Broadcast,
                    "muxer" | "none" => smartcut_core::si::Tables::Muxer,
                    other => bail!("--tables wants partial, broadcast or muxer, got {other:?}"),
                });
            }
            // What the option was called when there were only two answers.
            "--no-tables" => tables = Some(smartcut_core::si::Tables::Muxer),
            // Onto a disc of a given size, or at a share named outright.
            "--fit" => {
                i += 1;
                let v = args.get(i).context("--fit needs a size")?;
                fit = Some(disc_size(v)?);
            }
            "--video-share" => {
                i += 1;
                let v = args.get(i).context("--video-share needs a share")?;
                let share: f64 = v.parse().context("--video-share wants 0.35..1")?;
                if !(smartcut_core::fit::FLOOR..=1.0).contains(&share) {
                    bail!("--video-share wants {}..1, got {share}", smartcut_core::fit::FLOOR);
                }
                video_share = Some(share);
            }
            // Both given, one of them was taken without a word: the last.
            "--data-broadcast" | "--no-data-broadcast" => {
                let asked = args[i] == "--data-broadcast";
                if data_broadcast == Some(!asked) {
                    bail!("--data-broadcast and --no-data-broadcast ask for opposite things: give one");
                }
                data_broadcast = Some(asked);
            }
            "--no-chapters" => chapters_wanted = false,
            "--proxy" => make_proxy = true,
            "--as-proxy" => as_proxy = true,
            "--analyze" => analyze = true,
            "--verify" => verify = true,
            "--log" => {
                i += 1;
                let v = args.get(i).context("--log needs a path")?;
                if v.is_empty() {
                    bail!("--log needs a path");
                }
                log_to = Some(v.clone());
            }
            "-o" | "--output" => {
                i += 1;
                let v = args.get(i).context("-o needs a path")?;
                // As `--seek-index`: an empty name was carried through the
                // whole open and plan to a muxer that said ": Invalid argument".
                if v.is_empty() {
                    bail!("-o needs a path");
                }
                // One cut, one file. Taken quietly, the second name replaced
                // the first and the cut went where the line said last -- a
                // script that added its own `-o` after the user's wrote over
                // a file nobody had named for this run.
                if let Some(first) = &output {
                    bail!("-o is given twice ({first:?} and {v:?}): one run writes one file");
                }
                output = Some(v.clone());
            }
            // Onto a disc rather than into a file. The name of the file is
            // the disc's to decide -- a recording on one is `00001.m2ts` --
            // and what the programme is called goes in the index beside it.
            "--bdav" => {
                i += 1;
                // Without a separator on the end: the image is named by
                // appending `.iso` to this, and `disc/` would make it
                // `disc/.iso`, inside the folder it is an image of.
                let v = args.get(i).context("--bdav needs a folder")?;
                // An empty name is the folder the run stands in, and its
                // image a hidden `.iso` beside whatever else is there.
                if v.trim().is_empty() {
                    bail!("--bdav needs a folder");
                }
                // As `-o`: the second folder replaced the first without a word.
                if let Some(first) = &bdav {
                    bail!("--bdav is given twice ({first:?} and {v:?}): one run writes onto one disc");
                }
                let mut trimmed = v.trim_end_matches(['/', '\\']);
                // Nor a `.` on the end: `disc/.` is the folder `disc`, and
                // kept as it was typed the folder an `--iso-only` emptied
                // stayed behind (`bdav::remove_disc` cannot remove `disc/.`)
                // and every line named `disc/./BDAV`.
                while let Some(rest) =
                    trimmed.strip_suffix("/.").or_else(|| trimmed.strip_suffix("\\."))
                {
                    trimmed = rest.trim_end_matches(['/', '\\']);
                }
                // Nor the separator after a drive: `E:` is the folder the run
                // last stood in on that drive, and `--bdav E:\` -- a card or a
                // disc's own root -- wrote the disc into wherever that was.
                let drive = |t: &str| {
                    let b = t.as_bytes();
                    cfg!(windows) && b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
                };
                bdav = Some(if trimmed.is_empty() {
                    v.clone()
                } else if drive(trimmed) && trimmed.len() < v.len() {
                    format!("{trimmed}\\")
                } else {
                    trimmed.to_string()
                });
            }
            // And whether to wrap the finished disc in an image. The
            // folder is what is written either way; this is the burner's
            // copy of it.
            "--iso" => {
                i += 1;
                let v = args.get(i).context("--iso needs a UDF revision")?;
                iso = Some(
                    smartcut_core::udfw::Revision::parse(v)
                        .with_context(|| format!("--iso wants 2.50 or 2.60, got {v:?}"))?,
                );
            }
            // The image on its own: the folder is still written, still what
            // the image is made of, and taken away once the image holds it.
            "--iso-only" => iso_only = true,
            // What the burned disc is to say about itself. Read-only unless
            // asked, which is what a burned disc is.
            "--iso-access" => {
                i += 1;
                let v = args.get(i).context("--iso-access needs read-only or overwritable")?;
                iso_access = smartcut_core::udfw::Access::parse(v).with_context(|| {
                    format!("--iso-access wants read-only or overwritable, got {v:?}")
                })?;
                iso_access_given = true;
            }
            "--disc-title" => {
                i += 1;
                disc_title = Some(args.get(i).context("--disc-title needs a name")?.clone());
            }
            "--programme" => {
                i += 1;
                programme = Some(args.get(i).context("--programme needs a name")?.clone());
            }
            // The other two things a disc's index says about a recording,
            // for a stream that no longer carries them: a recording that has
            // been through tools that kept none of its tables still belongs
            // on a disc under the channel it came off.
            "--channel" => {
                i += 1;
                let v = args.get(i).context("--channel needs a name")?.clone();
                // `衛星第一` or `衛星第一,161`: the number is what a viewer
                // knows the channel by, and is optional because only
                // satellite has one this can be sure of.
                match v.split_once(',') {
                    Some((name, n)) => {
                        given_channel = Some(name.to_string());
                        given_number = Some(n.trim().parse().with_context(|| {
                            format!("--channel {v:?}: the number after the comma is not one")
                        })?);
                    }
                    None => given_channel = Some(v),
                }
            }
            "--about" => {
                i += 1;
                about = Some(args.get(i).context("--about needs some text")?.clone());
            }
            "--made" => {
                i += 1;
                let v = args.get(i).context("--made needs a date and time")?;
                given_made = Some(
                    smartcut_core::si::Began::parse(v)
                        .with_context(|| format!("--made wants 2026-08-17 01:00:00, got {v:?}"))?,
                );
            }
            a if a.starts_with('-') => bail!("unknown option {a}"),
            // One recording per run; the rest of a join is named by `--join`.
            // Taken quietly, the second name replaced the first and a
            // different recording was cut from the one the user began with.
            a if input.is_some() => bail!(
                "one recording at a time: {a:?} follows {:?} -- to join several, name the \
                 others with --join",
                input.as_deref().unwrap_or_default()
            ),
            a => input = Some(a.to_string()),
        }
        i += 1;
    }
    // What a disc's index says, which a run that writes no disc would take
    // and do nothing with.
    if bdav.is_none() {
        let disc_only = [
            ("--iso", iso.is_some()),
            ("--disc-title", disc_title.is_some()),
            ("--programme", programme.is_some()),
            ("--channel", given_channel.is_some()),
            ("--about", about.is_some()),
            ("--made", given_made.is_some()),
        ];
        if let Some((name, _)) = disc_only.iter().find(|(_, given)| *given) {
            bail!("{name} describes a disc and needs --bdav <folder>");
        }
    }
    // A disc names its own recordings, so `-o` would be overwritten by it.
    if bdav.is_some() && output.is_some() {
        bail!("-o and --bdav are two places to write the same cut: give one");
    }
    // The elementary stream would land in the disc's STREAM folder, and from
    // there in its image, as a file no player asked for.
    if bdav.is_some() && audio_es {
        bail!("--audio-es writes a file beside the cut, which does not go onto a disc");
    }
    // The same for subtitles written out beside the clip.
    if bdav.is_some() && subtitles != smartcut_core::cut::Subtitles::Pgs {
        bail!("--subtitles beside and sup write files beside the cut, which do not go onto a disc");
    }
    // A disc's stream is Blu-ray's partial transport stream, which is what
    // the window always writes onto one. Left to the muxer, its PMT declared
    // the sound (AAC, MPEG audio) as a private stream (type 0x06) and carried
    // no SIT: a stream no recorder writes, put on a disc meant for one.
    if bdav.is_some() && tables.is_some_and(|t| t != smartcut_core::si::Tables::Partial) {
        bail!("--tables: a disc's stream is written as a partial transport stream, as a recorder writes it");
    }
    // The size is worked out from the first recording's ranges before the
    // others are opened, so it would leave them out of the sum and say a
    // join fits that does not. And a cut of sound alone has no pictures to
    // shrink.
    if fit.is_some() && !joined.is_empty() {
        bail!("--fit cannot yet count the recordings of a --join: fit them one at a time");
    }
    // What happens between recordings, asked of a run that has only one:
    // nothing reads it, and a run that ignores what it was told should say
    // so rather than succeed.
    if let Some(name) = join_only.filter(|_| joined.is_empty()) {
        bail!("{name} is about the joins between recordings and needs --join");
    }
    // One past the last recording was taken as the last, without a word.
    if master > joined.len() {
        bail!(
            "--master {} names a recording there is not: there are {}",
            master + 1,
            joined.len() + 1
        );
    }
    // Two answers to one question: the share would have been applied where
    // the cut already fits, and replaced without a word where it does not.
    if fit.is_some() && video_share.is_some() {
        bail!("--fit works the share out and --video-share names it: give one");
    }
    // Named as given: both were named whichever one was.
    if sound_only {
        let moot = match (video_share.is_some(), audio_es) {
            (true, true) => Some("--video-share and --audio-es have"),
            (true, false) => Some("--video-share has"),
            (false, true) => Some("--audio-es has"),
            (false, false) => None,
        };
        if let Some(moot) = moot {
            bail!("--sound-only writes the sound alone: {moot} nothing to act on");
        }
    }
    if fit.is_some() && sound_only {
        bail!("--fit shrinks the pictures, and --sound-only writes none");
    }
    // A proxy is read by its own marks (`proxy::open`) and its index is
    // never written: given anyway, an index of another recording handed
    // `--scenes` that recording's thumbnails, and a stale one was said to be
    // "made again" when nothing was.
    if as_proxy && seek_index.is_some() {
        bail!("--as-proxy reads a proxy by its own marks and keeps no --seek-index: leave --seek-index out");
    }
    // Each of these answers its question and ends the run, in this order, so
    // anything after the first -- a second of them, or a cut -- was never
    // done, and the run still ended well. `--proxy` and `--preview` also
    // take `-o` as their own file: a cut's `-o out.ts` beside one got a proxy
    // or a JPEG written under the name the cut was meant to have.
    let stops = [
        ("--cut-near", cut_near.is_some()),
        ("--detect-cm", detect_cm),
        ("--proxy", make_proxy),
        ("--preview", preview_at.is_some()),
        ("--still", still_at.is_some()),
    ];
    // A check of a cut, asked of a run that writes none.
    if verify {
        if let Some(name) = stops.iter().find(|(_, given)| *given).map(|(name, _)| *name) {
            bail!("--verify reads a cut back, and {name} writes none");
        }
        if analyze {
            bail!("--verify reads a cut back, and --analyze writes none");
        }
        // Nowhere to write is a run that writes nothing, and it ended well
        // with "(no -o given; nothing written)" -- a check asked for, never
        // made, and an exit a script read as the cut having passed it.
        if output.is_none() && bdav.is_none() {
            bail!("--verify reads a cut back, and without -o or --bdav none is written");
        }
    }
    let mut stopping = stops.iter().filter(|(_, given)| *given).map(|(name, _)| *name);
    let stopping_at = stops.iter().find(|(_, given)| *given).map(|(name, _)| *name);
    if let Some(first) = stopping.next() {
        if let Some(second) = stopping.next() {
            bail!("{first} ends the run before {second} is looked at: give one at a time");
        }
        if first == "--cut-near" && scenes {
            bail!("--cut-near ends the run before --scenes is looked at: give one at a time");
        }
        let cutting = !keeps.is_empty()
            || !cuts.is_empty()
            || !joined.is_empty()
            || bdav.is_some()
            || sound_only
            // What only a cut being written reads: `--preview 60 --fit bd25`
            // ended well with the size never looked at.
            || fit.is_some()
            || video_share.is_some()
            || poster_at.is_some()
            || !chapters_wanted
            || audio_es;
        if cutting {
            bail!("{first} ends the run without writing a cut: run the cut on its own");
        }
        if output.is_some() && matches!(first, "--cut-near" | "--detect-cm") {
            bail!("{first} prints what it finds and writes no file: -o has nothing to name");
        }
    }
    // A list of the scene changes, as `--detect-cm` lists the breaks: it
    // writes no cut (it goes on to the plan, for `--analyze --scenes`). With
    // `-o` the whole recording was written as well, which `--detect-cm -o`
    // was refused for.
    if scenes && stopping_at.is_none() && (output.is_some() || bdav.is_some()) {
        bail!("--scenes lists the scene changes and writes no cut: run the cut on its own");
    }
    // Asked here rather than once the recording is open: that is after the
    // index has been read or the whole recording walked for one, minutes on
    // a long broadcast, to be told that `-o still.gif` was never possible.
    if still_at.is_some() {
        let path = output.as_deref().unwrap_or("still.png");
        let ext = std::path::Path::new(path)
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if !smartcut_core::STILL_EXTENSIONS.contains(&ext.as_str()) {
            bail!("--still writes a .png, .jpg or .bmp, not {path}");
        }
    }
    // `--preview` writes the JPEG the editor's strip is made of, whatever
    // the name: `-o x.png` was a JPEG under a PNG's name, which a viewer
    // that goes by the name refuses to open. A name with no ending is the
    // user's to give; one that says another kind of picture is a still.
    if preview_at.is_some() {
        let ext = output.as_deref().map(smartcut_core::carry::extension).unwrap_or_default();
        if !matches!(ext.as_str(), "" | "jpg" | "jpeg") {
            let path = output.as_deref().unwrap_or_default();
            bail!("--preview writes a JPEG, not {path}: name it .jpg, or use --still for a .png or .bmp");
        }
    }
    // `-o -` is no file: the muxers cannot write a cut to standard output
    // (it is sought back into), and the run went as far as opening and
    // planning the recording -- minutes on a long broadcast -- to end on a
    // bare "-: Invalid argument". (`--analyze` writes nothing, and with
    // `-o -` printed its plan as it always had.)
    if stopping_at.is_none() && !analyze && output.as_deref() == Some("-") {
        bail!("-o -: a cut is written into a file and not onto standard output: name a file");
    }
    // A file that holds sound and nothing else, named for a cut with
    // pictures in it. The muxer turned the pictures down only once the file
    // had been created, with "Invalid argument", and a file already under
    // that name was left truncated to nothing.
    if !sound_only && stopping_at.is_none() {
        let sound_file = output.as_deref().and_then(|o| {
            // As libavformat reads the name (`carry::extension`): `-o .aac`
            // is an ADTS file to it, and no extension at all to `Path`.
            let ext = smartcut_core::carry::extension(o);
            // And the other files libavformat names for sound alone, which it
            // turned down the same way after creating them (`.aif`, `.caf`,
            // `.oga`, `.w64` ... ). Not `.m4a`, `.mka`, `.m4b` or `.wma`, whose
            // muxers take pictures, nor `.ogg`, which can hold Theora.
            [
                "aac", "ac3", "eac3", "thd", "mp2", "mp3", "dts", "opus", "wav", "flac", "aiff",
                "aif", "aifc", "caf", "w64", "oga", "wv", "spx", "au", "mpa", "tta", "amr", "gsm",
                "mlp", "sbc",
            ]
                .contains(&ext.as_str())
                .then_some(ext)
        });
        if let Some(ext) = sound_file {
            bail!("a .{ext} holds sound and no pictures: add --sound-only to write the sound alone");
        }
    }
    // The rest of what only a file with pictures in it has: its tables, its
    // subtitles, its data broadcast and how its pictures are joined.
    if sound_only {
        let moot = [
            (tables.is_some(), "--tables"),
            (data_broadcast.is_some(), "--data-broadcast / --no-data-broadcast"),
            (subtitles_given, "--subtitles"),
            (!drop_subpictures.is_empty(), "--drop-subpicture"),
            (vc1_quant.is_some(), "--vc1-quant"),
            (clean_join, "--clean-joins"),
            (!allow_open_gop, "--no-open-gop"),
            // A still laid over the pictures of a crossing, of which there
            // are none. The transition's length and kind still shape the
            // sound; the image was read by nothing and the run ended well.
            (crossing_image.is_some(), "--transition-image"),
            // A cover for a file of pictures; the sound writer never saw it.
            (poster_at.is_some(), "--poster"),
            // A chapter list is the file's, and the sound writer writes
            // none: there was nothing for this to leave out.
            (!chapters_wanted, "--no-chapters"),
        ];
        if let Some((_, name)) = moot.iter().find(|(given, _)| *given) {
            bail!("--sound-only writes the sound alone: {name} has nothing to act on");
        }
    }
    // Two ways of reading the recording for commercials, which only the
    // detection does.
    if (use_logo || find_inserts) && !detect_cm {
        bail!("--logo and --inserts are ways of running --detect-cm: give it too");
    }
    // Nothing to take the folder away *for*: the image is what is kept in
    // its place, and without one this would be a run that deletes its own
    // output.
    if iso_only && iso.is_none() {
        bail!("--iso-only needs --iso 2.50|2.60: the image is made of the folder");
    }
    if iso_access_given && iso.is_none() {
        bail!("--iso-access needs --iso 2.50|2.60: it is a thing the image says");
    }
    // A disc is a list of recordings with pictures in them; a clip of sound
    // alone would be written into its folder with nothing to describe it.
    if sound_only && bdav.is_some() {
        bail!("--sound-only writes an audio file, which does not go onto a disc: use -o");
    }
    let Some(input) = input else { bail!(usage()) };
    // A share the machine has already mounted may be named the way it is
    // written down -- `smb://nas/rec/a.ts` or `\\nas\rec\a.ts` -- rather than
    // by the mount point it happens to have been given.
    let input = smartcut_core::netpath::resolve(&input)?
        .to_string_lossy()
        .into_owned();
    // And so may the places written to. Taken as they stood, `-o
    // '\\nas\rec\cut.ts'` wrote a file of that name into the folder the run
    // stood in and said "wrote", and `smb://nas/rec/cut.ts` failed with "No
    // such file or directory" for a share that was mounted all along.
    let written_to = |at: Option<String>| -> Result<Option<String>> {
        at.map(|at| {
            smartcut_core::netpath::resolve(&at).map(|p| p.to_string_lossy().into_owned())
        })
        .transpose()
    };
    let mut output = written_to(output)?;
    // A folder, or a name with nothing in it to pick a container by: each
    // went as far as the muxer, once the recording had been opened and
    // planned, to end on a bare "Invalid argument" -- and `--analyze` with
    // the same line ended well. (`-o -` with `--analyze` prints the plan.)
    if let Some(out) = output.as_deref().filter(|o| stopping_at.is_none() && *o != "-") {
        if std::path::Path::new(out).is_dir() {
            bail!("-o {out} is a folder: name a file in it");
        }
        if smartcut_core::carry::extension(out).is_empty() && !out.contains("://") {
            bail!("-o {out}: the extension picks the container, and this name has none (.ts, .mp4 or .mkv, say)");
        }
    }
    let bdav = written_to(bdav)?;
    // And the disc's folder, where that name is a file: the run ended on "Not
    // a directory" from inside it, and `--analyze` ended well.
    if let Some(dir) = &bdav {
        let there = std::path::Path::new(dir);
        if there.exists() && !there.is_dir() {
            bail!("--bdav {dir} is a file, and a disc is written as a folder: name another");
        }
    }
    // A disc's folder is a place on this machine as `-o` is. Named as a URL
    // (`--bdav http://host/disc`), the disc's folders were made under an
    // `http:` folder where the run stood, the first recording was read and
    // planned, and only the stream's name was refused, by the cut -- while
    // `--analyze` with the same line ended well.
    if let Some(at) = &bdav {
        smartcut_core::input::refuse_url_output(at)?;
    }
    let seek_index = written_to(seek_index)?;
    // Where the open may find what the look at a large transport stream
    // found last time (`seek_index::held_at`): told before anything parses
    // the recording.
    // Under the name the open looks under (`Input::parse`): a recording
    // named `file:a.ts` is looked at as `a.ts`, and under the name as typed
    // its index was never found, so the 64 places were paid at every run.
    if let Some(ix) = &seek_index {
        let ix = std::path::Path::new(ix);
        smartcut_core::seek_index::held_at(std::path::Path::new(&input), ix);
        if let Some(file) = input.strip_prefix("file:").filter(|f| std::path::Path::new(f).is_file()) {
            smartcut_core::seek_index::held_at(std::path::Path::new(file), ix);
        }
    }
    // The still laid over a crossing is read the same way, and only once the
    // first crossing is written: a name that was mistyped, or a share named
    // as it is written down, failed with "No such file or directory" after
    // the whole of the first recording had been cut, and took the cut with
    // it.
    let crossing_image = written_to(crossing_image)?;
    if let Some(image) = crossing_image.as_deref() {
        if !std::path::Path::new(image).is_file() {
            bail!("--transition-image {image}: there is no such file");
        }
        // And one that is a file but no picture (a text file, a name typed
        // onto the wrong file) failed the same way, as late: the whole first
        // recording cut, and a file already under `-o` gone with the run.
        // What a probe can tell is asked here; only where a crossing will be
        // written, since without one the image is read by nothing.
        if !matches!(crossing, smartcut_core::transition::Crossing::None) {
            // A name with a `%` in it (`a%03d.png`) the probe reads as a
            // numbered sequence and cannot open, where the image itself is
            // read as the one file it is: that read has the last word.
            match smartcut_core::mediainfo::media_info(image) {
                Ok(probed) => {
                    if !probed.streams.iter().any(|s| s.kind == "video") {
                        bail!(
                            "--transition-image {image}: there is no picture in it to lay over the transition"
                        );
                    }
                }
                Err(e) if smartcut_core::blend::check_laid(image).is_err() => {
                    return Err(e.context(format!("--transition-image {image}: not a picture that can be read")));
                }
                Err(_) => {}
            }
            // And one that opens but does not decode (a PNG cut short),
            // which only reading its picture tells.
            smartcut_core::blend::check_laid(image)
                .with_context(|| format!("--transition-image {image}: not a picture that can be read"))?;
        }
    }
    // A joined recording is one recording: a disc names several, and opened
    // as a file it failed with libav's "Is a directory" or "Invalid data
    // found", once the first recording had been read and planned (and a
    // `--bdav` slot taken).
    for j in &joined {
        let at = smartcut_core::netpath::resolve(j).unwrap_or_else(|_| j.into());
        if at.exists() && smartcut_core::disc::looks_like_disc(&at) {
            // The path to give is the one the disc's own list opens, and the
            // example is that list's first. Made up from the disc's layout it
            // was wrong in two ways: `disc/BDAV` was told to try
            // `disc/BDAV/BDAV/STREAM/00001.m2ts`, and a DVD was told to try
            // `VIDEO_TS/VTS_01_1.VOB` -- which opens, without a word, as the
            // first gigabyte of the title set rather than as a title.
            let base = j.trim_end_matches(['/', '\\']);
            let read = smartcut_core::disc::read(&at);
            // An image is a disc by its name only (`looks_like_disc`): one
            // that holds no disc this can read was told to name "one of its
            // recordings", of which it has none.
            if let (Err(e), false) = (&read, at.is_dir()) {
                bail!(
                    "--join {j} is not a recording, and not a disc that can be read either \
                     ({e:#}): --join takes one recording"
                );
            }
            let first = read
                .ok()
                .and_then(|d| d.entries.first().map(|e| e.path.clone()))
                .map(|p| format!(" -- the first one's is {p}"))
                .unwrap_or_default();
            bail!(
                "--join {j} is a disc, and --join takes one recording: name one of its recordings \
                 by the path `smartcut {base} --title N --analyze` prints on its `input :` \
                 line{first}"
            );
        }
        // Nor is a folder that holds no disc: it failed the same way, as
        // late (libav's "Is a directory").
        if at.is_dir() {
            bail!("--join {j} is a folder, and --join takes one recording: name a file in it");
        }
        // Nor a plain name with nothing under it -- ` `, `-`, a typo: as the
        // empty one was, it was planned past (and `--analyze` ended well)
        // and the run failed on "cannot open" once the first recording had
        // been read and a `--bdav` slot taken. Only a name that is a path and
        // nothing else: a stretch of a DVD title, a clip inside an image or
        // anything with a protocol in it is a name of another kind, and a
        // share that is not mounted says so where it is opened.
        // A colon alone does not make a protocol: libavformat reads a
        // Windows path (`C:\rec\b.ts`) and a name like `番組 21:00.ts` as a
        // file, and `12:00.ts` as a protocol nobody has -- each a file name
        // all the same, and a typo in one of them went through to the late
        // failure. `file:` and this program's own `restamp:` are not.
        let named_as_file = !j.contains(':')
            || (!j.starts_with("file:")
                && !j.starts_with("restamp:")
                && smartcut_core::input::refuse_url_output(j).is_ok());
        let plain = smartcut_core::netpath::resolve(j).is_ok()
            && named_as_file
            && smartcut_core::input::Input::parse(&at.to_string_lossy()).is_ok_and(|i| {
                i.range.is_none() && i.parts.is_empty() && i.url == i.spec
            });
        if plain && !at.exists() {
            bail!("--join {j:?}: there is no such file");
        }
    }
    // A recording named the way libavformat names several files or a part
    // of one -- `concat:a.ts|b.ts`, `subfile,,start,0,end,N,,:a.ts`, a
    // `restamp:` table over a clip -- is read out of files that are not its
    // name, so nothing that asks whether an output is the recording found
    // them, and `-o a.ts` was created over the first file of the list while
    // it was being read. The files such a name reads are asked here, of
    // every name the run writes that is known before it opens anything.
    let read_through: Vec<(std::path::PathBuf, &str)> = std::iter::once(&input)
        .chain(&joined)
        .filter(|spec| !std::path::Path::new(spec.as_str()).exists())
        .flat_map(|spec| files_in_url(spec).into_iter().map(move |f| (f, spec.as_str())))
        .collect();
    {
        let mut writes: Vec<String> = [&output, &seek_index].into_iter().flatten().cloned().collect();
        if let Some(out) = &output {
            if audio_es && !sound_only {
                writes.push(std::path::Path::new(out).with_extension("aac").to_string_lossy().into_owned());
            }
            writes.push(format!("{out}.si"));
        }
        for w in &writes {
            if let Some((_, spec)) = read_through.iter().find(|(f, _)| one_place(&f.to_string_lossy(), w)) {
                bail!(
                    "{w} is one of the files {spec} reads; writing there would destroy it. Choose \
                     another name or folder"
                );
            }
        }
    }
    // The index is written as soon as the recording is open and the cut over
    // it afterwards, so the run ended well with the index gone -- and the
    // next run with the same line stopped at a seek index that was a cut.
    if let (Some(o), Some(s)) = (&output, &seek_index) {
        if one_place(o, s) {
            bail!("-o and --seek-index both name {o}: give the index a file of its own");
        }
        // Nor one of the files the cut writes beside `-o` once it is done --
        // the `.aac` of `--audio-es`, the name a transport stream's tables
        // are put back under: the index was written at the open and
        // replaced at the end, and the next run's seek index was a sidecar.
        if let Some(side) = beside_the_cut(o, std::path::Path::new(s), audio_es && !sound_only, false) {
            bail!("--seek-index {s} is {side}, which the cut writes beside -o: give the index a file of its own");
        }
    }
    // Opened before anything is read, so that what the recording's open
    // says is in it too. The command line heads it: the one line that says
    // what the run was asked to do.
    // Where the log is, once it is open, for the names that are only known
    // once the recording is: see `the_log`.
    let mut log_file: Option<std::path::PathBuf> = None;
    // And what was under its name before, so that a log refused once the
    // recording is open goes as one refused above does.
    let mut log_was = LogWas::Made;
    // And the folders this run made to put it in, which go with it as they
    // go with a log refused before anything was read.
    let mut log_dirs: Vec<std::path::PathBuf> = Vec::new();
    if let Some(at) = written_to(log_to)? {
        let log = std::path::Path::new(&at);
        // Opened to be added to, so named as the recording it wrote the run
        // onto the end of it -- and named as the cut or anything else the
        // run writes, it was truncated under the log, or the log's lines went
        // on into the cut. Asked once the log exists, so that a cut not yet
        // written under the same name is still the same file.
        let mut taken: Vec<std::path::PathBuf> = std::iter::once(&input)
            .chain(&joined)
            .flat_map(|at| {
                let at = smartcut_core::netpath::resolve(at).unwrap_or_else(|_| at.into());
                match smartcut_core::input::Input::parse(&at.to_string_lossy()) {
                    Ok(i) => std::iter::once(i.file).chain(i.parts).collect::<Vec<_>>(),
                    Err(_) => vec![at],
                }
            })
            .collect();
        taken.extend(read_through.iter().map(|(f, _)| f.clone()));
        taken.extend(
            [output.as_ref(), seek_index.as_ref(), crossing_image.as_ref()]
                .into_iter()
                .flatten()
                .map(std::path::PathBuf::from),
        );
        if let Some(out) = output.as_ref().filter(|_| audio_es) {
            taken.push(std::path::Path::new(out).with_extension("aac"));
        }
        // And the subtitles written beside the cut where that was asked for
        // (the names that depend on the recording are asked once it is
        // open: see `the_log`).
        if let Some(out) = output.as_ref().filter(|_| subtitles != smartcut_core::cut::Subtitles::Pgs) {
            if let Some(side) = beside_the_cut(out, log, false, true) {
                bail!("--log {at} is {side}, which this run writes beside -o: name another file");
            }
        }
        // And the name a transport stream's tables are put back under before
        // it is renamed over the cut (`si::graft`), which is taken away and
        // made afresh: a log there was unlinked mid-run, with every earlier
        // run's lines in it, and the run ended well.
        if let Some(out) = &output {
            taken.push(format!("{out}.si").into());
        }
        // And what `--preview` and `--proxy` write when `-o` does not say:
        // `--preview 60 --log preview.jpg` wrote the picture over the log.
        if output.is_none() {
            if preview_at.is_some() {
                taken.push("preview.jpg".into());
            }
            if still_at.is_some() {
                taken.push("still.png".into());
            }
            if make_proxy {
                let named = input.strip_prefix("file:").filter(|f| std::path::Path::new(f).is_file());
                taken.push(std::path::Path::new(named.unwrap_or(&input)).with_extension("proxy.mp4"));
            }
        }
        if let (Some(at), Some(_)) = (&bdav, iso) {
            if let Ok(image) = image_beside(std::path::Path::new(at)) {
                // And the name the image is written under until it is whole
                // (`udfw::write`), which is taken away and made afresh: a log
                // there was unlinked mid-run and the rest of it went nowhere.
                let mut part = image.clone().into_os_string();
                part.push(".part");
                taken.push(part.into());
                taken.push(image);
            }
        }
        // And a disc's own folders, which the names above leave out: a disc
        // opened by its folder is read through its index and its clips, and a
        // clip on one through the index beside it. Named as the log, the
        // recording on the disc (or its clip information) had the run's lines
        // added onto its end. The disc a `--bdav` run adds to as well: its
        // recordings and its index are the user's, and what else is in its
        // folder goes into the image.
        let discs: Vec<std::path::PathBuf> = std::iter::once(&input)
            .chain(&joined)
            .flat_map(|at| {
                let at = smartcut_core::netpath::resolve(at).unwrap_or_else(|_| at.into());
                if let Some((root, _)) = smartcut_core::disc::clip_on_a_disc(&at.to_string_lossy()) {
                    return vec![std::path::PathBuf::from(root)];
                }
                if at.is_dir() && smartcut_core::disc::looks_like_disc(&at) {
                    return disc_folders(&at);
                }
                // A DVD title named by its stretch (`VTS_01_1.VOB@...`, the
                // path the disc's own list gives, and how `--join` takes
                // one): read through the files of its title set, and the
                // rest of its `VIDEO_TS` is the disc's as well.
                let here = std::path::Path::new(".");
                if let Ok(i) = smartcut_core::input::Input::parse(&at.to_string_lossy()) {
                    if let Some(dir) = i.parts.first().and_then(|p| p.parent()) {
                        return vec![if dir.as_os_str().is_empty() { here } else { dir }.to_path_buf()];
                    }
                }
                // And one piece of a title set opened by itself
                // (`VIDEO_TS/VTS_01_1.VOB`), which is a plain file to the
                // reader: its folder is still the disc's, and `--log
                // VIDEO_TS/VTS_01_2.VOB` added the run's lines onto the end of
                // the next piece of the title.
                let vob = |p: &std::path::Path| {
                    p.file_name().is_some_and(|n| {
                        let n = n.to_string_lossy().to_ascii_uppercase();
                        n == "VIDEO_TS.VOB"
                            || (n.len() == 12
                                && n.starts_with("VTS_")
                                && n.ends_with(".VOB")
                                && n.as_bytes()[6] == b'_')
                    })
                };
                // Where it is linked from as well: through a link of the
                // user's own, the folder that holds the title set is the
                // one the link points into, and `--log VIDEO_TS/VTS_01_2.VOB`
                // beside the real piece was still added onto. Each by its own
                // name: a link called something else (`film.vob`) names a
                // piece of the title all the same, and was let write there.
                let real = std::fs::canonicalize(&at).ok();
                let named = [Some(at.as_path()), real.as_deref()];
                let folders: Vec<std::path::PathBuf> = named
                    .into_iter()
                    .flatten()
                    .filter(|p| vob(p) && at.is_file())
                    .filter_map(|p| p.parent())
                    .map(|dir| if dir.as_os_str().is_empty() { here } else { dir })
                    .filter(|dir| ["VIDEO_TS.IFO", "video_ts.ifo"].iter().any(|n| dir.join(n).is_file()))
                    .map(std::path::Path::to_path_buf)
                    .collect();
                if !folders.is_empty() {
                    return folders;
                }
                Vec::new()
            })
            .chain(bdav.as_deref().map(|at| smartcut_core::bdav::root(std::path::Path::new(at))))
            .collect();
        // The folders the log is put in, made here one at a time and kept
        // the deepest first, so that a log refused below takes away exactly
        // the ones this run made: one named into a disc's folder that is not
        // there yet left an empty one inside it.
        //
        // Made before asking whether the log is there: through a folder that
        // is not there yet, `new/../in.ts` is no file at all until `new` is
        // -- and the recording it does name, taken for a log this run had
        // created, was deleted with the refusal. And one at a time rather
        // than guessed from which names were missing beforehand: `new/../c`
        // was missing too until `new` was, and a folder `c` of the user's
        // that happened to be empty went with the refusal.
        let mut made: Vec<std::path::PathBuf> = Vec::new();
        let take_back = |made: &[std::path::PathBuf]| {
            // Only empty ones go, and none of them was there before.
            for d in made {
                let _ = std::fs::remove_dir(d);
            }
        };
        if let Some(dir) = log.parent().filter(|d| !d.as_os_str().is_empty()) {
            let wanted: Vec<&std::path::Path> =
                dir.ancestors().filter(|d| !d.as_os_str().is_empty()).collect();
            for d in wanted.into_iter().rev() {
                if d.exists() {
                    continue;
                }
                match std::fs::create_dir(d) {
                    Ok(()) => made.insert(0, d.to_path_buf()),
                    // Made meanwhile by somebody else: theirs to keep.
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && d.is_dir() => {}
                    Err(e) => {
                        take_back(&made);
                        return Err(e).with_context(|| format!("cannot write the log {at}"));
                    }
                }
            }
        }
        let existed = log.exists();
        let held = std::fs::metadata(log).map(|m| m.len()).unwrap_or(0);
        // A link to nothing yet: opening the log makes the file it names, so
        // a refused log takes that file away and leaves the user's link.
        let dangling = !existed && log.symlink_metadata().is_ok();
        let refused = || {
            smartcut_core::log::close();
            if dangling {
                if let Ok(file) = std::fs::canonicalize(log) {
                    let _ = std::fs::remove_file(file);
                }
            } else if !existed {
                let _ = std::fs::remove_file(log);
            }
            take_back(&made);
        };
        if let Err(e) = smartcut_core::log::open(log) {
            refused();
            return Err(e).with_context(|| format!("cannot write the log {at}"));
        }
        if let Some(clash) = taken.iter().find(|t| smartcut_core::input::same_file(log, t)) {
            refused();
            bail!(
                "--log {at} is {}, which this run reads or writes: name another file",
                clash.display()
            );
        }
        // Asked of where the log really is, now that it exists: through a
        // link as well, and into a disc folder opening the log has made.
        let real = std::fs::canonicalize(log).ok();
        let inside = |d: &std::path::PathBuf| {
            let d = std::fs::canonicalize(d).ok();
            real.as_ref().zip(d).is_some_and(|(r, d)| r.starts_with(d))
        };
        if let Some(disc) = discs.iter().find(|d| inside(d)) {
            refused();
            bail!(
                "--log {at} is inside the disc {}, which this run reads or writes: name a file \
                 outside it",
                // The folder by its name where it was only "the one this was
                // typed in" (`STREAM/00001.m2ts` from inside `BDAV`), or the one
                // above it (`00001.m2ts` from inside `STREAM`).
                std::fs::canonicalize(disc)
                    .ok()
                    .filter(|_| disc.as_os_str() == "." || disc.as_os_str() == "..")
                    .unwrap_or_else(|| disc.clone())
                    .display()
            );
        }
        log_file = Some(log.to_path_buf());
        log_was = if dangling {
            LogWas::Linked
        } else if existed {
            LogWas::Held(held)
        } else {
            LogWas::Made
        };
        log_dirs = made;
        smartcut_core::log::write_only(&format!(
            "# smartcut {} -- {}",
            smartcut_core::VERSION,
            std::env::args_os()
                .skip(1)
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(" ")
        ));
    }
    // A still for a crossing, asked of joins that have none: it is laid
    // over nothing, and the run said nothing of it.
    if crossing_image.is_some() && matches!(crossing, smartcut_core::transition::Crossing::None) {
        smartcut_core::say!(
            "note: --transition-image is laid over a crossing, and without --transition there is \
             none: it is ignored"
        );
    }
    // A disc holds several recordings and is opened by naming one of them.
    // Without a name it is a question rather than a job: say what is on it.
    // The chapter points the disc's index carried, on the clip's own clock.
    // Held until the recording is open: saying where a mark *is* means
    // rebasing it by the container's start, and nothing knows that yet.
    let mut chapters: Vec<f64> = Vec::new();
    // What the disc this came off said the programme was, for a cut of it
    // being written onto a disc of its own.
    let mut off_a_disc: Option<smartcut_core::disc::Entry> = None;
    let input = match on_a_disc(&input)? {
        // A recording is not a disc, and there is nothing on it to pick
        // between. Carried silently, `--title` then named nothing and the
        // whole recording was cut instead -- which is a different job from
        // the one that was asked for.
        None if title.is_some() => bail!(
            "--title {:?}: {input} is a recording rather than a disc, so there is nothing on \
             it to choose between",
            title.unwrap_or_default()
        ),
        None => input,
        Some(disc) => match pick(&disc.entries, title.as_deref())? {
            Some(entry) => {
                tell!("title : {}", shown(&entry.label));
                // What the disc's own playlist says about the recording
                // beside its name. Worth printing because it is what a cut
                // of this recording carries onto a disc of its own -- see
                // `--bdav` -- and because a disc is the only place a
                // recording is described at all.
                let mut about: Vec<String> = Vec::new();
                if let Some(channel) = &entry.channel {
                    let channel = shown(channel);
                    about.push(match entry.channel_number {
                        0 => channel,
                        n => format!("{channel} ({n})"),
                    });
                }
                if let Some(made) = entry.made {
                    about.push(made.to_string());
                }
                if !about.is_empty() {
                    tell!("        {}", about.join("  "));
                }
                if let Some(text) = &entry.description {
                    // One line of it: a description runs to several hundred
                    // characters and this is a heading, not the programme
                    // guide.
                    let flat = shown(&text.replace('\n', " "));
                    let short: String = flat.chars().take(100).collect();
                    let more = if flat.chars().count() > 100 {
                        "…"
                    } else {
                        ""
                    };
                    tell!("        {short}{more}");
                }
                chapters = entry.marks.iter().map(|m| entry.start + m).collect();
                off_a_disc = Some(entry.clone());
                entry.path.clone()
            }
            None => {
                list_disc(&input, &disc);
                // The list answers a run that asked what is on the disc. One
                // that asked for a cut, a picture or a look at a recording
                // got the list and ended well, having written nothing -- and
                // a script took that for the cut being done.
                let asked = output.is_some()
                    || bdav.is_some()
                    || !keeps.is_empty()
                    || !cuts.is_empty()
                    || !joined.is_empty()
                    || sound_only
                    || analyze
                    || scenes
                    || detect_cm
                    || make_proxy
                    || preview_at.is_some()
                    || still_at.is_some()
                    || cut_near.is_some()
                    // A recording read as a proxy: of which one?
                    || as_proxy
                    // An index of which recording? Listed and ended well,
                    // the file asked for was never written.
                    || seek_index.is_some();
                if asked {
                    bail!("{input} is a disc: name the recording to work on with --title N");
                }
                return Ok(());
            }
        },
    };
    if !keeps.is_empty() && !cuts.is_empty() {
        bail!("use --keep or --cut, not both");
    }

    // `auto` asks whoever already knows before reading anything: the disc's
    // own entry-point map, then the container's seek table, and the walk over
    // the packets last. Which one answered is printed with the access points,
    // so a run that took a second instead of nine minutes says why.
    let index_source: Box<dyn index::IndexSource> = match index_kind.as_str() {
        // A recording that is not a clip on a disc has no disc map to ask,
        // and asking opened it and read its head before saying so -- once for
        // the map, once for the container, once more for the walk.
        "auto" if smartcut_core::disc::clip_on_a_disc(&input).is_none() => {
            Box::new(index::ContainerIndex)
        }
        "auto" | "disc" => Box::new(index::DiscIndex),
        "scan" => Box::new(index::PacketScan),
        "container" => Box::new(index::ContainerIndex),
        other => bail!("unknown --index {other}; want auto, disc, scan or container"),
    };
    let fall_back_to_the_walk = index_kind == "auto";
    // Where the first choice was the container's table, the fallback goes
    // straight to the walk: asking the container again is the same answer.
    let asked_the_container =
        index_kind == "auto" && smartcut_core::disc::clip_on_a_disc(&input).is_none();
    // A seek index written by an earlier run stands in for the walk over the
    // packets. Reading it back is the whole point: it is the same answer, and
    // it did not cost a pass over the recording to get.
    let index_file = seek_index.as_ref().map(std::path::PathBuf::from);
    // One that cannot be read -- written by another version, or damaged --
    // is written again rather than stopping the run: it is a cache, and the
    // walk it stands in for is still there to be done.
    //
    // Nor is one older than the recording. The file carries no word of which
    // recording it was made from -- the window keys its own by the path, size
    // and time, and this is a path somebody typed -- so a recording recorded
    // again under the same name was cut by the old one's byte positions.
    //
    // Both of those write over the file, so it has to be a seek index to
    // begin with. A path that names something else -- another recording, a
    // cut, a typo that landed on a real file -- was read whole into memory,
    // found not to be one, and replaced with an index. The first four bytes
    // are `SCIX` (`seek_index::MAGIC`); an empty file is nobody's.
    if let Some(p) = index_file.as_ref().filter(|p| p.is_file()) {
        use std::io::Read as _;
        let mut head = [0u8; 4];
        let got = std::fs::File::open(p).and_then(|mut f| f.read(&mut head));
        if matches!(got, Ok(n) if head[..n] != b"SCIX"[..n]) {
            bail!(
                "--seek-index {}: that file is not a seek index, and is left alone. Name \
                 another file",
                p.display()
            );
        }
    }
    let modified = |p: &std::path::Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let recorded = smartcut_core::input::Input::parse(&input)
        .ok()
        .and_then(|i| modified(&i.file));
    let mut held = match &index_file {
        Some(p) if p.is_file() && recorded.is_some_and(|r| modified(p).is_none_or(|ix| ix < r)) => {
            smartcut_core::say!("note: {} is older than the recording; it is made again", p.display());
            None
        }
        Some(p) if p.is_file() => match smartcut_core::SeekIndex::load(p) {
            Ok(held) => Some(held),
            Err(e) => {
                smartcut_core::say!("note: {e}; it is made again");
                None
            }
        },
        _ => None,
    };
    // `--as-proxy` reads the input as a proxy of something else: same file,
    // but its timestamps are the recording's and must not be rebased again.
    // An index that read but does not fit the recording -- made while it
    // was still being written, so of fewer bytes than are there now, or one
    // holding no entry point -- is made again, as one that does not read is.
    // Refused, the run ended on "delete it" for a file it could rewrite.
    // Only the index's own refusals (`seek_index::Unfit`): a recording that
    // will not open stops the run as before.
    //
    // One 0.9.9 or before walked on the smaller of two pictures is made
    // again for the next run's sake (and one of 22 where the larger is no
    // longer chosen: `Unfit::Pictures` either way), as one of a joined
    // recording is below (`remade_joined`): up to 0.9.9 it was read and
    // never written, so a folder this user may not write in did not end the
    // run over it. So is one of an earlier version whose pictures are placed
    // or judged by another rule now (`Unfit::Older`), which that version read
    // and cut from.
    let mut remade_pictures = false;
    let from_held = match held.as_ref().filter(|_| !as_proxy) {
        Some(ix) => match smartcut_core::scan_with(&input, ix) {
            Ok(src) => Some(src),
            Err(e) => match e.downcast_ref::<smartcut_core::seek_index::Unfit>() {
                Some(smartcut_core::seek_index::Unfit::Another { .. }) => {
                    let ix = index_file.as_deref().map(|p| p.display().to_string()).unwrap_or_default();
                    smartcut_core::say!(
                        "note: {ix} was made from another recording than {input}, or from it as it \
                         was then; it is made again"
                    );
                    None
                }
                Some(
                    unfit @ (smartcut_core::seek_index::Unfit::Pictures | smartcut_core::seek_index::Unfit::Older),
                ) => {
                    smartcut_core::say!("note: {unfit}; it is made again");
                    remade_pictures = true;
                    None
                }
                Some(
                    unfit @ (smartcut_core::seek_index::Unfit::Empty
                    | smartcut_core::seek_index::Unfit::Length
                    | smartcut_core::seek_index::Unfit::Clock),
                ) => {
                    smartcut_core::say!("note: {unfit}; it is made again");
                    None
                }
                None => return Err(e),
            },
        },
        None => None,
    };
    if from_held.is_none() && !as_proxy {
        held = None;
    }
    // An index made on the clock the file states, of a file the open has
    // since found to be recordings joined end to end (a short overlap cat,
    // which 0.9.4 and earlier read as one clock): the open walked the whole
    // file again to say so, and with the index taken as held it was never
    // written over, so every later run read it all again (535 MB a run
    // instead of 190 on a 112 MB cat). Made again, as the window does
    // (`scan_cached_reporting`).
    //
    // Made again for the next run's sake only: the recording opened right
    // from it. So one that cannot be written (a read-only share, a folder
    // this user may not write in) is left as it was with a word, and the cut
    // goes on -- not ended over a cache it had no need of, as it was not
    // before it was made again.
    //
    // Only into a file this run may write to, as the thumbnail track below
    // (`track_due`): `save` puts the index in place by a rename, which the
    // folder allows whatever the file does, so a held index made read-only
    // (or another user's, in a folder both write in) was replaced by one of
    // this run's, its permissions gone with it.
    let mut remade_joined = false;
    let mut left_as_it_was = false;
    if held.as_ref().is_some_and(|ix| ix.joined().is_none())
        && from_held.as_ref().is_some_and(|s| s.input.found_joined().is_some())
    {
        let ix = index_file.as_deref().map(|p| p.display().to_string()).unwrap_or_default();
        match index_file.as_deref().map(|p| std::fs::OpenOptions::new().write(true).open(p)) {
            Some(Err(e)) => {
                smartcut_core::say!(
                    "note: {ix} was made before {input} was found to hold recordings joined end \
                     to end, and is not made again: {e}"
                );
                left_as_it_was = true;
            }
            _ => {
                smartcut_core::say!(
                    "note: {ix} was made before {input} was found to hold recordings joined end \
                     to end; it is made again"
                );
                remade_joined = true;
            }
        }
        // Not believed either way: its thumbnail track, where it has one, is
        // on the clock the file states.
        held = None;
    }
    let mut src = if as_proxy {
        smartcut_core::proxy::open(&input)?
    } else if let Some(src) = from_held {
        src
    } else {
        match smartcut_core::scan_with(&input, index_source.as_ref()) {
            Ok(src) => src,
            Err(_) if fall_back_to_the_walk && asked_the_container => {
                smartcut_core::scan_with(&input, &index::PacketScan)?
            }
            Err(_) if fall_back_to_the_walk => {
                smartcut_core::scan_with(&input, &index::ContainerIndex)
                    .or_else(|_| smartcut_core::scan_with(&input, &index::PacketScan))?
            }
            Err(e) => return Err(e),
        }
    };
    // Written straight away, so that a run which never builds a thumbnail
    // track still leaves the expensive half behind. The `--scenes` path
    // writes it again with the track once it has one.
    let mut writing = index_file.filter(|_| held.is_none() && !as_proxy && !left_as_it_was);
    // A walk that stopped at read errors -- a share that went away half way
    // -- hands over the entry points of what it read, and the run goes on
    // with those. Said whether or not an index was asked to be kept: a cut
    // planned on half a recording's entry points is worth a word, and it
    // used to be given only beside `--seek-index`.
    if !src.read_whole {
        smartcut_core::say!(
            "note: the recording was not read to its end, so only what was read is indexed{}",
            if writing.is_some() { " and no seek index is written" } else { "" }
        );
    }
    // Whether the cut writes subtitles beside itself, as the render line
    // below says it does: a disc's subtitles where the pair or the `.sup`
    // was asked for, and a DVD's wherever they are not converted into a
    // transport stream.
    let subtitled_beside = |s: &smartcut_core::Source, out: &str| {
        let drawn = !s.graphics.is_empty() || !s.subpictures.is_empty();
        (drawn && subtitles != smartcut_core::cut::Subtitles::Pgs)
            || (!s.subpictures.is_empty() && smartcut_core::carry::family(out) != "ts")
    };
    // Whether a name the run is about to write is the log, for the names
    // known only now that the recording is open: the proxy's own beside the
    // recording, and the subtitles beside the cut. Asked of the log's name
    // as it was given, it took `--log` for another file than the proxy that
    // then wrote over it.
    let the_log = |at: &std::path::Path| {
        let clash = log_file
            .as_deref()
            .is_some_and(|l| one_place(&l.to_string_lossy(), &at.to_string_lossy()));
        if clash {
            log_refused(log_file.as_deref(), log_was, &log_dirs);
        }
        clash
    };
    let mut not_made = false;
    if let Some(p) = &writing {
        src.input.refuse_as_output(&p.to_string_lossy())?;
        if let Some(side) = output
            .as_deref()
            .filter(|o| subtitled_beside(&src, o))
            .and_then(|o| beside_the_cut(o, p, false, true))
        {
            bail!(
                "--seek-index {} is {side}, which the cut writes beside -o: give the index a file \
                 of its own",
                p.display()
            );
        }
        // Not for a walk that stopped at read errors -- half an index kept
        // is half a recording on every later open. Said above, not fatal.
        // Any other failure to write the file that was asked for still ends
        // the run, as it always did.
        //
        // One that was not made again is not tried again by `--scenes` below:
        // the same folder refused the same write a second time, and the run
        // said so twice, the second time as a thumbnail track not given to an
        // index that had never been written.
        if src.read_whole {
            // Nor over one made read-only, as below (`track_due`).
            let ours = match remade_pictures {
                true => std::fs::OpenOptions::new().write(true).open(p).map(drop).map_err(anyhow::Error::from),
                false => Ok(()),
            };
            match ours.and_then(|()| smartcut_core::SeekIndex::of(&src, None).save(p)) {
                Err(e) if remade_joined || remade_pictures => {
                    smartcut_core::say!("note: {} was not made again: {e:#}", p.display());
                    not_made = true;
                }
                saved => saved?,
            }
        }
    }
    if not_made {
        writing = None;
    }
    let v = &src.video;
    tell!("input : {}", src.path);
    tell!(
        "        {} {}x{} {:.3}fps{}  has_b_frames={}  dur={:.3}s  start={:.3}s",
        v.codec,
        v.width,
        v.height,
        v.frame_rate,
        // Where the pictures do not keep to the rate that is worth saying
        // beside it rather than leaving the reader to wonder why the frame
        // counts below do not add up. Not called the declared rate: on an
        // MP4 it is the average, and a screen recording declared at 60 read
        // "26.809fps (declared; ...)". See
        // [`smartcut_core::VideoInfo::variable_rate`].
        if v.variable_rate { " (the pictures vary)" } else { "" },
        v.has_b_frames,
        src.duration,
        src.start_time
    );
    // Where the recorder set its chapters, in the recording's own seconds --
    // which is what the editor draws them at, and what `--cut` would take.
    // A file's own chapter list where it did not come off a disc.
    // Only those inside the recording, as the editor and the cut take them:
    // a list a file carries can name times it never reaches.
    if chapters.is_empty() {
        chapters = src
            .chapters
            .iter()
            .copied()
            .filter(|c| {
                let t = c - src.start_time;
                t >= -0.5 && (src.duration <= 0.0 || t <= src.duration)
            })
            .collect();
    }
    if !chapters.is_empty() {
        let shown: Vec<String> = chapters
            .iter()
            .take(8)
            .map(|c| c - src.start_time)
            // A mark on the first picture lands a rounding away from zero,
            // the playlist counting in 45 kHz and the container in
            // microseconds. Printed as `-0.000` it reads like a mark before
            // the recording, which it is not.
            .map(|t| if t.abs() < 0.0005 { 0.0 } else { t })
            .map(|t| format!("{:.3}", mark_secs(t)))
            .collect();
        let more = if chapters.len() > 8 { ", ..." } else { "" };
        tell!("marks : {} [{}{more}]", chapters.len(), shown.join(", "));
    }

    // Which AAC the recording carries is the thing to know before a cut
    // re-encodes any of it: a broadcast is MPEG-2 AAC, and a frame this tool
    // writes has to say the same. Read off the main track; a recording does
    // not mix the two within itself.
    let form = match smartcut_core::aac::of_source(&src) {
        Some(f) => format!("  {}", f.as_str()),
        None => String::new(),
    };
    for (n, a) in src.audios.iter().enumerate() {
        // The stream index is what names a track to `--drop-stream`, so it
        // is printed even when there is only one.
        let main = if src
            .audio
            .as_ref()
            .is_some_and(|m| m.stream_index == a.stream_index)
        {
            "  main"
        } else {
            ""
        };
        // The broadcaster's own name for the track where it gave one, and
        // the language code otherwise. Both are printed when they are not
        // the same thing: a recording in two languages says `eng 英語` on
        // its second track and one carrying commentary for a viewer who
        // cannot see the picture says `jpn 音声解説`, and the language alone
        // would have called those two the same.
        let said = a.said.as_ref().and_then(|s| s.name.as_deref());
        let lang = match (a.language.as_deref().map(shown), said.map(shown)) {
            (Some(code), Some(name)) => format!("  {code} {name}"),
            (Some(code), None) => format!("  {code}"),
            (None, Some(name)) => format!("  {name}"),
            (None, None) => String::new(),
        };
        // The PID only where there is one. A recording out of an MP4 has a
        // track number in that field and calling it a PID would name it
        // something it is not; the stream index names it either way, and is
        // what `--drop-stream` takes.
        let pid = if src.on_a_ts {
            format!(" pid 0x{:04x}", a.pid)
        } else {
            String::new()
        };
        tell!(
            "audio{}: {} {}Hz {}{lang}{}{main}   [stream {}{pid}]",
            if src.audios.len() > 1 {
                format!(" {}", n + 1)
            } else {
                "  ".to_string()
            },
            a.codec,
            a.sample_rate,
            smartcut_core::audio::channels_named(a.channels),
            if n == 0 { form.as_str() } else { "" },
            a.stream_index,
        );
    }
    for c in &src.captions {
        let lang = c
            .language
            .as_deref()
            .map(|l| format!(" {}", shown(l)))
            .unwrap_or_default();
        let pid = if src.on_a_ts {
            format!(" pid 0x{:04x}", c.pid)
        } else {
            String::new()
        };
        // What it is and what it is written in. A station's crawl is named
        // apart from the programme's own subtitles: both are carried, and
        // only one of them is the programme's.
        let what = match c.kind {
            smartcut_core::TextKind::Caption => "caption",
            smartcut_core::TextKind::Superimpose => "crawl  ",
        };
        let form = match c.format {
            smartcut_core::TextFormat::Arib => "ARIB STD-B24",
            smartcut_core::TextFormat::Ttml => "ARIB-TTML",
        };
        tell!("{what}:{lang} {form}   [stream {}{pid}]", c.stream_index);
    }
    for g in &src.graphics {
        let lang = g
            .language
            .as_deref()
            .map(|l| format!(" {}", shown(l)))
            .unwrap_or_default();
        let pid = if src.on_a_ts {
            format!(" pid 0x{:04x}", g.pid)
        } else {
            String::new()
        };
        tell!("subtitle:{lang} PGS   [stream {}{pid}]", g.stream_index);
    }
    // Named by the id the disc gives them, which is all they have: see
    // `smartcut_core::SubpictureInfo`. Said to be beside the cut rather than
    // in it, because that is where they go.
    for s in &src.subpictures {
        let lang = s
            .language
            .as_deref()
            .map(|l| format!(" {}", shown(l)))
            .unwrap_or_default();
        tell!("subtitle:{lang} subpicture   [id 0x{:02x}]", s.id);
    }
    // The data broadcast, unless it has been turned down or the cut is
    // being written in a shape that cannot hold one -- a disc's stream, an
    // MP4, a run that leaves the tables to the muxer. Asked here rather
    // than assumed, because listing a carousel among the streams that
    // travel and then not writing it is the one answer that misleads; where
    // it cannot travel it is said to be left behind, with the rest.
    //
    // A run with nothing to write is only being asked what the recording
    // holds, and the answer to that does not depend on a shape nobody has
    // named. A disc's stream is Blu-ray's own framing whatever the folder
    // is called, which is settled here rather than waiting for the name the
    // disc gives the file.
    //
    // And only off a transport stream, as the render line below has it: a
    // DVD's navigation packets and a camera's timecode or metadata track in a
    // .mov are "data" to the demuxer too, and were listed as a carousel that
    // would travel into a .ts -- where nothing of them is written.
    //
    // And only where the recording the output is shaped like is a transport
    // stream: the tables are put back from that one, and the map that names
    // a carousel is written by the same pass that carries it. Where it is,
    // every recording of a `--join` carries its own carousel over its own
    // stretch of the output (`cut::reel_carousels`); before, only the
    // master's travelled. Read off the master's first packets where the
    // master is a recording not yet opened.
    let data_shape = data_broadcast != Some(false)
        && match (&bdav, &output) {
            (Some(_), _) => false,
            (None, Some(out)) => smartcut_core::can_carry_data_broadcast(out, tables),
            (None, None) => true,
        };
    let master_on_a_ts = match master {
        0 => src.on_a_ts,
        n => joined.get(n - 1).is_some_and(|path| {
            smartcut_core::netpath::resolve(path)
                .is_ok_and(|at| smartcut_core::si::is_transport_stream(&at.to_string_lossy()))
        }),
    };
    // And only where its carousels are described as the master's are, for a
    // component the master's map already names: the cut leaves out a
    // recording whose carousel would go out under another station's data
    // component descriptor (`cut::DataComponents`). Asked in the order the
    // cut asks it, the master's carousels first.
    let mut data_known = if data_shape && master_on_a_ts && !joined.is_empty() {
        match master {
            0 => smartcut_core::cut::data_components(&src),
            n => joined
                .get(n - 1)
                .and_then(|path| smartcut_core::netpath::resolve(path).ok())
                .map(|at| smartcut_core::cut::data_components_at(&at.to_string_lossy()))
                .unwrap_or_default(),
        }
    } else {
        smartcut_core::cut::DataComponents::default()
    };
    // Which of a joined recording's data PIDs the cut carries
    // (`cut::DataComponents::join`): none where its data broadcast is left
    // out, and not one whose PID is taken.
    let data_carried = |known: &mut smartcut_core::cut::DataComponents, s: &smartcut_core::Source| {
        smartcut_core::cut::data_map(s)
            .map(|(own, pids)| known.join(&own, &pids))
            .unwrap_or_default()
    };
    // The first recording's: every data PID where it is the master.
    let src_carried: Option<Vec<u16>> = (master > 0 && data_shape && src.on_a_ts && master_on_a_ts)
        .then(|| data_carried(&mut data_known, &src));
    let src_data_agrees = src_carried.as_ref().is_none_or(|c| !c.is_empty());
    let data_travels = data_shape && src.on_a_ts && master_on_a_ts && src_data_agrees;
    let src_travels = |d: &smartcut_core::DroppedStream| {
        data_travels
            && d.what == "data"
            && src_carried
                .as_ref()
                .is_none_or(|c| u16::try_from(d.pid).is_ok_and(|p| c.contains(&p)))
    };
    for d in src.dropped.iter().filter(|d| src_travels(d)) {
        tell!(
            "data   : carousel   [{}]",
            smartcut_core::track_name(src.on_a_ts, d.pid, d.stream_index)
        );
    }
    // Said out loud rather than dropped in silence: these are streams a cut
    // has no way to carry. See `smartcut_core::DroppedStream`.
    for d in src.dropped.iter().filter(|d| !src_travels(d)) {
        tell!(
            "        not carried: {} on {}",
            d.describe(),
            smartcut_core::track_name(src.on_a_ts, d.pid, d.stream_index)
        );
    }

    let open = src.points.iter().filter(|p| p.open_gop()).count();
    let droppable = src
        .points
        .iter()
        .filter(|p| p.open_gop() && p.droppable)
        .count();
    let gaps: Vec<f64> = src
        .points
        .windows(2)
        .map(|w| w[1].time - w[0].time)
        .collect();
    let mean_gop = if gaps.is_empty() {
        0.0
    } else {
        gaps.iter().sum::<f64>() / gaps.len() as f64
    };
    // An index that did not read the pictures cannot say which GOPs are open,
    // and the points it hands over say "closed" because that is the value a
    // field nobody filled in holds. Only the ones a boundary lands on are
    // measured afterwards -- see `index::refine_leading` -- so "all closed"
    // here would be a claim about a stream nothing has looked at.
    let note = if !src.leading_known && open == 0 {
        "open GOPs measured only where the cut lands".to_string()
    } else if open == 0 {
        "all closed".to_string()
    } else if droppable == open {
        format!("{open} open (leading pictures, droppable)")
    } else if droppable == 0 {
        format!("{open} open (leading pictures, referenced -- cannot start a copy there)")
    } else {
        format!(
            "{open} open ({droppable} droppable, {} referenced)",
            open - droppable
        )
    };
    tell!(
        "        {} access points, mean GOP {mean_gop:.3}s, {note}  [{}]",
        src.points.len(),
        src.index_name
    );

    if let Some(at) = cut_near {
        // As `--still`: past the last picture there is no change to find,
        // and the answer was the time asked for, "+0.000s" away -- a place
        // to cut that is not in the recording.
        if src.duration > 0.0 && past_the_end(at, src.duration) {
            bail!(
                "--cut-near {} is past the end of the recording ({})",
                fmt_hms(at),
                fmt_hms(src.duration)
            );
        }
        for w in [0.5, 1.0, 2.0] {
            let t = smartcut_core::thumbs::cut_near(&src, at, w, 0.08)?;
            tell!("  ±{w:.1}s window: {}  ({:+.3}s)", fmt_mark(t), t - at);
        }
        return Ok(());
    }

    if scenes {
        let opts = smartcut_core::ThumbOptions::default();
        let began = std::time::Instant::now();
        // A held index carries the track it was built with, so the pass over
        // the key pictures is not repeated either.
        let built;
        let (track, how, made) = match held.as_ref().and_then(|ix| ix.track.as_ref()) {
            Some(t) => (t, "読み込み", false),
            None => {
                built = smartcut_core::thumbs::build(&src, &opts, None)?;
                (&built, "構築", true)
            }
        };
        let bytes: usize = track.thumbs.iter().map(|t| t.jpeg.len()).sum();
        tell!(
            "\nサムネイル : {} 枚 ({:.2}s 間隔, 幅 {}px, {:.1} MB) — {:.2}s で{how}",
            track.thumbs.len(),
            track.interval,
            track.width,
            bytes as f64 / 1e6,
            began.elapsed().as_secs_f64()
        );
        tell!(
            "シーン    : {} 箇所（しきい値 {:.4}、素材の中央値 {:.4}、平均間隔 {:.1}s）",
            track.scenes.len(),
            track.threshold,
            track.typical,
            src.duration / track.scenes.len().max(1) as f64
        );
        // And into a held index that had no track -- one a cut wrote --
        // which was believed and so never written again: every `--scenes`
        // with it built the track afresh.
        let track_due = seek_index
            .as_ref()
            .filter(|_| made && held.is_some() && !as_proxy)
            .map(std::path::PathBuf::from)
            // Only one this run may write to. `save` puts the index in place
            // by a rename, which the folder allows whatever the file does: a
            // held index made read-only (or another user's, in a folder both
            // write in) was replaced by one of this run's, its permissions
            // gone with it, where a share that refused the write was left
            // alone.
            .filter(|p| match std::fs::OpenOptions::new().write(true).open(p) {
                Ok(_) => true,
                Err(e) => {
                    smartcut_core::say!(
                        "note: {} was not given the thumbnail track: {e}",
                        p.display()
                    );
                    false
                }
            });
        if let Some(p) = writing.as_ref().or(track_due.as_ref()) {
            src.input.refuse_as_output(&p.to_string_lossy())?;
            // As above: an index of half the recording is not kept, and was
            // said so when the recording was opened.
            if src.read_whole {
                let saved = smartcut_core::SeekIndex::of(&src, Some(track)).save(p);
                // Into a held index only for the next run's sake: one on a
                // share it was read from but cannot be written to is left as
                // it was, and the scenes found are still the answer.
                match (saved, &writing) {
                    (Err(e), _) if writing.is_none() || remade_joined || remade_pictures => smartcut_core::say!(
                        "note: {} was not given the thumbnail track: {e:#}",
                        p.display()
                    ),
                    (saved, _) => {
                        saved?;
                        tell!(
                            "シーク用インデックス : {} ({:.1} MB)",
                            p.display(),
                            std::fs::metadata(p).map(|m| m.len()).unwrap_or(0) as f64 / 1e6
                        );
                    }
                }
            }
        }
        if let Ok(path) = std::env::var("SMARTCUT_SCENES_OUT") {
            let dump: String = track.scenes.iter().map(|t| format!("{t:.3}\n")).collect();
            std::fs::write(path, dump)?;
        }
        for t in track
            .scenes
            .iter()
            .take(if std::env::var_os("SMARTCUT_SCENES_OUT").is_some() {
                0
            } else {
                24
            })
        {
            let began = std::time::Instant::now();
            let exact = smartcut_core::thumbs::refine(&src, *t)?;
            tell!(
                "   {}  →  精密化 {}  ({:.0}ms)",
                fmt_hms(*t),
                fmt_mark(exact),
                began.elapsed().as_secs_f64() * 1e3
            );
        }
    }

    if detect_cm {
        // Ask the caption stream first. When the broadcaster resets the
        // service at its junctions those marks are exact, which neither of
        // the other two readings can be, and they cost one pass over a
        // stream that needs no decoding. When they are absent -- and on
        // several channels they are -- nothing is lost by having looked.
        let opts = smartcut_core::DetectOptions {
            find_inserts,
            ..Default::default()
        };
        // The sound and the caption stream out of one read of the recording,
        // as the window reads them. See `cm::silences_and_resets`.
        // A recording with no sound still has captions to read; one whose
        // sound could not be read is an error, not a recording with no breaks.
        let (silences, found) = if src.audio.is_none() {
            (Vec::new(), smartcut_core::caption::resets(&src))
        } else {
            smartcut_core::cm_silences_and_resets(&src, &opts, None)?
        };
        let resets = match found {
            // And read instead of the other two only where the station marks
            // every junction rather than only the places its programme stops
            // and starts; see `cm_marks_every_junction`.
            Ok(r) if smartcut_core::cm_marks_every_junction(&r) => {
                tell!("\n字幕リセット : {} 箇所", r.len());
                Some(r)
            }
            Ok(r) => {
                tell!(
                    "\n字幕リセット : {} 箇所 — 継ぎ目ごとには打たれていないので、ロゴと無音で判定します",
                    r.len()
                );
                None
            }
            Err(e) => {
                tell!("\n字幕リセット : ありません（{e}）");
                None
            }
        };
        // The logo costs two more reads and is the weaker signal where the
        // resets exist, so it is not paid for then.
        let logo = if use_logo && resets.is_none() {
            match smartcut_core::logo::detect(&src, &Default::default()) {
                Ok(l) => Some(l),
                Err(e) => {
                    tell!("\nロゴ      : 見つかりません（{e}）— 無音のみで判定します");
                    None
                }
            }
        } else {
            None
        };
        if let Some(l) = &logo {
            tell!(
                "\nロゴ      : {:?} 隅 (強さ {:.1}) — 不在 {} 区間",
                l.corner,
                l.strength,
                l.absent.len()
            );
            for (a, b) in &l.absent {
                tell!("   {}  →  {}   ({:6.1}s)", fmt_hms(*a), fmt_hms(*b), b - a);
            }
        }
        let cands = smartcut_core::cm_candidates(&silences, &opts);
        // The same reading the window makes, arrived at the same way, so
        // that the two do not answer differently about one recording. The
        // arm that used to be missing here is the third: a logo that was
        // found and never went away is a recording that never left the air,
        // which is an answer -- and falling back to the silences instead
        // gave a programme with no commercials in it a block the window
        // would not have offered.
        let (blocks, how) = match (&resets, &logo) {
            (Some(r), _) => (
                // On the clock the kept pictures run on where two
                // overlapping recordings of one channel are joined (see
                // `cm::blocks_from_resets_in`); as before everywhere else.
                smartcut_core::cm::blocks_from_resets_in(&src, r, src.duration),
                "（字幕リセット）",
            ),
            (None, Some(l)) if !l.absent.is_empty() || (opts.find_inserts && !l.brief.is_empty()) => (
                smartcut_core::cm_blocks_from_logo(
                    &cands,
                    &l.absent,
                    &l.brief,
                    &opts,
                    3.0,
                    src.duration,
                    Some(&src),
                ),
                "（ロゴ＋無音）",
            ),
            (None, Some(_)) => (Vec::new(), "（ロゴが一度も消えない）"),
            _ => (smartcut_core::cm::blocks_in(&src, &silences, &opts, 0.6), "（無音のみ）"),
        };
        // Same treatment the window gives them, so what is printed here is
        // what would be marked there.
        let mut blocks = blocks;
        smartcut_core::cm_refine_boundaries(&src, &mut blocks, 0.5, 0.08);
        tell!("\nCM ブロック : {} 個{how}", blocks.len());
        for b in &blocks {
            tell!(
                "   {}  →  {}   ({:6.1}s, 継ぎ目 {} 箇所, score {:.2})",
                fmt_mark(b.start),
                fmt_stop(b.end, src.duration),
                b.duration(),
                b.junctions,
                b.score
            );
        }
        if let Some(r) = &resets {
            tell!("\n継ぎ目 : 字幕リセット {} 箇所", r.len());
            for t in r {
                tell!("   {:9.3}  ({})", t, fmt_hms(*t));
            }
            return Ok(());
        }
        tell!("\nCM 境界候補 : {} 個の無音から", silences.len());
        tell!("   score  run   silence   time");
        for c in cands.iter().filter(|c| c.score >= 0.4).take(40) {
            tell!(
                "   {:.2}   {:>3}   {:5.2}s   {:9.3}  ({})",
                c.score,
                c.run,
                c.silence,
                c.time,
                fmt_hms(c.time)
            );
        }
        return Ok(());
    }

    if make_proxy {
        // A recording inside a disc image has nothing to be written beside,
        // so the name has to be given rather than derived.
        if output.is_none() && src.input.nested() {
            bail!("--proxy on a recording inside a disc needs -o");
        }
        let out = output.clone().unwrap_or_else(|| {
            // Beside the file a `file:` name reads, as libavformat reads it:
            // taken as it was written, the proxy was a file called
            // `file:x.proxy.mp4` in the folder the run stood in.
            let named = src.path.strip_prefix("file:").filter(|f| std::path::Path::new(f).is_file());
            std::path::Path::new(named.unwrap_or(&src.path))
                .with_extension("proxy.mp4")
                .to_string_lossy()
                .into_owned()
        });
        if the_log(std::path::Path::new(&out)) {
            bail!("--log names {out}, which --proxy writes: name another file for the log");
        }
        // Nor the marks written beside the proxy once it is built
        // (`proxy::marks_path`): the log there was replaced by them, and the
        // run ended well.
        let marks = smartcut_core::proxy::marks_path(std::path::Path::new(&out));
        // And not the proxy itself: `-o x.marks` named both, and the
        // pictures renamed into place took the place of the marks.
        if one_place(&out, &marks.to_string_lossy()) {
            bail!(
                "--proxy writes its marks beside the proxy as {}, the name -o gives the proxy: \
                 name the proxy .mp4",
                marks.display()
            );
        }
        if the_log(&marks) {
            bail!(
                "--log names {}, which --proxy writes beside {out}: name another file for the log",
                marks.display()
            );
        }
        let opts = smartcut_core::ProxyOptions::default();
        let built = smartcut_core::proxy::build(
            &src,
            &out,
            &opts,
            &smartcut_core::ThumbOptions::default(),
            Some(Box::new(|f| {
                // Not `eprint!`, which panics once standard error has gone
                // (`2>&1 | head`): the run died at the first percentage, with no
                // proxy. See `log::line`.
                use std::io::Write as _;
                let mut err = std::io::stderr().lock();
                let _ = write!(err, "\r  proxy {:5.1}%", f * 100.0);
                let _ = err.flush();
            })),
            None,
            None,
        )?;
        smartcut_core::log::line("");
        tell!(
            "\nwrote {} ({:.1} MB)  {}x{}  {}  {} pictures  {} thumbs  {} scenes  {:.1}s",
            built.path,
            built.bytes as f64 / 1e6,
            built.width,
            built.height,
            built.encoder,
            built.pictures,
            built.track.thumbs.len(),
            built.track.scenes.len(),
            built.seconds
        );
        return Ok(());
    }

    if let Some(at) = preview_at {
        let shot = smartcut_core::shot_at(&src, at, 720)?;
        let path = output.clone().unwrap_or_else(|| "preview.jpg".into());
        // Not over the recording: `-o` naming it wrote a JPEG where it was.
        src.input.refuse_as_output(&path)?;
        if the_log(std::path::Path::new(&path)) {
            bail!("--log names {path}, which --preview writes: name another file for the log");
        }
        std::fs::write(&path, &shot.jpeg).with_context(|| format!("cannot write {path}"))?;
        // The time reported back is the picture actually decoded, not the one
        // asked for: a transport stream seek can land late, and saying so is
        // what makes the miss testable.
        tell!(
            "\nwrote {path} ({} bytes)  asked {:.3}s  got {:.3}s  {} picture",
            shot.jpeg.len(),
            at,
            mark_secs(shot.time),
            shot.kind
        );
        return Ok(());
    }

    if let Some(at) = still_at {
        // Its extension was checked with the rest of the command line.
        let path = output.clone().unwrap_or_else(|| "still.png".into());
        src.input.refuse_as_output(&path)?;
        if the_log(std::path::Path::new(&path)) {
            bail!("--log names {path}, which --still writes: name another file for the log");
        }
        if past_the_end(at, src.duration) {
            bail!("--still {} is past the end of the recording ({})", fmt_hms(at), fmt_hms(src.duration));
        }
        let (w, h) = smartcut_core::save_still(&src, at.max(0.0), std::path::Path::new(&path))?;
        tell!("\nwrote {path} ({w}x{h})  at {:.3}s", at.max(0.0));
        return Ok(());
    }

    // A cut that starts after the last picture removes nothing, and the run
    // wrote the whole recording without a word about it. Said rather than
    // refused: unlike a kept range out there, which leaves nothing to write,
    // this one leaves the rest of the cut as it was asked for -- and the same
    // `--cut` handed to recordings of different lengths is a script's
    // ordinary way of trimming a tail.
    for &(start, end) in cuts.iter().filter(|(start, _)| *start >= src.duration) {
        smartcut_core::say!(
            "note: cut {}-{} begins after the recording ends at {}, and removes nothing",
            fmt_hms(start),
            fmt_hms(end),
            fmt_hms(src.duration)
        );
    }
    // A title off a disc of recordings, cut with no ranges of its own, keeps
    // what the disc's playlist plays: the clip it is opened as holds a second
    // of the programme before, the moment either side of every break the
    // recorder was stopped for, and the start of the programme after. Cut as
    // the window cuts them when it puts the row down (see `unplayed_in`):
    // on the pictures, so that both count them alike.
    let mut unplayed: Vec<(f64, f64)> = match &off_a_disc {
        Some(entry) if cuts.is_empty() && keeps.is_empty() => {
            smartcut_core::disc::unplayed_in(&src, &entry.plays)
        }
        _ => Vec::new(),
    };
    // Run on over a dropout an end lies in, as `--cut`'s are below and as the
    // window's run has these (`cutsOverHoles`): the last picture cut away was
    // written again, and held for as long as the dropout lasts. `moved_on`
    // is each end that moved, with where it went, for the disc's own marks.
    let asked = std::mem::take(&mut unplayed);
    unplayed = smartcut_core::plan::cuts_over_holes(&src, &asked);
    let moved_on: Vec<(f64, f64)> = asked
        .iter()
        .filter_map(|&(a, from)| unplayed.iter().find(|c| c.0 == a && c.1 > from).map(|c| (from, c.1)))
        .collect();
    if std::env::var("SMARTCUT_DEBUG").is_ok() {
        if let Some(entry) = &off_a_disc {
            let rel: Vec<String> = entry
                .plays
                .iter()
                .map(|(a, b)| format!("{:.3}-{:.3}", a - src.start_time, b - src.start_time))
                .collect();
            smartcut_core::say!(
                "  plays {} head={:.3} dur={:.3} seams={:?}",
                rel.join(" "),
                src.points.first().map_or(0.0, |p| p.time),
                src.duration,
                src.joins.iter().map(|j| (j.ends, j.time)).collect::<Vec<_>>()
            );
        }
    }
    if !unplayed.is_empty() {
        let shown: Vec<String> = unplayed
            .iter()
            .map(|(a, b)| format!("{}-{}", fmt_mark(*a), fmt_stop(*b, src.duration)))
            .collect();
        tell!(
            "plays : the disc's playlist leaves out {} stretch(es), which are cut: {}",
            unplayed.len(),
            shown.join(", ")
        );
    }
    // Whether every cut in front of a range is the playlist's: those are
    // not chapters (see the marks below).
    let cut_by_the_playlist = cuts.is_empty() && keeps.is_empty() && !unplayed.is_empty();
    // Whether the ranges are the ones `--keep` named, for the note below.
    let named_ranges = !keeps.is_empty();
    let ranges = if !cuts.is_empty() {
        let mut over = smartcut_core::plan::cuts_over_holes(&src, &cuts);
        for &(_, end) in over.iter().filter(|&&(_, end)| !cuts.iter().any(|c| c.1 == end)) {
            smartcut_core::say!(
                "note: a cut ends where the recording has no pictures, and runs on to the next \
                 one, at {}",
                fmt_mark(end)
            );
        }
        complement(&mut over, src.duration)
    } else if !keeps.is_empty() {
        merge_ranges(keeps)
    } else if !unplayed.is_empty() {
        complement(&mut unplayed.clone(), src.duration)
    } else {
        vec![(0.0, src.duration)]
    };
    // Cutting the whole of a recording away leaves nothing to write. Said
    // here rather than carried: a plan of no ranges went all the way to a
    // nought-byte file reported as "wrote", which is the same mistake
    // [`parse_range`] stopped a backwards range making.
    if ranges.is_empty() {
        bail!(
            "the cuts cover the whole of {}, so there is nothing left to write",
            fmt_hms(src.duration)
        );
    }
    // A range that starts after the last picture selects nothing at all.
    // Said here, where the recording's length is finally known, rather than
    // left to the encoder to discover: that happened after the output file
    // had been created and a picture pushed through, and came out as
    // "no pictures decoded", which describes the symptom and not the cause.
    if let Some(&(start, end)) = ranges.iter().find(|(start, _)| *start >= src.duration) {
        bail!(
            "range {}-{} begins after the recording ends at {}",
            fmt_hms(start),
            fmt_hms(end),
            fmt_hms(src.duration)
        );
    }
    // A range named with `--keep` that lies wholly where the recording keeps
    // no picture is planned to nothing (`plan_on`): the tail of a recording
    // that the same channel's recording joined on after it holds again (the
    // overlap is kept once, from the later one), or the clock between two of
    // a recorder's stretches. Left out without a word, `--keep 2-5 --keep
    // 17-20` on such a file wrote the first range alone and said "1 range(s)".
    // To the millisecond the note prints the stretch in: those bounds typed
    // back (`--keep 48.021-50.631` for 48.0207..50.6307) reached a fraction
    // of a millisecond past it, which holds no picture either (the planner's
    // own slack is a millisecond at the least), and the range went without
    // a word again.
    //
    // And a microsecond over the half: where the stretch begins or ends on a
    // half millisecond of the 90 kHz clock (45 ticks in 90), the bound printed
    // is half a millisecond off, and typed back it fell short of that by the
    // last bit of a float, so the note was not given (a few bounds in ten
    // thousand). Still well within the planner's own slack.
    if named_ranges {
        let holes = src.unwritten();
        let ms = 0.0005 + 1e-6;
        for &(start, end) in &ranges {
            if let Some(&(from, to)) = holes.iter().find(|&&(from, to)| start >= from - ms && end <= to + ms) {
                smartcut_core::say!(
                    "note: range {}-{} lies where the recording keeps no picture ({} to {}, where \
                     one recording gives way to the next), and keeps nothing",
                    fmt_hms(start),
                    fmt_hms(end),
                    fmt_hms(from),
                    // A picture, and so a bound to type back.
                    fmt_mark(to)
                );
            }
        }
    }
    // Where the pictures cut are the larger of two video tracks, they need
    // not run as long as the file: a range outside them is written only where
    // they are, sound and all (the maintainer's rule for which track is cut,
    // 0.9.10 on). Said, rather than left to be found in the output. Not of
    // the sound alone, which runs on past the last picture as asked; what it
    // leaves out ahead of the first is said below. Asked only of a recording whose
    // pictures are the larger of two or more tracks (as the open found them,
    // whether libav or the open ranked them first: every fragmented .mp4 of
    // a webcam and a screen share is read by its larger track by libav
    // itself, and was cut to its pictures without a word): the answer opens
    // the recording once more, which every other run paid for nothing.
    //
    // And of the sound the run keeps: with every sound track dropped, "and
    // sound 09.000-16.000" was said of a cut that has none. Known here where
    // the first recording is the one the output is shaped like; a `--master`
    // further on is not open yet, and is taken to keep some.
    let heard = master != 0 || src.audios.iter().any(|a| !drop_streams.contains(&a.stream_index));
    let past = !sound_only && src.video.among_sizes;
    for line in if past { past_the_pictures(&src, &ranges, heard) } else { Vec::new() } {
        smartcut_core::say!("{line}");
    }
    // And where the pictures begin well after the sound (a webcam turned on
    // minutes into a recorded call), of whichever track.
    if sound_only {
        // Of the track that is written, which is known here where the first
        // recording is the one the output is shaped like.
        let place = (master == 0).then(|| written_place(&src, &drop_streams));
        if let Some(line) = ranges.first().and_then(|&r| sound_ahead(&src, r, place)) {
            smartcut_core::say!("{line}");
        }
    } else if let Some(first) = src.points.first().map(|p| p.time).filter(|_| !past) {
        // A range that ends before the first picture is planned to nothing,
        // and beside another range, or in front of a joined recording, it
        // went without a word (but for the recordings the lines above speak
        // of). The only range of the only recording ends the run in an error
        // that says as much. To the millisecond the picture's time is printed
        // in, as for the stretches with no picture above.
        let said_elsewhere = ranges.len() == 1 && joined.is_empty();
        let up_to = first + 0.0005 + 1e-6;
        for &(start, end) in ranges.iter().filter(|(_, end)| *end <= up_to && !said_elsewhere) {
            smartcut_core::say!(
                "note: range {}-{} lies before the recording's first picture, at {}, and keeps \
                 nothing",
                fmt_hms(start),
                fmt_hms(end),
                fmt_mark(first)
            );
        }
    }
    // Planned as asked on its own, a range past the end is only a copy that
    // stops where the packets do. Followed by another recording it is more:
    // a crossing and the sound's fade are laid over the range's last
    // seconds, and those were seconds after the recording had ended --
    // `--keep 60-99999 --join b.ts --transition dissolve` stopped with "no
    // pictures decoded between 99998.000 and 99999.000". The next recording
    // takes over where this one's pictures stop, so that is where it ends.
    let ranges: Vec<(f64, f64)> = if joined.is_empty() || src.duration <= 0.0 {
        ranges
    } else {
        ranges.into_iter().map(|(a, b)| (a, b.min(src.duration))).collect()
    };

    // A precomputed index knows where the entry points are but not what
    // hangs off them, so measure that for the ones this cut will use.
    if !src.leading_known {
        index::refine_leading(
            &src.input.url,
            &src.video,
            src.start_time,
            src.byte_seekable,
            &mut src.points,
            &ranges,
            &src.joins,
        )?;
    }

    if std::env::var("SMARTCUT_DEBUG").is_ok() {
        for p in src.points.iter().take(6) {
            smartcut_core::say!(
                "  point t={:.4} lead_start={:.4} open={} droppable={}",
                p.time,
                p.lead_start,
                p.open_gop(),
                p.droppable
            );
        }
    }

    let opts = PlanOptions {
        allow_open_gop,
        clean_join: clean_join.then_some(2.0),
        ..Default::default()
    };
    let mut plans = plan_on(&src, &ranges, &opts);
    // As the cut opens each range whose copy follows a copy (see
    // `smartcut_core::cut::open_the_reel`): said in the plan below, and held
    // to by `--verify`.
    smartcut_core::cut::open_the_reel(&src, &mut plans, &opts, false);

    // What is said, as against what is planned. A range asked for past the
    // end of the recording is planned as asked -- the copy stops where the
    // packets do, and a container's length is not always to be believed --
    // but saying so printed a 99899-second output for a two-hour recording.
    // Said up to the recording's end, and never below nought (a start a hair
    // under it printed as -0.000).
    let said = |t: f64| {
        let t = if src.duration > 0.0 { t.min(src.duration) } else { t };
        t.max(0.0)
    };
    let span = |a: f64, b: f64| (said(b) - said(a)).max(0.0);
    // As printed, for the pictures these mostly are; the recording's own end
    // has none after it, and stays as the `input` line rounds it.
    let told = |t: f64| {
        let t = said(t);
        if src.duration > 0.0 && t >= src.duration { t } else { mark_secs(t) }
    };
    let copied: f64 = plans
        .iter()
        .flat_map(|p| &p.segments)
        .filter(|s| s.kind == smartcut_core::SegmentKind::Copy)
        .map(|s| span(s.start, s.end))
        .sum::<f64>()
        + 0.0;
    let enc: f64 = plans
        .iter()
        .flat_map(|p| &p.segments)
        .filter(|s| s.kind != smartcut_core::SegmentKind::Copy)
        .map(|s| span(s.start, s.end))
        // An empty sum of floats is -0.0, which prints with its sign.
        .sum::<f64>()
        + 0.0;
    let total = copied + enc;
    tell!("\nplan  : {} range(s), {total:.3}s output", plans.len());
    for p in &plans {
        // Never backwards: a range wholly before the first picture is planned
        // from that picture, and read "keep 12.000 -> 5.000".
        tell!("  keep {:.3} -> {:.3}", told(p.t_in), told(p.t_out.max(p.t_in)));
        for s in &p.segments {
            tell!(
                "    {:>8}  {:8.3} -> {:8.3}  ({:6.3}s, {} frames)",
                s.kind.as_str(),
                told(s.start),
                told(s.end),
                span(s.start, s.end),
                s.frames
            );
        }
    }
    if total > 0.0 {
        tell!(
            "        copied {copied:.3}s ({:.1}%), re-encoded {enc:.3}s ({:.1}%)",
            100.0 * copied / total,
            100.0 * enc / total
        );
    }
    // What the pictures have to come to, where a size was named. Worked out
    // from the ranges actually being kept rather than from the recording, and
    // said out loud: a run that is about to rewrite every picture of a
    // four-hour recording should say so before it starts.
    // The size `--fit` priced against, and why the run would come out
    // larger than it, by what the pricing decided for the pictures: checked
    // against what the run came to once it is over (`said_over_the_fit`).
    let mut fit_room: Option<(u64, &'static str)> = None;
    // And where the pictures were written smaller, what the run was priced
    // at with them at that share: what it came to past that is what the
    // pricing missed, which is what the note says.
    let mut fit_priced: Option<(u64, f64)> = None;
    let video_share = match fit {
        Some(named) => {
            // What the disc holds of a disc of recordings, which an
            // overwritable image lays out as a recorder formats a BD-RE: less
            // than the "25GB" the disc is named by. See `fit::holds`.
            let overwritable =
                iso.is_some() && iso_access == smartcut_core::udfw::Access::Overwritable;
            let capacity = smartcut_core::fit::holds(named, overwritable);
            if capacity != named {
                tell!(
                    "fit   : an overwritable image is a BD-RE as a recorder formats it, which \
                     holds {} MB of files of the {} MB disc",
                    capacity / 1_000_000,
                    named / 1_000_000
                );
            }
            // How much of the recording is really being kept. A range asked
            // for past the end of it is planned as it was asked for -- the
            // copy simply stops when the packets do -- so the recording's own
            // length is what the arithmetic is done against.
            let ranges: Vec<(f64, f64)> = plans
                .iter()
                .map(|p| (p.t_in.min(src.duration), p.t_out.min(src.duration)))
                .collect();
            let kept: f64 = ranges.iter().map(|&(a, b)| (b - a).max(0.0)).sum();
            // And what those stretches really hold, against the recording's
            // average: a cut of its busiest minutes is dearer than that. See
            // `fit::Profile`.
            let busier = smartcut_core::fit::Profile::of(&src).busier(&ranges);
            let going = if bdav.is_some()
                || output.as_deref().is_some_and(|o| o.to_ascii_lowercase().ends_with(".m2ts"))
            {
                smartcut_core::fit::Going::Disc
            } else {
                smartcut_core::fit::Going::File
            };
            // The sound as it will be written: a track dropped or turned
            // into linear PCM changes what the disc holds as much as the
            // pictures do.
            let to_ts = going == smartcut_core::fit::Going::Disc
                || output.as_deref().is_some_and(|o| {
                    let o = o.to_ascii_lowercase();
                    [".ts", ".m2ts", ".mts", ".m2t"].iter().any(|e| o.ends_with(e))
                });
            let rates = smartcut_core::fit::rates_as_written(
                &src,
                &smartcut_core::fit::SoundAsked {
                    codec: audio_codec,
                    channels: audio_channels,
                    sample_rate: audio_sample_rate,
                    bits: audio_bits,
                    bit_rate: audio_bit_rate,
                    reencode: audio_mode == smartcut_core::AudioMode::Reencode,
                    dropped: drop_streams.clone(),
                    to_ts,
                },
            );
            let mut estimate = smartcut_core::fit::estimate_kept(rates, kept, busier, going);
            // Whether `--video-share` could have made these pictures any
            // smaller, for what is said once the run is over: it acts on
            // MPEG-2 alone, and an H.264 cut that came out over its size was
            // told to try it.
            let can_shrink = estimate.can_shrink;
            // The file's own rate stands in for everything a cut into a file
            // carries that was never counted -- see `fit::estimate`.
            if going == smartcut_core::fit::Going::File {
                let whole = smartcut_core::fit::estimate(&src, &[], going);
                let share = if src.duration > 0.0 { kept / src.duration } else { 1.0 };
                // Less what the run saves on the sound, by leaving a track
                // out or writing it smaller: priced with a FLAC track it was
                // turning into AAC, a cut had its pictures pressed to half
                // for two thirds of the room it was given.
                // From what each track was priced at: lossless sound states
                // no rate, and left out of a `.ts` it was credited at its
                // codec's few hundred kbit/s for the megabits it takes.
                let was: f64 = if to_ts {
                    smartcut_core::fit::priced(&src).iter().map(smartcut_core::fit::audio_rate).sum()
                } else {
                    smartcut_core::fit::rates(&src).audio
                };
                let saved = (was - rates.audio).max(0.0) / 8.0 * kept;
                // The same stretches, as the file carries them.
                let held =
                    whole.bytes as f64 * share + busier * smartcut_core::fit::TS_FRAMING - saved;
                estimate.bytes = estimate.bytes.max(held.max(0.0) as u64);
            }
            // A disc already in the --bdav folder is added to, so what this
            // recording has is the room left on it -- see `fit::already_on`.
            // Priced against the whole disc, a run onto a disc that was
            // nearly full said "it fits as it is" and wrote it larger than
            // the disc.
            let disc_at = bdav.as_deref().map(std::path::Path::new);
            let had = disc_at.map(smartcut_core::fit::already_on).unwrap_or(0);
            if let Some(at) = disc_at.filter(|_| had > 0) {
                // Full already: no share of the pictures is the answer, and
                // "written at 0.0% of their own size" or "only MPEG-2 can be
                // written smaller" would send somebody after the recording.
                if had >= capacity {
                    bail!(
                        "this will not fit: the disc in {} already holds {} MB of the {} MB, so \
                         there is no room left on it. Another --bdav folder, or a larger disc.",
                        smartcut_core::bdav::root(at).display(),
                        had / 1_000_000,
                        capacity / 1_000_000
                    );
                }
                tell!(
                    "fit   : {} MB of the {} MB disc is already written in {}: fitting into the \
                     {} MB left",
                    had / 1_000_000,
                    capacity / 1_000_000,
                    smartcut_core::bdav::root(at).display(),
                    capacity.saturating_sub(had) / 1_000_000
                );
            }
            let f = smartcut_core::fit::fit(
                &[estimate],
                capacity.saturating_sub(had),
                smartcut_core::fit::MARGIN,
            );
            tell!(
                "fit   : {} MB onto {} MB usable of {} MB",
                f.bytes / 1_000_000,
                f.usable / 1_000_000,
                f.capacity / 1_000_000
            );
            if f.fits {
                tell!("        it fits as it is");
                fit_room = Some((
                    capacity,
                    if can_shrink {
                        "it was priced to fit as it was, so the pictures were left as they were \
                         (--video-share writes them smaller)"
                    } else {
                        "it was priced to fit as it was, and only MPEG-2 pictures can be written \
                         smaller"
                    },
                ));
                video_share
            } else if !f.reachable && f.video_bytes == 0 {
                bail!(
                    "this will not fit, and only MPEG-2 pictures can be written smaller: a \
                     larger disc, or less of the recording."
                );
            } else if !f.reachable {
                bail!(
                    "this will not fit: the pictures would have to be written at {:.1}% of their \
                     own size, and below {:.0}% they stop being the same pictures. A larger disc, \
                     or less of the recording.",
                    f.share * 100.0,
                    smartcut_core::fit::FLOOR * 100.0
                );
            } else {
                tell!(
                    "        the pictures will be written at {:.1}% of their own size",
                    f.share * 100.0
                );
                fit_room = Some((
                    capacity,
                    "--fit prices a recording from what its index measured of it, and the \
                     pictures or what goes round them weighed more than that (where the \
                     pictures would not shrink as far as they were asked to, a note above says \
                     so)",
                ));
                // What is already on the disc is a measured size, and the
                // margin is kept back from the rest: priced, the run came to
                // the room usable on top of it.
                fit_priced = Some((had.saturating_add(f.usable), f.share));
                Some(f.share)
            }
        }
        None => video_share,
    };

    // What a disc cannot describe, refused before anything is cut or a slot
    // on the disc taken. The recording the output is shaped like: with
    // `--master N` that is one of the joined recordings, which are read
    // further down and asked there.
    if bdav.is_some() && master == 0 {
        disc_can_hold(&src, audio_codec, &drop_streams)?;
    }
    // A recording on a disc is `BDAV/STREAM/00001.m2ts`, and which number it
    // is depends on what is on the disc already. So the name is the disc's
    // to give, not `-o`'s.
    // The image goes beside the folder under the folder's name, and that can
    // be the very image the recording is being read out of. It would be
    // replaced by one of the new disc once the cut was done.
    // Asked before `--analyze` stops, which is how a run is checked before
    // it is made: these touch nothing, and after it the check said nothing
    // of a run that was going to be refused.
    if let (Some(at), Some(_)) = (&bdav, iso) {
        let image = image_beside(std::path::Path::new(at))?.to_string_lossy().into_owned();
        let reads = std::iter::once(src.input.file.clone()).chain(
            joined
                .iter()
                .filter_map(|j| smartcut_core::input::Input::parse(j).ok().map(|i| i.file)),
        );
        // And the name the image is written under until it is whole
        // (`udfw::write`), which is created over whatever has that name.
        let part = format!("{image}.part");
        for file in reads {
            if let Some(at) = [&image, &part]
                .into_iter()
                .find(|at| smartcut_core::input::same_file(&file, std::path::Path::new(at)))
            {
                bail!(
                    "{at} is the image being read; making the new disc's image there would \
                     replace it. Give --bdav another folder"
                );
            }
        }
    }
    // And a run that is to take the folder away writes its image beside it:
    // where an image is already there and the folder holds no disc to add
    // to, that image is of a disc this run would not hold -- or the same
    // list again -- and it would be replaced. Refused here, before the cut,
    // rather than after it by `udfw::write` (or not at all). See
    // `bdav::image_in_the_way`.
    // Asked after the check above: an image that is the recording being
    // read is told as that, and not as one to move away or delete.
    if let (Some(at), true) = (&bdav, iso_only) {
        let at = std::path::Path::new(at);
        if let Some(image) = smartcut_core::bdav::image_in_the_way(at) {
            bail!(
                "{} is already there, and {} holds no disc to add to: --iso-only would write a \
                 new disc's image over it. Move the image away to keep it (or delete it if it is \
                 no longer wanted), or give --bdav another folder",
                image.display(),
                at.display()
            );
        }
    }
    // And an image there that the run would not be let replace -- of another
    // disc, or of this one as it no longer is -- asked by the rule the image
    // writer asks it by (`udfw::refused`), before the cut rather than after
    // it: refused only once the image was due, a run had cut the whole
    // recording and written it onto the disc to be told its image could not
    // be made. After `--iso-only`'s own question, which says more about the
    // image in the way of a disc that is not there.
    if let (Some(at), Some(_)) = (&bdav, iso) {
        let at = std::path::Path::new(at);
        if let Some(why) = smartcut_core::udfw::refused(at, &image_beside(at)?) {
            bail!("{why}");
        }
    }
    // Names of sound files that libavformat writes with a muxer taking
    // pictures of a few kinds only: `.m4a` and `.m4b` (the iPod's MP4) H.264
    // and MPEG-4 Part 2 (`codec_ipod_tags`), `.ogg` and `.ogv` Theora and VP8
    // (`ogg_init`), `.ra` and `.rm` RealVideo. Other pictures were turned
    // away only once the output had been created, with a bare "Invalid
    // argument" or "Invalid data found", and a file already under the name
    // went with the run; H.264 into a `.ra` was written under RealVideo's
    // name, which no player decodes. `.mka` is a Matroska file and holds
    // them as they are. The pictures are the first recording's: a `--join`
    // is written in its shape, unless `--master` names another -- which is
    // asked once it is open (below). `master` counts from nought here: held
    // to `master <= 1`, `--master 2` was asked of the first recording's
    // pictures, refusing a cut the master's could be written as and letting
    // through one it could not, to fail with "Invalid argument" once `-o`
    // was gone.
    if !sound_only && stopping_at.is_none() && bdav.is_none() && master == 0 {
        if let Some(out) = output.as_deref() {
            container_takes(out, &src.video.codec)?;
        }
    }
    // And AAC of a kind ADTS has no form for, which is what a transport
    // stream and a bare `.aac` hold AAC in: the muxer turned it away once
    // the output had been created, with a bare "Invalid data found when
    // processing input". Of the first recording, as the pictures above; one
    // joined on can have the track written afresh.
    if stopping_at.is_none() && master == 0 && joined.is_empty() {
        let into = match (&bdav, output.as_deref()) {
            (Some(_), _) => Some("a disc's stream".to_string()),
            (None, Some(o)) if smartcut_core::carry::family(o) == "ts" || (sound_only && smartcut_core::carry::extension(o) == "aac") => {
                Some(format!("a .{}", smartcut_core::carry::extension(o)))
            }
            _ => None,
        };
        let afresh = |a: &smartcut_core::AudioInfo| {
            audio_mode == smartcut_core::AudioMode::Reencode
                || audio_channels.is_some_and(|c| c != a.channels)
                || audio_sample_rate.is_some_and(|r| r != a.sample_rate)
        };
        let copied = matches!(audio_codec, smartcut_core::AudioCodec::Source | smartcut_core::AudioCodec::Aac);
        if let Some(into) = into.filter(|_| copied) {
            let kept = src.audios.iter().filter(|a| !drop_streams.contains(&a.stream_index));
            // Of the sound alone, one track is written: the first kept.
            for a in kept.take(if sound_only { 1 } else { usize::MAX }).filter(|a| a.codec == "aac" && !afresh(a)) {
                if let Some(what) = not_for_adts(&src, a) {
                    bail!(
                        "{into} cannot carry the sound of stream {}: it is AAC {what}, and ADTS, \
                         which AAC goes in there, has no way to say so. A .mp4 or a .mkv holds it \
                         as it is, and --audio-mode reencode writes it as ordinary AAC",
                        a.stream_index
                    );
                }
            }
        }
    }
    // `--analyze` stops here, before the disc is touched. Reserving a slot on
    // one makes its directories and takes a number the next run counts past,
    // and asking what a cut would do is not asking for either.
    //
    // What the run refuses further on before it writes anything is refused
    // here too, where it can be asked without the joined recordings open:
    // `--analyze --drop-stream 9` and `--analyze -o <the recording>` ended
    // well, the run with the same line in an error.
    if analyze {
        if let (Some(out), Some(image)) = (&output, &crossing_image) {
            if smartcut_core::input::same_file(std::path::Path::new(image), std::path::Path::new(out)) {
                bail!("{out} is the --transition-image; writing there would destroy it");
            }
        }
        // The joined recordings' subpictures are read once they are open,
        // which `--analyze` does not do. And only where the run would go on
        // to write: with neither `-o` nor `--bdav` it stops at "nothing
        // written" before asking, and ends well.
        let writes = output.is_some() || bdav.is_some();
        // The recording the output is shaped like. One that is joined on is
        // opened for what its container says and not walked: which streams it
        // has and what they are coded as is all that is asked of it here.
        let led = match joined.get(master.wrapping_sub(1)) {
            Some(path) if writes => {
                let at = smartcut_core::netpath::resolve(path)?.to_string_lossy().into_owned();
                Some(smartcut_core::outline(&at)?.into_source())
            }
            _ => None,
        };
        let shaped_like = led.as_ref().unwrap_or(&src);
        if writes {
            if bdav.is_some() && master > 0 {
                disc_can_hold(shaped_like, audio_codec, &drop_streams)?;
            }
            drop_streams_named(shaped_like, &drop_streams)?;
        }
        if writes && joined.is_empty() {
            drop_subpictures_named(&src, &[], &drop_subpictures)?;
        }
        let reads = |at: &str| -> Result<()> {
            src.input.refuse_as_output(at)?;
            for j in &joined {
                let j = smartcut_core::netpath::resolve(j).unwrap_or_else(|_| j.into());
                if let Ok(i) = smartcut_core::input::Input::parse(&j.to_string_lossy()) {
                    i.refuse_as_output(at)?;
                }
            }
            Ok(())
        };
        if let Some(out) = output.as_deref().filter(|_| !sound_only) {
            if audio_es {
                reads(&std::path::Path::new(out).with_extension("aac").to_string_lossy())?;
            }
        }
        if let Some(out) = &output {
            // As the writer asks first (`cut::join`, `sound::write`): an
            // `-o http://...` ended `--analyze` well and the run in an error.
            smartcut_core::input::refuse_url_output(out)?;
            reads(out)?;
            // Nor into a folder that is not there, which the writer does not
            // make: `--analyze -o typo/x.ts` ended well and the run with the
            // same line in "No such file or directory".
            if let Some(dir) = std::path::Path::new(out).parent().filter(|d| !d.as_os_str().is_empty()) {
                if !dir.is_dir() {
                    bail!("{out}: there is no folder {}", dir.display());
                }
            }
            // And what the container has no room for, or would play at the
            // wrong times: `--analyze -o x.avi` of FLAC sound ended well.
            if !sound_only && bdav.is_none() {
                if master > 0 {
                    container_takes(out, &shaped_like.video.codec)?;
                }
                let written = Written {
                    codec: audio_codec,
                    mode: audio_mode,
                    bits: audio_bits,
                    channels: audio_channels,
                    sample_rate: audio_sample_rate,
                    joined: !joined.is_empty(),
                };
                refused_by_container(out, shaped_like, &drop_streams, &written)?;
            }
        }
        return Ok(());
    }
    // A disc's slot is taken before the cut, as an empty stream (see
    // `bdav::prepare`). A run that stops before the cut is written leaves it,
    // or half a recording, on the disc under a number nothing names.
    // And the folders `bdav::prepare` makes for it, where this run made them:
    // a failed first run into a new folder left `BDAV/STREAM` and the rest
    // behind, empty.
    let mut slot = Slot::default();
    let onto = match &bdav {
        Some(at) => {
            let at = std::path::PathBuf::from(at);
            slot.made = Slot::not_there(&at);
            let clip = smartcut_core::bdav::prepare(&at, 1)?.remove(0);
            let stream = smartcut_core::bdav::stream_of(&at, &clip);
            slot.streams = stream.parent().map(|p| p.to_path_buf());
            slot.stream = Some(stream.clone());
            tell!("\ndisc  : {} -- recording {clip}", at.display());
            output = Some(stream.to_string_lossy().into_owned());
            Some((at, clip))
        }
        None => None,
    };
    if output.is_none() {
        smartcut_core::say!("\n(no -o given; nothing written)");
        return Ok(());
    }
    let out = output.unwrap();
    // What was already under the name, for a run that fails once it has
    // started writing over it: see `written_over`. Not a disc's stream,
    // which is the slot this run reserved and `Slot` gives back.
    let was_there = onto.is_none().then(|| Was::of(std::path::Path::new(&out))).flatten();
    // The still laid over a crossing is read when the crossing is written,
    // long after the output file was created: named as `-o`, it was
    // truncated first and the user's image lost along with the transition.
    if let Some(image) = &crossing_image {
        if smartcut_core::input::same_file(std::path::Path::new(image), std::path::Path::new(&out)) {
            bail!("{out} is the --transition-image; writing there would destroy it");
        }
    }
    // A `.wav` of sound alone is linear PCM unless a codec was named (see
    // the `--sound-only` writer below), and the line that says what the
    // sound will be has to say so: it said "smart" over a whole-track
    // re-encode of a broadcast's AAC.
    let audio_codec = if sound_only
        && out.to_ascii_lowercase().ends_with(".wav")
        && audio_codec == smartcut_core::AudioCodec::Source
    {
        smartcut_core::AudioCodec::Lpcm
    } else {
        audio_codec
    };
    // The main track's codec, for what the engine makes of what was asked
    // of its samples (`cut.rs` `plan_audio`, where `recoded`, `lossless` and
    // `requantised` are decided): DTS and TrueHD are carried through whole
    // unless another codec is named, whatever is asked of them; a width
    // reaches only a codec that carries samples; and a track the container
    // has no box for -- a DVD's LPCM anywhere, a Blu-ray's anywhere but a
    // transport stream -- is written afresh as plain PCM whatever mode was
    // asked for. Each of those is decided by what the track is *written as*
    // (`carriage`), which is what `written_as` answers here: taken from what
    // was asked instead, a Blu-ray's LPCM cut into an .mkv printed "smart"
    // over a whole-track re-encode, and `--audio-codec lpcm` on it into a
    // .m2ts printed "reencode, as lpcm" over a smart-rendered cut.
    // The track the line is about: the main one, unless `--drop-stream`
    // takes it away -- and for a file of sound alone, the one track it
    // writes, which is the first kept (`sound::track_of`). Read off the main
    // track whatever was dropped, `--drop-stream 1 --audio-channels 1` on a
    // file of mono AAC beside 5.1 AC-3 printed "smart" over the AC-3 folded
    // to mono and re-encoded whole.
    let main_track = src
        .audio
        .as_ref()
        .filter(|m| !sound_only && !drop_streams.contains(&m.stream_index))
        .or_else(|| src.audios.iter().find(|a| !drop_streams.contains(&a.stream_index)));
    let main_codec = main_track.map_or("", |a| a.codec.as_str());
    let source_bits = main_track.map_or(16, |a| a.bits);
    // A sound-only file is planned as one that is not a transport stream
    // (`sound::write`), and a disc's stream is one.
    let to_ts_out = !sound_only && {
        let o = out.to_ascii_lowercase();
        [".ts", ".m2ts", ".mts", ".m2t"].iter().any(|e| o.ends_with(e))
    };
    // Float and 32 bit integer samples asked as LPCM of a file of sound
    // alone, with no width named, keep their own width (`plan_audio` in the
    // engine).
    let floats = sound_only
        && audio_codec == smartcut_core::AudioCodec::Lpcm
        && audio_bits.is_none()
        && matches!(main_codec, "pcm_f32le" | "pcm_f32be" | "pcm_s32le" | "pcm_s32be");
    let target = if floats {
        main_codec.to_string()
    } else {
        written_as(main_codec, to_ts_out, audio_bits.unwrap_or(source_bits), audio_codec)
    };
    // Whether what goes out is another codec than what came in, and whether
    // that is because one was named.
    let changes = !main_codec.is_empty()
        && written_as(main_codec, to_ts_out, source_bits, audio_codec) != main_codec;
    let named = changes && audio_codec != smartcut_core::AudioCodec::Source;
    let carried = matches!(main_codec, "dts" | "truehd" | "mlp") && !named;
    // What the audio will be, which is not always what was asked for: a
    // downmix has no copy path, and the engine says so and re-encodes.
    let asked = audio_channels
        .filter(|_| !carried)
        .filter(|&c| main_track.is_some_and(|a| a.channels != c));
    // A rate the recording does not have is the same story told about the
    // other axis of a sample, and so is a width.
    let resampled = audio_sample_rate
        .filter(|_| !carried)
        .filter(|&r| main_track.is_some_and(|a| a.sample_rate != r));
    let requantised = audio_bits
        .filter(|_| uncompressed(&target) && !carried)
        .filter(|&b| main_track.is_some() && source_bits != b);
    // As is writing another codec: there is no copying a frame into one it
    // is not already in. And a lossless track asked to be re-encoded is
    // copied (`plan_audio`: "the one mode a lossless track cannot be given").
    let recoded = changes;
    // And FLAC written alone into a `.flac` or an Ogg file, which the writer
    // of sound alone re-encodes whatever mode was asked (`sound::write`: the
    // file opens on a STREAMINFO that copied frames would contradict). This
    // line said "smart" over that whole-track re-encode.
    let flac_afresh = sound_only
        && target == "flac"
        && matches!(smartcut_core::carry::extension(&out).as_str(), "flac" | "ogg" | "oga");
    // And WavPack or TTA in frames too long to cut between, which the cut
    // writes afresh into a .mkv (`long_frames` in `cut.rs`).
    let long_afresh = !sound_only
        && audio_mode == smartcut_core::AudioMode::Smart
        && smartcut_core::carry::family(&out) == "mkv"
        && matches!(target.as_str(), "wavpack" | "tta")
        && main_track.is_some_and(|a| in_long_frames(&src, a));
    let reencoded = asked.is_some()
        || resampled.is_some()
        || requantised.is_some()
        || recoded
        || flac_afresh
        || long_afresh
        || (audio_mode == smartcut_core::AudioMode::Reencode && !carried);
    // Whose encoder writes the partial GOPs. Worth saying for the one codec
    // libavcodec cannot encode, because the answer is "this program's own"
    // and because the step it writes at is the one setting that changes what
    // comes out of it.
    if matches!(src.video.codec.as_str(), "vc1" | "wmv3") {
        tell!(
            "\nvideo :  partial GOPs written as VC-1 intra pictures at quantizer {} \
             (this program's own encoder; libavcodec has none)",
            vc1_quant.unwrap_or(smartcut_core::cut::VC1_DEFAULT_QUANT),
        );
    }
    tell!(
        "\nrender:  audio {}{}{}{}{}{}",
        if reencoded {
            "reencode"
        } else if carried && audio_mode == smartcut_core::AudioMode::Reencode {
            smartcut_core::AudioMode::Copy.as_str()
        } else {
            audio_mode.as_str()
        },
        if named {
            format!(", as {}", audio_codec.as_str())
        } else if recoded {
            format!(", as {target}")
        } else {
            String::new()
        },
        asked.map_or(String::new(), |c| format!(", downmixed to {c}ch")),
        resampled.map_or(String::new(), |r| format!(", at {r} Hz")),
        requantised.map_or(String::new(), |b| format!(", {b} bit")),
        audio_bit_rate.map_or(String::new(), |b| format!(", {} kbit/s", b / 1000)),
    );
    // What is going out beside the pictures, and what is not.
    // By the name as the muxer reads it: an output called just `.ts` is a
    // transport stream to libavformat and has no extension to `Path`, and
    // this line said it carried no captions while the cut carried them.
    let to_ts = smartcut_core::carry::family(&out) == "ts";
    let kept_audio = src
        .audios
        .iter()
        .filter(|a| !drop_streams.contains(&a.stream_index))
        .count();
    let kept_caps = if to_ts {
        src.captions
            .iter()
            .filter(|c| !drop_streams.contains(&c.stream_index))
            // A crawl does not go onto a disc (`cut`).
            .filter(|c| onto.is_none() || c.kind != smartcut_core::TextKind::Superimpose)
            .count()
    } else {
        0
    };
    // A disc's own subtitles are kept where a transport stream is being
    // written, which can carry them, and wherever the pair beside the cut was
    // asked for, which anything can be written next to.
    let beside = subtitles != smartcut_core::cut::Subtitles::Pgs;
    let kept_graphics = if to_ts || beside {
        src.graphics
            .iter()
            .filter(|g| !drop_streams.contains(&g.stream_index))
            .count()
    } else {
        0
    };
    // Said only where there are any: a broadcast recording would otherwise
    // carry a line about a kind of subtitle no broadcast sends.
    let graphics = if src.graphics.is_empty() {
        String::new()
    } else {
        format!(
            ", {kept_graphics} of {} subtitle stream(s){}",
            src.graphics.len(),
            match subtitles {
                smartcut_core::cut::Subtitles::Beside => " beside the cut, as a pair",
                smartcut_core::cut::Subtitles::Sup => " beside the cut, as a .sup",
                smartcut_core::cut::Subtitles::Pgs => "",
            },
        )
    };
    // A DVD's subtitles are counted apart from the rest: they are kept, and
    // they are kept somewhere else. See `smartcut_core::vobsub`.
    let subpictures = if src.subpictures.is_empty() {
        String::new()
    } else {
        let kept = src
            .subpictures
            .iter()
            .filter(|s| !drop_subpictures.contains(&s.id))
            .count();
        let where_to = match (subtitles, to_ts) {
            (smartcut_core::cut::Subtitles::Pgs, true) => "converted into the cut",
            (smartcut_core::cut::Subtitles::Sup, _) => "converted, into a .sup beside the cut",
            _ => "beside the cut",
        };
        format!(
            ", {kept} of {} subtitle stream(s) {where_to}",
            src.subpictures.len()
        )
    };
    // Said out loud only where it is actually going in: asked for on a
    // recording that carries none, or in a shape that cannot hold one, the
    // engine says so itself rather than this promising it here.
    // Only off a transport stream: the carousel goes in with the broadcast's
    // own tables, and a DVD's navigation packets are "data" too.
    //
    // And only where the recording the output is shaped like is a transport
    // stream, as `data_travels` has it: its tables are what a carousel goes
    // in with. Each recording of a join carries its own, so this line, which
    // counts the first recording's streams, says the first one's.
    let data = if data_broadcast != Some(false)
        && master_on_a_ts
        && src.on_a_ts
        && smartcut_core::can_carry_data_broadcast(&out, tables)
        && src.dropped.iter().any(|d| d.what == "data")
        && src_data_agrees
    {
        ", the data broadcast"
    } else {
        ""
    };
    // A file of sound alone is one track and nothing else (`sound::write`):
    // none of the lines below reaches it. Said with them, a `--sound-only -o
    // x.ts` promised its captions and the broadcast's own tables, and a
    // recording of two tracks "2 of 2 sound track(s)" over a note that only
    // the first is written.
    if sound_only {
        tell!(
            "         {} of {} sound track(s), and nothing else",
            kept_audio.min(1),
            src.audios.len()
        );
    } else {
        tell!(
            "         {kept_audio} of {} sound track(s), {kept_caps} of {} caption \
             stream(s){graphics}{subpictures}{data}{}",
            src.audios.len(),
            src.captions.len(),
            // A recording that is not a transport stream has no tables of its
            // own to keep or to pare down: the muxer writes them whatever was asked.
            match (to_ts, smartcut_core::tables_for(&out, tables)) {
                (true, _) if !src.on_a_ts => ", tables left to the muxer",
                (true, smartcut_core::si::Tables::Partial) => ", written as a partial transport stream",
                (true, smartcut_core::si::Tables::Broadcast) => ", the broadcast's own tables",
                (true, smartcut_core::si::Tables::Muxer) => ", tables left to the muxer",
                (false, _) => "",
            },
        );
    }
    // The recordings written after this one, each taken whole. What --keep
    // and --cut name is a range of the first; a command line that gave every
    // file its own ranges would be a project file with a worse syntax, and
    // the window is where a list with cuts in it belongs.
    let mut joined_src: Vec<smartcut_core::Source> = Vec::new();
    for path in &joined {
        let at = smartcut_core::netpath::resolve(path)?
            .to_string_lossy()
            .into_owned();
        // Chosen for this recording, as the first one's was: a disc map for
        // a clip on a disc, the container's table for anything else.
        let own: Box<dyn index::IndexSource> = match index_kind.as_str() {
            "auto" if smartcut_core::disc::clip_on_a_disc(&at).is_some() => {
                Box::new(index::DiscIndex)
            }
            "auto" | "container" => Box::new(index::ContainerIndex),
            "scan" => Box::new(index::PacketScan),
            _ => Box::new(index::DiscIndex),
        };
        let on_a_disc = smartcut_core::disc::clip_on_a_disc(&at).is_some();
        let mut also = match smartcut_core::scan_with(&at, own.as_ref()) {
            Ok(s) => s,
            // `disc`, `container` and `scan` ask one table and stop, for a
            // joined recording as for the first one: the run does not go on
            // planned on a table that was not asked for.
            Err(e) if index_kind != "auto" => {
                return Err(e.context(format!(
                    "--index {index_kind} cannot read the joined recording {path}"
                )));
            }
            // The container's table was the first choice and has answered
            // already; the walk is what is left.
            Err(_) if !on_a_disc => smartcut_core::scan_with(&at, &index::PacketScan)?,
            Err(_) => smartcut_core::scan_with(&at, &index::ContainerIndex)
                .or_else(|_| smartcut_core::scan_with(&at, &index::PacketScan))?,
        };
        // As the first recording's walk says it (above): one that stopped at
        // read errors is planned on the entry points of what was read, and
        // for a recording joined on nothing said so.
        if !also.read_whole {
            smartcut_core::say!(
                "note: {} was not read to its end, so only what was read is indexed",
                also.path
            );
        }
        let whole = vec![(0.0, also.duration)];
        if !also.leading_known {
            index::refine_leading(
                &also.input.url.clone(),
                &also.video.clone(),
                also.start_time,
                also.byte_seekable,
                &mut also.points,
                &whole,
                &also.joins.clone(),
            )?;
        }
        tell!(
            "join  : {}  {} {}x{} {:.3}fps  dur={:.3}s",
            also.path,
            also.video.codec,
            also.video.width,
            also.video.height,
            also.video.frame_rate,
            also.duration,
        );
        // And what this one cannot carry, under its own `join` line as the
        // first recording's is said under its own: a joined .mkv's SubRip
        // went without a word. Each recording's in full, a repeat of the
        // first's included -- left out as said already, a reel dropping the
        // same kind of stream at the same number read as the first's alone.
        // A transport stream's data as the first recording's is: listed as
        // a carousel where it travels, which is wherever the recording the
        // output is shaped like is a transport stream (see `data_travels`):
        // each recording's own carousel goes in over its own stretch.
        // Where it is not the master, only what the cut carries of it
        // (`cut::DataComponents::join`).
        let own_data = data_shape && also.on_a_ts && master_on_a_ts;
        let carried: Option<Vec<u16>> = (own_data && joined_src.len() + 1 != master)
            .then(|| data_carried(&mut data_known, &also));
        let travels = |d: &smartcut_core::DroppedStream| {
            own_data
                && d.what == "data"
                && carried
                    .as_ref()
                    .is_none_or(|c| u16::try_from(d.pid).is_ok_and(|p| c.contains(&p)))
        };
        for d in also.dropped.iter().filter(|d| travels(d)) {
            tell!(
                "data   : carousel   [{}]",
                smartcut_core::track_name(also.on_a_ts, d.pid, d.stream_index)
            );
        }
        for d in also.dropped.iter().filter(|d| !travels(d)) {
            tell!(
                "        not carried: {} on {}",
                d.describe(),
                smartcut_core::track_name(also.on_a_ts, d.pid, d.stream_index)
            );
        }
        // And where its pictures are the larger of two tracks that do not
        // run its length, as the first recording's ranges are said above:
        // it is cut to them all the same, taken whole, and a screen share
        // joining a webcam's recording late lost the head of it without a
        // word. Under its own `join` line, which names it.
        if !sound_only && also.video.among_sizes {
            for line in past_the_pictures(&also, &[(0.0, also.duration)], heard) {
                smartcut_core::say!("{line}");
            }
        }
        if sound_only {
            // The track in the place of the one the master gives, as
            // `sound::track_for` pairs them -- where the master is open yet.
            let place = match master {
                0 => Some(written_place(&src, &drop_streams)),
                n if n == joined_src.len() + 1 => Some(written_place(&also, &drop_streams)),
                n => joined_src.get(n - 1).map(|m| written_place(m, &drop_streams)),
            };
            if let Some(line) = sound_ahead(&also, (0.0, also.duration), place) {
                smartcut_core::say!("{line}");
            }
        }
        joined_src.push(also);
    }
    // The recording the output is shaped like, whose stream numbers are the
    // ones `--drop-stream` names: the engine reads them as the master's
    // (`cut::cut_into`, `sound::track_of`). Checked against the first
    // recording instead, `--master 2` refused a track only the second has,
    // and took one only the first has and dropped nothing.
    let shaped_like = match master {
        0 => &src,
        n => joined_src.get(n - 1).unwrap_or(&src),
    };
    if bdav.is_some() && master > 0 {
        disc_can_hold(shaped_like, audio_codec, &drop_streams)?;
    }
    drop_streams_named(shaped_like, &drop_streams)?;
    drop_subpictures_named(&src, &joined_src, &drop_subpictures)?;
    // The pictures a `--master N` writes the join in, as the first
    // recording's were asked above.
    if !sound_only && onto.is_none() && master > 0 {
        container_takes(&out, &shaped_like.video.codec)?;
    }
    // The sound and no pictures. Taken here, once every recording of the run
    // is open: what the sound writer wants is the ranges and the joins, both
    // of which are in hand, and nothing the planner works out.
    if sound_only {
        // A .wav is linear PCM, and the usage says so. Left to the recording,
        // a broadcast's AAC would be copied into a RIFF header few players
        // open.
        let audio_codec = if out.to_ascii_lowercase().ends_with(".wav")
            && audio_codec == smartcut_core::AudioCodec::Source
        {
            smartcut_core::AudioCodec::Lpcm
        } else {
            audio_codec
        };
        let between = smartcut_core::transition::Transition {
            kind: crossing,
            seconds: crossing_secs,
            easing,
            overlay: crossing_image.clone(),
            fade_out: join_fade_out,
            fade_in: join_fade_in,
        };
        let mut pieces = vec![smartcut_core::sound::Piece {
            src: &src,
            ranges: &ranges,
            after: between.clone(),
        }];
        let whole: Vec<Vec<(f64, f64)>> = joined_src
            .iter()
            .map(|s| vec![(0.0, s.duration)])
            .collect();
        for (s, r) in joined_src.iter().zip(&whole) {
            pieces.push(smartcut_core::sound::Piece {
                src: s,
                ranges: r,
                after: between.clone(),
            });
        }
        if let Some(last) = pieces.last_mut() {
            last.after = Default::default();
        }
        // Where the track written sits among the master's, for `--verify`,
        // as the cut with pictures tells it (`sound_places`, below). Only
        // where `--drop-stream` took the tracks ahead of it: a recording
        // joined on with fewer tracks has none in that place, and held to its
        // first one the sound was called OFF. And of one recording with more
        // tracks than the one written, first or not: paired by length, sound
        // missing at the head passed for another track's late start.
        let place = written_place(shaped_like, &drop_streams);
        let several = joined_src.is_empty() && src.audios.len() > 1;
        let sound_place = (place > 0 || several).then_some([place]);
        let written = smartcut_core::sound::write(
            &pieces,
            master,
            &out,
            &CutOptions {
                audio_mode,
                audio_codec,
                aac,
                audio_channels,
                audio_bit_rate,
                audio_sample_rate,
                audio_bits,
                drop_streams,
                audio_fade,
                ..Default::default()
            },
        );
        if written.is_err() {
            written_over(&out, was_there.as_ref());
        }
        written?;
        tell!("wrote {out} (sound only)");
        if verify {
            // What follows each piece, as the writer was given it: a crossing
            // that overlaps two pieces' sound makes the file that much shorter.
            let after: Vec<_> = pieces.iter().map(|p| p.after.clone()).collect();
            let mut pieces = vec![smartcut_core::verify::Piece { src: &src, ranges: &ranges, plans: &[] }];
            for (s, r) in joined_src.iter().zip(&whole) {
                pieces.push(smartcut_core::verify::Piece { src: s, ranges: r, plans: &[] });
            }
            let places = sound_place.as_ref().map(|p| p.as_slice());
            check_output_placed(&out, &pieces, &after, places, smartcut_core::verify::Compare::Nothing)?;
        }
        return Ok(());
    }
    // The AAC beside the cut takes the cut's name with `.aac` on it, and that
    // name can be a recording being read: a transport stream saved as
    // `x.aac` and cut to `x.ts` had its sidecar written over it once the cut
    // was done. Asked before anything is written, as the cut asks of `-o`.
    if audio_es {
        let beside = std::path::Path::new(&out).with_extension("aac");
        for s in std::iter::once(&src).chain(&joined_src) {
            s.input.refuse_as_output(&beside.to_string_lossy())?;
        }
    }
    // And the log, against what the cut writes beside itself now that the
    // recordings say whether there are subtitles to write there.
    if let Some(log) = log_file.as_deref() {
        let subs = std::iter::once(&src).chain(&joined_src).any(|s| subtitled_beside(s, &out));
        if let Some(side) = beside_the_cut(&out, log, audio_es, subs) {
            log_refused(Some(log), log_was, &log_dirs);
            bail!("--log {} is {side}: name another file for the log", log.display());
        }
    }
    // Only where the container has a place for one; said rather than
    // dropped without a word, as the other options this output cannot use.
    let poster = match poster_at {
        Some(t) => {
            let ext = smartcut_core::carry::extension(&out);
            // Not .mov: libavformat's QuickTime muxer drops a cover
            // picture without a word, and the file came out as without one.
            if matches!(ext.as_str(), "mp4" | "m4v" | "mkv") {
                // As a `--cut` past the end: said, and the last picture taken.
                if t > src.duration {
                    smartcut_core::say!(
                        "note: --poster {} is past the end of the recording ({}): the last \
                         picture is taken",
                        fmt_hms(t),
                        fmt_hms(src.duration)
                    );
                }
                let at = t.min(src.duration).max(0.0);
                Some(smartcut_core::poster_at(&src, at).context("cannot take the cover picture")?)
            } else {
                let what = if ext.is_empty() { "this output".to_string() } else { format!("a .{ext}") };
                smartcut_core::say!("note: --poster is ignored: {what} has no place for a cover picture");
                None
            }
        }
        None => None,
    };
    let mut joined_plans: Vec<Vec<smartcut_core::RangePlan>> = joined_src
        .iter()
        .map(|s| plan_on(s, &[(0.0, s.duration)], &opts))
        .collect();
    // As the cut opens each of them (see `smartcut_core::cut::open_the_reel`),
    // so that `--verify` holds the same pictures to coming back as copies.
    for (s, p) in joined_src.iter().zip(&mut joined_plans) {
        smartcut_core::cut::open_the_reel(s, p, &opts, true);
    }
    // On every reel but the last: a transition belongs to the clip that
    // gives way, and the last one gives way to nothing. The window is where
    // a fade at the end of the file is asked for.
    let between = smartcut_core::transition::Transition {
        kind: crossing,
        seconds: crossing_secs,
        easing,
        overlay: crossing_image,
        fade_out: join_fade_out,
        fade_in: join_fade_in,
    };
    let mut afters = vec![between.clone(); joined_src.len() + 1];
    if let Some(last) = afters.last_mut() {
        *last = Default::default();
    }
    // And the entry points a transition plans around. A crossing writes the
    // last seconds of the clip before it and the first of the clip after it
    // afresh, and the rest of each of those ranges is planned again to end
    // or begin where the crossing does -- seconds inside the range, where
    // nothing above measured the points: it measured only around the ends
    // asked for. Where those instants are is the engine's answer
    // (`cut::transition_bounds`, the one `cut::ranges_with_transitions`
    // plans on), taken from the plans the reels are handed below.
    if between.happens() && !joined_src.is_empty() {
        let all_plans: Vec<&[smartcut_core::RangePlan]> = std::iter::once(plans.as_slice())
            .chain(joined_plans.iter().map(Vec::as_slice))
            .collect();
        let bounds = smartcut_core::cut::transition_bounds(&all_plans, &afters);
        for (s, at) in std::iter::once(&mut src).chain(joined_src.iter_mut()).zip(&bounds) {
            if !s.leading_known && !at.is_empty() {
                let at: Vec<(f64, f64)> = at.iter().map(|&t| (t, t)).collect();
                index::refine_leading(
                    &s.input.url.clone(),
                    &s.video.clone(),
                    s.start_time,
                    s.byte_seekable,
                    &mut s.points,
                    &at,
                    &s.joins.clone(),
                )?;
            }
        }
    }
    // The master again, as above, now that its points may have been measured.
    let shaped_like = match master {
        0 => &src,
        n => joined_src.get(n - 1).unwrap_or(&src),
    };
    let reels: Vec<smartcut_core::cut::Reel> = std::iter::once((&src, &plans))
        .chain(joined_src.iter().zip(&joined_plans))
        .zip(&afters)
        .map(|((src, plans), after)| smartcut_core::cut::Reel {
            src,
            plans,
            after: after.clone(),
        })
        .collect();
    if between.happens() && reels.len() > 1 {
        tell!(
            "        {} between the clips, {:.2}s",
            between.kind.as_str(),
            between.seconds,
        );
    }
    // The sound the AAC sidecar is written from: the first track the cut
    // keeps, which is the one `write_audio_es` takes out of the cut (and the
    // one the editor plays) -- of the recording the output is shaped like.
    // Asked of the main track instead, `--drop-stream` taking that track
    // away -- or every track -- or an AC-3 track kept before it left the
    // sidecar to be written from a track the ADTS muxer cannot take, which
    // failed once the cut had been written.
    let first_kept_sound: Option<String> = shaped_like
        .audios
        .iter()
        .find(|a| !drop_streams.contains(&a.stream_index))
        .map(|a| a.codec.clone());
    // Where each sound track a join writes sits among the master's, for
    // `--verify`: the engine pairs every other recording's tracks with the
    // master's by that place (`cut::Threads`), so with the master's first
    // track dropped the output's first is its second, and a recording with
    // one track has nothing there. Counted in the output's order, the check
    // held that recording's one track against it and called the sound off.
    // A single recording needs it only where `--drop-stream` took a track
    // away, and not where the cut may still leave out a track the ranges do
    // not hear (`cut.rs` `heard_in`: one transport stream, more than one
    // track kept), which this list would not know of. Without it, a .mp4
    // whose first track was dropped had its one output track paired by
    // length rather than by place.
    let kept_sounds = shaped_like.audios.iter().filter(|a| !drop_streams.contains(&a.stream_index)).count();
    let placed_alone = kept_sounds < shaped_like.audios.len() && !(src.on_a_ts && kept_sounds > 1);
    let sound_places: Option<Vec<usize>> = (reels.len() > 1 || placed_alone).then(|| {
        shaped_like
            .audios
            .iter()
            .enumerate()
            .filter(|(_, a)| !drop_streams.contains(&a.stream_index))
            .map(|(p, _)| p)
            .collect()
    });
    if reels.len() > 1 {
        tell!(
            "        {} recording(s) into one file, shaped like {}",
            reels.len(),
            reels[master.min(reels.len() - 1)].src.path,
        );
    }
    // A chapter point where each kept range begins, and on every chapter the
    // disc it came off set that is still in what is kept: a disc's playlist
    // carries them, and so does an MP4 or a Matroska file. Worked out before
    // the cut because the second kind is written into the file's header.
    let was = off_a_disc.as_ref();
    // The chapters the recording came with, on the stream's own clock: the
    // disc's index for a recording off a disc, and otherwise the container's
    // own list -- an MP4 or a Matroska file cut again keeps the chapters it
    // had, where they are still in what is kept.
    //
    // A disc's mark on the end of a stretch its playlist leaves out goes with
    // that end where it was carried on over a dropout, from a frame ahead of
    // it: left behind, the range had no chapter (`markOverHole` in `app.js`).
    let ahead = src.video.frame_duration();
    let carried_on = |m: f64| {
        let s = m - src.start_time;
        moved_on.iter().find(|&&(from, to)| s >= from - ahead && s < to).map_or(m, |c| c.1 + src.start_time)
    };
    let came_with: Vec<f64> = match was {
        Some(e) => e.marks.iter().map(|m| carried_on(e.start + m)).collect(),
        None => src.chapters.clone(),
    };
    // Where each kept range begins is where the cuts are: the one place a
    // viewer would want to skip to.
    let mut at_out = 0.0;
    // On the pictures rather than the times asked for: see `shown_at`.
    let on_picture = |t: f64| shown_at(&src, t);
    // A recording of another shape than the master's is written afresh on
    // the master's frames: see `kept_length`. Asked of each recording once:
    // it is asked for every range and every chapter, and the records are read
    // off the two files opened anew.
    let answers = std::cell::RefCell::new(Vec::<(*const smartcut_core::Source, bool)>::new());
    let afresh = |s: &smartcut_core::Source| {
        if reels.len() < 2 {
            return None;
        }
        let known = answers.borrow().iter().find(|(one, _)| std::ptr::eq(*one, s)).map(|(_, a)| *a);
        let written = known.unwrap_or_else(|| {
            let a = smartcut_core::conform::fit(shaped_like, s).video
                || smartcut_core::record_unlike(shaped_like, s).is_some();
            answers.borrow_mut().push((std::ptr::from_ref(s), a));
            a
        });
        // Into a master whose pictures come finer than their average, a
        // recording's go at their own instants (`cut_conform::own_instants`)
        // and take the time they took: counted in the master's average
        // frames, a chapter was up to half of one off its picture.
        written.then(|| match shaped_like.video.off_the_average() {
            true => 1e-6,
            false => shaped_like.video.frame_duration(),
        })
    };
    let mut marks = Vec::new();
    let mut chapters = Vec::new();
    // The range asked for that the last chapter of a cut was put down for.
    let mut marked: Option<Option<usize>> = None;
    for plan in &plans {
        // One where each range asked for begins, and not where the planner
        // split one at a seam the recorder left (`plan_on`): nobody cut
        // there, and the editor puts no chapter there either. Told by which
        // range asked for the plan lies in, not by how near the seam is to
        // the range's ends: `at_the_seams` splits at every seam inside a
        // range however near either end, and a range that begins on a seam
        // is moved on to the first entry point past it (`past_the_seam`),
        // half a second or more on a recorder's stream, and is still where a
        // cut is. Held to a margin of 0.1 s, a seam just inside a range's
        // end put a chapter a few pictures before the cut, or one a moment
        // before the end of the file.
        //
        // The first piece of a range that has a picture in it: a piece in
        // front of a seam can be shorter than one (it is not written), and
        // the chapter goes on the piece after it rather than nowhere.
        // A frame's grace in front: a plan opens on the picture it found,
        // up to half a frame either side of the instant asked for.
        let frame = src.video.frame_duration();
        let asked = ranges
            .iter()
            .position(|&(a, b)| plan.t_in >= a - frame && plan.t_in < b);
        //
        // Nor where the cut in front of the range is one the disc's playlist
        // made (`unplayed_in`): the recorder stepped over that moment, and
        // nobody cut there either. The disc's own marks say where its
        // chapters are, and a title kept as its playlist plays it has those
        // and no more -- the window's rule as well (`chaptersFor`). Where
        // the disc has a mark on the range's start (within a frame: the
        // recorder sets one on an item's IN, and the start is on a picture),
        // that chapter is the range's start, and wins over a mark of the
        // range before half a second away as a range start does.
        if !plan.segments.is_empty() && marked != Some(asked) {
            let marked_there = |i: usize| {
                came_with
                    .iter()
                    .map(|m| m - src.start_time)
                    .any(|s| s >= ranges[i].0 - frame && s < ranges[i].0 + frame)
            };
            let playlists = cut_by_the_playlist && marked.is_some();
            if !playlists || asked.is_some_and(marked_there) {
                marks.push(at_out);
            }
            marked = Some(asked);
        }
        // And the chapters it came with, where they are still in what is
        // kept. A disc read and written straight back used to
        // come out with one chapter where it had gone in with a dozen.
        // Off the stream's clock the way the editor takes them off it
        // (`applyDiscChapters`), a mark just ahead of the first picture
        // moved onto it.
        let first = plans.first().map_or(0.0, |p| p.t_in);
        for m in &came_with {
            let s = m - src.start_time;
            let s = if s < first && s >= first - 0.5 { first } else { s };
            if s >= plan.t_in && s < plan.t_out {
                // Written afresh on the master's frames, the picture a mark
                // is on is the master frame that is showing at it, counted as
                // `kept_length` counts the range; on its own pictures it was
                // up to a frame off.
                let into = match afresh(&src) {
                    Some(step) => kept_length(
                        &src,
                        &smartcut_core::RangePlan { t_out: off_the_rounding(&src, s), ..plan.clone() },
                        Some(step),
                    ),
                    None => (on_picture(off_the_rounding(&src, s)) - on_picture(plan.t_in)).max(0.0),
                };
                chapters.push(at_out + into);
            }
        }
        at_out += kept_length(&src, plan, afresh(&src));
    }
    // And one where each recording of a `--join` begins, which is a cut
    // as much as any range boundary is. Left out, everything after the
    // first recording was one long chapter. A crossing that has both
    // clips up at once takes its length out of the join, held to half
    // of the shorter range beside it the way the cut holds it.
    // A range the planner found no picture in -- the sliver a `--cut` a
    // moment short of the end leaves -- has none to give (`cut.rs`, `room`
    // in `ranges_with_transitions`): the crossing is not made, and taken out
    // here it put the next recording's chapter on the last picture before it.
    let half = |p: Option<&smartcut_core::RangePlan>| {
        p.filter(|p| !p.segments.is_empty())
            .map_or(0.0, |p| ((p.t_out - p.t_in) / 2.0).max(0.0))
    };
    let mut before = plans.last();
    // Where the first recording's own pictures end: the end of the
    // output, or where it gives way to the second. The chapters it came
    // with are all the first recording's, and one in the stretch a crossing
    // overlaps is past that point -- a dissolve took the last second of
    // the first range, and a chapter in that second came out a second
    // into the recording after it. Nor is a chapter a moment before the
    // end one: a range's plan runs to a picture past what was asked, and
    // a mark the disc set just after it was a chapter of nothing.
    let mut gives_way = at_out;
    let mut first_join = true;
    // And the chapters each joined recording came with, as the first one's
    // are taken above and the window takes every clip's (`joinedChapters`):
    // its own container's list, moved along by everything written before
    // it. Left out, a joined .mkv's chapters were all gone from the file.
    // Each beside where that recording gives way, which is known only once
    // the crossing after it is: see `gives_way`.
    let mut joined_chapters: Vec<(f64, usize)> = Vec::new();
    let mut joined_ends: Vec<f64> = Vec::new();
    for (k, (s, plans)) in joined_src.iter().zip(&joined_plans).enumerate() {
        if between.kind.overlaps() {
            let overlap = between.takes().0.min(half(before)).min(half(plans.first()));
            at_out = (at_out - overlap).max(0.0);
        }
        if std::mem::take(&mut first_join) {
            gives_way = at_out;
        } else if let Some(end) = joined_ends.last_mut() {
            // The recording before gives way where this one begins.
            *end = at_out;
        }
        before = plans.last();
        // One where the recording begins, and none where the planner split
        // its one whole range at a seam the recorder left: nobody cut there,
        // as the first recording's loop above says, and a recorder's clip
        // joined on came out with a chapter at every stop and start.
        if !plans.is_empty() {
            marks.push(at_out);
        }
        let first = plans.first().map_or(0.0, |p| p.t_in);
        for plan in plans {
            for m in &s.chapters {
                let t = m - s.start_time;
                let t = if t < first && t >= first - 0.5 { first } else { t };
                if t >= plan.t_in && t < plan.t_out {
                    let into = match afresh(s) {
                        Some(step) => kept_length(
                            s,
                            &smartcut_core::RangePlan { t_out: off_the_rounding(s, t), ..plan.clone() },
                            Some(step),
                        ),
                        None => (shown_at(s, off_the_rounding(s, t)) - shown_at(s, plan.t_in)).max(0.0),
                    };
                    joined_chapters.push((at_out + into, k));
                }
            }
            at_out += kept_length(s, plan, afresh(s));
        }
        joined_ends.push(at_out);
    }
    // A chapter on a range boundary is one chapter, not two -- and the
    // one kept is the boundary. A disc's mark a moment ahead of where a
    // range begins is the tail of the range before; kept in place of the
    // boundary, the chapter opened on what was cut up to.
    marks.sort_by(f64::total_cmp);
    marks.dedup_by(|b, a| *b - *a <= 0.5);
    let joined_chapters = joined_chapters.into_iter().map(|(c, k)| (c, joined_ends[k]));
    for (c, gives_way) in chapters.into_iter().map(|c| (c, gives_way)).chain(joined_chapters) {
        if c > gives_way - 0.5 {
            continue;
        }
        if !marks.iter().any(|m| (m - c).abs() <= 0.5) {
            marks.push(c);
        }
    }
    marks.sort_by(f64::total_cmp);
    // The plans the cut was written by in the end, where they are not the
    // ones above: see `CutOptions::replanned`.
    let replanned = std::sync::Arc::new(std::sync::OnceLock::new());
    let written = smartcut_core::cut::join(
        &reels,
        master,
        &out,
        &CutOptions {
            audio_mode,
            audio_codec,
            aac,
            audio_channels,
            audio_bit_rate,
            audio_sample_rate,
            audio_bits,
            drop_streams,
            drop_subpictures,
            subtitles,
            tables,
            data_broadcast,
            vc1_quant,
            video_share,
            audio_fade,
            poster,
            chapters: if chapters_wanted { marks.clone() } else { Vec::new() },
            plan: opts.clone(),
            replanned: Some(replanned.clone()),
            // The disc's stream is stamped by `bdav::write` below; any other
            // `.m2ts`, wherever it was named, has its arrival times written
            // by the cut.
            disc_clip: onto.is_some(),
            ..Default::default()
        },
    );
    if written.is_err() {
        written_over(&out, was_there.as_ref());
    }
    written?;
    // The stream is the run's now; the folders it made stay the run's to
    // take away until the disc's index is written (see `Slot::indexed`).
    slot.keep();
    // Read back once the output is whole, which for a disc is once its index
    // is written: a check that stopped the run before that left the
    // recording on the disc under a number no index named, and every later
    // `--iso-only` into that disc refused to take the folder away.
    let check_cut = || -> Result<()> {
        if !verify {
            return Ok(());
        }
        let whole: Vec<Vec<(f64, f64)>> =
            joined_src.iter().map(|s| vec![(0.0, s.duration)]).collect();
        // Held to the plans the file was written by: an AV1 cut into MP4
        // that had to be written again re-encoded copies nothing, and held
        // to the copies planned above it was called a mismatch.
        let (plans, joined_plans): (&[smartcut_core::RangePlan], &[Vec<smartcut_core::RangePlan>]) =
            match replanned.get() {
                Some(again) if again.len() == joined_plans.len() + 1 => (&again[0], &again[1..]),
                _ => (&plans, &joined_plans),
            };
        // A recording made over into the master's shape is copied nowhere,
        // whatever its plan says, and is read to the length it states and no
        // further. Held to a copy that takes what lies past it as well -- the
        // last picture of a file cut by `ffmpeg -t -c copy` -- a right join
        // was said to have its sound a tenth of a second late. As the window
        // has it (`verify_output`).
        let mut held: Vec<Vec<smartcut_core::RangePlan>> = Vec::new();
        if !joined_src.is_empty() {
            held.push(plans.to_vec());
            held.extend(joined_plans.iter().cloned());
            let sources: Vec<&smartcut_core::Source> = std::iter::once(&src).chain(&joined_src).collect();
            for (n, plan) in held.iter_mut().enumerate() {
                if n != master && smartcut_core::conform::fit(sources[master], sources[n]).video {
                    made_over(plan, sources[n].duration);
                }
            }
        }
        let (plans, joined_plans) = match held.split_first() {
            Some((first, rest)) => (&first[..], rest),
            None => (plans, joined_plans),
        };
        let mut pieces = vec![smartcut_core::verify::Piece { src: &src, ranges: &ranges, plans }];
        for ((s, r), p) in joined_src.iter().zip(&whole).zip(joined_plans) {
            pieces.push(smartcut_core::verify::Piece { src: s, ranges: r, plans: p });
        }
        // A crossing's pictures belong to neither clip, so a join with one
        // is read for damage and length only. See `smartcut_core::verify`.
        let compare = if between.happens() && reels.len() > 1 {
            smartcut_core::verify::Compare::Nothing
        } else if video_share.is_some() {
            smartcut_core::verify::Compare::Count
        } else {
            smartcut_core::verify::Compare::Pictures
        };
        // With what follows each reel, as the cut was given it: a crossing
        // that overlaps two reels takes its length out of the join, and told
        // nothing of it the check could hold the pictures only to running no
        // longer than the reels (`verify`, `crossings_untold`).
        check_output_placed(&out, &pieces, &afters, sound_places.as_deref(), compare)
    };
    if onto.is_none() {
        check_cut()?;
    }
    // The sidecar exists for the ARIB workflow, where what is wanted beside
    // the video is an AAC elementary stream. A cut written in another codec
    // has no AAC in it to put there, and a `.aac` holding AC-3 would be worse
    // than no file at all.
    //
    // Asked for by name, the sound is AAC because that is what was asked for.
    // Left as the recording's own, it is AAC only if the recording's was: a
    // cut of a disc is AC-3 or LPCM, and `--audio-es` on one used to write a
    // nought-byte `.aac` and then stop with "Invalid argument", the muxer
    // having been handed a stream it has no header for.
    let es_is_aac = match audio_codec {
        smartcut_core::AudioCodec::Aac => first_kept_sound.is_some(),
        smartcut_core::AudioCodec::Source => first_kept_sound.as_deref() == Some("aac"),
        _ => false,
    };
    if audio_es && es_is_aac {
        let beside = std::path::Path::new(&out).with_extension("aac");
        let n = smartcut_core::write_audio_es(&out, &beside.to_string_lossy(), aac)?;
        tell!("wrote {} ({n} packets)", beside.display());
    } else if audio_es {
        // Named by what it actually is, not by the setting: "source" tells
        // nobody why the sidecar was declined.
        let is = match audio_codec {
            _ if first_kept_sound.is_none() => "nothing".to_string(),
            smartcut_core::AudioCodec::Source => first_kept_sound.clone().unwrap_or_else(|| "nothing".into()),
            other => other.as_str().to_string(),
        };
        smartcut_core::say!(
            "note: --audio-es writes the sound out as an AAC elementary stream, and this cut's \
             sound is {is}. No sidecar was written.",
        );
    }
    if let Some((at, clip)) = onto {
        // What the recording knew about itself. The disc it came off first,
        // where there was one -- a playlist's name is a name somebody has
        // already read and accepted -- and otherwise what the broadcast
        // itself carried. Each field on its own: a disc that named the
        // programme and not the channel should still take the channel from
        // the stream.
        // Of the service whose map names the pictures, the one the cut's own
        // tables carry: asked of service 0, a recording that kept every map
        // of its multiplex was named after whichever neighbour's programme
        // the file described first.
        let service = if src.on_a_ts {
            let video_pid = smartcut_core::input::demux(&src.input.url)
                .ok()
                .and_then(|d| d.stream(src.video.stream_index).map(|s| s.id()))
                .and_then(|id| u16::try_from(id).ok())
                .unwrap_or(0);
            smartcut_core::si::read_service(&src.input, video_pid, &[]).map_or(0, |s| s.service_id)
        } else {
            0
        };
        let said = smartcut_core::si::programme(&src.input, service).unwrap_or_default();
        let name = programme
            .or_else(|| was.map(|e| e.label.clone()))
            .or_else(|| said.name.clone())
            .unwrap_or_else(|| {
                std::path::Path::new(&input)
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| clip.clone())
            });
        let made = given_made
            .or_else(|| was.and_then(|e| e.made))
            .or(said.began);
        // How long it ran on air, which nothing on the command line offers:
        // it is the listing's own length and not a thing anybody types.
        let ran = was.and_then(|e| e.ran).or(said.ran);
        let description = about
            .or_else(|| was.and_then(|e| e.description.clone()))
            .or(said.description);
        let channel = given_channel
            .or_else(|| was.and_then(|e| e.channel.clone()))
            .or(said.channel);
        let channel_number = given_number
            .or_else(|| was.map(|e| e.channel_number).filter(|n| *n > 0))
            .unwrap_or(said.channel_number);
        // What to call the disc, when nobody said: the series this
        // recording is an episode of, which is what a run of them written
        // one after another onto the same disc has in common. The channel
        // only where the name says nothing at all -- see
        // [`smartcut_core::series`].
        //
        // Except on a disc that already has a name: a recording added to it
        // is added to that disc, and the series of the one added renamed
        // it every time -- a name given with --disc-title, or typed into the
        // recorder, gone at the next run that did not repeat it. A disc
        // nobody named keeps no name, as the recorder left it.
        let title = disc_title
            .or_else(|| smartcut_core::bdav::kept_title(&at))
            .or_else(|| smartcut_core::series::shared(std::slice::from_ref(&name)))
            .or_else(|| channel.clone())
            .unwrap_or_else(|| name.clone());
        smartcut_core::bdav::write(
            &at,
            &title,
            &[smartcut_core::bdav::Recording {
                clip: clip.clone(),
                name: name.clone(),
                made,
                ran,
                description,
                channel,
                channel_number,
                marks,
            }],
            None,
        )?;
        slot.indexed();
        tell!("wrote {} -- {}", at.join("BDAV").display(), shown(&name));
        check_cut()?;
        // The whole disc against the whole disc, as the window's check after a
        // run has it: what was on it already is part of what has to fit.
        // A read-only image is weighed as the image, once it is written: its
        // files each take whole extents, and the image has its own structures
        // besides, so a folder under the size can make an image over it. An
        // overwritable one is priced as the files a recorder's BD-RE holds
        // (`fit::holds`), and the folder's clusters are exactly what it lays
        // out (`udfw::overwritable_cost`).
        let read_only =
            iso.is_some() && iso_access != smartcut_core::udfw::Access::Overwritable;
        if let Some((capacity, why)) = fit_room.filter(|_| !read_only) {
            let overwritable = iso.is_some();
            let came = disc_bytes(&smartcut_core::bdav::root(&at), overwritable);
            said_over_the_fit("disc", came, capacity, fit_priced, why);
        }
        if let Some(revision) = iso {
            // Beside the folder and named after it. The folder stays unless
            // `--iso-only` says otherwise: it is what the image was made of,
            // and deleting somebody's disc because they asked for an image of
            // it is not this program's decision to make on its own.
            let image = image_beside(&at)?;
            let bytes =
                smartcut_core::udfw::write(&at, &image, revision, iso_access, &title, None)?;
            tell!(
                "wrote {} ({:.1} MB, UDF {}, {})",
                image.display(),
                bytes as f64 / 1e6,
                revision.as_str(),
                iso_access.as_str()
            );
            if let Some((capacity, why)) = fit_room.filter(|_| read_only) {
                // Where the files alone are under the size, the pictures are
                // not what took it over: the image's own structures (about
                // 1.6 MB, and each file rounded up to a whole extent) are,
                // which the 1% `--fit` holds back covers on a real disc.
                let files = disc_bytes(&smartcut_core::bdav::root(&at), false);
                let why = if files <= capacity {
                    format!(
                        "its files came to {:.1} MB, and the rest is the image's own file \
                         system, which --fit does not price",
                        files as f64 / 1e6
                    )
                } else {
                    why.to_owned()
                };
                said_over_the_fit("image", bytes, capacity, fit_priced, &why);
            }
            // And the folder, now that the image holds all of it. After the
            // image and never instead of it: a folder taken away before
            // there is an image is the disc lost.
            if iso_only {
                smartcut_core::bdav::remove_disc(&at)?;
                // The folder only where the disc was all it held; out of a
                // folder of somebody's own only `BDAV` goes, and naming the
                // folder said their files had gone with it.
                let gone = if at.exists() { smartcut_core::bdav::root(&at) } else { at.clone() };
                tell!("removed {}", gone.display());
            }
        }
        return Ok(());
    }
    if let Some((capacity, why)) = fit_room {
        if let Ok(meta) = std::fs::metadata(&out) {
            said_over_the_fit("cut", meta.len(), capacity, fit_priced, why);
        }
    }
    tell!("wrote {out}");
    Ok(())
}

/// What a disc folder holds, as the image it becomes will hold it: an
/// overwritable image keeps every file in whole clusters
/// (`udfw::overwritable_cost`). The window's check after a run counts it the
/// same way.
fn disc_bytes(at: &std::path::Path, overwritable: bool) -> u64 {
    let Ok(entries) = std::fs::read_dir(at) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.file_type() {
            // Not through a link, as `fit::already_on`.
            Ok(t) if t.is_dir() => disc_bytes(&e.path(), overwritable),
            _ => {
                let len = e.metadata().map(|m| m.len()).unwrap_or(0);
                if overwritable {
                    smartcut_core::udfw::overwritable_cost(len)
                } else {
                    len
                }
            }
        })
        .fold(0u64, u64::saturating_add)
}

/// Say so where a run `--fit` priced to fit came out larger than the size it
/// names. The line before the run said what was expected; this is what
/// happened, and they part company where the pictures would not shrink as
/// far as they were asked to -- which can only be found out by trying, and
/// was not said at all: a disc 15% over its size ended with "wrote".
/// Nothing is changed or refused; the output is what it is. `why` is what
/// the pricing decided for the pictures, as `fit_room` holds it, and
/// `priced` what the run was priced at with the pictures at their share,
/// where they were written smaller: how far past that it came is what the
/// pricing missed. Said as "the pictures would not shrink as far as they
/// were asked to", a disc whose pictures had come to exactly the share they
/// were asked for was blamed on them, where it was the tables a disc sends
/// at a rate of their own that had been priced short.
fn said_over_the_fit(what: &str, came: u64, capacity: u64, priced: Option<(u64, f64)>, why: &str) {
    if came <= capacity {
        return;
    }
    let past = match priced {
        Some((priced, share)) => format!(
            "it was priced at {:.1} MB with the pictures at {:.1}% of their own size, and came \
             to {:.2} MB more than that: ",
            priced as f64 / 1e6,
            share * 100.0,
            came.saturating_sub(priced) as f64 / 1e6,
        ),
        None => String::new(),
    };
    smartcut_core::say!(
        "note: the {what} came to {:.1} MB, which is {:.2} MB more than the {:.1} MB --fit \
         names: {past}{why}",
        came as f64 / 1e6,
        (came - capacity) as f64 / 1e6,
        capacity as f64 / 1e6,
    );
}

/// What a sound track is written as, by libav's name for the codec (as
/// `AudioInfo::codec` has it): the CLI's copy of `carriage` in
/// `smartcut_core::cut`, which is private there and answers in codec ids.
/// `bits` is the width the samples are written at. Kept to the same arms:
/// the render line says from this what the engine will do with the sound.
fn written_as(source: &str, to_ts: bool, bits: u8, want: smartcut_core::AudioCodec) -> String {
    use smartcut_core::AudioCodec;
    let pcm = || {
        if to_ts {
            "pcm_bluray"
        } else if bits > 16 {
            "pcm_s24be"
        } else {
            "pcm_s16be"
        }
    };
    match want {
        AudioCodec::Aac => "aac",
        AudioCodec::Ac3 => "ac3",
        AudioCodec::Dts => "dts",
        AudioCodec::Lpcm => pcm(),
        AudioCodec::Source => match source {
            "pcm_bluray" | "pcm_dvd" => pcm(),
            "pcm_s16le" | "pcm_u8" | "pcm_s8" if !to_ts && bits > 16 => "pcm_s24le",
            "pcm_s16be" if !to_ts && bits > 16 => "pcm_s24be",
            "pcm_s24le" | "pcm_s32le" | "pcm_f32le" if !to_ts && bits <= 16 => "pcm_s16le",
            "pcm_s24be" | "pcm_s32be" | "pcm_f32be" if !to_ts && bits <= 16 => "pcm_s16be",
            other => other,
        },
    }
    .to_string()
}

/// Whether a track comes in frames of more than a tenth of a second
/// (`LONG_FRAME` in `cut.rs`): by the length its packets state, or how far
/// apart they are where they state none.
fn in_long_frames(src: &smartcut_core::Source, track: &smartcut_core::AudioInfo) -> bool {
    use smartcut_core::input::ReadPackets as _;
    let Ok(mut probe) = smartcut_core::input::demux(&src.input.url) else { return false };
    let (mut longest, mut last) = (0i64, None);
    for (_, packet) in probe
        .read_packets()
        .take(8192)
        .filter(|(stream, _)| stream.index() == track.stream_index)
        .take(8)
    {
        let apart = packet.pts().zip(last).map_or(0, |(now, was): (i64, i64)| now.saturating_sub(was));
        longest = longest.max(packet.duration()).max(apart);
        last = packet.pts();
    }
    longest as f64 * track.time_base > 0.1
}

/// The plans of a recording `end` seconds long as they are carried out where
/// it is made over into another's shape: nothing copied, nothing past its end.
fn made_over(plans: &mut [smartcut_core::RangePlan], end: f64) {
    for p in plans {
        if end > 0.0 && p.t_in < end {
            p.t_out = p.t_out.min(end);
        }
        for s in &mut p.segments {
            s.kind = smartcut_core::plan::SegmentKind::Reencode;
        }
    }
}

/// What about a track of AAC no ADTS header can state, if anything: read off
/// the AudioSpecificConfig its container gives it, by the questions
/// libavformat's ADTS writer asks of it. A track with no such record (out of
/// a transport stream or a bare `.aac`) was in ADTS already; a transport
/// stream is not opened again to find that out.
fn not_for_adts(src: &smartcut_core::Source, track: &smartcut_core::AudioInfo) -> Option<&'static str> {
    if src.on_a_ts {
        return None;
    }
    let opened = smartcut_core::input::demux(&src.input.url).ok()?;
    let par = opened.stream(track.stream_index)?.parameters();
    // SAFETY: the parameters belong to the stream of the open context, and
    // the record is as long as they say.
    let config = unsafe {
        let p = par.as_ptr();
        let len = usize::try_from((*p).extradata_size).ok()?;
        if (*p).extradata.is_null() || len == 0 {
            return None;
        }
        std::slice::from_raw_parts((*p).extradata, len).to_vec()
    };
    adts_cannot_state(&config)
}

/// [`not_for_adts`] of the record itself.
fn adts_cannot_state(config: &[u8]) -> Option<&'static str> {
    let mut at = 0usize;
    let mut bits = |n: usize| -> Option<u32> {
        let mut v = 0;
        for _ in 0..n {
            v = v << 1 | u32::from(config.get(at / 8)? >> (7 - at % 8) & 1);
            at += 1;
        }
        Some(v)
    };
    let mut kind = bits(5)?;
    if kind == 31 {
        kind = 32 + bits(6)?;
    }
    let rate = bits(4)?;
    if rate == 15 {
        bits(24)?;
    }
    bits(4)?;
    // SBR or PS stated ahead of the AAC it goes with: its rate, and then
    // which AAC that is.
    if matches!(kind, 5 | 29) {
        if bits(4)? == 15 {
            bits(24)?;
        }
        kind = bits(5)?;
    }
    if !(1..=4).contains(&kind) {
        return Some("of a newer kind (xHE-AAC, AAC-ELD and the like)");
    }
    if rate == 15 {
        return Some("at a sampling rate off its own list");
    }
    (bits(1)? == 1).then_some("in frames of 960 samples")
}

/// Whether a codec (libav's name) carries samples rather than a description
/// of them: `smartcut_core::audio::uncompressed`, by name.
fn uncompressed(codec: &str) -> bool {
    matches!(
        codec,
        "pcm_bluray"
            | "pcm_dvd"
            | "pcm_s16be"
            | "pcm_s16le"
            | "pcm_s24be"
            | "pcm_s24le"
            | "pcm_s32be"
            | "pcm_s32le"
            | "pcm_f32be"
            | "pcm_f32le"
            | "pcm_u8"
            | "pcm_s8"
    )
}

/// Refuse a recording whose pictures or kept sound a disc of recordings has
/// no coding type for, as each will be written (see
/// `smartcut_core::carry::on_a_disc_as`). A transport stream takes Opus, so
/// the cut went ahead and the disc's index refused it once it was written.
fn disc_can_hold(
    src: &smartcut_core::Source,
    asked: smartcut_core::AudioCodec,
    dropped: &[usize],
) -> Result<()> {
    use smartcut_core::carry::{disc_holds_audio, disc_holds_video, on_a_disc_as};
    if !disc_holds_video(&src.video.codec) {
        bail!(
            "--bdav: a disc of recordings has no coding type for {} pictures ({}); \
             cut it into a file instead",
            src.video.codec,
            src.path
        );
    }
    for a in src.audios.iter().filter(|a| !dropped.contains(&a.stream_index)) {
        let written = on_a_disc_as(&a.codec, asked.as_str());
        if !disc_holds_audio(written) {
            bail!(
                "--bdav: a disc of recordings has no coding type for {written} sound (stream {} \
                 of {}); --audio-codec aac, ac3 or lpcm writes it in one a disc has, or \
                 --drop-stream {} leaves it out",
                a.stream_index,
                src.path,
                a.stream_index
            );
        }
    }
    Ok(())
}

/// Refuse an output named as a sound file whose muxer takes pictures of a few
/// kinds only, for pictures of another kind (see the call before
/// `--analyze`).
fn container_takes(out: &str, codec: &str) -> Result<()> {
    let ext = smartcut_core::carry::extension(out);
    let takes: &[&str] = match ext.as_str() {
        "m4a" | "m4b" => &["h264", "mpeg4"],
        "ogg" | "ogv" => &["theora", "vp8"],
        "ra" | "rm" => &["rv10", "rv20"],
        _ => &[],
    };
    if !takes.is_empty() && !takes.contains(&codec) {
        bail!(
            "a .{ext} cannot carry {codec} pictures: it holds only {} ones. Add --sound-only to \
             write the sound alone, or name a .mkv, which holds the pictures as they are",
            takes.join(" or ")
        );
    }
    Ok(())
}

/// How the run was asked to write its sound, for [`refused_by_container`].
struct Written {
    codec: smartcut_core::AudioCodec,
    mode: smartcut_core::AudioMode,
    bits: Option<u8>,
    channels: Option<u16>,
    sample_rate: Option<u32>,
    /// Whether a recording is joined on, which can have the cut write a
    /// track afresh, or at another rate.
    joined: bool,
}

/// The pictures or a kept track of sound the container `out` names cannot
/// carry, by the table the cut asks before it writes anything
/// (`carry::holds`), for `--analyze`, which never gets that far. Of a track
/// written in its own codec or in the one asked for; what only the cut can
/// tell -- a recording joined on, for one -- is left to it.
fn refused_by_container(
    out: &str,
    src: &smartcut_core::Source,
    drop_streams: &[usize],
    want: &Written,
) -> Result<()> {
    use smartcut_core::carry;
    let family = carry::family(out);
    // What an .avi has a tag for and would time wrongly, asked as the cut
    // asks it: of what the recording states about the track, where its own
    // frames go in -- which with a recording joined on they may not: FLAC
    // written afresh for one was refused here and cut well.
    let opened = (family == "avi").then(|| smartcut_core::input::demux(&src.input.url).ok()).flatten();
    let afresh = |a: &smartcut_core::AudioInfo, codec: &str| {
        want.mode == smartcut_core::AudioMode::Reencode
            || codec != a.codec
            || want.channels.is_some_and(|c| c != a.channels)
            || want.sample_rate.is_some_and(|r| r != a.sample_rate)
    };
    let mistimed = |a: &smartcut_core::AudioInfo, codec: &str| {
        let channels = want.channels.unwrap_or(a.channels);
        let own = opened
            .as_ref()
            .filter(|_| !want.joined && !afresh(a, codec))
            .and_then(|i| i.stream(a.stream_index))
            .map(|s| s.parameters());
        family == "avi" && carry::avi_mistimes(codec, channels, own.as_ref())
    };
    let refuse = |codec: &str, what: &str| {
        anyhow::anyhow!(
            "a .{} cannot carry {codec} {what}, and the cut would stop there. A .mkv holds \
             nearly everything this program writes",
            carry::extension(out)
        )
    };
    if !carry::holds(family, &src.video.codec) {
        return Err(refuse(&src.video.codec, "pictures"));
    }
    // And those a container of this kind has no name for, whatever the codec.
    if matches!(family, "avi" | "mov") {
        if let Some(why) = carry::pictures_refused_at(&src.input.url, family) {
            bail!("a .{} cannot carry these {} pictures: {why}", carry::extension(out), src.video.codec);
        }
    }
    let kept: Vec<_> = src.audios.iter().filter(|a| !drop_streams.contains(&a.stream_index)).collect();
    let refused: Vec<String> = kept
        .iter()
        // At the width asked for: 8-bit sound asked for as 24 goes where its
        // own codec does not.
        .map(|a| (a, written_as(&a.codec, family == "ts", want.bits.unwrap_or(a.bits), want.codec)))
        .filter(|(a, codec)| {
            // LATM goes out as plain AAC where a whole track is encoded
            // again, which an .mp4 holds and an .mpg does not either.
            if codec == "aac_latm" && (want.joined || afresh(a, codec)) {
                return !carry::holds(family, "aac");
            }
            // The one an MP4 refuses by the rate, as the cut does.
            let too_low = family == "mp4"
                && codec == "mp3"
                && !want.joined
                && want.sample_rate.unwrap_or(a.sample_rate) < 16_000;
            too_low || !carry::holds(family, codec) || mistimed(a, codec)
        })
        .map(|(_, codec)| codec)
        .collect();
    // Of a transport stream the cut leaves out a track with no sound in the
    // ranges kept, which is not known here; never all of them.
    let may_be_left_out = src.on_a_ts && refused.len() < kept.len();
    match refused.first() {
        Some(codec) if !may_be_left_out => Err(refuse(codec, "sound")),
        _ => Ok(()),
    }
}

/// [`smartcut_core::ranges_past_the_pictures`] of `src` as the run writes
/// it: where it keeps no sound (`heard` false), as of a recording that has
/// none, which is what the cut then is.
fn past_the_pictures(src: &smartcut_core::Source, ranges: &[(f64, f64)], heard: bool) -> Vec<String> {
    if heard || src.audios.is_empty() {
        return smartcut_core::ranges_past_the_pictures(src, ranges);
    }
    let mut unheard = src.clone();
    unheard.audios.clear();
    smartcut_core::ranges_past_the_pictures(&unheard, ranges)
}

/// Where the one track a file of sound alone is written from sits among the
/// sound tracks of the recording it is shaped like: the first that
/// `--drop-stream` leaves (`sound::track_of`).
fn written_place(shaped_like: &smartcut_core::Source, drop_streams: &[usize]) -> usize {
    shaped_like
        .audios
        .iter()
        .position(|a| !drop_streams.contains(&a.stream_index))
        .unwrap_or(shaped_like.audios.len())
}

/// [`smartcut_core::sound_ahead_left_out`] of the track in `place`, or of any
/// of them where the place is not known yet. Asked of every track, it said
/// "the sound before it is left out" of a second track the file never holds;
/// and of a recording with no sound at all, joined on and passed over, that
/// its sound was written.
fn sound_ahead(src: &smartcut_core::Source, range: (f64, f64), place: Option<usize>) -> Option<String> {
    let mut written = src.clone();
    if let Some(place) = place {
        written.audios = src.audios.get(place).cloned().into_iter().collect();
    }
    if written.audios.is_empty() {
        return None;
    }
    smartcut_core::sound_ahead_left_out(&written, range)
}

/// A number that names no track that can be dropped would drop nothing,
/// and the run would go ahead as though it had been obeyed. `shaped_like` is
/// the recording the output is shaped like, whose numbers these are.
fn drop_streams_named(shaped_like: &smartcut_core::Source, drop_streams: &[usize]) -> Result<()> {
    let droppable = |n: usize| {
        shaped_like.audios.iter().any(|a| a.stream_index == n)
            || shaped_like.captions.iter().any(|c| c.stream_index == n)
            || shaped_like.graphics.iter().any(|g| g.stream_index == n)
            // Left out already, being of a codec libav does not know. Naming
            // it was the only way round until 0.9.18, which stopped at it.
            || shaped_like.dropped.iter().any(|d| d.what == "sound stream" && d.stream_index == n)
    };
    // The reason in brackets only where the number is the pictures': said of
    // every number, `--drop-stream 9` on a file of three streams, or the
    // other pictures of a recording in two layers, read as a refusal to
    // drop the pictures.
    if let Some(n) = drop_streams.iter().find(|&&n| !droppable(n)) {
        let why = if *n == shaped_like.video.stream_index { " (the pictures cannot be dropped)" } else { "" };
        bail!(
            "--drop-stream {n}: {} has no sound, caption or subtitle stream {n}{why}",
            shaped_like.path
        );
    }
    Ok(())
}

/// The same courtesy `--drop-stream` gets: an id no recording of the run
/// carries -- a typo, or a stream of another disc -- dropped nothing, and
/// the run went ahead as though it had been obeyed.
fn drop_subpictures_named(
    src: &smartcut_core::Source,
    joined: &[smartcut_core::Source],
    ids: &[i32],
) -> Result<()> {
    if let Some(id) = ids.iter().find(|&&id| {
        !std::iter::once(src)
            .chain(joined)
            .any(|s| s.subpictures.iter().any(|p| p.id == id))
    }) {
        bail!(
            "--drop-subpicture 0x{id:02x}: {} has no subtitle stream with that id",
            src.path
        );
    }
    Ok(())
}

/// A disc's stream taken for this run, given back unless the run keeps it,
/// and the folders the run made for it, taken away with it where they are
/// still empty.
#[derive(Default)]
struct Slot {
    stream: Option<std::path::PathBuf>,
    /// The disc's STREAM folder, still known once the stream is kept.
    streams: Option<std::path::PathBuf>,
    /// Innermost first. Only folders that were not there before the run: a
    /// disc added to keeps every folder it had, empty or not.
    made: Vec<std::path::PathBuf>,
}

impl Slot {
    /// The cut is written: the stream is not given back. The folders still
    /// go where the disc's index then fails on the run's one recording --
    /// `bdav::write` takes it off the disc and, adding nothing, leaves no
    /// table either, so a new folder was left as three empty ones.
    fn keep(&mut self) {
        self.stream = None;
    }

    /// The disc's index is written: the folders are the disc's.
    fn indexed(&mut self) {
        self.made.clear();
    }

    /// The folders `bdav::prepare` would make for a disc in `at`, innermost
    /// first: its three, `BDAV`, and `at` with any of its parents that are
    /// not there either (it makes them all).
    fn not_there(at: &std::path::Path) -> Vec<std::path::PathBuf> {
        // Not through a `..`: behind a folder that is not there, `new/../e`
        // asks after `e` and is told it is missing because `new` is, and a
        // folder `e` of somebody's own, empty, was taken away with the run.
        let missing = |p: &std::path::Path| {
            !p.as_os_str().is_empty()
                && !p.components().any(|c| c == std::path::Component::ParentDir)
                // Missing, and not merely unanswered: a share that did not
                // answer once was taken for a folder that is not there.
                && std::fs::symlink_metadata(p)
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        };
        let root = smartcut_core::bdav::root(at);
        let mut made: Vec<std::path::PathBuf> = ["STREAM", "PLAYLIST", "CLIPINF"]
            .iter()
            .map(|d| root.join(d))
            .chain(std::iter::once(root.clone()))
            .filter(|p| missing(p))
            .collect();
        made.extend(at.ancestors().take_while(|p| missing(p)).map(|p| p.to_path_buf()));
        made
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        // The disc's STREAM folder, which another run into the same folder
        // reserves its own number in (`bdav::prepare`).
        let streams = self.streams.take();
        if let Some(path) = self.stream.take() {
            let _ = std::fs::remove_file(path);
        }
        // Another run's stream is there: the disc is in use, and its empty
        // PLAYLIST and CLIPINF are where that run writes its index once its
        // cut is done -- taken away, its recording was taken off the disc
        // with "No such file or directory" at the end of the cut.
        let in_use = streams.is_some_and(|at| {
            std::fs::read_dir(at).is_ok_and(|mut d| d.next().is_some())
        });
        if in_use {
            self.made.clear();
        }
        // `remove_dir` and never more: it refuses a folder with anything in
        // it, so what another run put there meanwhile stays. Innermost first,
        // and none outside one that stays.
        for dir in self.made.drain(..) {
            if std::fs::remove_dir(dir).is_err() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clock_never_reads_sixty() {
        assert_eq!(fmt_hms(0.0), "00:00:00.000");
        assert_eq!(fmt_hms(3661.5), "01:01:01.500");
        assert_eq!(fmt_hms(90.09), "00:01:30.090");
        // A hair under a minute is that minute, not its sixtieth second.
        assert_eq!(fmt_hms(59.9999), "00:01:00.000");
        assert_eq!(fmt_hms(3599.9999), "01:00:00.000");
        // And the sign goes in front of the whole reading, not into each
        // field of it.
        assert_eq!(fmt_hms(-12.34), "-00:00:12.340");
    }

    /// A picture's time is printed at or before it.
    #[test]
    fn a_time_to_cut_at_is_never_after_its_picture() {
        assert_eq!(fmt_mark(589.8206), "00:09:49.820");
        assert_eq!(fmt_hms(589.8206), "00:09:49.821");
        // Times that are whole milliseconds stay themselves.
        for ms in [0, 1, 33, 1001, 90_090, 588_453, 7_199_999] {
            assert_eq!(fmt_mark(ms as f64 / 1000.0), fmt_hms(ms as f64 / 1000.0));
        }
        // The recording's end is printed at or after it, and nothing else is.
        assert_eq!(fmt_stop(24.0453, 24.0453), "00:00:24.046");
        assert_eq!(fmt_stop(24.045, 24.045), "00:00:24.045");
        assert_eq!(fmt_stop(24.0123, 24.0453), "00:00:24.012");
        assert_eq!(fmt_stop(24.0123, 0.0), "00:00:24.012");
    }

    #[test]
    fn a_mark_in_seconds_is_never_after_its_picture() {
        let said = |t: f64| format!("{:.3}", mark_secs(t));
        assert_eq!(said(589.8206), "589.820");
        assert_eq!(said(589.8203), "589.820");
        // A tick under a whole millisecond is that millisecond.
        assert_eq!(said(9.99999), "10.000");
        for ms in [0, 1, 33, 1001, 90_090, 588_453, 7_199_999] {
            assert_eq!(said(ms as f64 / 1000.0), format!("{:.3}", ms as f64 / 1000.0));
        }
    }

    #[test]
    fn adts_states_ordinary_aac() {
        // LC at 48 kHz in stereo, in frames of 1024 and of 960; the same
        // with SBR stated in front; mono HE-AAC with it stated behind.
        assert_eq!(adts_cannot_state(&[0x11, 0x90]), None);
        assert!(adts_cannot_state(&[0x11, 0x94]).is_some_and(|w| w.contains("960")));
        assert_eq!(adts_cannot_state(&[0x2b, 0x11, 0x88, 0x00]), None);
        assert_eq!(adts_cannot_state(&[0x13, 0x08, 0x56, 0xe5, 0x98]), None);
        // xHE-AAC (42), and a rate written out.
        assert!(adts_cannot_state(&[0xf9, 0x46, 0x40]).is_some_and(|w| w.contains("xHE")));
        assert!(adts_cannot_state(&[0x17, 0x80, 0x5d, 0xc0, 0x10]).is_some_and(|w| w.contains("rate")));
        assert_eq!(adts_cannot_state(&[]), None);
    }

    #[test]
    fn a_range_has_to_be_one() {
        assert_eq!(parse_range("3-9").unwrap(), (3.0, 9.0));
        assert_eq!(parse_range("1:30-2:00").unwrap(), (90.0, 120.0));
        // A start at or after the end selects nothing, which is not a cut.
        assert!(parse_range("9-3").is_err());
        assert!(parse_range("2-2").is_err());
        assert!(parse_range("3").is_err());
    }

    #[test]
    fn a_time_is_seconds_from_nought() {
        assert_eq!(parse_time("1:02:03.5").unwrap(), 3723.5);
        for bad in ["nan", "inf", "-5", "1:-30", "1e400", "0-inf"] {
            assert!(parse_time(bad).is_err(), "{bad}");
        }
        assert!(parse_range("0-inf").is_err());
    }

    #[test]
    fn a_size_is_a_disc_or_bytes() {
        assert_eq!(disc_size("bd-25").unwrap(), disc_size("bd25").unwrap());
        assert_eq!(disc_size("2000000000").unwrap(), 2_000_000_000);
        assert!(disc_size("-30000000000").is_err());
    }

    #[test]
    fn a_libav_name_reads_the_files_it_lists() {
        use std::path::PathBuf;
        let got = files_in_url("concat:a.ts|b.ts");
        assert!(got.contains(&PathBuf::from("a.ts")) && got.contains(&PathBuf::from("b.ts")));
        assert!(files_in_url("subfile,,start,0,end,9,,:file:/r/x.iso").contains(&PathBuf::from("/r/x.iso")));
        assert!(files_in_url("restamp:T|subfile,,start,0,end,9,,:file:x.iso").contains(&PathBuf::from("x.iso")));
        assert_eq!(files_in_url("file:x.ts"), [PathBuf::from("x.ts")]);
        assert!(files_in_url("x.ts").is_empty());
    }

    #[test]
    fn the_files_beside_a_cut() {
        let p = std::path::Path::new;
        assert!(beside_the_cut("cut.ts", p("cut.aac"), true, false).is_some());
        assert!(beside_the_cut("cut.ts", p("cut.aac"), false, false).is_none());
        assert!(beside_the_cut("cut.ts", p("cut.ts.si"), false, false).is_some());
        assert!(beside_the_cut("cut.mp4", p("cut.mp4.si"), false, false).is_none());
        for side in ["cut.idx", "cut.sub", "cut.sup", "cut.eng.sup"] {
            assert!(beside_the_cut("cut.mkv", p(side), false, true).is_some(), "{side}");
            assert!(beside_the_cut("cut.mkv", p(side), false, false).is_none(), "{side}");
        }
        assert!(beside_the_cut("cut.mkv", p("cut.log"), true, true).is_none());
    }

    #[test]
    fn overlapping_ranges_become_one() {
        assert_eq!(merge_ranges(vec![(1.0, 3.0), (2.0, 4.0)]), [(1.0, 4.0)]);
        // Touching counts as overlapping: two ranges that meet describe one
        // stretch, and splicing it to itself is not what was asked for.
        assert_eq!(merge_ranges(vec![(0.0, 5.0), (5.0, 9.0)]), [(0.0, 9.0)]);
        // One inside another leaves the outer one.
        assert_eq!(merge_ranges(vec![(0.0, 9.0), (3.0, 4.0)]), [(0.0, 9.0)]);
        // And ranges that do not meet are left alone, in order.
        assert_eq!(
            merge_ranges(vec![(8.0, 9.0), (1.0, 2.0)]),
            [(1.0, 2.0), (8.0, 9.0)]
        );
    }

    #[test]
    fn cut_ranges_are_the_complement_of_the_kept_ones() {
        assert_eq!(
            complement(&mut [(3.0, 5.0)], 10.0),
            [(0.0, 3.0), (5.0, 10.0)]
        );
        // A cut running to the end leaves only what is in front of it.
        assert_eq!(complement(&mut [(8.0, 20.0)], 10.0), [(0.0, 8.0)]);
        // Overlapping cuts are one cut.
        assert_eq!(
            complement(&mut [(3.0, 6.0), (5.0, 8.0)], 10.0),
            [(0.0, 3.0), (8.0, 10.0)]
        );
    }
}

/// A time as the picture that shows at it: the first on or after it, on the
/// grid the recording's pictures sit on. A time asked for in seconds is
/// rarely one of them, and measured between the times themselves a
/// recording whose first picture comes a moment after its start (a Matroska
/// file remuxed by ffmpeg opens 21 ms in) had every chapter after its first
/// range land that much early -- on the last picture of the range before.
///
/// The grid is the one the nearest entry point sits on, as the planner
/// counts its frames (`plan::frames_in`): a broadcast's pictures move half a
/// frame wherever a field is repeated. And a time is on a picture to within
/// the container's tick: a Matroska file counts in milliseconds, so its
/// pictures are up to half of one off the grid, and a time given as one of
/// them (10.455, the grid putting it at 10.4543) was taken as the picture
/// after it. Not where the recording is known to vary: its pictures are
/// placed by their own times, and the grid is a number none of them keeps to.
fn shown_at(src: &smartcut_core::Source, t: f64) -> f64 {
    let frame = src.video.frame_duration();
    if src.video.variable_rate || !(frame > 0.0 && frame.is_finite() && t.is_finite()) {
        return t;
    }
    // Never finer than the cutter's own slack (`cut::reencode_segment`, a
    // thousandth of a frame), which keeps a picture a hair before the bound:
    // on a 90 kHz clock a bound between one and three ticks past a picture
    // had it in the cut and the chapter on the picture after it.
    //
    // And never coarser than the planner's (`plan::coarse_tick`, a twelfth of
    // a frame). An AVI counts in whole frames, and held to half of one this
    // took a time between two pictures for the nearer of them: a range ending
    // less than half a frame past a picture was measured a frame short, and
    // every chapter after it was on the last picture of the range before.
    let tick = src.video.time_base.max(0.0).min(frame / 12.0).max(frame * 1e-3);
    let at = src.points.partition_point(|p| p.time < t);
    // A recorder's clip is stretches recorded apart, each on a grid of its
    // own (`Source::joins`), and a time is on the grid of the stretch it
    // lies in. The end of a range planned to a seam -- the end of the last
    // picture in front of it -- has the stretch after it nearer than its own
    // last entry point as often as not: taken from that one, the range was
    // measured up to a frame long, and every chapter after it in the output
    // (`--keep 1385-1392` across a seam of a recorder's title: the disc's
    // mark 27 ms after its picture) was that much late, a frame more at
    // every seam the ranges cross.
    let stretch_of = |x: f64| src.joins.iter().filter(|j| j.time <= x).count();
    let own = stretch_of(t);
    let near: Vec<f64> = [at.checked_sub(1), Some(at)]
        .into_iter()
        .flatten()
        .filter_map(|i| src.points.get(i))
        .map(|p| p.time)
        .collect();
    let same: Vec<f64> = near.iter().copied().filter(|&p| stretch_of(p) == own).collect();
    let phase = if same.is_empty() { near } else { same }
        .into_iter()
        .min_by(|x, y| (x - t).abs().total_cmp(&(y - t).abs()))
        .unwrap_or(0.0);
    phase + ((t - phase - tick) / frame - 1e-6).ceil() * frame
}

/// A chapter the recording came with, `t`, on the picture it was put on
/// where that is what its container rounded: a chapter list counts in
/// milliseconds, in an MP4 whose pictures are on a clock of 90 kHz as well,
/// so a chapter put on a picture is stored up to half of one after it -- and
/// a remux of a Matroska file has the picture up to half of one before. Taken
/// as it is stored, every third chapter of an `.mp4` cut a second time was a
/// picture late, and later by another the time after. Any further from a
/// picture is where somebody put it, and `t` as it is; so is a time in a
/// recording whose pictures come at no rate (`shown_at`).
fn off_the_rounding(src: &smartcut_core::Source, t: f64) -> f64 {
    if src.video.variable_rate {
        return t;
    }
    // The two halves of a millisecond whatever the rate: a twelfth of a frame
    // is 0.35 ms at 240 fps, and a chapter rounded by more stayed late.
    let rounded = (src.video.frame_duration() / 4.0).min(1e-3);
    let picture = shown_at(src, t - rounded);
    if (picture - t).abs() <= rounded { picture } else { t }
}

/// Whether a time asked for lies past the recording's end, as the two are
/// printed: to the millisecond. The length printed on the `input` line
/// (`dur=19.997s`) is a rounding of one a fraction shorter, and that length
/// typed back was refused as "00:00:19.997 is past the end of the
/// recording (00:00:19.997)".
fn past_the_end(at: f64, duration: f64) -> bool {
    (at * 1000.0).round() > (duration * 1000.0).round()
}

/// How long a kept range runs in the output: from the picture it opens on to
/// the one after its last, which is where the next range (or recording)
/// begins.
///
/// Except at the end of the recording, where there is no picture after the
/// last: the cut holds the last one up until the recording ends
/// (`cut::held_to_the_end`), counted in whole fields from the picture the
/// range opens on. Taken to the next picture instead, a recording joined on
/// after one kept to its end was marked up to a frame late, a frame into its
/// own first picture.
///
/// And not at all where the recording is written afresh into the shape of
/// the `--join` master (`afresh` is then the master's frame): its pictures
/// are laid on the master's frames counted from where the range opens, every
/// frame up to the range's end begun (`cut_conform::pictures_afresh`).
/// Counted on its own pictures instead, a recording of another rate or
/// aspect joined after it was marked up to a frame early, on the last
/// picture of the one before.
fn kept_length(
    src: &smartcut_core::Source,
    plan: &smartcut_core::RangePlan,
    afresh: Option<f64>,
) -> f64 {
    // A range the planner found no picture in is not written at all (see
    // `cut::ranges_with_transitions`). Counted, a sliver at a recording's
    // end came to a frame on the master's grid, or a field held to the end.
    if plan.segments.is_empty() {
        return 0.0;
    }
    if let Some(step) = afresh.filter(|s| *s > 0.0 && s.is_finite()) {
        let until = if src.duration > 0.0 { plan.t_out.min(src.duration) } else { plan.t_out };
        // Where `plan::reencode_range` opens the segment, and so the anchor.
        let a = plan.t_in.max(src.points.first().map_or(plan.t_in, |p| p.time));
        // `cut_conform::far_slack`, on the clock it asks: a Matroska remuxed
        // to an .mp4 keeps the Matroska's milliseconds, and held to the
        // .mp4's own finer tick a range was counted a frame long, and every
        // chapter after it was on the second picture of what it opens.
        let tb = smartcut_core::plan::picture_tick(src);
        let fine = step * 1e-3;
        let slack = if tb.is_finite() && tb > fine { (3.5 * tb).min(step / 3.0).max(fine) } else { fine };
        return (((until - slack - a) / step).ceil() * step).max(0.0);
    }
    let a = shown_at(src, plan.t_in);
    let field = src.video.frame_duration() / 2.0;
    if src.duration > 0.0 && plan.t_out >= src.duration {
        if src.video.variable_rate || !(field > 0.0 && field.is_finite()) {
            return (src.duration - plan.t_in).max(0.0);
        }
        return (((src.duration - a) / field).round() * field).max(0.0);
    }
    (shown_at(src, plan.t_out) - a).max(0.0)
}

/// Whether two paths name one file, including one neither run has written
/// yet. Neither there, [`smartcut_core::input::same_file`] cannot say, and
/// `-o cut.ts --seek-index ./cut.ts` went through as two files; so each is
/// also read as the folder it is in, resolved, and the name in it.
fn one_place(a: &str, b: &str) -> bool {
    use std::path::{Path, PathBuf};
    let (a, b) = (Path::new(a), Path::new(b));
    if a == b || smartcut_core::input::same_file(a, b) {
        return true;
    }
    let at = |p: &Path| -> Option<PathBuf> {
        let dir = p.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
        Some(std::fs::canonicalize(dir).ok()?.join(p.file_name()?))
    };
    match (at(a), at(b)) {
        // Windows does not tell `Cut.ts` from `cut.ts`.
        (Some(x), Some(y)) if cfg!(windows) => {
            x.to_string_lossy().to_lowercase() == y.to_string_lossy().to_lowercase()
        }
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// What was under the log's name before this run opened it.
#[derive(Clone, Copy)]
enum LogWas {
    /// Nothing: the run made the file.
    Made,
    /// A link to nothing yet: the run made the file it points to.
    Linked,
    /// A file this long, which the run's lines were added onto.
    Held(u64),
}

/// The log, refused once the recording was open: closed, and put back as it
/// was (`was`), as one refused before anything was read -- taken away where
/// this run made it, and cut back to its old length where it was there
/// already. Only taken away, a file that was there kept the lines the run
/// had added to it: `--log x.proxy.marks` beside a proxy built before was
/// refused, and the marks had the run's head on the end of them.
fn log_refused(log: Option<&std::path::Path>, was: LogWas, made: &[std::path::PathBuf]) {
    smartcut_core::log::close();
    let Some(log) = log else { return };
    match was {
        LogWas::Made => {
            let _ = std::fs::remove_file(log);
        }
        LogWas::Linked => {
            if let Ok(file) = std::fs::canonicalize(log) {
                let _ = std::fs::remove_file(file);
            }
        }
        LogWas::Held(len) => {
            if let Ok(f) = std::fs::OpenOptions::new().write(true).open(log) {
                let _ = f.set_len(len);
            }
        }
    }
    // The folders made for it as well (the deepest first; only empty ones
    // go): `--proxy -o new/p.mp4 --log new/p.marks` left `new` behind.
    for d in made {
        let _ = std::fs::remove_dir(d);
    }
}

/// A file that was under the output's name before the run, as it was then.
struct Was {
    len: u64,
    modified: Option<std::time::SystemTime>,
}

impl Was {
    /// Only a file with something in it, reached by its own name: an empty
    /// one is the writers' own to take away (`cut::join`), and through a
    /// link the name that would go is the user's link, not the file.
    fn of(at: &std::path::Path) -> Option<Was> {
        let m = std::fs::symlink_metadata(at).ok().filter(|m| m.is_file() && m.len() > 0)?;
        Some(Was { len: m.len(), modified: m.modified().ok() })
    }
}

/// A run that failed after it had begun writing over a file that was
/// already there. The writers take away only a file they created
/// (`cut::join`, `sound::write`): one that had been there was left as far as
/// the failed run had got -- the old file gone and a short new one in its
/// place, which reads as the cut. Taken away here too where it is no longer
/// what it was, and said; one the run never touched (refused before writing)
/// is left as it is.
fn written_over(out: &str, was: Option<&Was>) {
    let Some(was) = was else { return };
    let at = std::path::Path::new(out);
    let Ok(now) = std::fs::symlink_metadata(at) else { return };
    if !now.is_file() || (now.len() == was.len && now.modified().ok() == was.modified) {
        return;
    }
    if std::fs::remove_file(at).is_ok() {
        smartcut_core::say!(
            "note: {out} was already there and had been written over when the run failed; what \
             the run left of it is removed"
        );
    }
}

/// The files a name libavformat reads through its own protocols takes its
/// bytes from: each of a `concat:` list, the file under a `subfile` window or
/// a `restamp:` table (this program's own, see `input::Input`), and the file
/// a `file:` names. Nothing for a name that is none of those: it is a file,
/// and the reader's own checks have it.
fn files_in_url(spec: &str) -> Vec<std::path::PathBuf> {
    if let Some(rest) = spec.strip_prefix("restamp:") {
        return rest.split_once('|').map_or_else(Vec::new, |(_, under)| files_in_url(under));
    }
    if let Some(list) = spec.strip_prefix("concat:") {
        return list.split('|').flat_map(|p| files_in_url(p).into_iter().chain(Some(p.into()))).collect();
    }
    if spec.starts_with("subfile,") {
        return spec.split_once(",,:").map_or_else(Vec::new, |(_, under)| {
            files_in_url(under).into_iter().chain(Some(under.into())).collect()
        });
    }
    if let Some(rest) = spec.strip_prefix("file:") {
        return vec![rest.into()];
    }
    Vec::new()
}

/// Which of the files a cut into `out` writes beside it `p` is, if it is one
/// of them, by the names their writers give them: the `.aac` of
/// `--audio-es` (`aac`), the name a transport stream's tables are put back
/// under before it is renamed over the cut (`si::graft`), and -- where the
/// cut writes subtitles beside itself (`subtitles`) -- the `.idx` / `.sub`
/// pair and the `.sup`, which takes a language or a number before its
/// ending where a recording has several (`vobsub::named_after`,
/// `pgs::Sup::named_after`). Asked of names neither run may have written
/// yet, as [`one_place`] asks.
fn beside_the_cut(out: &str, p: &std::path::Path, aac: bool, subtitles: bool) -> Option<String> {
    use std::path::Path;
    let same = |a: &Path| one_place(&a.to_string_lossy(), &p.to_string_lossy());
    if aac {
        let side = Path::new(out).with_extension("aac");
        if same(&side) {
            return Some(format!("the .aac --audio-es writes ({})", side.display()));
        }
    }
    if smartcut_core::carry::family(out) == "ts" {
        let side = format!("{out}.si");
        if same(Path::new(&side)) {
            return Some(format!("the name the cut's tables are put back under ({side})"));
        }
    }
    if subtitles {
        let fold = |s: String| if cfg!(windows) { s.to_lowercase() } else { s };
        let stem = Path::new(out).file_stem().map(|s| fold(s.to_string_lossy().into_owned()))?;
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned())?;
        let rest = fold(name.clone()).strip_prefix(&format!("{stem}.")).map(str::to_string)?;
        let side = matches!(rest.as_str(), "idx" | "sub" | "sup") || rest.ends_with(".sup");
        if side && same(&Path::new(out).with_file_name(&name)) {
            return Some(format!("a subtitle file the cut writes beside it ({name})"));
        }
    }
    None
}

/// The folders of a disc named by its own folder that hold the disc: its
/// `BDMV`, `BDAV` or `VIDEO_TS` (and `AUDIO_TS`), or the folder itself where
/// it is one of those -- a disc copied under somebody's own name. What else
/// the folder holds is not the disc's.
fn disc_folders(at: &std::path::Path) -> Vec<std::path::PathBuf> {
    let inner: Vec<std::path::PathBuf> =
        ["BDMV", "bdmv", "BDAV", "bdav", "VIDEO_TS", "video_ts", "AUDIO_TS", "audio_ts"]
            .iter()
            .map(|n| at.join(n))
            .filter(|p| p.is_dir())
            .collect();
    if inner.is_empty() {
        vec![at.to_path_buf()]
    } else {
        inner
    }
}

/// The image of a disc folder: beside it, under the folder's name. Appended
/// to the name rather than `with_extension`, which would take a folder called
/// `2026.09` and write `2026.iso`, and put beside the folder by path rather
/// than by string: `out/` and `out/.` are the folder `out` too, and
/// `out/.iso` was inside the very folder the image is made of.
fn image_beside(at: &std::path::Path) -> Result<std::path::PathBuf> {
    let Some(name) = at.file_name() else {
        bail!("{}: an image goes beside the disc's folder, and this has nothing beside it", at.display());
    };
    let mut file = name.to_os_string();
    file.push(".iso");
    Ok(at.with_file_name(file))
}
