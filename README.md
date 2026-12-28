<div align="center">

# SmartCut

**Keep the recording. Lose the commercials.**

Cut commercials out of a TV recording without re-encoding it.

[![Release](https://img.shields.io/github/v/release/DeepRegular/SmartCut?style=flat-square&color=1f883d)](https://github.com/DeepRegular/SmartCut/releases)
[![License](https://img.shields.io/badge/license-GPL--3.0-blue?style=flat-square)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-Linux%20%C2%B7%20Windows-lightgrey?style=flat-square)](#download)
[![Core](https://img.shields.io/badge/core-Rust-dea584?style=flat-square)](rust/)

English ・ [日本語](README.ja.md)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/hero-dark.svg">
  <img src="docs/images/hero.svg" width="1000"
       alt="A recording with two commercial blocks in it, and under it the export: what you keep has closed up into one file that is copied byte for byte, with a rebuilt sliver at each seam">
</picture>

</div>

## What is SmartCut?

SmartCut is a desktop application for cutting Japanese TV recordings. Drop a
night's worth of `.ts` files onto it and it finds the commercial breaks for you.
You check the boundaries, cut, and export.

**What matters is how it exports.** A normal video editor takes the whole file
apart into pictures and builds it again from scratch. That takes time, and every
frame comes out slightly worse than it went in.

SmartCut does not do that. Video is stored as **key frames**, which are complete
pictures, and frames that hold only what changed since the last one. Cut on a key
frame and the rest of the file can simply be **copied, byte for byte**. Only the
few frames caught between key frames at a cut point have to be rebuilt.

On real broadcast recordings, **more than 99% of the output is an exact copy of
the input** — and when the cuts land on key frames, which commercial breaks
usually do, nothing is rebuilt at all.

This technique is called **smart rendering**. SmartCut applies it to the video,
to the audio, and to the subtitle and programme-information streams a Japanese
broadcast carries alongside them.

## Why SmartCut?

**No quality is lost unnecessarily.** Re-encoding a two-hour recording makes
every frame in it slightly worse. SmartCut touches a few dozen frames at most,
and often none at all.

**It is fast.** Copying bytes is limited by your disk, not your processor. A
30-minute recording is written out in well under a minute.

**Broadcast recordings come through intact.** Captions, programme information,
the station name, the data broadcast behind the d button, both languages of a
bilingual broadcast, interlacing and 2:3 pulldown all survive. The output still looks like a recording, so it opens in
whatever you already use for recordings.

**A night's cuts can leave as a disc.** Not only as files. SmartCut can write a
BDAV folder — the same shape a recorder writes to a BD-RE — with each programme
under the name it went out under, the channel it came off, the night it was
recorded, what the broadcaster said it was about, and a chapter point wherever a
commercial break was taken out. Ask for it and the finished disc is wrapped in a
**`.iso`** a burner can take. See [Writing a disc](docs/technical/bdav.md).

**A night that will not fit on one disc can be made to.** The gauge on the
output settings screen draws what the list comes to against the disc, and
where it will not fit the pictures are written back smaller until it does.
**Nothing is decoded.** The quantiser is made coarser and the coefficients
that cost more bits than they are worth are dropped, so the GOPs, the
timestamps, the motion vectors, the sound, the subtitles and the programme
information all survive untouched. MPEG-2 recordings; see
[Fitting a disc](docs/technical/transrate.md).

**You can place a cut by the subtitles.** The editor's preview will draw them
over the picture (off by default): a broadcast's ARIB captions as characters, at
the position and colour the broadcaster asked for — including the ones the
broadcaster sends as dots rather than as characters, such as the arrow that
carries a line onto the next one — and a disc's, PGS and a DVD's subpictures, as
the pictures they are. Whether a seam lands in the middle
of a line is not something the picture alone will tell you.

**And by the sound, and by the pixels.** A level meter stands beside the preview:
what is being heard while something plays, and the frame under the playhead while
nothing does, so the silence at a junction can be walked up to a frame at a time.
`Z` opens a magnifier showing part of the picture at the recording's own pixels --
the interlace comb that a preview scaled to the window takes out with it.

**Commercial breaks are found for you.** SmartCut uses three independent
clues: the marks the broadcaster puts in its own subtitle stream at every
switch, runs of silence, and whether the station logo is on screen. It places
the marks; **you** decide what to cut.

**Blank and silent stretches are found too.** A pass apart from that one:
nothing is ranked and nothing is grouped, the stretches go on the timeline as
they were found, and a keyframe goes at each end of each. A junction is
usually a few black frames and about a second of silence, so these are what to
look at wherever the detection above missed one.

**It handles a whole evening at once.** Drop in twenty recordings, press
`Ctrl+A` then `Ctrl+D`, and come back later. Reading, detection and editing all
run at the same time, so a batch never stops you from working.

**And it writes them out with nobody in the room.** Line up saved projects in
a queue and the **batch tool** writes them one after another. The tool is a
window and a process of its own, so closing the main window does not stop the
queue, and a job that fails does not stop the ones behind it. It can put the
machine to sleep or shut it down when the queue is empty. See
[handling a whole evening](docs/user-guide/batch.md#an-overnight-queue-of-projects).

## 30-second demo

<img src="docs/images/demo.gif" width="1000"
     alt="Two commercial blocks being removed from a recording in the SmartCut editor">

Two commercial blocks are removed from a 3 minute 45 second recording:

- **134.41 seconds copied bit-for-bit, 0.47 seconds re-encoded**
- **14 frames out of 6743 were touched at all**

The clip is a practice recording built by
[`tests/make_demo_media.sh`](tests/make_demo_media.sh) out of ffmpeg's own test
sources: colour cards, a fake station logo and a 15-second commercial grid. No
broadcast material is involved.

Here is the same idea as a diagram. For each range you keep, only the parts that
stick out past the key frames have to be rebuilt:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/seam-dark.svg">
  <img src="docs/images/seam.svg" width="1000"
       alt="One kept range across a row of pictures: the head, before the first key frame the copy can start at, and the tail, after the last one it reaches, are re-encoded; everything between them is copied byte for byte">
</picture>

A 22-minute export of 5 ranges, placed by the automatic commercial detector,
came out **bit-identical across all 40589 frames**.

## Download

Builds are on the [Releases page](https://github.com/DeepRegular/SmartCut/releases).
Every build bundles FFmpeg, so there is nothing else to install.

| Platform | File | Notes |
|---|---|---|
| **Linux** | `SmartCut_0.9.24_amd64.AppImage` | Make it executable and run it |
| **Linux** | `SmartCut-0.9.24-linux-x86_64.tar.gz` | Unpack and run `./smartcut`. Use this if you would rather not deal with FUSE |
| **Linux (Debian/Ubuntu)** | `smartcut_0.9.24_amd64.deb` | `sudo apt install ./smartcut_0.9.24_amd64.deb`. About 32 MB, because GTK and WebKitGTK come from your system. Add the [APT repository](https://deepregular.github.io/smartcut-apt/) and `apt upgrade` takes later versions |
| **Linux (Flatpak)** | `SmartCut-0.9.24-x86_64.flatpak` | `flatpak install --user https://deepregular.github.io/smartcut-flatpak/smartcut.flatpakref`, and `flatpak update` takes later versions; an install from the Releases file does too. The runtime (GNOME 50) comes from Flathub. The command-line tool is `flatpak run --command=smartcut-cli dev.smartcut.app` |
| **Windows** | `SmartCut_0.9.24_x64-setup.exe` | Installer. The command-line tool, `smartcut-cli.exe`, goes into the same folder |
| **Windows** | `smartcut-portable-x64-0.9.24.zip` | Unzip and run `smartcut.exe`. The command-line tool is `smartcut-cli.exe` |

**Requirements.** The AppImage and the tar.gz need glibc 2.35 or newer, which
means Ubuntu 22.04, Debian 12, Fedora 36 or later. The `.deb` is for Ubuntu 22.04
or later and Debian 13 or later. The Flatpak runs on any distribution with flatpak,
and keeps its settings and queue in `~/.var/app/dev.smartcut.app/`, apart from the
other builds. The `.deb` installs the GUI as
`smartcut` and the command-line tool as `smartcut-cli`, which on Windows is
`smartcut-cli.exe`. The Windows builds are
x64 only and need the WebView2 runtime, which ships with Windows 11 and is
already present on nearly all Windows 10 machines.

**Updates.** From 0.9 on the AppImage, the tar.gz and both Windows builds update
themselves. A few seconds after the start SmartCut looks for a newer release on
GitHub, and when there is one the SmartCut button in the corner gets a blue dot;
nothing is downloaded until you choose the update from its menu, and the files are
replaced only once their signature has checked out. 環境設定 > 更新 (Preferences >
Updates) turns the check off. The `.deb` and the Flatpak update through
`apt upgrade` and `flatpak update`. From 0.8.x, replace it by hand once.

To build from source, see [Building](docs/technical/building.md).

## Quick start

### With the GUI

1. **Add your recordings.** Drag them onto the window, or use **＋ Add files**.
   Each row is filled in the moment the file lands, and the preparation runs
   behind it. You can open a recording before it has finished being read.
2. **Find the commercials.** Press `Ctrl+A` to select everything, then `Ctrl+D`.
   SmartCut works through the list and marks the start of every commercial block
   and every point where the programme resumes.
3. **Cut.** Double-click a recording to open the cut editor. The marks are
   already in place: click the one at the start of a break and press `I`, click
   the one where the programme resumes, press `←` then `O`, and press
   **✂ Cut**. Press **OK** when you have finished with that recording.
4. **Check the settings.** The output settings tab applies to the whole list:
   where to write, which format, and what to do with the sound.
5. **Export.** The export tab writes the whole list, top to bottom.

You can save the list at any point with `Ctrl+S`, and it comes back next time
with your cuts intact. There is a full walkthrough with screenshots in
[Using the GUI](docs/user-guide/gui.md).

### From a disc

SmartCut opens a disc as it is — as a folder, or as an `.iso` that never needs
mounting. It reads both halves of the Blu-ray specification: **BDAV**, what a
recorder writes, and **BDMV**, what a pressed disc is. It reads **DVD-Video**
too: the titles, how long each one runs, the chapters the disc set, and the
audio and subtitle tracks it declares.

Drop a disc on the window and SmartCut asks which of the recordings on it you
meant, and which of their tracks to take. That question is worth asking: a
pressed season set holds twelve episodes among fifty logos, warnings and menu
loops, and the disc calls all sixty-two of them `000NN`. The ones likely to be
programmes are ticked for you.

**Opening one is instant.** A disc keeps its own list of the places playback can
start from, so SmartCut reads that instead of examining the whole recording: a
UHD title of 81 GB and 2 hours 34 minutes went from 8 minutes 45 seconds to
under a second. Audio languages come off the same list, so cutting a bilingual
disc leaves an output that still says which track is which.

Cuts are written next to the disc under the programme's name. The chapters the
disc set are already on the timeline as marks, and on a Japanese recording they
are frequently the commercial breaks themselves.

```bash
smartcut Anime.iso                      # what is on it
smartcut Anime.iso --title 2 --cut 8.0-20.0 -o out.ts
```

Encrypted discs are out of scope. See [Reading a disc](docs/technical/disc.md)
for how a disc is read and what SmartCut does not do with it.

### From the command line

```bash
smartcut input.ts --keep 5.3-12.7 -o out.ts   # keep this range
smartcut input.ts --cut 8.0-20.0  -o out.ts   # drop this range
smartcut input.ts --analyze                   # show the plan, write nothing

smartcut input.ts --analyze --detect-cm --logo  # list the commercial candidates
smartcut input.ts --analyze --scenes            # list the scene changes

smartcut input.ts --cut 8.0-20.0 --bdav ~/disc  # onto a disc rather than into a file
```

`--keep` and `--cut` can be repeated, and accept `1:23:45.6` as well as plain
seconds. Every option is listed in
[Using the command line](docs/user-guide/cli.md).

## What it can read and write

**Files it can open:** `.ts` `.m2ts` `.mts` `.m2t` `.mp4` `.mkv` `.webm` `.mov`
`.m4v` `.vob` `.mpg` `.mpeg` `.m2p`, plus discs — Blu-ray (BDAV or BDMV) and
DVD-Video, as a folder or as an unencrypted `.iso`, read where they lie.

A DVD stores one continuous stream in pieces of about a gigabyte, because the
format required it. SmartCut joins the pieces back together and takes the part
you asked for out of them, without unpacking or copying anything first. The cut
comes out as a transport stream: putting it back into a DVD's own shape would
mean writing several kinds of table SmartCut does not write.

**Files it can write:** MPEG-TS, M2TS, MP4, Matroska, WebM, QuickTime — or a
**BDAV disc**, a folder of recordings with an index a player reads as a list of
programmes, optionally wrapped in a `.iso`. By default the output uses the same
format and folder as the input. An MP4, Matroska, WebM or QuickTime file gets a
chapter where each kept range begins and on every mark that survives the cut,
and a recording can be divided into parts by count, length or size.

**Several recordings into one file.** Tick one box on the output settings
screen and the list is written as a single output instead of one per row —
two halves of a film, twelve episodes, the same broadcast recorded twice.
Everything that matches is smart-rendered exactly as it would be on its own,
so joining twenty recordings costs what cutting twenty of them costs.

A recording that does *not* match — another size, another rate, another codec,
another sound — is written afresh to fit the one you chose as the **master**,
which is what makes a list of clips off different sources joinable at all.
Only that recording's pictures are re-encoded -- where it is the sound that
differs, the joined file's sound is, from end to end -- and the run says which
of them and why before it writes a byte.

**Transitions** can go at the joins: a fade through black or white, a dissolve,
a wipe or a slide from any of the four sides, over as long as you like up to
thirty seconds and shaped by any of twelve easing curves. A still image can be
laid over the crossing. This is the one thing here that is not smart rendering
— a transition is pictures that are in neither recording, so its seconds are
written afresh — and that is exactly why it is offered at the joins and
nowhere else. The sound has its own two settings at each join: how long the
clip that is ending takes to fade out, and how long the next one takes to come
back.

**Video:** H.264, HEVC, MPEG-2, MPEG-4 Part 2, VC-1, VP9, AV1. Interlaced
material stays interlaced, and 2:3 pulldown is handled properly rather than
flattened.

**Variable frame rate** is handled as what it is: a picture is on screen
until the next one replaces it, not for however long its own header says it
is worth. A screen capture that holds a frame for a minute keeps that minute,
a range that ends inside a hold still lasts as long as it was asked for, and
a range that falls entirely inside one is the picture that was up, shown for
the whole of it.

Recordings vary the other way too — a 23.976 programme with a second of 59.94
in it for the credits, which is how a lot of what is downloaded is authored —
and there the output timeline is built on the rate the material was made at
rather than on the average of the two, finely enough to hold the fast
stretch. Measured on a 24-minute programme of that shape: three ranges came
out with all 6294 of their pictures and no gap wrong by more than 0.6 ms,
where before eleven pictures were dropped outright.

None of it changes what a constant-rate recording does.

**4K HDR10** cuts too. The few pictures rewritten at a boundary carry the
recording's own HDR settings, so the picture does not visibly shift partway
through — including the backward-compatible way a 4K broadcast signals HLG,
where two parts of the stream say different things on purpose.
**Dolby Vision** is copied intact wherever the pictures are copied, and in the
common kinds of recording (profiles 5, 8.1 and 8.4, an iPhone's among them) the
pictures rewritten at a boundary carry it too. In the others they cannot, and a
cut that has to rewrite any says so: where the recording's base layer stands on
its own, it gives Dolby Vision up throughout rather than dropping it only at the
seams. A join of Dolby Vision with other clips, or one with a transition, is not
marked as Dolby Vision.
Which file it goes into matters too: a `.mp4` or a `.mkv` still says it is Dolby
Vision, and so does a `.ts` cut from a `.ts` that does. A `.mov` cannot, even
where the recording is one (an iPhone's clip); the cut says so, and writing it
as `.mp4` keeps the mark.

**VP9 and AV1** are cut the same way as the rest, which took less than it
looked like it would. Neither carries a parameter set the way H.264 does: a VP9
key frame states its own size and colour in the clear, and every AV1 encoder
measured here writes a sequence header in front of every key frame. So the
recording's own pictures follow a rewritten opening without anything having to
be patched between them. Measured on a 1080p VP9 recording with Opus sound, a
range that begins and ends mid-GOP comes out with 83% of its pictures the
recording's own bytes.

The one thing that had to be said outright is **which** AV1 encoder writes the
seam. Left to libavcodec it is libaom at its slowest setting, which spends 348
seconds on two seconds of 1080p; SmartCut asks for SVT-AV1 instead, which
spends four, and falls back to rav1e and then to libaom on a build that has no
SVT. The difference in what comes out is two thousandths of a decibel.

**VC-1 is a special case.** Most Blu-rays pressed before about 2010 were written
in it, and there is no VC-1 encoder anywhere — not in FFmpeg, not on a graphics
card. So SmartCut carries its own, purely for the frames at the ends of a range.
It writes whole pictures only, which is all a joined fragment needs and only a
small part of the format. Those pictures cost more bits than the ones they
replace, but a fragment is under a second long, so the trade is worth making.
Everything else is copied byte for byte as usual.

**Audio:** AAC, AC-3, E-AC-3, MP2, MP3 and a Blu-ray's linear PCM are all smart
rendered. Every track in the file is cut separately, so a bilingual broadcast
keeps both languages.
5.1 can be folded down to stereo, and the sound can be written as a different
codec entirely — AAC, AC-3, DTS or linear PCM — although that leaves no frame to
copy, so the whole track is rebuilt. The same is true of changing the sample
rate. The fold is chosen per row and per track, so the 5.1 film in a list can
go to stereo while the broadcast beside it is left alone.

**Sound only**, at the foot of the container list, writes the sound of the cut
— ranges, joins and fades — as an audio file, without reading or writing a
single picture.

The output settings screen only offers combinations that **can actually be
written**: a rate a codec does not support, or a bitrate below what its frames
need, is greyed out there rather than discovered at the end of an export.
A disc's lossless audio — DTS-HD and TrueHD — is carried byte for byte and never
re-encoded.

**Broadcast extras (when writing a `.ts`):** captions are carried across byte
for byte, and so is the **crawl** — the line a station writes across whatever is
on air, for an earthquake or a vote count — which travels on a stream of its own
and stays on one. A caption line already on screen where a range begins is
written again at its start, with only the time it has left to stay up changed.
A **4K** broadcast writes its subtitles as XML rather than as
ARIB characters; those are carried too, with the times moved *inside* each
document, since that is where a 4K recorder puts them. Programme information, the
station name and the broadcast clock are put back afterwards, and every stream
goes back where it arrived. **Data broadcasting** — what is behind the blue
button — is carried too: it cannot go through the muxer at all, so its packets
are taken out of the recording and dealt back into the finished file byte for
byte, and a receiver reassembles the same pages. `--no-data-broadcast` leaves it
out, which is worth asking for when size matters more than the pages: a carousel
is between a hundredth and a fifth of what a multiplex spends.

**A disc's subtitles (when writing a `.ts` or `.m2ts`):** a Blu-ray draws its
subtitles rather than writing them, so what travels is a picture spread over
several packets that mean nothing apart from one another. Those are carried
across whole, and both ends of every kept range are mended: a subtitle that
was already on screen when the range opens is put up again at its first
frame, and one still on screen when the range ends is taken down, instead of
standing there into the next scene. See
[the subtitles a disc draws](docs/technical/disc.md#the-subtitles-a-disc-draws).

**Inside the cut, or beside it.** A DVD draws its subtitles the same way and a
transport stream has nowhere to put those, so they are **converted** by
default: written as the kind a Blu-ray carries, the same pixels and the same
colours, so the cut is one file with its subtitles inside. Two other answers
go for either disc, and both put the subtitles next to the cut instead —
**`.idx` and `.sub`**, the VobSub pair every player and subtitle tool already
reads, or **`.sup`**, the display sets themselves, which is a Blu-ray's
subtitles byte for byte. Either way both ends of every kept range are mended,
and beside is the one way an `.mp4` of a disc keeps its subtitles at all. See
[a disc's subtitles, inside the cut or beside it](docs/technical/disc.md#a-discs-subtitles-inside-the-cut-or-beside-it).

One video track per file. See
[known limitations](docs/technical/validation.md#known-limitations) for the full
list.

## Why is this harder than it looks?

"Find a key frame, cut there, join the pieces" is the obvious approach, and it
does not work. Every one of these was hit for real while building the prototype,
and every one has a test pinning the reproduction:

- **The parameter sets do not match.** A re-encoded fragment's SPS cannot be made
  bit-identical to the original encoder's, and an MP4 `avcC` box holds only one
  set. Join the pieces naively and half the output is decoded with the wrong one.
- **Key frames cannot be found by decoding.** `ffprobe -skip_frame nokey` misses
  the access points in open GOPs, because the decoder cannot output an I picture
  whose references are absent. On the first test material it found 3 of 10.
- **Leading pictures.** Pictures that come after an I picture in decode order but
  before it in display order reference the GOP that just ended. Whether they can
  simply be dropped depends on whether the codec allows them to be reference
  pictures — and MPEG-2, H.264 and VC-1 each answer differently.
- **Seconds are the wrong unit.** Under `-c copy` a duration is measured against
  the DTS, which runs ahead of presentation time by the reorder depth. 180 frames
  came out as 182.
- **Audio has no GOP structure,** so its frames never land where the video's cut
  does.
- **The picture order counts either side of a splice are not one another's.**
  A decoder hands pictures back in that order, and the two sides of a seam were
  numbered by different encoders. Where they overlap, one picture of the outgoing
  scene comes back a frame *after* the incoming one.

There are eleven of them, in [the pitfalls](docs/technical/algorithm.md#pitfalls),
in the order they were hit. If you read one page of the documentation, make it
that one.

## How safe is it?

**Your original file is never modified.** SmartCut only reads it. The output
goes to a new file, by default in the same folder with `cut_` in front of the
name.

**Most of the output is provably identical to the input.** The copied parts are
byte-for-byte the same bytes. That is not an estimate — it is what copying
means.

**The rebuilt parts are measured, not assumed.** The test suite decodes the
output and compares it against the source frame by frame. Against real
broadcast recordings:

| Material | Result |
|---|---|
| Terrestrial NHK E-Tele (MPEG-2 1440x1080i) | 899/899 frames, 98.2% lossless, interlacing preserved |
| BS11 (MPEG-2 1920x1080i) | 899/899 frames, 98.2% lossless |
| AT-X (MPEG-2 1440x1080, 2:3 pulldown) | 719/719 frames, 99.9% lossless, pulldown pattern preserved |
| A 22-minute commercial cut, 5 ranges | 40589/40589 frames, **100% bit-identical** |
| A Blu-ray in VC-1 (1920x1080i animation), 10s between key frames | 308/308 frames, 90% of the video byte-identical, the rest rewritten at 48 dB |
| A Blu-ray in VC-1 (1920x1080p film, heavy grain), same 10s | 246/246 frames, 90% byte-identical, the rest at 45 dB with the grain intact |

**The GUI shows you the result before you commit to it.** The plan under the
timeline is the one the engine will actually carry out: how much is copied, how
many frames are rebuilt, and, unfolded, which ranges each of those is. If it says "Video
completely lossless", not one frame will be re-encoded.

**"100%" is never rounded up.** Two rebuilt frames out of 40000 rounds to 100.0%
in ordinary arithmetic, and that is exactly the number a smart renderer must
never print. SmartCut shows the frame count instead, and writes 100% only when
it means it.

Full results, including the bugs found along the way and the limits inherent in
the approach, are in [Validation](docs/technical/validation.md).

## Under the hood

The engine is one Rust crate. The GUI and the command-line tool are two front
ends onto it: neither of them decides anything about a cut.

```
             gui/                          rust/crates/cli/
  ┌──────────────────────────┐   ┌──────────────────────────┐
  │  Tauri v2, vanilla JS    │   │  smartcut-cli            │
  └────────────┬─────────────┘   └────────────┬─────────────┘
               └───────────────┬──────────────┘
                               ▼
  ┌─────────────────────────────────────────────────────────┐
  │  rust/crates/core — smartcut-core                       │
  ├─────────────────────────────────────────────────────────┤
  │  opening a source    input  netpath  index  seek_index  │
  │                      proxy  thumbs                      │
  │  the cut itself      plan  bitstream  cut  audio  adts  │
  │  the broadcast       si  arib  caption  series  text    │
  │  finding the breaks  cm  logo                           │
  │  discs, both ways    disc  dvd  udf  bdav  udfw restamp │
  │  fitting a disc      fit                                │
  │  subtitles           pgs  vobsub  subs                  │
  │  the editor's view   preview  playback_audio            │
  └────────────┬───────────────────────────┬────────────────┘
               ▼                           ▼
  ┌──────────────────────────┐   ┌──────────────────────────┐
  │  FFmpeg  libav*          │   │  rust/crates/vc1         │
  │  demux, decode, encode   │   │  intra-only VC-1 encoder │
  │                          │   ├──────────────────────────┤
  │                          │   │  rust/crates/mpeg2       │
  │                          │   │  writing the pictures    │
  │                          │   │  smaller without         │
  │                          │   │  decoding them           │
  └──────────────────────────┘   └──────────────────────────┘
```

### Why trust the implementation?

Because it is written twice.

The `smartcut/` directory holds a Python implementation of the same algorithm.
It is not a prototype left lying around: it is what pinned down the algorithm and
its pitfalls in the first place, and it is kept as a **reference implementation
and test oracle**. Both implementations are put through the same frame-hash
verification, and both have to report the same lossless ratio on the same input.

```
                        the algorithm
                              │
              ┌───────────────┴───────────────┐
              ▼                               ▼
   smartcut/        (Python)        rust/crates/core   (Rust)
   reference implementation         the one that ships
   planner · renderer ·             plan · cut · audio ·
   bitstream · probe · verify       bitstream · ...
              │                               │
              ▼                               ▼
     tests/run_tests.sh              tests/run_rust_tests.sh
              │                               │
              └───────────────┬───────────────┘
                              ▼
               the same frame-hash comparison
              against the same real recordings
                              │
                              ▼
                  identical lossless ratios
```

An engine change the oracle disagrees with does not get to be called correct.
That is the whole reason the Python is still there.

`tests/` holds the 30 end-to-end suites and 576 checks both sides are run
through. See [Rust core](docs/technical/rust-core.md) for what lives in each
module, and [Design notes](docs/technical/design.md) for why the split is shaped
this way.

## Documentation

The documentation is in two parts. Every page exists in English and Japanese;
the switch is at the top of each one.

**[→ All documentation](docs/README.md)**

| | |
|---|---|
| **User guide**<br>How to use it | [Using the GUI](docs/user-guide/gui.md) ・ [Commercial detection](docs/user-guide/cm-detection.md) ・ [Working through a batch](docs/user-guide/batch.md) ・ [Projects](docs/user-guide/projects.md) ・ [Using the command line](docs/user-guide/cli.md) |
| **Technical**<br>What it does inside | [Algorithm](docs/technical/algorithm.md) ・ [Validation](docs/technical/validation.md) ・ [Audio](docs/technical/audio.md) ・ [Broadcast TS](docs/technical/broadcast-ts.md) ・ [Commercial detection internals](docs/technical/cm-detection.md) ・ [Reading a disc](docs/technical/disc.md) ・ [Writing a disc](docs/technical/bdav.md) ・ [Fitting a disc](docs/technical/transrate.md) ・ [Rust core](docs/technical/rust-core.md) ・ [Design notes](docs/technical/design.md) ・ [Building](docs/technical/building.md) ・ [Distribution](docs/technical/distribution.md) ・ [Compatibility](docs/technical/compatibility.md) |

## License

[GPL-3.0](LICENSE).

x264 and x265 are GPL, and linking against them makes the whole application GPL.
A hardware encoder (NVENC, QSV, VideoToolbox, AMF) is used only for making
proxies. The seams are always re-encoded in software, because they have to be
written to the recording's own parameter sets. If you intend to distribute
commercially, patent licensing for H.264 and HEVC needs separate consideration.
