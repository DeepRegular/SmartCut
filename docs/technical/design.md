# Design notes

[← Documentation](../README.md) ・ [← SmartCut](../../README.md) ・ [日本語](design.ja.md)

This page covers why SmartCut is built the way it is: the architecture decision, the
licence position, and the implementation of the GUI — the filmstrip, the seek index,
the proxy, playback, and the two languages.

For how to *use* the GUI, see [the user guide](../user-guide/gui.md).

## A Rust core with a Tauri GUI

The decision was a Rust core driving libav directly, with a Tauri front end.

**The core** does demux, packet selection and mux through `ffmpeg-next`, the
libavformat and libavcodec bindings. That buys three things over the Python
prototype's approach of shelling out to ffmpeg:

- Timestamps are assigned by us, so the seam problem disappears by construction.
- `nal_ref_idc` can be read straight off the packet, so the reference test does not
  have to sample one place in the file and assume the rest; for H.264 whose
  parameter sets travel in band, the reference lists of the pictures that follow can
  be built during the same scan as well
  ([pitfall 3](algorithm.md#3-leading-pictures--the-heart-of-the-open-gop-problem)).
- No intermediate files, and no repeated ffprobe passes.

**The GUI** is Tauri v2 plus vanilla JS. It runs on Windows, macOS and Linux, the
distribution is small, and a timeline UI is something web technology is genuinely good
at. It embeds the core as a crate, and the engine barely needed to change for it: the
first two additions were extracting a single frame and reporting progress, and the
thumbnail track and the proxy came later.

**The Python prototype is kept as a reference implementation and test oracle.**
`tests/run_tests.sh` (Python) and `tests/run_rust_tests.sh` (Rust) share the same
frame-hash comparison.

## Licence and patents

**SmartCut ships under GPL-3.0.** Of the two options described below, the software
encoders are the side that was chosen.

- **x264 and x265 are GPL.** Linking them makes the whole application GPL.
- The way around that is a **hardware encoder** — NVENC, QSV, VideoToolbox, AMF. Only
  partial GOPs get re-encoded, so the quality compromise is small and the licence
  situation is clean. The prototype can switch between them with `--video-encoder`.
- **SmartCut itself does not do that for the seams.** A seam has to be written to
  the recording's own parameter sets, which a hardware encoder gives no control over,
  so the seams are always re-encoded in software. Hardware encoders are used only for
  proxies (see [How the encoder is chosen](#how-the-encoder-is-chosen)).
- The **patent licences** for H.264 and HEVC (MPEG LA, Access Advance) need separate
  consideration for commercial distribution.

## Four screens, and the windows beside them

The screens are split along the order the work goes in. TMPGEnc MPEG Smart Renderer 6,
the reference, has the same shape — including **the cut editor being a window of its
own**.

The list window's three screens are tabs, and only one is up at a time. They are
**stages you pass through**, not panels laid side by side.

**Cutting is not among them, because it is not something settled once for the whole
list; it is done to one clip at a time.** As a tab it made the same window both the
list and the thing being edited, and there was no moment anywhere that meant "done with
this one". That moment is the OK button, and it belongs in a window of its own —
`editor.html`, built by `open_editor` on the Rust side.

`バッチ出力` is not among them either, for that reason turned the other way
round: it is a queue of saved projects written out one after another, which is
about many lists rather than about this one. It has no tab in the list window at
all. What that window does with the queue is put a list into it — the button
under 出力開始 — and open the tool, from the menu.

The tool is **a second process** — this same executable started with
`--batch`, which opens the same page. Its own process because that is the whole
of what a queue is for: one lined up at midnight has to go on being written when
the window it was lined up in is closed. And the same page because a job is run
the way a person runs one — open the project, wait for the list, press 出力開始 —
so it gets the disc pass, the image and the sidecars by driving the screens that
already do them, rather than by a second engine that would have to be kept in
step with the first.

**The tool's bar has no tabs, and the tool never leaves the queue.** It runs
one job at a time and the queue is the thing being watched, so the rows carry
the run. Each is a card after the reference tool's own batch window: a picture
off the job's first recording, then where the job writes — which is what a card
leads with, the folder being the first thing one job differs from the next by,
and worked out the way `outputBase` works it out, so that a project with no
folder of its own names the one its recordings sit in rather than saying it
has none —
then which project it is and what it holds, with the sentence the pass itself
is saying at the right of that line, and then the bar.

The bar is a box that fills in, and what stands in it is the numbers: elapsed,
percentage, estimated remaining. The sentence is not in there with them — it is
the length of a sentence, and the three numbers would be read past each other
to be found. It stops where the bar stops all the same: the card's lines are a
two-column grid with the 中止 in the second column, so the right edge of what a
row says and the right edge of its bar are the same edge by construction rather
than by a number kept level with whatever the button's label comes to.

Everything a row says in words is on that line above the bar, at the right:
what is being written while it is, and what state the row is in when it is not.
Which leaves the bar to mean one thing only — empty for a job that has not
started, as far along as it got for one that ran, full for one that is written
— rather than being a bar sometimes and a label the rest of the time.

The numbers outlive the run. A job's clock is frozen where the job ended, and
how far it got is carried across the two-second re-read of the queue file:
that file holds what a job *is*, and how long it took is about a run rather
than about a job, so a poll that took the file at its word would empty every
bar two seconds after the queue finished. The percentage is always drawn, for
the same reason the box has one line-height whatever is in it — a bar that
changed thickness between a job that is running and one that has finished
would be two different bars.

**Nothing stands at the foot of the screen.** A line saying which job is
running, and a bar saying how far the queue has got, were both being read off
the rows already: one of them is lit and says what it is doing, and the
counters above the list say how many are written. 完了後 is not on a screen
either — it is a standing answer about the machine rather than about a job, so
it folds out of the menu in the corner, where the rest of what is about the
program lives. What the foot does carry, and only while it is counting, is the
minute before the machine is put down.

What a card knows about a project it reads once per session and keeps in
memory, not in the queue file: the file holds what a job *is*, and this is
what it currently looks like. The picture costs a seek and a GOP
(`clip_glance`), so the jobs are looked at one at a time behind an already
drawn list.

What is on the bar is what can be said to the queue as a whole. `バッチ開始`
and `すべて中止` are two buttons rather than one that toggles, because they
are not the same act said backwards: stopping the lot is one of *two* ways to
stop something here. Beside them are ジョブ追加 and ジョブ削除, the latter with
its two bulk forms — the rows already written, and all of them — on a caret
hanging off it rather than as controls of their own.

**What is about one job is on that job's row.** Its own `中止` stands on every
row and is live only while there is something on that row to stop: the job
being written stops the way 出力中止 stops it — the recording in hand is
finished first — and the queue goes on to the next, while one whose turn has
not come is passed over when the loop reaches it. Either way it is waiting
again at the next start, because calling a job off is about this run and
deleting it is what the bar is for. Where it sits in the queue is on the row
too, under the right button and under the pointer that drags it, both following
the clip list's own — as does picking rows at all: plain, Ctrl and Shift mean
what they mean there, the picked rows carry the same ground, a press on the
empty part of the list lets them go, and five rows move and are taken out
together. Clicking a row means one thing in this program and not two. The job in
hand gave up its own ground for it, and was right to: a ground says picked, and
what a row is *doing* is said the way the clip list says it — on the row, in
the bar that fills and the sentence at the end of the line above; and the rest of what one job needs — the ends of the
queue, putting a written job back, opening its project or the folder it writes
into — is on that same menu, since none of it is about the queue.

The list window's own screens say the same thing about one list rather than
about a queue, and there the one button is right: 出力開始 before a run, 出力中止
during one, because a list being written has exactly one way of being stopped
and the pair would have spent its life with one half greyed out. Its neighbour
バッチに登録 is the other answer to a settled list, and it asks nothing on the
way: a job is a file, so the list is written — over its own file, or, where it
has none, as a copy in the queue's own folder under the first row's name — and
the tool is started over the queue it just landed in, a queue with nobody over
it being a queue nobody writes.

**The queue owns every project it runs.** Whether a job arrives from
バッチに登録 or from ジョブ追加, what is queued is a copy in a folder of the
queue's own, and that settles four questions at once. It is not written where
the cuts go, a `.scproj` nobody asked for left beside the recordings after the
job has run being litter. It is deleted with the row that named it — the
backend deciding which files those are by the folder they are in rather than
trusting a flag in the queue, since a queue that deleted whatever path it was
handed would be one removal away from deleting somebody's own project, and a
flag would have to be right in every queue ever written. The job does not
change under the queue when somebody edits the project they queued from, or
break when they move it. And the copy does not become the project the list
window is about: a title bar naming a file in a folder nobody can find, and a
保存 that wrote there instead of over the project that is open, would be the
price of saying so.

Registering is nonetheless a saving, and says so. The list is on disc after
it either way, and a window that went on claiming there was work to lose
would be wrong about work somebody had just put where they meant it to go. So
the project that is open is written first where there is one, exactly as 保存
writes it, and where there is none the copy is what there is to have been
saved and the `*` comes off for it. What that costs is worth knowing: an
untitled list registered and then taken out of the queue goes with the copy,
which is what 名前を付けて保存 is still for.

What the queue gives up for that is the one thing it had: a job it re-read at
midnight was a job that could be fixed by fixing the file. So the fixing moves
onto the row, where the job is. プロジェクトを開く hands the copy to a list
window told what it is holding — one flag on the command line — and there
バッチに登録 reads バッチを上書き and writes that file rather than making the
queue a copy of a copy. The tool is told, because what a row shows about a
project it read once and kept.

That one button comes off altogether in the tool, for the reason the settings
screens do: the list it is holding is a job out of the queue, and nothing
should be able to start or stop it but the bar and the row. The menu in
the corner goes the same way — the four items about a project, and the one that
opens a batch tool, are not things a batch tool has any business offering, and
neither are the keys that do the same. What is left of it there is 完了後,
環境設定 and the about box, which are about the program rather than about any
list: the tool is the process doing the cutting, so the answers on that panel
are its own.

The queue is a file in the config directory. The tool re-reads it every two
seconds and writes it as each job ends; the list window only ever *appends* to
it, which is a write that cannot disturb the row the tool is working on, so the
two need no turn-taking. What was appended is picked up as each job ends. A
heartbeat file beside it, refreshed every ten seconds and believed for thirty,
is how a second tool is refused while one is running. **The tool takes its own
heartbeat away as it goes**: telling somebody who closed the tool with the cross
and opened it again that there is already one running is a program that has not
noticed its own window close. The thirty seconds stay, because a tool that is
killed outright never gets to take anything away — the clock is still what
decides, and this is only the fast way out of it. What it takes away is its own
heartbeat alone, which is why the process id is written beside the time: a tool
wedged past the thirty seconds lets a second one start, and the first one
leaving must not then clear the second one's name off the door.

**A row still saying it is running is taken back to waiting as the tool
opens.** There is never a second tool over the queue, so a row that says it is
running the moment this one opens is running nowhere: it is where a tool went
away mid job. Back to waiting rather than to failed, because nothing about the
job failed — it is what 出力開始 does to every row that is not done — and the
note says why it is back, until the next start clears it. 実行中 is written
into the file for that reason: every other unfinished state goes down as 待機,
because a run is over when the process that was running it is, but a row left
mid job is the one thing the next tool has to be able to tell apart.

**A job that throws is a job that failed, and nothing more than that.** The walk
opens projects, waits for lists and drives the output screen, all of it code
written for somebody standing at the window, where a mistake is a message and
the next press puts it right. There is nobody here. So each job is walked inside
a `try`: what comes out of one is written on its row and the queue goes on to
the next, which is the whole of what this screen is for. The walk itself is
inside another, so that however it ends the queue stops saying it is running —
a queue that says it is running with nothing running is a queue whose バッチ開始
is switched off for good.

### A window keeps its own size and its own place

None of them holds the same kind of thing, so none of them wants the same
size. The list is rows and wants height; the editor is a picture over a timeline
and wants width; the tool is a queue somebody leaves in a corner while it runs;
the magnifier is parked wherever there is room — and where each one is put is
the same kind of answer. Having done it once, nobody should have to do it again.

The size is kept per **role** rather than per window label. The tool's window is
the list window's own `main` label, so labels would make the two of them one
entry — which is the one thing this is for. The roles are `main`, `batch`,
`editor` and `zoom`, and they live in `windows.json` in the config directory
beside the queue. `geometry.rs` is the whole of it.

A place is only used again if the screens there are now agree to it. A config
directory travels, a laptop is undocked, a second monitor is unplugged, and any
of those leaves a place that is nowhere; a window at nowhere cannot be dragged
back. What is checked is the corner of the title bar — the part a person takes
hold of — against the monitors as they stand. A place that fails is dropped for
the desktop's own placement, which is what these windows had before any of this:
the editor centres itself, and the tool asks for the middle once it is up. Both
of those stand down when the place was used.

What is written is what the window comes back to, not what it covered.
Maximizing arrives first as a resize to the whole screen, and the window says it
is maximized only after that, so by the time the flag can be read the covered
size and corner have already been measured; the step back at the flag is what
keeps them out of the file. Without it a window creeps a little larger and a
little further into the corner every time it opens.

The size is cut down to the monitor the window is opening on, and the cut-down
size is what is then watched and written back, so that one opening on the
smaller screen is all it takes to come right.

Two units, on purpose. The size is logical pixels, which is what the
configuration states the defaults in. The place is device pixels, because that
is what a desktop of two monitors at two scales is laid out in; logical
coordinates across it mean nothing.

The file is written once, on the way out. Dragging an edge is a hundred resizes
and none of them is worth a file.

### The input screen

```
Clips: 3   Total: 14 min 41 s                       [x use logo]
┌───────────────────────────────────────┬──────────────┐
│ 1 ┌────┐ demo_broadcast.ts                    [Smart]│ File input   │
│   │ ▤  │ 3 m 45 s (6743 frames) 1440x1080 29.97 fps  │ + Add files  │
│   └────┘ CM: logo+silence: 2 blocks / 00:01:30.09    │ Clip editing │
│          / 1 cut — output 00:02:45.20                │ ✂ Cut editor │
├───────────────────────────────────────┤ Detect CM    │
│ 2 ┌────┐ atx.ts                               [Smart]│ Stop reading │
│   │ ▤  │ 8 m 9 s (14683 frames) …                    │ Other        │
│   └────┘ detecting 39% — looking for a logo ▓▓▓░░░░  │ Move up      │
├───────────────────────────────────────┤ Move down    │
│ 3 ┌────┐ terrestrial_nhke.ts            [reading]    │ Select all   │
│   │ ▤  │ /home/kaz/media/terrestrial_nhke.ts         │ Remove clip  │
│   └────┘ seek index 63% ▓▓▓▓▓▓░░░░                   │ Remove all   │
└───────────────────────────────────────┴──────────────┘
 Quick properties — details of the one selected clip
```

Two things about it are worth noting, because both are consequences of Tauri rather
than of design:

- **Drag and drop is a Tauri event, not an HTML5 one.** Tauri intercepts the drag
  before the page sees it, so what is listened for is `tauri://drag-drop` and not the
  HTML5 `drop` event. That is also what makes a drop anywhere in the window count.
- **Reordering rows is built on the page's own mouse events**, for the same reason: a
  `dragstart` inside the page is no use when Tauri takes those first. The rows being
  carried go dim and a line shows where they would land; the whole selection moves, so
  five rows go to the top in one drag. `Esc` puts them back.

### SMB shares

A share path — given on the command line, dropped in from a file manager, or typed as
the output folder — is translated, before anything opens it, into **where this machine
has already mounted it**. `netpath` (`rust/crates/core/src/netpath.rs`) reads both kinds
of mount: the kernel's cifs ones, which `/proc/self/mounts` lists as `//nas/rec`, and
the desktop's gvfs ones, which are directories named `smb-share:server=nas,share=rec`
under the session's runtime directory. On Windows the UNC path is already the path, and
nothing is translated.

**Nothing is mounted here.** Mounting means handling a password, which belongs in the
desktop's keyring rather than in a cut editor. A share that is not connected is refused,
and SmartCut says where to connect it:

```
Not connected to \\nas\rec. Open smb://nas/rec in the file manager and add
it again. (shares connected now: \\nas\録画)
```

After the translation it is an ordinary path, so the packet scan, the seek index and the
output all go on without knowing a network was involved.

### Blu-ray discs (`disc.rs`, `udf.rs`, `input.rs`)

A Blu-ray arrives the same way a share does. Both halves of the specification
are read — BDAV, what a recorder writes, and BDMV, what a pressed disc is —
by one reader that is told which dialect it is looking at, because the two
differ in four places and agree everywhere else.

**This program identifies a recording by one string**: the list holds it, the
seek index and the proxy are cached against it, the output is written beside it,
and the demuxer is handed it. A recording inside a disc should not break that.

So a recording inside an image is named as though the image were a directory:
`/rec/Anime.iso/BDAV/STREAM/00001.m2ts`. `input.rs` walks that path back to the
point where it stops being a directory and answers with three things — the URL
to hand libavformat (a byte range, through the `subfile` protocol), the real
file to ask the operating system about, and the range itself. Nothing is
mounted. What a row is called, what a cut of it is called and where it goes are
all decided by the disc's own index.

A pressed disc is a list rather than a recording, and mostly not the film: 45
playlists naming 62 clips, twelve of which are episodes and fifty of which are
logos and menu loops. So its rows are deduplicated — one clip, one row — and the
window asks which of them were meant, and which of their tracks to take, before
anything is opened. That answer is given in PIDs, since a stream index does not
exist until a stream has been opened. See [Reading a disc](disc.md).

### Duplicates made a row and a recording different things

[Duplicating a clip](../user-guide/batch.md#4-splitting-one-recording-across-two-rows) puts the same recording
in the list twice. That made **a row and a recording different things**, so a row now
carries an `id`.

Everything about a row — the round trip to the editor window, what Cancel puts back,
which row an export's progress belongs to — is addressed by that id. `path` is left to
mean the file. Looking a row up by path with two of them in the list can hand you the one
that is not running.

A duplicate carries the cuts and the marks over, along with the index, the length and
whatever commercial detection found; all of those are the same file's answer, so a
duplicate costs no pass over the disk.

Output filenames gain `_1` and `_2` in list order when a recording is in the list more
than once. Remove one copy and the survivor gets its plain name back, because the number
is counted off the list each time rather than stamped on at duplication.

### A row can be told what it is called

A row is named after the file it came off, and that name is worth keeping: a broadcast
filename carries the date, the channel and the episode. It is not always the name the
*cut* wants. Twelve recordings that are about to be twelve episodes want 第1話 … 第12話,
and nothing in any of the files says so. So `F2` puts a field over the name where it
stands, which is what a file manager does.

What is typed is held beside the arrival name rather than over it. That is what lets an
emptied field mean "back to what it was called" rather than "called nothing", and it
keeps a disc's own programme name recoverable after a rename.

The name reaches everywhere the row is named: the list, the quick properties, the
editor's header and window title, the file a cut of it is written to, and the programme
on a BDAV index — where the output screen's own field still outranks it. On the way into
a filename it goes through the same substitution `filename` in `disc.rs` does to a
programme name off a disc: the characters a filesystem will not take become their full
width forms, because `第1話？` still reads and `第1話` is a different name.

### The background lanes, and an editor that stays open

There are five background lanes: **one walks the packets and builds the index, one
decodes the key pictures into thumbnails and scenes, one detects commercials, one finds
the flat black and white pictures and one finds the silences.** The first two run on
their own as a list fills; the other three are only ever started by somebody asking for
them. The user-level description is in [working through a batch](../user-guide/batch.md);
what follows is why they are shaped that way.

**The two flat detections are lanes apart rather than one lane doing both.** They answer
different questions and they do not cost alike: the silences are the sound alone, which
is seconds on half an hour of broadcast, and the flat pictures are every picture in the
recording decoded, which is a minute. Behind one lane, a list asked for the silences of
twenty recordings would wait behind twenty full decodes for an answer it could have had
while the kettle boiled. They do read the same file at the same time when both are
asked for, which on a share is where the cost is -- and that is the trade taken, because
over a share either pass alone is already the network being measured (67 seconds for the
sound against 76 for the pictures on the NAS this was measured on).

They are split because **their costs are different in kind.** The walk is disk-bound:
one core reading at a gigabyte a second and touching no decoder at all. The thumbnails
are CPU-bound: every key picture through libavcodec, on as many cores as the lane is
allowed ([`entrypool`](#one-picture-at-a-time-left-the-machine-idle-entrypoolrs)) — a
second or so a gigabyte of broadcast MPEG-2, ten on the 4K a recorder writes. A
detection is one core and a great deal of waiting, because libavcodec threads none of
what it reads — neither captions, nor audio, nor a logo.

**Running the walk and the thumbnails side by side rather than one after the other is
what makes the list quick.** Serially they added up: the walk read the whole recording,
and then the thumbnail pass read the whole recording again, and neither was doing what
the other was waiting on. Side by side, the walk runs ahead through the list while the
thumbnails follow it clip by clip, so **every row is filled in at disk speed** and the
decoding costs almost nothing on the clock, because it happens during reads it is not
holding up.

**The thumbnails follow the walk closely, on purpose.** They read a recording the walk
has just pulled through, so the second read comes out of the page cache rather than off
the disk again. Sweeping all the walks first and all the thumbnails afterwards was tried
and lost that: by the time a clip's pictures came up, three other recordings had washed
the cache through, and **the thumbnail passes ran 18% slower.**

There is room for the commercial lane because it is not a decoder. A second decoder on
the same cores would not be worth having; the walk reads packet headers, and a detection
threads nothing -- neither captions, nor audio, nor a logo. What contends for cores is
the thumbnail pass and the filmstrip, and that is what `WIDE_LANES` is really limiting.
The flat-picture lane is the second wide decoder, which is why that number is two and
not one, and it is the other half of why that lane is never started unless it was asked
for by name.

**No lane stops for the cut editor.** Sharing nothing is what makes that possible;
what makes it bearable is that the background passes take **only part of the machine** —
while that window is up the wide lanes divide half of it between them
(`background_threads`, on the Rust side).

**What the share costs, and what it was not able to buy.** The flat-picture pass was
measured on a four-core machine against a 24-minute 1440x1080 MPEG-2 recording off BS:
**36 seconds on every core, 46 on two, 72 on one.** So the background share — a quarter
of the machine, which is one core there — is twice the wall time, and that is the right
way round for a pass nobody is watching. What could **not** be measured on that machine
is the other side of the trade. Stepping the playhead twenty pictures at a time and
timing the decode behind it, the median came out at 39 ms and 57 ms on two *idle* runs,
against 49 ms with an unlimited pass running beside it and 49 ms with a one-core pass:
**the run-to-run noise is larger than the effect.** The mechanism says why. The stage and
the filmstrip ask for **one** core (`video_decoder_with(params, 1)` in `preview.rs`,
because frame threading holds the first picture back until its pipeline fills), and a
four-core machine has one to spare however wide the pass beside it is. Playback is the
exception and asks for every core (`Cores::All`): it reads ahead of what is on screen,
so a pipeline filling up is not a wait, and on one core a UHD disc's 4K HEVC came out at
21 pictures a second against the 23.976 it plays at. The share is worth
keeping for the machine where that is not true and for the promise the other lanes
already keep — not for a number this one could show.

**The editor's own menu line is a different question and gets a different answer: half the
machine** (`asked_for_threads`). There the person is watching a percentage count up, so
the background quarter would be the 72 seconds above against 36; half is 46, and the
half left over is more than the one core the picture under the pointer wants.

**A clip the list has not read yet can be opened in the editor too.** The editor makes
that pass itself, showing the recording as far as it has got (`prepare`). While the
editor has the clip, the index lane walks past that row; the index the editor writes
stays on disk, so when the editor closes and the lane takes the row up, it costs one
read.

**The queue shares nothing with the editor.** Indexing a clip, detecting its commercials
and writing it out all reopen the recording from the seek index on disk (`scan_cached`),
touching neither `Opened` nor `Thumbs` nor `Proxy`.

**`BatchStop` is a count per lane, not a flag.** A pass takes the number as it starts and
gives up when it sees a larger one. A flag would have to be lowered before the next pass
could start, and there is no moment to lower it in, because the other lanes are still
watching it. There is one count per lane, so that stopping one pass stops nothing else:
the walk and the thumbnails run **at the same time on different recordings**, and a stop
meant for one of them must not throw away the other's minutes of work. The two flat
detections are counted apart for the same reason one step further in -- a row taken out
from under the pictures pass must not stop a silence pass on another recording.

### Two reads, even on a share

The walk and the thumbnails read the same file twice, both of them end to end.
**Usually the second one is not a read at all.** The thumbnails follow the walk by about a
clip, so they read a recording the machine has just pulled through, and it comes out of
the page cache. A read that hits the cache reaches neither the disk **nor the wire**.

This was got wrong once. From the arithmetic — two passes across a share must be twice the
transfer — the path taken was decided by where the recording lived. Standing up a loopback
samba share, mounting it back over cifs and counting the bytes that actually crossed the
SMB connection (`Bytes read` in `/proc/fs/cifs/Stats`) said otherwise.

| Working set | Pipelined (two passes) | One read |
|---|---|---|
| 1.80 GB (fits in the cache) | **1.00x** | 1.00x |
| 9.02 GB (does not) | 1.29x | 1.00x |

**Where it fits, two passes put nothing extra on the wire.** Where it does not, they cost
1.29x rather than the 2x the arithmetic suggests, because most of the second read still
hits. And the measurement is a pessimistic one: server and client are the same machine
here and share one pool of memory, so a real NAS on the other end of the wire leaves the
client roughly twice the cache to work with.

Against that, what two passes buy is **every row filling in three to four times
sooner** — the index at disk speed, a second a gigabyte, rather than at decoder speed,
around four. On a local disk they are the faster of the two on total time as well.

So **the list pipelines, always.** The one-read path (`scan_with_pictures`) is still there
and `SMARTCUT_ONE_READ=1` selects it, because it stays the right answer for a narrower
pipe or for recordings larger than memory — and because having both is what made it
possible to measure one against the other.

### The container's own answer comes first

What `find_stream_info` can answer costs **thirty milliseconds whatever the file's
length**: how long, how big, how fast, what it is written in, what sound it carries —
everything on a row's own line. That used to sit behind the walk and the thumbnails, so a
folder of twenty recordings left its last row showing a path and a blank rectangle for
minutes. Now a sweep of `clip_outline` runs the moment the rows are made, and fills them
in alongside the picture from `clip_glance` (`fillFirstLook`).

**The walk's answer is always the better one.** Where the two differ is the length: a
program stream does not record its own, and libavformat has been seen to work out eight
seconds for an hour of DVD. `factsOf` takes the walk's answer where there is one and the
container's only until then, never the other way round.

**And the walk is not always what runs.** Opening a recording asks whoever already
knows: a recording on a disc has an entry point map beside it — the disc wrote one —
and an MP4 or a Matroska file carries a seek table of its own. `scan_cached_reporting`
tries the disc's index, then the container's, then the walk over the packets, which is
what answers for a transport stream because it has neither. On an 81 GB UHD title that
is the difference between under a second and eight minutes forty-five. A container
table is only taken where it covers the recording — reaching the end is not enough, and
a table with a hole in the middle of it is what a program stream's probe leaves behind,
so those leftovers are declined, [as on the command line](disc.md#the-containers-seek-table-has-to-cover-the-recording-not-just-reach-the-end).

### Between the two windows

The two windows are separate documents, so nothing passes between them but events. Three
steps:

1. the editor window says `editor-ready` once its page is up;
2. the list answers with `editor-open`, naming the clip and handing over whatever was
   done to it last time;
3. from then on the editor reports every change back as `editor-state`.

**Reporting as it goes rather than at the end is the point of it.** By the time the
window goes away the list already has everything, so closing it by the title bar's cross
loses nothing — it is the same as OK. Undoing, on the other hand, has to be said out
loud: only Cancel emits `editor-cancel`, and the list puts back the snapshot it took
before opening.

**Both ways out of that ask first, where there is anything to lose.** Cancel is aimed at,
but it sits beside OK; Escape is a reflex, and the hand that reached for it was as likely
putting a menu away. Either way what is dropped is an evening's cutting and there is no
taking it back. What the question is asked about is not the undo history: the
timeline is compared against the string it arrived as — the cuts, the marks, and the
tracks switched off — so undoing every cut back to the start closes on the first press,
and so does a window opened only to look. Marks that came with the recording move that
string rather than counting against it, which is the same `settling` the history is kept
clear with, and a detection landing while the window is open moves it too.

**A commercial detection is not undone by Cancel.** It is minutes of reading the
recording, started from the list as readily as from the editor, and the marks it leaves
are *its answer* rather than something anybody did to the clip in this session. So the
state the marks landed in becomes what cancelling goes back to. Without that, detecting
from the list and then opening the editor to look and backing out lost the marks — and
lost them for good, since the finding had already been handed over and would not be
offered again.

**The two flat detections are handed over the same way.** The list's lanes do not stand
aside for the editor, so either of them can finish while its clip is being cut — and that
window reads the cache once, on the way in, and does not look again. What lands after
that arrives as `flat-found` and goes up where the `≡` menu's own line would have put it:
the band, the marks Preferences asks for, and the sentence naming which pass answered.

That the window has gone at all is reported from Rust, by `on_window_event` as
`editor-closed`. The page that is being destroyed is in no position to say so itself.

**Both halves of the handshake are races, and both of them had to be answered.** A
listener is in the backend's registry only once the call that asked for it has been
there and back, so `editor-ready` said from the last line of the page could be said
while the answer still had nowhere to land. The answer was then dropped, and what was
on screen was a cut editor that never loaded a recording and had nothing to do but
close. So the registrations are waited for, and the question is asked again every half
second until the list names a clip. The other way round, `editor-closed` can arrive
after the next window has been asked for: close the editor and double-click another row
straight away, and the news of the first window going comes to the list down a different
road from the double-click. Acting on it there let go of the row that had just been
opened, and the new window then asked for a clip nobody was left to name. So a close is
passed over while a window is being built, and otherwise checked against `editor_up`,
which answers whether one is on screen at this moment.

### Projects: saved or not, worked out rather than remembered

What a project file holds is in [projects](../user-guide/projects.md). What is worth
setting down here is how "is there unsaved work" is decided.

It is answered by **comparing**, not by raising a flag. `shapeOf()` is what the project
would be if it were written this instant — the settings and, per row, the path and the
edit — as one string, and what was last written or read is kept beside it.

It is what would be written, not what is in force, which is where `outputSettled` comes
in: an output nobody has settled is not written, so it is left out of the shape too.
Otherwise walking onto the output settings screen — which fills a folder name in by
itself — would put a `*` in the title over a change no save would record and no save
could clear.

Nor does the shape count the order keys were built in (`shapeKeys`), or, in the edit,
what says nothing (`leanEdit`). Every key added to the edit since a project was written
arrives from the editor holding nothing — `poster: null`, `detectedWith: {cm: null, ...}`,
`flatRuns: []` — and is absent from the file, and the same edit arrives with its keys in
the order the editor built it, the backend passed it on, or the file had it. Compared as
written, a row of a project from an older version, opened and left with OK and nothing
changed, put a `*` up. So each object's keys are sorted, and in the edit a key whose value
is null, false, empty, or an object of nothing but those is left out. Arrays keep their
order and every element.

Only in the edit. Outside it, empty and absent are two answers: a description, channel or
date emptied on the output settings screen means "write nothing there", where absent means
"what the recording says". Read as the same, emptying one put no `*` up, and closing the
window lost it without asking.

A flag would have to be lowered again by everything that puts the work back where it was:
cancelling out of the editor, a clip added and then removed. The one place that forgets is
a program insisting there is something to lose when there is not, which is the state in
which people stop reading the question.

The comparison runs from the two places everything funnels through — `paintList`, which
every add, removal, reorder and duplication ends in, and the `editor-state` handler,
which repaints one row rather than the list — plus the output settings as they are typed.
That is a `JSON.stringify` of a few hundred bytes at each of three call sites — a few
kilobytes where the rows carry detections — against remembering to raise a flag at twelve.

Closing is the one part a page cannot do for itself. Rust keeps the answer in a `DIRTY`
flag — told, never asked, the same way the language is — and the list window's
`CloseRequested` calls `prevent_close` and emits `close-requested` when it is up. The
frontend puts the question and calls `quit` if it is answered; cancelling answers it by
doing nothing, which is why nothing is remembered about having asked. The question goes up
over an open cut editor or seam window too, and while files are being written (`RUNNING`,
told the same way): closed then, the run ended there with a file half written.

### The output screen shows the frames that get re-encoded

A smart render copies the recording byte for byte apart from the partial GOPs a cut lands
inside. Those few frames are **the whole of what this program can be blamed for**, which
makes them the one thing on that screen worth looking at. A poster frame would only repeat
what the list already said.

`clip_plan` works out the plan for one clip without opening the editor on it, and
`clip_thumbs` decodes a frame from the middle of each segment that is not a copy. The
*middle*, because the start is the join itself and what you want to see is the picture the
encoder had to invent.

**It is shaped like the cut editor's preview**, and made of the same CSS classes
(`.stage`, `.overlay`): one picture filling the stage with its numbers under it, so
changing how a picture is shown lands on both screens at once. What differs is only what
moves it along: the playhead there, the writing head here.

**There is no strip of them.** This screen is watched while it works rather than worked
in, and the question it is asked is "how is the part being written right now?". How many
there are in total is what the overlay's `1 / 4` and the line below are for.

The numbers are read off **the clock of the file being written**, not the recording's.

A clip whose cuts all landed on access points shows its own poster frame with "Nothing
re-encoded — the whole clip is copied losslessly" under it. Showing a poster there is not
a false claim: directly beneath it says that not one frame is being made again.

**When the run ends the stage stays where the head left it.** Idle, this screen speaks for
the clip about to be written first — and the moment the last clip is finished that is the
top of the list again, so the frame somebody had been watching the encoder make would be
swapped, at the very instant it was finished, for one from a clip written minutes ago. So
the last frame of the run is held: the clip finishing catches the stage up with the head
(`followWrite(1)`), and `renderOutScreen` leaves it there. It goes back to speaking for the
list at the next reason to — another run, or the screen being opened again — and the hold
drops by itself if the clip leaves the list or its cuts move, since the picture was worked
out for joins that would no longer be made.

## The cut editor

```
[Cut editor] full_ntv.ts
Lossless points: 3607  1440x1080  29.97 fps  interlaced (TFF)  audio  [x logo] [Detect commercials]
┌──────────────┬─────────────────────────────────────────────┐
│ Keyframes: 9 │                                             │
│ ┌──┐#01      │                  Preview                    │
│ │▤ │00:00    │                                             │
│ └──┘00.00    │           20   00:00:00.66                  │ <- big frame number and TC
│ ┌──┐#02 ✕    │      I frame — lossless point  sel 0-54111   │
│ │▤ │09:49    │                                             │
│ └──┘49.75    ├─────────────────────────────────────────────┤
│ ┌──┐#03 ✕    │ [GOP][GOP][GOP]▼[GOP][GOP][GO]▒▒  view GOP·6s│ <- one cell = one GOP,
│ │▤ │12:19    │  34.55 35.05 35.55 ┊ 36.06 36.56 37.06      │    the mark stays centred
│ └──┘19.90    ├─────────────────────────────────────────────┤
│    …         │   ▼      ▼        ▼   <- keyframes           │
│              │ ┌─────────────────────────────────────────┐ │
│              │ │███████ green = the output itself ██│███ ●│ │ <- playhead
│              │ └────────────────────────────────────┴────┘ │
│              │                      ↑ red line = a cut seam │
│              │  ◤[                             ]◥  <- IN/OUT│
│              │  ▏▏▏ ▏ ▏▏▏▏▏▏  <- scene changes              │
│              ├─────────────────────────────────────────────┤
│              │ ⚑Keyframe ⇤Scene Scene⇥ │ |◀ ◀| ◀ ⇤| [IN ✂Cut OUT] |⇥ ▶ |▶ ▶| │ Cut outside  Snap to lossless  ↺Undo ↻Redo  Clear all │
│              │ 20 / 54111  00:00:00.66   selection 0 - 54111 : 00:30:05.50 │
│              ├─────────────────────────────────────────────┤
│              │ █████████████████ blue = copy / orange = re-encode │
│              │ 20 / 44766 …  <- the counter counts the output too │
│              │ output 00:24:53.02 (2 intervals, 1 cut) — lossless copy 100.0% │
│              │ [video fully lossless] ─────────  [OK] [Cancel] <- corner │
└──────────────┴─────────────────────────────────────────────┘
```

The screen layout follows TMPGEnc MPEG Smart Renderer 6's cut editor. What was borrowed
is not the look but **the movements of the hand**, and above all not mixing two ideas
together.

### It comes up in three stages

This window used to show **its own name and nothing else** until the walk had finished.
The walk reads the whole recording — a second a gigabyte, and over half a minute for four
gigabytes across a share — and there was nothing to do for the length of it.

It comes up in three stages now, and each one waits only for what it actually needs.

| Stage | Waits for | Brings |
|---|---|---|
| 1 | `open_outline` (thirty milliseconds) | Length, size, rate, sound, codec; the timeline, the scrubber, the cards, the marks, **cutting itself**, the track list and commercial detection. The stage's picture comes from `glimpse` and the film strip's from `glimpses`, both approximate seeks |
| 2 | The walk (a second a gigabyte) | The lossless points, snapping, a GOP-divided filmstrip, exact stage pictures, the plan, playback |
| 3 | The picture pass (four seconds a gigabyte) | The filmstrip's pictures, the scenes, the hover |

**The marks come up in stage one too.** A `.keyframe` file beside the recording is a list
of frame numbers counted from the recording's first picture, so nothing can be placed from
one until that picture is known. That is what used to make them wait for the walk, and a
recording across a share showed no marks at all for half a minute. `outline()` now reads a
little of the front of the file and finds that picture itself (`first_picture`). It is the
same picture the walk calls `points[0]` — broadcast, disc and VC-1 material to hand all
agree — and `tests/run_index_tests.sh` watches that they go on agreeing. A megabyte or two
is read, so stage one costs what it cost.

**Cuts are held as times.** A cut made before the walk finished stands at the instant it
was made, and the points arriving never move it. What changes is only the answer to what
it *costs*: a cut that missed an access point re-encodes the few frames at its join, and
無劣化点へ吸着 — enabled once the points are in — makes it lossless. Measured, a cut made
during the walk came out as sixteen re-encoded frames, 99.9% lossless.

**Only two things are switched off in stage one.** 無劣化点へ吸着 has nothing to snap to,
and 再生 decodes continuously, so an approximate seek gives it no reliable start. Nothing
else waits.

**The plan is asked for once more when the open is over.** Every step above schedules the
plan panel while the window is still `opening`, and a plan asked for then can only be
answered 「読み込み中」. That was the last ask the panel ever got, so whether it settled came
down to whether the picture decode at the end of `pointsArrived` beat a 120 ms timer — on a
1440x1080 recording in a wide window it did not, and a recording that had been read through
sat under a band saying it was still being read, for as long as the window stayed open.
`openPath` asks again after the walk has been put in place.

**The pointer steps by frames in stage one; the picture under it does not.** `showFrame`
snaps the playhead onto the instant the picture that came back turned out to be at, so that
the counter and the picture can never disagree — and **that snap is only made once the walk
has been over the recording**. Before it, the stage is filled by a container seek
(`glimpse`), which lands on an entry point near the instant rather than on it: measured a
hundred seconds into four recordings, five to fifteen frames past the frame asked for on
broadcast material and thirty-nine on the one with the longest GOPs. Snapping to that turned
every press of 1 フレーム送り into a jump of a GOP — six presses during the walk landed on
frame 49 instead of frame 6 — and 1 フレーム戻る went *forwards*, because the entry point
nearest the frame behind is the same one ahead. So during the walk the pointer keeps the
frame it was moved to, the stage carries the nearest picture there is, and the overlay says
which it is (「I フレーム — 近くの絵（解析中）」). `pointsArrived` asks again for the frame the
pointer is really on, and from there the two agree exactly.

**A glimpse that comes back past the instant is asked once more.** A
transport stream is sought by decoding time, and an entry picture is decoded a
few pictures before it is shown, so a seek aimed at one lands on the pictures
decoded after it and the first entry picture from there is the next GOP's.
That is how a landing came out past its frame, and the first picture the stage
opens on did too: on 12 of 19 broadcast and disc recordings it
was the second GOP's, under a counter on frame 0, for the whole walk.
`glance_now` in [`preview.rs`](../../rust/crates/core/src/preview.rs) now
reads once more from a quarter of a second earlier, stopping at the first
packet decoded after the instant (`Glancer::at_until`), and takes that answer
where it is at or before the instant and is an entry picture, or the first
answer was not one either. The stage opens on the recording's first picture
(one VC-1 disc title still opens 0.2 s in), and elsewhere during the walk it
carries the entry picture at or before the frame rather than the one after
it -- except where that picture is one a cut took, as it can be on the first frame
after a cut: there `showFrame` in [`main.js`](../../gui/src/main.js) asks the
film strip's way (`glimpses`, which does not look back) and carries the kept
picture after the frame. Up to 0.8.34 it carried the one after. The second read costs a seek:
about a megabyte and a half more a glimpse on broadcast material, and a few
per cent on a pressed disc whose entry pictures stand seconds apart, since it
reads no further than the instant. Only the stage's `glimpse` does this; the
film strip's cards (`glance_run`) and the list's pictures are read as before.

**An entry picture is one that stands on its own: typed I, or flagged a key frame
by the decoder** (`stands`). The second is an interlaced VC-1 disc's entry
picture, an I field and a P field, which libavcodec types P. Waiting for an I
there read on to the next picture that was I in both fields: on a 1080i clip,
asks at two entry points were answered up to 10 s past them, and on a pressed
disc's interlaced title each glimpse took 2 to 13 seconds. Every other decoder
flags a key frame only on an I picture or a recovery point, so nothing else
changes. This one holds wherever a glance
waits for an entry picture -- the stage, the film strip's cards found by seeking
(`glance_run`) and the list's pictures.

**And where no entry picture has been found by then, one more read starts two
seconds earlier.** The last second or so of a transport stream lies past its last entry
picture, and a seek into it has nothing to decode from: End before the walk left
the stage on the picture it had and said the preview failed, on 9 of 16
recordings and disc titles tried, or showed a grey field. That read stops
at the instant too and is taken only where it found an entry picture, so the
stage shows an entry picture at or before the last frame -- not always the
nearest one, but never one past it. Up to 0.8.35 neither of these was done.

**The film strip fills in stage one as well, and its own shape says how far to trust it.**
There are no access points to divide the reel on yet, so it is cut on an even grid
(`evenCells`) and every cell is filled by the seek the stage is already using — one open
for the whole reel (`glance_run`), not one per cell. A landing is the entry point at or
before the instant asked for, which on broadcast material is 0.31s away at the median and
0.56s at the worst: **one GOP.** So a landing is put under the cell it fell in rather than
under the cell that asked for it, and where two landings fall in one cell the second is
dropped rather than moved. That is the whole difference between a strip that fills and one
that does not — at `GOP・6 秒`, four cells of eleven under "the cell that asked keeps it"
against nine under "the cell it landed in keeps it".

**What a seek per cell cannot do is answer a cell the recording has no entry point in.**
A seek can only land on one, so two cells lying between the same pair of entry points share
a single answer and one of them stays black — and a cell narrower than the GOP cannot be
answered at all. That is where the gaps in a stage-one strip come from, and it is entirely
a question of the cell's width against the recording's own spacing: half a second between
entry points on most broadcast material, **a whole second on some stations**, against cells
0.55s wide at the default setting and 0.27s at the closest.

So there is a second way: **read the reel through** (`glance_sweep`), one seek and a straight
decode, keeping **the first picture in each cell whatever its kind**. Every cell of the reel
is answered that way, whatever the GOP length. Taking any picture rather than only the entry
ones is free — they are decoded either way, on the path to the ones that were wanted — and
it is no less honest, because a strip drawn before the walk cannot say where a cut is free
in any case. What a cell promises is a picture out of the stretch it covers.

| Span | A cell covers | Seeking, 0.5s GOPs | Reading | Seeking, 1.0s GOPs | Reading |
|---|---|---|---|---|---|
| `GOP・3 秒` | 0.27s | 51% | 93% | 21% | 81% |
| `GOP・6 秒` | 0.55s | 84% | **100%** | 54% | **96%** |
| `GOP・30 秒` | 2.73s | 100% | — | 100% | — |
| `GOP・3 分` | 16.36s | 100% | — | 100% | — |

*Eleven cells of two half-hour MPEG-2 recordings, one carrying an entry point every half
second and one every whole second; `examples/glancecost.rs`, which measures this on any
recording and reports why each unfilled cell was unfilled (`SC_WALK=1` adds what the walk
says is really there). A reel reads through in 0.17s at `GOP・3 秒` and 0.31s at
`GOP・6 秒` against 0.11s for the seeks, and in 1.4s at `GOP・30 秒` — which is why reading
is only done on a reel covering at most `SWEEP_MAX`, eight seconds. What is left unfilled by
the reading is the front of the reel: nothing is decoded until a key packet has arrived, so
the first cells go without.*

**The reading is never done while the hand is on the playhead.** A search on the strip, a
drag on the scrubber, a run of wheel notches, playback — `moving()` — and the strip is filled
by the seeks alone, which are a tenth of the cost and keep up. A third of a second is an age
when the strip is meant to be following the hand, and the reel it was read for is gone by the
time it arrives. Every one of those movements ends by asking for the picture it stopped on,
which asks for the strip again, so the reading happens as soon as the hand comes off — and
what is on screen until then is the same strip, a few cells short.

**Which way a span gets is settled by trying it.** The numbers above are a property of the
recording as much as of the setting, and there is no way to know a recording's GOP length
before the walk. So the seeks go first, being cheap and all a wide reel needs; a reel they
leave gaps in is read through, and from then on that span goes straight to the reading,
which finds everything the seeks do and more. Nothing is settled on a reel the reading was
held off on — a moving hand says nothing about what reading it would have found.

**What is not asked is "did the reading beat the seeks on that reel".** It was, and it
locked the wrong spans out. The reel drawn as the editor opens sits at the head of the
recording, where the cells before the first entry point cannot be filled by anything at all;
on a recording whose seeks already answer nine cells in ten, the reading has nothing left to
add *there*, and the span was written off on the strength of the one reel least able to show
what it is worth. Two of five broadcast recordings did exactly that and then spent the rest
of the walk with a gap in every reel. What marks the reading as not worth repeating is the
reading coming back with nothing at all.

**An answer that arrives after the walk has landed is dropped.** The output clock rebases
when the access points arrive — the timeline begins at the first of them — so instants
asked for before that no longer fall in the cells they were asked for, and placing them
would move pictures a cell to the left. The reel is redrawn from the access points
themselves a moment later; that is the one to wait for.

What comes back is kept under **the picture's own instant** rather than under the instant
asked for, which is what lets the two ways share one store and what makes scrubbing back
over a stretch free: the grid stands on the recording's clock rather than on the playhead,
so it comes back asking about the very same pictures.

**The cell's caption and its click follow the picture, not the instant asked for.** The
reel is a ruler and its marks stay evenly spaced, but what a cell says underneath it is
when the picture over it actually is. The stage has always worked this way — the frame
counter follows the picture that came back — and the strip agreeing with it is what keeps
a click landing where it looked.

**The track list and the detection turned out not to need the wait at all.** Both were
shaped as "read the recording through the opened `Source`", which is what held them back —
but what they wanted out of a `Source` was never the access points. Everything the track
list lays out — stream index, PID, language, codec, channels, what cannot be carried — is
**named by the container**, so `outline()` answers it. (It went through `scan_cached`
before, which on a recording with no index meant **a second walk over a file the very
window asking was already walking**.) And the three reading passes a detection makes —
captions, audio, logo — never look at `points` once.

### A detection is a reading half and a refining half

What a detection needs the index for is **moving a boundary it has already found**. The
caption resets, the silences and the logo all come out of reading the recording from the
front. Only `cm::refine_boundaries`, which puts a boundary on the frame a scene actually
changes, needs the key pictures.

So the recording to refine against is asked for at the **end** of the pass rather than at
the start — which is why `detect_now` takes a closure for `pictures` rather than a
recording. The reading is minutes and the walk is seconds, so **by the time there is a
boundary to move, the walk is long finished.** Measured, a detection started during the
walk wrote out refined values.

Where it somehow is not, the blocks keep the times they were found at: an estimate, and a
better one than nothing. `refine_boundaries` makes the same check itself for a recording
with no points — without it `thumbs::cut_near` would look for the entry point before each
boundary, find none, and **read the file from its beginning to get there**: twenty minutes
decoded to move one mark by a frame, and again for the next mark.

**The lock is let go before the pass starts.** A detection runs for minutes, and the
filmstrip and the stage read through the same `Opened`. It used to be held for the whole
of it. The recording is copied out first now (`opened_clone`), which also picks the path:
the proxy where there is one — refining a boundary is a picture comparison and nothing
more — and **`None` where what is open is a different recording.**

### Output time and source time

**What is on screen is the edited timeline, not the original recording.** A cut region
does not go grey, it disappears — the seek bar shrinks, the filmstrip closes over the
hole, and the frame counter counts **the length that will be written**. Cut 9345 frames
out of a 54111-frame recording and it becomes 44766 on the spot. All that remains is a red
vertical line marking the seam.

So there are two kinds of time: **output time** and **source time**. Every number and
coordinate on screen is output time. `cuts`, keyframes, scenes and the arguments to the
engine are all source time. Exactly two functions, `outToSrc()` and `srcToOut()`, stand on
the border.

**A time that has fallen inside a cut gets "no such time" from `srcToOut()`.** The
keyframe leaves the list — undo the cut and it comes back — and the playhead moves to the
seam. The arrow keys move in output time, which is the same mechanism that makes stepping
across a cut point jump automatically.

Once that split was made, the button layout became obvious too. **Cut is in the middle,
`[ IN` to its left and `OUT ]` to its right, and outward from there, symmetrically: "go to
that point", "one frame", "lossless point", "start/end".** Which side an action belongs to
is readable from where it is.

### Two rules about IN and OUT

**IN to OUT includes the OUT frame.** "I put OUT where I wanted the deletion to end and
one frame survived" is not a thing that should be sayable. Select five frames and five
frames go.

**Setting one end does not move the other.** IN and OUT are placed one end at a time as
you close in, so re-placing IN is no reason to lose OUT. Only when the two cross does the
one just placed win, and the other retreat to the end of the timeline — "from here on" and
"up to here" is the honest reading until the range is narrowed.

### Where OUT's picture ends when the pictures do not come at a rate

"IN to OUT includes the OUT frame" needs to know where OUT's picture ends.
At a constant rate that is a frame after it begins, and `frame()` is that
frame. On a variable-rate recording `frame()` is the average, which on a
screen recording that holds still pictures is three times the gap where the
screen moves: ✂ took OUT's picture and the two after it, and a kept stretch
ended two pictures late. The engine now hands the window two figures beside
the rate, `SourceInfo.least_gap` and `SourceInfo.closest` (see [the Rust
core](rust-core.md#how-close-the-pictures-come-asked-in-one-place)), and
`main.js` uses them as below. All of it applies only once the walk has
given the entry points, and none of it to a constant-rate recording.

**Where the end is not looked up** (`onePicture`: the selection's length on
screen, the loop, Snap to lossless and the inner end of `Ctrl+Del`), the bound
goes where the cutter reads it as OUT's picture:

| Where OUT is | The end |
|---|---|
| The next entry point is nearer than two of the closest gaps | That entry point. Nothing can lie between, and a kept stretch that ends there copies the GOP before it rather than re-encoding it (a phone recording's every second, a screen recording's long GOPs) |
| The least gap is finer than the average | Three quarters of it past OUT: past the half the cutter rounds by, short of a whole one |
| Otherwise, on an entry point | Half a frame and 4 ms past it, to clear the cutter's half-frame rounding; at 4 ms an OUT on an entry point was read as the point itself, and a kept stretch lost OUT's picture |
| Otherwise | 4 ms past it, under the gap of anything up to 120 a second, on a millisecond clock too |

**✂ Cut and Cut outside look the end up**, because a held OUT picture is
longer than any of those: the range after the cut opened inside the hold, and
the cutter put what was on screen there back. A phone recording's held
picture, IN i49 OUT i55, came out with 176 pictures where 175 were left.
Except where the first row above already settles it, `selEndExact` asks the
preview for the picture after OUT's (`pictureAfter`),
from the closest gap and twice as far each time the same picture comes back,
so no ask passes one. Each ask decodes from an entry point, so it is begun
when OUT is put down (`setOut`) and the ✂ that follows waits on the same one.
No picture after OUT's is the end of the timeline, and one past the end of
the kept stretch OUT is in is the join. A ✂ whose selection, cuts or
recording changed while it asked does nothing, and only one asks at a time.
**OK waits for a ✂ still asking**: O, Del and Shift+Enter in one go on a phone
recording closed the window before the cut was made, and the list kept the row
without it.

**An end put down before the stage has answered goes onto the picture it
shows.** After a J jump, a press on the timeline or a step, the playhead is
put where it was asked for and then onto the picture that comes back. An IN
put down in between stood on the instant, a hair after its picture began,
with `[` drawn on that picture, and ✂ began just past it and kept it: J
00:00:02.961 then I on a phone recording whose picture begins at 2.960633
kept 180 pictures where 179 were left. Such an end is now moved onto the
picture the preview names for that instant (`ontoPicture`), unless the end,
the selection or the recording moved meanwhile. Not on a recording with
pulldown.

Two more steps go by pictures there. ← →, a notch of the wheel and ◀ ▶ step
to the next picture rather than by a frame of the average (`stepFrame`), which
on a hold took every press back to the held picture and, where the screen
moved, went over two pictures out of three: the step asks 10 ms on (less where
the pictures come closer than 20 ms), then twice
as far each time the same picture comes back. And Snap to lossless puts OUT a
quarter more than the closest gap before the point rather than a frame of the
average, which ended the keep short of the point, re-encoded the last GOP and
lost the pictures between.

### Seams become keyframes, and seam cells decode for real

**A seam left by a cut becomes a keyframe.** That is exactly what you will want to check
afterwards, and it works the same for commercial removal and for manual cuts. **The same
applies when the head of the recording is cut.** Removing the head leaves only one
interval, so no "between two intervals" is created, but the new start is a seam in every
sense and it needs a mark too.

**Seam cells decode the actual frame at that point.** What the thumbnail track retains are
key pictures, so the nearest retained image to a seam is usually **the frame the cut took
away** — "the frame you supposedly cut is standing in as the mark" is not something you can
check anything against. Seam cells set `exact` and really decode.

This was missed in the filmstrip. **"Is this a seam" was written twice, and the copy the
filmstrip consulted only counted intervals from the second onwards** — so only when the
head was cut, the one thing that mattered most, the new start was not treated as a seam and
showed a key picture instead. The test was unified onto the `joinTimes()` list.

**The cards decode every mark, seam or not.** A card carries its own time in its caption,
and marks do not sit on key pictures: `⚑` takes the playhead where it is, and commercial
detection reports **the frame** a break falls on. Answering with the nearest retained
picture therefore put some other frame next to that caption — off by up to half a GOP,
seven frames on broadcast material. Twenty marks placed across a 30-minute recording
measured eighteen showing another frame.

The cards now go out as one `thumbs_at` call asking for the frame at each mark's own time,
and a retained picture only fills a card for as long as that decode takes — at a seam not
even that, the nearest one there being material the cut removed. The frame at an instant
does not change with the edit around it, so the cache is keyed by time alone and holds
across cutting and undoing.

**A mark that was just placed comes up selected.** A keyframe registered with `K` and a
seam left behind by a cut both turn the list card selection-coloured immediately: the one
you want to check right after is almost always that one, and the more marks there are, the
more the eye pays to find "which is the new one". The selection is remembered by **time**,
not by position in the list, so cutting something earlier and shifting the numbering leaves
the same mark selected. Only when several go up at once, as with commercial detection, is
the selection left alone, since there is no reason to prefer any one of them.

### `.keyframe` sidecar files

Keyframes can be written out alongside the output, and from the cut editor. The contents
are **line numbers only, CRLF, no header** — the shape the tools that read this kind of file
expect.

**The numbers count pictures in the file the sidecar is lying next to.** One written with
the output counts the exported timeline; one written from the editor, beside the recording,
counts the recording. One rule, and where the file sits settles it:

```
1532<CR><LF>
2827<CR><LF>
```

**A `.keyframe` of the same name beside the video is read back when the video is opened.**
Opening what you exported and starting from an empty list means doing the last session's
work again. `0` lands on the first picture even when the recording's clock starts at
00:00:00.94.

**They are read before the walk, against the head the container's own answer now carries.**
The numbers count pictures from the recording's first one, so reading them needs to know
where that picture is, and for a while only the walk knew: read at the moment the container
opened, the numbers turned into seconds against a base of zero and every mark came out the
best part of a second early — exactly how far into its own clock a broadcast recording
begins. `outline()` reads a megabyte or two off the front of the file and finds that
picture itself (`first_picture`), so the marks are on the timeline and in the list on the
left while the walk is still reading — which over a share is most of a minute of having
them. A recording whose opening holds no picture to find is the one case that waits for the
walk, as everything used to.

Numbers past the end are dropped — a list written for a different cut of the same recording
is the likely reason, and a mark with no material behind it can neither be shown nor
exported. Header lines, and lines like `fps 29.970`, are skipped: files that arrive from
elsewhere carry them, and failing to open the recording over one unreadable line would be
the worse trade. The selection is left alone, as with commercial detection. The number read
shows in the status line.

### AviSynth Trim sidecars

There is a second file that can sit in the same place: one line of AviSynth `Trim` calls
for the ranges that survive, named after the recording with `.trim.avs` on the end, so
`recording.ts` becomes `recording.ts.trim.avs`. That keeps the extension where `.keyframe`
drops it; both are the convention of whoever reads them, and neither is ours to reconcile.

```
Trim(0,314) ++ Trim(916,6742)
```

Both ends inclusive, which is what `Trim` means by them. No header and no comment: another
program reads this, and a line with our name in it is one more thing for it to trip over. A
negative second argument is AviSynth's other spelling of the same call, a length rather
than an end, and is read as one.

### Saved detections

A third file can sit in the same place, and this one is ours alone: what a detection made
of the recording, as `recording.cm.json`. Neither of the other two can hold it. A
`.keyframe` is a list of places and a Trim line is a cut, while a finding is a set of
ranges that have not been cut, carrying how it was arrived at — the caption resets, the
logo, or the silence alone — because that is what the sentence under the timeline is
written from.

```json
{ "smartcut_cm": 1, "blocks": [ … ], "note": "…", "logo_found": true, "resets": 0 }
```

The times are the recording's own seconds, exactly as the detection gave them, and not
pictures counted from the first one the way the other two write their numbers. Those two
are read by other programs and have to speak that way; this one is read back here, where a
second of the recording's clock is what every block already speaks in. The sentence is
saved with it and used where the file does not say how the recording was read, which is a
finding restored from a project written before that was carried.

A detection is already written to SmartCut's own cache, keyed by the recording, and comes
back on its own the next time the row is added; the file is for the cases a cache cannot
serve — another machine, or handing the finding to somebody else.

**The three do not say the same thing.** A `.keyframe` is a list of places and leaves the
timeline whole; a Trim line is the edit itself, and reading it opens the recording already
cut; a saved detection arrives as the detection it was, band and marks together. When more
than one is beside a recording, a preference says which is read; any of them on its own is
read whatever that preference says. Reading two would put marks pointing at material the
timeline had already closed over, and would mix two answers about one recording into one
column.

**Where one of them was read, the detection the list is holding does not put its marks
down.** The list hands the editor whatever it has detected, from this session or from the
cache, and the editor is the one that can turn it into marks — it knows where the material
begins. But a file beside the recording is somebody's own answer, and a detection is the
program's, and marks from both in one column cannot be told apart afterwards. Neither was
an edit, so there is no undo to reach for either. The finding is still shown, as the band
under the timeline and the sentence beside it, and a menu line puts its marks down for
anyone who wants them.

**Whether a detection marks at all is a preference**, on out of the box, asked of every
detection rather than of that one case: a pass over the recording that said only a sentence
would be minutes spent for nothing, and placing the marks is what detection has always
done. It cannot overrule the rule above — a preference about detections is not an answer
about somebody else's list — and it is not asked of a finding read out of a file, which is
a mark file being read.

### Chapters off a disc

A recording opened from a disc has a third source of marks: the chapter points the
disc wrote into the playlist, which on a Japanese recording are frequently the
commercial breaks themselves. They are read once, by the list, and travel with the row —
the editor is the only place that can put them down, because a mark on the disc is on the
stream's own clock and this timeline is rebased to the container's start.

They are placed under the same rule as the sidecar, and behind it: on a first visit only,
and only where there was no `.keyframe` beside the recording. That file is somebody's
answer; the disc's is the answer when nobody has given one. Marks landing outside the
material are dropped rather than clamped, and nothing is snapped to an access point — a
mark says where the chapter is, and moving it onto the nearest lossless point is a separate
decision with its own button. See [Reading a disc](disc.md).

### Detection progress, and the claim of "fully lossless"

**Detection progress shows on the button.** A 30-minute recording with the logo takes a
minute and a half; you can tell you are waiting, but not knowing how far along you are is
the problem. The `Detect commercials` button itself becomes `Detecting 34%`, with the stage
beside it: "examining the audio", "looking for the logo". **Audio takes seconds and the
logo ten times that, being two passes over the video**, so progress is weighted 1:9 —
otherwise it jumps to 10% instantly and then appears stuck.

Detection goes as far as placing the marks; a human does the cutting. A "drop all the
detected regions" button was added once and then removed: as long as you want to check the
boundaries by eye first, the one-press route goes unused.

**The point of the plan under the buttons is that the copy ratio is visible under your
finger.** Every added cut re-runs the planner and updates the bar and the segment list.

**"Fully lossless" is claimed only when not a single frame was re-encoded.** Cut away from
a lossless point and a few frames are always rebuilt, but 2 frames in 40000 rounds to
100.0% — **the one number a smart renderer must never print**. The badge gives the actual
frame count instead of a percentage (`re-encoded 14 frames`). The percentage too refuses to
write 100% when it has not reached 100% (99.96% becomes `99.9%`).

## The filmstrip

The filmstrip is the tool for deciding where to cut. The playhead sits at the centre with
pictures laid out around it, as many as fit the window. In the caption, `▲` is a lossless
point, `✂` is a scene change, and `⚑` is a registered keyframe.

**The unit of division is the GOP, not seconds.** Count the timecodes in a TMSR6 screenshot
and the thumbnails go 00:03:42.36 / 42.86 / 43.36 — steps of **0.50 seconds**, which is
exactly one GOP for broadcast MPEG-2 at 29.97 fps. And the cell at the end of the clip is
**narrower**. So that is not "frames at equal spacing" but **a fixed time window divided at
GOP boundaries**, with each cell's width being that GOP's length.

**The widths, however, do not follow GOP length here. Every cell is one picture wide**, and
the caption says how many seconds that cell represents. What the menu selects is not "cell
width" but "seconds per cell".

> This was rebuilt twice. The first version **apportioned the window width by GOP length**.
> Step one frame and the leftmost thumbnail is shaved while the rightmost grows — the
> pictures are still, but their sizes creep. That was the real content of "the thumbnail
> size is variable and unsettling". The second version made **each cell a whole GOP and
> clipped at the window's edge**. The creeping stopped, but as long as width follows GOP
> length, **wide and narrow cells still mix within one reel**. And shortening the window,
> which widens each GOP, opens up more than a picture's worth of empty backing beside each
> picture — "GOP · 3 s" was exactly that, too wide to be usable. Fixing the width makes this
> whole family of complaints go away at once.

**There is one scale factor for the whole reel.** Back when cell width followed GOP length,
fitting the picture to the cell with `object-fit: cover` made the scale factor move with the
cell width too. On material carrying 2:3 pulldown, GOP lengths scatter in half-frame steps
(0.63 s next to 1.07 s on real AT-X material), so a face is 1.7× larger in one cell than in
its neighbour. That was the other half of "the thumbnail size is not constant".

Now **the height is fixed at 62 px and the width is whatever the picture's shape asks for at
that height**. The cell takes the same value (`cellPx()`), so picture and cell are exactly
the same size. The shape is **read from the picture on screen**, not from the resolution in
the code, because broadcast material is anamorphic and the pictures the engine hands over
have already been corrected.

> There was a period in between where every picture was drawn at **the width of the longest
> cell in the reel**. That does give a single scale factor, but `object-fit: cover` fills
> the box it is given, so **when the box is wider than 16:9 it enlarges the picture and
> crops the top and bottom**. One long GOP in the mix, or simply a shorter window, turns the
> entire reel into that. On real material this produced 250 px-wide cells at 62 px tall — a
> 4:1 box holding a 16:9 picture. Decide the height and let the picture decide the width, and
> this failure mode cannot occur in the first place.

The cell's backing is the same colour as an empty cell, so that a 1px rounding error does
not leave a bright stripe; normally the picture covers it. Positions and widths are laid out
in pixels, so the reel is rebuilt when the window width changes.

This unit is right in two senses. **The head of a GOP is the only place a cut costs nothing
but a copy**, and **its picture is already in memory from the scan** (`thumbs.rs` keeps one
per key picture), so filling a cell needs no decoding.

**Every cell, including the one you are standing on, shows the head of its GOP.** Replacing
just the playhead's cell with the preview's picture was tried, and it is worse: the moment
you cross a scene change, one cell jumps to a different picture while both neighbours stay
put. The eye can only read that as a glitch. The strip is a ruler; saying where you are is
the mark's job.

**The window is centred on the playhead, so the mark automatically sits in the middle.**
Step one frame and the whole row of cells flows one frame to the left. "The mark is fixed at
the centre and the pictures move" and "it moves one frame at a time" are the same mechanism.
Outside the recording stays grey, because closing the gap would take the mark off centre.

The view width is chosen from GOP · 3 s / 6 s / 30 s / 3 min. Since the width is constant,
the number of cells that fit (13 at 1400 px) is known in advance. **Each cell is asked for
the chosen duration divided by that count, and begins at the GOP boundary nearest to where
that falls** — for 3 minutes, about 14 seconds a cell, which on broadcast material comes to
28 half-second GOPs. A cell's head is always a real GOP head, so picture and timecode agree.

A cell is never shorter than one GOP, since there is only one picture. So "3 s" really shows
about 6 seconds; it means "draw every boundary", the finest view available.

**Cells are measured in time, not counted in GOPs.** The two are the same thing only where
the GOPs are evenly spaced, which broadcast material is and a disc is not: a Blu-ray puts an
entry point at every scene change on top of one every second or so, and on a VC-1 disc they
run from 0.067 s to 0.801 s apart. One cell per GOP drew those as cells of equal width
standing for stretches of time twelve times apart — a window of nine covering 0.6 s in an
action scene and 7.2 s in a quiet one, both labelled "6 s". The strip stopped being a ruler:
the playhead crawled across one cell and then jumped four of the next, and clicking a place
on it landed nowhere near where it looked. Going by time brings that same window to
5.5–7.9 s and leaves evenly spaced broadcast material exactly as it was. The boundary taken
is the nearest one either side — never one that would leave the cell less than half the
width asked for, since rounding always upwards hands a recording with 0.5 s GOPs a window
half as wide again as the menu says, and nearest on its own draws a sliver wherever a dense
run of boundaries stops. Counting GOPs also had to be done off **the whole recording's
average**, because counting around the playhead halved the answer at either end, where only
one side exists, and drew 1 minute 15 under "3 min"; going by time does not raise the
question.

**There is also a frame view.** That is the one for closing in on a cut point frame by
frame, and reusing a 41-frame window gets it to a measured 27 ms per frame. One wheel notch
is one frame; Shift plus wheel jumps by GOP. Cell width is one picture, same as the GOP
view, so changing the menu changes only how much time is on screen.

**Frame-by-frame fetches 41 frames or more at a time.** Asking naively for just the 13
frames on screen pays a seek and a GOP decode per step, and 12 of those 13 are the same as
last time. Fetching a wider window once and reusing it until you approach its edge keeps a
measured single-frame step at about 27 ms.

**The request is "this list of times", not "a centre and a spacing".** Walking the edited
timeline, adjacent cells can be minutes apart across a cut (`preview::shots_at()`).
Contiguous times are decoded in one seek, and the run is broken where there is a jump.
Rather than hard-coding the jump threshold, it is **2.5× the smallest requested spacing plus
0.5 s** — one-frame spacing and two-second spacing are both regular, and neither should be
broken. On top of that sits a **2-second cap**: even regular 14-second spacing ("GOP · 3
min") would, with the run kept whole, decode three whole minutes to keep 13 pictures. See
[the five reasons it froze while building](#five-reasons-it-froze-while-building).

### Scrolling and hovering

| Strip action | Behaviour |
|---|---|
| Left click | Go to that frame |
| **Right drag (held)** | **Smooth search back and forth.** Right of centre goes forward, left goes back, and further out is faster |
| Middle click | Find and jump to the next scene change from there |
| Wheel | Flow one step at a time. Taken across the whole editor window rather than the strip alone, and given up only over a box that scrolls |

TMSR6's "search over a flowing filmstrip" flows **only while the right button is held**. The
speed is the cube of the distance from centre (up to 60×), so near the centre you can crawl
a frame at a time, and taken to the edge it crosses a 30-minute recording in 30 seconds.

**Nothing is decoded while it flows.** With hundreds of milliseconds per picture, no amount
of care makes decoding smooth. The already-scanned thumbnails — one per key picture, 0.45 s
apart — are used as they are. The filmstrip draws from the same array, so pictures and strip
flow together.

At slow speeds the coarseness shows, so **only below 2.5 seconds per second, a real decode
is slipped in from behind every 320 ms**. At speed the persistence of vision hides it;
slowly, the decode keeps up. The cost is paid only where it is needed. The moment the button
is released, that position is re-rendered at full resolution.

**Hover** traces the seek bar and floats a picture of that position. It is a lookup in
`Track::nearest()` and **decodes nothing at all**; while it is not ready yet, it shows the
time and says "preparing". Showing what you have beats making people wait on principle, and
it feels faster.

### Repeated fields are shown as the frames they make (`weave.rs`)

Film and animation go out at 29.97 by `repeat_first_field`: four pictures, two of them shown
for three fields, fill five frames. The decoder hands over the four pictures. Put on the screen
as they are, **one frame in five had no picture of its own** — the one-frame filmstrip drew it
black, a step went straight past it — and the film looked cleaner than the recording is,
because two of every five frames a television shows are woven from two pictures and comb on a
moving edge.

So where the walk found pulldown (`VideoInfo::pulldown`), every picture the preview decodes is
laid out field by field on the recording's clock and read off again two fields at a time
(`Weave`, inside `preview::walk`). A frame whose two fields come from one picture is that
picture, untouched; only the mixed frames are built, line by line in every plane. The one-frame
reel, the stage, playback, the magnifier and the proxy all get the frames. The walks over entry
pictures alone do not: they are asked about pictures, and nothing between them is decoded to be
woven with.

**The frames are paired from the first access point**, where the editor's timeline begins, so
every frame made lands exactly on a frame the counter counts. That puts some pictures —
access points and scene changes among them — half way through a frame, a field after its start.
Handed their own instants, a step forward from that frame found the same point still ahead and
never moved. They reach the editor as the frame they fall in (`weave::on_frame`), and a cut
placed there still copies from that picture: the planner takes the first entry point within half
a frame of the bound. What the detections find — the ends of a commercial block, a stretch of
black, a silence — are instants of the recording too and fall half way through frames the same
way, but they never pass through the backend on their way to a mark. The editor puts each mark
down on the frame it falls in by the same rule (`onFrame` in `main.js`); left where they were,
a step to the next mark stood still on it, and Insert over one laid a second mark beside it.

The length of a field comes from the MPEG-2 sequence header, not from the container's average
rate. The same recording remuxed into MP4 states an average of 25.46 fps, and fields paired on
that would be paired with the wrong partners.

What is written is cut picture by picture as before, and every picture repeats exactly the
fields the recording did — the copied ones carry their flags, and the re-encoded ones are given
theirs back (see [validation](validation.md#repeated-fields-in-a-re-encoded-stretch)). An IN on
a mixed frame starts the output with the picture that begins in it, one field after the frame on
screen.

## Playback

**It plays** (`▶ Play` / `Space`). The pictures come at the stage's own width, capped at
1280, and at the recording's own frame rate. Each one becomes a JPEG and a data URL, so on a
machine that cannot make that many the pacing lets the late ones go by: a picture more than
two frames past its moment is decoded and dropped rather than shown, since the sound keeps
to the same clock and waits for nothing. What that buys is that playback is never slow — it is
in time at whatever rate the machine can draw. Asking for fewer pictures outright, which is
what this did before there was anything to drop a late one, made the whole preview run slow
instead.

**The audio plays with it.** This is playback for **checking that the seams are right**, not
for watching the programme, and that is enough for it. The clock runs on the edited
timeline, so cuts take no time and playback continues straight across an interval boundary.

The audio follows the same intervals as the video (`playback_audio.rs`), so it jumps at the
seams too. **It keeps to the pictures' clock.** Left to the sound card, it did not: the card
was opened before the recording and played silence through the device's opening, the
demuxer's, the seek and the first decode, and every sample after that was heard that much
late -- 0.55 to 0.8 s on a PipeWire desktop, measured from Play to the first sample reaching
the card. A decode that fell behind added its silence to that, and a gap in the recording's
own audio took time out of it.

Now each sample carries the moment on the edited timeline it is due, and both halves start
their clock from one instant: the one at which the first of the sound is in the ring buffer
(`Start`). The pictures wait for it, for two seconds at most. Each buffer the card asks for
compares its head with when it will leave the speaker, and past 40 ms either way the sound is
put right in one go -- late samples thrown away, early ones waited for behind silence. On that
desktop no correction was needed after the start. What is not measured is the sound server's
own buffer: ALSA's PulseAudio plugin reports no delay, on PipeWire or on PulseAudio, so the
sound leaves about 70 ms after this reckons. That is about what the window takes to draw a
picture once it has it, and the two are left to cancel.

**Closing the window stops it.** The two threads watch one flag and have no handle on the
window, so until the editor's `Destroyed` and `CloseRequested` events cleared that flag they
played on after the window went: the pictures went nowhere, but the audio thread paced itself
against the sound card and kept the sound coming for whatever was left of the recording —
three quarters of an hour, where the editor was closed near the start of a programme. It was
reported from Windows as music playing from nowhere.

**During playback the strip is slid, not rebuilt.** A picture arrives every frame, and
redrawing the window on each arrival would give thirty jumps a second. So the cells sit on **a reel
wider than the window** and playback merely rewrites `translateX`. Playback advances the
edited timeline at 1× wall clock, so the current position between two pictures is computed,
not guessed — from the last picture's time and when it arrived — and re-placed on every
repaint. The arriving picture's time is eased in rather than taken directly, since tens of
milliseconds of decode jitter otherwise looks like running backwards. The reel is only
redrawn when the playhead nears the drawn edge, and since the same pictures land in the same
places, the swap is invisible. Measured at 160 px/s, tracked for 1.8 s with no jumps and no
stalls (GOP · 6 s, 2–7 px every 16 ms).

### The level meter reads from two places

The meter beside the picture has two sources, and which one answers depends on whether
anything is playing.

**While it plays, the two ends of the playback path answer together.** Neither can answer
alone. The decode end knows the recording's own channels but runs up to a second ahead of the
card — that second is the ring buffer — so a meter fed from there shows a level before it is
heard. The output end knows what has been played, but by then the channels are the card's:
WASAPI mixes every application at one format, so a 5.1 broadcast on a stereo output arrives
there as two channels, and the meter would drop from six bars to two the moment playback
started.

So each decoded frame is measured as the recording holds it, and the answer is left in the
ring beside the samples it produced. The output callback, having handed those samples over,
says how many frames' worth went, and the peaks behind them are what the meter takes
(`Levels::eat`). The bars are the recording's channels; the levels are the moment coming out
of the speakers. Measured before the volume is applied, too: what the meter says is what the
recording holds, and turning the monitoring down does not make a programme quieter.

Atomics rather than a lock, for the same reason the volume is one: a callback that waits is a
callback that misses its deadline, and a missed deadline is audible. `fetch_max` is used on
the bits of the `f32` directly, which works because every one of them is a magnitude — of two
non-negative floats, the larger bit pattern is the larger number.

**While nothing plays, the frame under the playhead is read** (`peaks_at`, behind
`audio_peak_at`). That half is the point of the meter: a commercial junction is a second of
near silence, and stepping a frame at a time towards it with a meter stuck at zero says
nothing. It is also the expensive half — a seek and a short decode — so it waits for the
playhead to settle, the same 140 ms the plan panel waits, and a reading for a frame the
window has already left is dropped rather than drawn.

## 拡大表示, a window that decodes its own pictures

Whether a frame is interlaced is a question about **single lines**: the comb along a moving
edge is one line out of step with the next. The stage cannot answer it. Its picture is scaled
to the width of the stage, and `encode_jpeg` notes as much — downscaling far enough takes the
comb out, which is why the preview needs no deinterlacer of its own.

So the magnifier asks for the picture again, and `zoom_shot` is the one place in the program
that asks for one at the recording's own size. `shot_at` caps the width it is given at the
picture's *display* width, and the height that comes with that cap is the coded height: a
1440x1080 broadcast frame at 16:9 comes back 1920x1080. Stretched across, which is how it is
meant to be looked at, and untouched down the lines, which is where the answer is.

**From the recording, never from the proxy.** A proxy is re-encoded and smaller; its pictures
cannot answer this question at all. `zoom_shot` clones the opened `Source` and lets the lock
go, like every other pass that reads for minutes, so a detection under way does not hold the
magnifier up.

The window itself holds nothing. The editor says which picture (a url into the same `shot:`
store the stage draws from, so nothing is decoded twice or copied between windows) and where
the pointer is over it, as fractions of the picture rather than pixels of a stage whose size
it does not know. The window decides how far to magnify and draws, with smoothing off: a
magnifier that interpolates invents the very detail it was opened to check.

Pictures are not sent while playback runs. One full-size decode per frame at thirty frames a
second would be the playback it is there to watch; the window holds the last still it was
given and catches up when playback stops.

## Subtitles over the preview

**Off by default.** The cut editor is a place to look at the picture, and a subtitle
is wanted only when a cut is being placed by one. A picker on the bottom line chooses a
track and it is drawn over the preview; a recording that carries no subtitles has no
picker at all.

The backend is asked one question — what is on screen at this instant — once per frame
(`subs.rs`). It reads a **stretch at a time**, 30 seconds back and 30 on, so a question
inside that stretch is a lookup. Reading back is what makes the answer right: the
subtitle on screen was put there by an earlier statement. Playback asks per frame too
and crosses the end of a window about once a minute.

Two shapes come back. A broadcast's captions are **characters and positions**, and the
window draws them on a `<canvas>` — one character at a time, at the advance the
broadcaster asked for, with an outline. Where a character goes is the broadcaster's
advance rather than the font's, so it holds up in whatever font the machine has. A
disc's subtitles are **a PNG and a rectangle**, and an `<img>` goes on the same part
of the picture.

Both are laid over the **picture** rather than over the stage. `object-fit: contain`
leaves black bands beside a 16:9 picture in a wider stage, and a subtitle placed
against the stage would drift into them as the window changed shape. The frame number
and time stay at the foot of the stage whether subtitles are drawn or not — that is
where they are looked for — and they are drawn over the subtitle layer rather than
under it, so a caption never takes the playhead's own readout with it. A stage has no
third place to put either of them, so which one may be in the way is the person's to
say: **Counter**, on the bottom line beside what the cut costs, takes the box off the
picture — a button that stays down while they are drawn, because what it switches has
no label of its own to go dim — and the answer is kept
in the browser's own store beside the language, because the editor window is built
afresh for every clip.

A character is placed by the square it fills rather than by the font's idea of a line.
`textBaseline: "top"` puts the *ascent* on the line it is given, and a Japanese font's
ascent stands well above its em square, so every caption hung a third of a character
below the box drawn behind it. The baseline goes 0.88 of the character's height down
instead, which is where a Japanese font puts it in that square — and a glyph the font
draws wider than the field the broadcaster gave it is squeezed into it, because a font
that has never heard of ARIB draws a full-width bracket full width whether it was
given half a field or a whole one.

## Output naming and containers

**The output inherits the input's name.** The default is the same directory and the same
container as the original with `cut_` prefixed to the name — open
`2026年08月20日00時00分-ＢＳフジ…#8.ts` and you get
`cut_2026年08月20日00時00分-ＢＳフジ…#8.ts`. Broadcast recording names carry the date, the
station and the episode number, and that is the only handle for finding them later.
Collapsing that to `cut.ts` is a loss. The container follows the input too, since nobody
wants everything moved to MP4 every time.

**A recording on a disc has neither a name nor a folder to inherit.** Its path is
`…/Anime.iso/BDMV/STREAM/00014.m2ts`: a folder that does not exist, and a file called
`00014`. So the disc's index answers instead — the cut is written beside the disc, under
the programme's name, with the characters a filesystem will not take turned into their
full width forms the way a Japanese recorder writes them. And "the same as the input"
means `.ts` rather than `.m2ts`: asked for a `.m2ts`, the muxer writes Blu-ray's own
framing and PID numbering, which is not what [the tables put back after
muxing](broadcast-ts.md) describe. Choosing M2TS explicitly still gets one,
and says that the tables are being left to the muxer. See [Reading a disc](disc.md).

**A joined run takes the first row's name.** A file made of the whole list is the
list, and the list already has a name at the top of it: the first row's, prefix and
number and all. A name of its own would be a second thing to think of for a run whose
whole point is that there is one output rather than twenty -- and the subfolder still
does its work, so twelve episodes joined into one land in the folder the twelve would
have landed in.

**The join is a box on the output settings screen, not a screen of its own.** What it
changes is what the list comes out *as*, which is the question that screen answers, and
it changes the meaning of the three rows above it rather than adding a stage: with it
ticked the prefix and the numbering describe one file instead of twenty. Its master
picker sits on the same row, because a file made of several recordings and the shape it
takes are one question asked twice.

**The transitions go in the panel file output leaves empty.** The left panel of that
screen is the disc's: the programme name, the channel, the broadcast time, the chapter
count. Written as files there is nothing in it but the format summary, and a joined run
has six rows about one join to put somewhere -- which clip, which effect, how long,
which easing, what image, and the pair of buttons that put one answer on every join. Six
rows in the file settings panel would push the container and the sound off the bottom of
the window; six rows in the panel that is otherwise empty cost nothing.

**A transition belongs to the clip that gives way**, which is [the reference tool's own
arrangement](joining.md#transitions) and the only one that reads in the order the file is
written. So the picker lists every row but the last, and the last row's own setting --
which the reference tool reads as a fade to black at the end -- is not inherited from
"apply to every join": the window sends nothing for the last row, because a fade at the
end of the file is a thing to ask for rather than to be given by a button that was about
the joins.

**Two rows that would be written to the same file are numbered.** The list already
numbered the copies of one recording; two recordings of the same programme in different
folders share a name too, and every recording read off a disc is called `00001`. What is
numbered is therefore what would land on the same path, whatever made it collide -- the
alternative is a run that reports two files written with one of them silently gone.

**More than one output goes in a folder of its own.** A disc always does, since a disc is
the `BDAV` folder itself and two of them cannot share one; files do where there is more
than one of them, an evening's dozen cuts having no business landing loose beside last
night's. The name is filled in from the disc's title, or the project's, and is a plain
field after that -- emptied, the run writes straight into the folder above, and a single
cut goes where it was told to go with no folder made for it.

These are settings on the output settings screen rather than a question asked once per
file: the folder (empty meaning the input's own), the subfolder, the prefix (`cut_`), and
the container,
which is a list naming a container and its extension together — **Same as the input** /
`MPEG-2 TS (.ts)` / `M2TS (.m2ts)` / `MP4 (.mp4)` / `Matroska (.mkv)` / `WebM (.webm)` /
`QuickTime (.mov)`. **An entry is greyed out where the list cannot go into it.** That used
to mean WebM alone, on the grounds that every other container takes whatever reaches it,
and it stopped being true when VP8, VP9 and AV1 could arrive: a transport stream has no
stream type for any of the three, declares them as private data of no stated kind, and
writes the file without a word — and every player reads the pictures back as `bin_data`,
carried and unplayable. QuickTime turns the three away outright, and lossless sound with
them. So the window asks the engine, which keeps the table in `carry`: `containers_holding`
is handed the codecs in the list and the codec the sound is to be written in, and answers
with the containers that hold all of them. `lockContainer` greys out the rest and puts the
setting back to **Same as the input** where a recording is added that the answer changes.
**Same as the input** is never greyed: it is the absence of a choice rather than a
container, and each recording goes back into the kind it came out of.
**A container per entry** rather than one "video" line, because choosing one is what swaps
the extension; without that, the container would become "an extension you have to remember".

**The order of the list goes into the names.** The row's number goes between the prefix
and the name (`cut_01_…`) in two to four digits, which is on by default. That order is an
answer somebody gave — two halves of a film, twelve episodes — and a folder sorted by name
is where the answer is otherwise lost. It is the number *on the row*, counted off the list
rather than off the run, so a row that will not open does not renumber the rows below it.
The prefix and the number both have a standing answer in 環境設定, which is what a project
starts from; this screen is where one project disagrees with it.

TS output is verified on real material (60 seconds of terrestrial, **1798/1798 frames, 99.2%
lossless, interlacing preserved**). The engine branches on the container name, and only the
MP4 family needs the `avc3`/`hev1` manoeuvre — an Annex-B container carries parameter sets in
the stream natively and just works. One thing does differ: **in TS the start is 0.050 s, not
0.000 s**. MPEG-TS makes no promise of starting at zero, and it is a constant applied equally
to video and audio, so it does not affect sync.

**Multiple intervals are supported.** Every added cut is sorted and merged with overlapping
ones, and the output intervals are built as the complement, so the engine's precondition —
ascending, non-overlapping — always holds. On the seek bar, green is the output itself, light
blue the current selection, and a red vertical line a cut seam. Right after a cut the
selection collapses onto the seam.

Files exported from the GUI have been verified with `tests/verify_real.py` too: real
terrestrial material, 872/872 frames, 99.5% lossless, A/V 2.9 ms. Multiple intervals on real
material give 1799/1799 frames, 99.0% lossless, A/V 0.6 ms across two intervals. A
five-interval, 22-minute-34-second export produced by automatic commercial removal gives
**40589/40589 frames, 100.0% bit-exact, uniform timeline, interlacing preserved**.

> `verify_real.py` reports an "A/V skew" of 399 ms on that last material, but that is **a
> property of the material** and not an error in the output. This recording's audio track ends
> 383 ms before the video, visible in `start_time` plus `duration`. The last of the five
> intervals is a 1.5-second fragment sitting exactly at that end, so the whole difference
> shows up there. Export each interval on its own and the other four are all within ±18 ms,
> inside one AAC frame (21.3 ms). This metric is the **difference in length** between video
> and audio, not accumulated drift.

## Fast thumbnails and scene search (`thumbs.rs`)

The goal was to reproduce TMSR6's "search over a flowing filmstrip" and "hover a thumbnail of
the seek target". **Neither can keep up if it decodes on demand.** One seek plus a GOP decode
is hundreds of milliseconds, so issuing a request every time the pointer moves builds a
queue.

The answer is **to decode everything once, right after opening**. And **intra pictures alone**
suffice: non-keyframe packets are never even handed to the decoder, since handing them over
means they are parsed only to be thrown away. Broadcast material has an I picture every 0.5 s,
which is more than fine enough for hover and for scene detection.

**The thinning has to happen on the packet side.** Doing the same thing with libavcodec's
`skip_frame` (`AVDISCARD_NONKEY`) breaks — see below.

**Scene detection comes free on the same pass.** The way to find a scene change is to compare
adjacent I pictures, and those I pictures are already being decoded for the thumbnails, so the
extra cost is a few hundred bytes of signature. The signature is luma collapsed to a 16×9
average: a scene change swaps out a wide area of the screen, and anything finer would respond
to camera shake just as strongly.

**All key pictures are retained**, thinning only where holding them all would not fit in
`ThumbOptions::max_bytes` — 256 MB, which no ordinary recording reaches. The scroll-search
pictures come from here, so the retention interval is the granularity of the search. The cap
used to be a count and is now a size; [why](#the-cap-on-held-pictures-is-a-size-not-a-count).

| Material | Scan time | Thumbnails | Scenes |
|---|---|---|---|
| Nihonkai TV, 30 min (3.5 GB) | 4.6 s | 3607 / 37 MB (0.50 s apart) | 602 (3.0 s apart) |
| AT-X, 30 min (1.8 GB) | 2.1 s | 1889 / 14 MB (1.00 s apart) | 360 (5.0 s apart) |
| NHK E-Tele, 6.5 min (700 MB) | 0.8 s | 776 / 5 MB (0.50 s apart) | 129 (3.0 s apart) |

On the four-core VM, and with the pictures spread over those four cores; one decoder took 8.2,
3.6 and 1.5 seconds for the same three. See [one picture at a time left the machine
idle](#one-picture-at-a-time-left-the-machine-idle-entrypoolrs). Peak resident memory is 125 MB
for a 30-minute recording.

**The scene threshold comes from the material.** The baseline is "3× the typical difference",
but on a quiet educational programme the typical value is 0.0016, too small to mean anything,
so there is a floor. On material that moves throughout, marks would appear every half second,
so there is a ceiling of "one every 3 seconds on average", with the threshold taken as the
quantile that implies. On AT-X the material-derived value won (median 0.0672 × 3); on the
other two the ceiling did.

### One picture at a time left the machine idle (`entrypool.rs`)

**An entry picture decodes on its own, so each one is drained and flushed by itself.** That is
not incidental. A decoder handed a *subset* of a stream's packets cannot order what comes out
of it: it orders by picture order count, and the counts of pictures that were not consecutive
in the stream say nothing about which of them comes first. Fed the entry pictures of a Blu-ray
alone, one h.264 decoder handed back 1814 of the disc's 1992, a tenth of them out of order and
one of them eight seconds early. Draining each picture as it is sent is what makes the order
that comes out the order the file holds.

**It is also what left fifteen cores of sixteen idle.** libavcodec threads a decode two ways.
By frame, which needs several pictures in flight — and the flush is exactly what stops that.
By slice, which needs the picture to be coded in several — which of this material only MPEG-2
is, carrying a slice per macroblock row. Decoding 400 entry pictures with the decoder's thread
count set to 1 and then to 16 gave **the same figure either way** on H.264 and on HEVC; on
MPEG-2 it gave 287 a second against 766 (`examples/thumbcost.rs`).

**That is the whole of why the pass felt different on everything except MPEG-2**, and why
"adding a file is slow" and "the film strip does not follow in the cut editor" were one
complaint rather than two. A 53-minute 4K recording off a recorder's BD-RE took **3 minutes
21 seconds**, nearly all of it one core decoding; and until that finishes there is nothing held
for the strip to answer from, so every cell of it is decoded out of the recording as well.

So the pictures are spread. One demuxer hands each entry picture's packets to whichever worker
is free, every worker holds a decoder of its own, and what comes back is put into the file's
order again before the collector sees it. **Each worker does to its picture exactly what the
single decoder did to every picture** — send, drain, flush — so the answer is the same answer.
`examples/poolcheck.rs` builds the track both ways and compares it picture for picture.

| Whole recording, 16 cores | As one decoder | On a pool |
|---|---|---|
| MPEG-2 1920×1080 broadcast, 2 m 43 s | 0.64 s | **0.26 s** |
| VC-1 1920×1080 Blu-ray, 1 m 2 s | 0.72 s | **0.17 s** |
| H.264 1440×1080 recorder BD-RE, 46 min | 43.9 s | **5.5 s** |
| HEVC 3840×2160 recorder BD-RE, 53 min | 200.8 s | **34.2 s** |

**What a caller makes of a picture goes with it.** `make` runs on the worker, so scaling a 4K
frame down to 192 pixels and encoding the JPEG are spread too, and what crosses back between
the threads is the thumbnail rather than the picture. `Collector::take` — measuring a picture
against the one before it, and the thinning — stays on the one thread and in the file's order,
because that is the half that cannot be done out of order.

**The width is a memory budget, not a core count.** Every worker holds a decoder with a handful
of frames in it however promptly it is flushed, and a 4K 10-bit picture is 25 MB: sixteen
workers on the 4K material reached 1.4 GB resident against the single decoder's 0.4 GB. So what
is spent is what the frames may come to — 768 MB — which gives 4K seven workers and everything
smaller the machine. It costs almost nothing, the gain having flattened out well before sixteen
anyway: 161 pictures a second at eight workers against 174 at sixteen. On the four-core VM,
where the budget never binds, peak resident memory over a 30-minute broadcast recording went
from 114 MB to 125 MB.

**The film strip's own decode is spread the same way**, which is the other half of the
complaint: while the pass is still running the strip has nothing to answer from and decodes
every cell it draws. On the 4K material at `GOP・6 秒`, with nothing held, a refresh of 11
cells went from **482 ms to 196 ms** (`SC_ALLCELLS=1 examples/stripcost.rs`).

The strip's wider settings ask for a run per cell rather than one run of a dozen, and there a
pool buys nothing — so it is opened no wider than the first run has pictures for. Sixteen
decoders opened to decode one picture cost more than the picture does: on MPEG-2 at `GOP・3 分`
that showed up as a refresh a third slower than before there was a pool at all.

**And it found a picture that had been wrong all along.** Comparing the two ways on broadcast
MPEG-2 turned up three pictures of 314 that differed, all of them in the first twenty seconds —
and the single decoder's were the wrong ones. It gave a different picture on each run, one of
them visibly torn into vertical bands. Sixteen frame threads flushed between every picture is
not a thing that has to be deterministic, and at the head of a recording, where the first GOPs
are only half there, it was not. What the pool gives is the same picture every time.

`SMARTCUT_PICTURE_CORES=1` puts one decoder back, which is how the two are compared on one
machine.

### A pass that reads a recording stands aside (`nice.rs`)

**The pool gave the pass the machine, and the machine is not this program's.** Spreading the
entry pictures over every core is the right answer to "why is adding a file slow", and it is
the wrong answer to everything else running at the time: a file added in the background is the
one thing here that nobody is sitting and watching, and it was the one thing taking all sixteen
cores. Building a proxy is the same shape — a decoder and an encoder that each thread
themselves.

So the thread a pass runs on takes **nice 10** as the first thing it does, and every thread it
goes on to start inherits that. Measured on the four-core VM against four threads of competing
work, with a 2.6 GB broadcast recording read from a local disc:

| | the other work | the pass |
|---|---|---|
| each with the machine to itself | 11.9 s | 30.3 s |
| both, pass at its old priority | **16.3 s** | 30.3 s |
| both, pass standing aside | **12.5 s** | **88.8 s** |

That is the trade, and it is the one that was asked for: the other work goes from half again as
long to within five per cent of what it costs alone, and the pass pays for it — but pays only
while something else wants the cores. **On an idle machine there is no difference at all**: a
thread with nothing competing for a core gets the core whatever its nice value is, and the
picture pass measured 3.79 s against 3.83 s either way.

Nice 5 was measured and is not worth having: the other work came to 15.6 s, which is most of
the way back to 16.3, while the pass stayed at 30.7. The useful settings are 10 and nothing,
and `SMARTCUT_NICE=0` is nothing.

**It is taken once and never given back**, which is what decides where it may be asked for. An
unprivileged program can raise its nice value and not lower it again — `RLIMIT_NICE` is 0
unless somebody has raised it — so this is only ever called at the top of a thread that exists
for one pass and ends with it. `off_thread_behind` in the GUI gives each pass a thread of its
own for exactly that reason: the pooled thread `spawn_blocking` hands out would carry the nice
value into whatever it was given next, and what it is given next may well be the export.

**What stands aside**: reading a recording for the clip list (the walk and the entry pictures),
the proxy and thumbnail track built when a file is opened, and commercial detection. **What
does not**: the film strip's own pool — `Standing::Front`, because it exists to answer the
pointer inside a frame or two and standing aside is how it would fail to — the stage, and the
export, which is the thing somebody is actually waiting for.

On Linux the nice value belongs to the thread rather than the process, and a thread inherits
its maker's, so one call covers libavcodec's threads inside the pass as well. On Windows
nothing is inherited: each thread this program makes asks for itself (`THREAD_PRIORITY_LOWEST`,
without background mode, which would throttle the pass's I/O even on an idle machine), and the
threads libavcodec makes stay where the process is. For the entry pictures that costs nothing,
a pool worker decoding with one thread; the proxy's encode is the case that keeps its priority
there.

### `Track::interval` is measured, not asked for

**It used to report the floor, and the floor was an order of magnitude out.** What the pass is
given is "hold nothing closer together than this", which at the time was worked out as the
recording's length over the 4000-picture cap. What it holds are key pictures, and a recording
puts those where it likes. On a 2 m 46 s BS Fuji recording the floor came to **0.042 s** and
the pictures land **0.50 s** apart — and 0.042 was what the track reported, what the status
line printed, and what two decisions in `thumbs_at` were taken against.

`Track::interval` is now **the median gap between neighbouring held pictures**. The median
rather than the mean or the smallest: on that recording the gaps run from 0.27 s (an extra
entry point where the picture changed) to 6.5 s (a stretch with none at all), and neither end
is what the filmstrip is drawn at.

Two consequences, both in `thumbs_at`:

- **"Is the caller asking for something finer than we hold?"** now compares two numbers
  arrived at the same way — the median gap *asked* for against the median gap *held*. It has
  to be the median on the asking side too: GOP mode asks at the recording's own entry points,
  and one short GOP anywhere in the window would otherwise send the whole strip off to be
  decoded (1.7 s for sixty cells) when every time it asked for is a picture already in hand.
- **"Is the nearest held picture near enough, or is this a hole?"** no longer asks the spacing
  at all. Every time asked for down that path is a key picture's own, so the held picture has
  to *be* that picture: the tolerance is two nominal frames, which under 2:3 pulldown is one
  picture's worth. Taking it from the spacing made it scale with the recording's length for no
  reason to do with the question — a hundredth of a second on a three-minute recording, half a
  second on a half-hour one — and on the corrected spacing it would have grown to 0.50 s, wide
  enough to caption the picture beside a hole with the hole's own time. Thirty minutes of AT-X
  is where that showed: 25 of its 1889 entry points were closer together than the floor of the
  day and so were not held, and a tolerance of 0.45 s let each of those cells be answered by
  the picture next to it. (Under the byte budget that recording has no floor at all and there
  are no such holes; there still are wherever the budget does bite.) Two frames is itself too
  wide on a disc, so the tolerance is capped at **half
  the distance to the entry point either side**: a Blu-ray puts one at every scene change,
  and on a VC-1 disc a pair can be 0.067 s apart — the tolerance exactly — so a cell asking
  for one of the pair was answered with the picture from the other, a different shot under
  this one's caption.

Frame mode, meanwhile, was only saved from answering a 0.033 s request with pictures 0.50 s
apart by 0.033 falling narrowly under 0.038. It is now 0.033 against 0.45, which is not a
coincidence to rely on.

The seek index keeps the field in its format so that indexes already on disk stay readable,
but **the value in them is not trusted**: the spacing is taken from the pictures the file
carries, so an index written when the field meant the floor still loads with the right answer.
The stored number stands in only when there are fewer than two pictures to measure anything
from.

### The cap on held pictures is a size, not a count

The ceiling on the track used to be **4000 pictures**. A picture is 3–8 KB, so what that
really said was "about 25 MB" — but said as a count it stopped being about memory and became
about **length**, because the floor it implies is the recording's length divided by 4000.
Half an hour of broadcast is unaffected. A film is not:

| Material | Floor the count implied | Held | Spacing |
|---|---|---|---|
| BS Fuji, 28 min | 0.42 s | every entry point | 0.50 s |
| A VC-1 disc, 8 min | 0.12 s | 942 of 1203 | 0.80 s |
| A VC-1 disc feature, 2 h 20 m | **2.1 s** | about one in four | 2.1 s |

The film strip's cells stand on the recording's own entry points, and `thumbs_at` answers a
cell from the track only when the held picture **is** the picture asked for. A track coarser
than the cells is therefore not a track that answers approximately — it is one that does not
answer at all, and every cell falls through to a decode out of the recording. That is what
"the film strip does not keep up on a VC-1 Blu-ray" was. Measured over 20 refreshes at
`GOP・6 秒`, 12 cells each (`examples/stripcost.rs`):

| | Cells decoded | Cost per refresh |
|---|---|---|
| 8-min VC-1 disc clip, 4000-picture cap | 61 / 240 | 137 ms |
| the same, squeezed to the 2.1 s a film got | **240 / 240** | 313 ms |
| either, under the byte budget | **0 / 240** | 0 ms |

It shows on a disc first for two reasons that compound. A disc puts an entry point at every
scene change on top of one every second or so, so it carries about twice the entry points a
broadcast does and a pair of them can be 0.067 s apart — which the floor thins away even on a
short recording, where a film's floor is nowhere near. And VC-1 is dear to decode: a refresh
answered by decoding costs **250–780 ms** on 1080p VC-1 against **80–100 ms** on 1440×1080
MPEG-2, so the same fallback that broadcast material survives is one a disc does not. (Those
are one decoder's figures. The fallback is now spread over the cores as well — see [one
picture at a time left the machine
idle](#one-picture-at-a-time-left-the-machine-idle-entrypoolrs) — which shortens it without
making it a thing to rely on.)

**The budget is 256 MB and it is spent against measured pictures, not assumed ones.** The
collector counts what it has been offered, what it has kept and what the kept ones weigh, and
asks each time whether holding *every* entry point of the whole recording would fit. While it
would — which is every recording anyone opens here, a 2 h 20 m disc title coming to about
96 MB — **nothing is thinned at all**, and the strip has a picture for every cell it can ask
for. Only when it would not does a floor appear, and then it spreads what is left of the
budget over what is left of the recording. The projection counts the pictures *offered* rather
than the ones kept: thinning lowers the rate they are kept at, so a projection made from that
would report the budget safe again the moment it began thinning, and the floor would come and
go by turns.

On the 8-minute VC-1 clip the track goes from 942 pictures / 4.6 MB at 0.80 s to **1203 / 6.0
MB at 0.20 s** — every entry point — and the seek index from 5 MB to 6 MB. The index cache's
budget goes from 1 GB to 2 GB to match: a film's index is now around a hundred megabytes
rather than the same twenty-five as a television programme's.

`seek_index::VERSION` is bumped, because an index written under the old cap carries the thin
track and would otherwise be picked up in place of building the right one.

### A window's spacing is not the recording's

**Holding every entry point was not enough on its own.** With the budget in and the pass
finished, a Blu-ray episode read straight out of a 34 GB `.iso` still sent one refresh in
seven off to be decoded — the whole reel of it, three quarters of a second at a time. The
scroll search asks for a redraw every 70 ms, so at the fastest speed that is the strip
standing about while three quarters of a minute of the recording goes past under the
playhead. That is what "the film strip does not keep up when a Blu-ray is read from an ISO"
was.

What threw it there is the first of `thumbs_now`'s two tests: **is the caller asking for
something finer than we hold?** [`Track::interval` is measured, not asked
for](#trackinterval-is-measured-not-asked-for) made both sides of that comparison a median —
the median gap the cells ask at, against the median gap the pictures are held at. What it
left in was that the two were **measured over different stretches**: the asking side over
the few seconds on screen, the holding side over the whole recording.

On broadcast material that is a distinction without a difference. A GOP is half a second
wherever you look, so a window's spacing and the recording's are the same number. **A disc
is not like that.** It puts an entry point at every scene change on top of one a second or
so, so a minute of fast cutting carries them twice as thickly as a minute of dialogue. On the
episodes of the series disc measured, the entry points run from 0.42 s to 1.08 s apart against
a median of 0.96 s — and over a fast-cut stretch the cells, which stand on those very entry
points, come to ask at half a second. Under 0.9 × 0.96, so the whole reel was thrown to the
decoder although **every cell of it stood on a picture already in hand**.

`Track::spacing_over(a, b)` answers the same question about a stretch, and the gate is
weighed against that instead. Measured on the disc itself, out of the `.iso`
(`examples/stripcost.rs`, 40 refreshes of 16 cells at `GOP・6 秒`):

| A series episode, 11 m 52 s, 810 entry points | Refreshes decoded whole | Cells decoded | Cost per refresh |
|---|---|---|---|
| against the recording's spacing | 6 / 40 | 96 / 640 (15%) | 119 ms (790 ms on the six) |
| against the window's | **0 / 40** | **0 / 640** | **0 ms** |

`examples/scixdiag.rs` asks the same of the seek index the last open left behind, which is a
second rather than the minute a fresh pass costs, and says the same for five episodes of
that disc at both close settings: 1 to 7 refreshes in 40 fell back whole, and none do now.
Broadcast material was answering entirely from memory before and still is — the number it is
weighed against has not moved there, because on broadcast material the two are the same.

Frame view is untouched, and has to be: it asks at one frame, and what is held are key
pictures, which no material puts one frame apart. The tightest run of them measured anywhere
here is two frames, on a VC-1 disc — still more than 0.9 × the frame the view asks at — so
the gate turns frame view away wherever it is measured, and it goes on decoding for real.

### Verifying scene detection without looking

Scene detection is not verified by "looking about right". **A commercial boundary is always a
hard cut**, and it has been found through two completely independent routes — silence and logo
— so it can serve as the answer key (`tests/run_scene_tests.sh`).

```
602 scenes, CM 4 blocks: edges 8/8, 15s junctions 31/32
```

All 8 edges of the commercial blocks, and 31 of the 32 points on the 15-second grid inside
them, had a scene mark.

### "The filmstrip breaks on BS Fuji and BS Nittele" — one frame is not always one I picture

The report was that GOP-view cells showed **pictures from the wrong time** and that the
pictures themselves were **corrupted in places**. The decisive observation was that it does
not happen in frame view. Frame view decodes afresh every time through `shots_at()`
(`preview::walk()`), while GOP view comes from the thumbnail track built at open time. What
was broken was `thumbs::build()`.

That code set `skip_frame = AVDISCARD_NONKEY` on the decoder. **That setting is per picture**,
meaning "do not read the slices of non-I pictures". But **interlaced MPEG-2 does not always
put one picture in one frame.** Broadcast encoders switch between frame coding and field
coding depending on the content, and **a field-coded entry point is two pictures: an I top
field plus a P bottom field**. `AVDISCARD_NONKEY` throws the second away for being a P,
leaving either a half-decoded picture or no frame at all. That is what "corrupted" and "holes"
were, and the cells over a hole were filled by whatever distant picture `Track::nearest()`
returned. Measured, pictures **up to 16 seconds off** were being displayed.

It is material-dependent, hence "sometimes". Counting directly in the bitstream:

| Material | Entry points | Of which field-coded |
|---|---|---|
| BS Fuji (a series episode, 28 min) | 3371 | **350 (10.4%)** |
| BS Fuji (another series episode, 24 min) | 2879 | **669 (23.2%)** |
| BS11 | 422 | 1 (0.2%) |
| Terrestrial NHK E-Tele / AT-X | 776 / 487 | 0 |

**`skip_frame` was removed.** Non-keyframe packets are not handed over in the first place, so
it was redundant to begin with and did nothing but harm. Scan time went from 16.8 s to 17.1 s,
essentially unchanged. Retained thumbnails went from **3020 to 3371** — the full count of
entry points — and every one is 0.000 s from its access point. The JPEGs are **byte-identical**
to re-decoding the same times through `shots_at()`.

Two more things were fixed along the way:

- **The last GOP was being dropped.** The decoder holds one picture back for reordering, so
  without `send_eof()` after the packets are exhausted, only the entry point at the end of the
  file never comes out. `preview::walk()` already did this.
- **`Track::nearest()` does not care about distance.** With a hole in the track it returns
  *something* however far away, and the filmstrip lines that up with a caption from a different
  time. `thumbs_at` now treats "further than the retention interval" as a hole and really
  decodes that one cell. Material thinned by the cap of the day (25 out of 1889 on 30 minutes
  of AT-X) was rescued by the same path, and material thinned by the byte budget still is.

### "No audio" — only sample-accurate × TS was broken

Chasing a report from real material, **exactly one of the four combinations** was broken. Two
causes had stacked up.

1. **The output stream always advertised the source's parameters.** On a re-encode the packets
   come from our own encoder, yet the output-side parameters were copied from the source. MP4
   does not notice, but **MPEG-TS uses that parameter set's extradata to re-wrap raw AAC into
   ADTS**, so a muxer handed somebody else's identity writes out bytes with no sync word. To a
   decoder that is noise; to a player it looks like silence. Fixed by constructing the encoder
   **before declaring the stream** and taking the identity from it.
2. **Timestamps were not converted on the re-encode path.** The copy path converted seconds to
   the output time base, while the re-encode path wrote the encoder's sample count directly.
   MP4's audio time base happens to be the sample rate, so it worked by accident, but **TS
   forces 90 kHz and a 799-second track came out as 426 seconds** (exactly 48000/90000).

Both are the kind that pass by coincidence in MP4, and **they were missed because only one
container had been tried**. TS × sample-accurate has been added to
`tests/run_audio_content_tests.sh`.

### Two more found along the way

- **An access point's time can be negative.** Source times are formed by subtracting the
  container's start time, so the first picture can land at −0.0000003 seconds. The head of a
  range is rounded to that, so cutting from the beginning dies with "cannot seek to that time".
  A floor of 0 is now applied when the index is built.
- **"Seek to the start" did not mean the start of the file.** It aimed at the container's start
  time, but MPEG-TS binary-searches byte positions by time, so if the first PES found has a time
  later than the header claims, **it lands after the file's first entry point** — and from
  there, there is nowhere to go back to. Aiming at 0 or below now means "the very first" rather
  than a time (`cut::seek_to`).

  **The same trap remained on the preview side (`preview::walk`).** Aiming at the first entry
  point lands on the second, reproducibly, on all four pieces of real material to hand, and on a
  recording with an entry point at time 0 **the first picture simply cannot be read** — with
  nowhere to go back to, the `seek_margin` retry lands in the same place. The strip's first cell
  was empty during building, and `shot_at` quietly returned the picture at 0.6 s. This too now
  means "the very first", and the boundary is **the first entry point** rather than 0. Nothing
  before it can be decoded anyway, which removes an entire pass of aiming, missing and retrying.

### A decoder handed a subset of a stream cannot order what comes out of it

Both paths that read only the entry pictures — the strip's own decode and the
thumbnail pass behind it — send the key packets to the decoder and nothing else, which
is the whole point: an entry picture decodes on its own, so everything between them
can go by unparsed. But a decoder orders its output by the picture order count, and
**the counts of pictures that were not consecutive say nothing about which comes
first.** Fed the entry pictures of a pressed Blu-ray alone, one H.264 decoder handed
back 1814 of the disc's 1992, a tenth of them out of order and one of them eight
seconds early.

Both halves of that are damage. A picture arriving before one already collected is
measured against the wrong neighbour for the scene marks, and one arriving behind the
spacing is dropped for being too close to it — while in the strip, a picture from past
the end of the run being drawn stopped the run there with its remaining cells empty.

Each key packet is **drained on its own** now, because it was sent on its own, and
what comes out is the order the file holds. The disc's thumbnail track goes from 1814
pictures to all 1992, none out of order and none astray; the strip answers 40 of 40
entry points where it answered 32, and does it in half the time. Material that
reorders nothing — an interlaced MPEG-2 recording — is unaffected either way, at 2941
of 2941 before and after.

### An entry picture marked in one packet can still take two

The rule those paths skip by is the key flag: a key packet is an entry picture, everything
else is not, and everything else goes by unparsed. **PAFF breaks the rule.** A Blu-ray
recorder codes 1440x1080 H.264 as field pairs, libavcodec's H.264 parser hands each field
over on its own, and only the first of the pair carries the flag. Fed that half and then
drained, the decoder holds it back waiting for the other half and gives nothing at all
back: **0 pictures out of 3802 entry points** on a recorder's own BD-RE.

Nothing failed and nothing was logged. The clip's row had no picture, its film strip had
no cells, its scene marks were an empty list, and the cached index was written down with
no thumbnail track in it. The material decodes perfectly well — the cut editor's own
preview, which sends every packet, shows it — so the report from outside was simply that
the pictures were missing on these discs and on no others.

`EntryPictures` now says which packets an entry picture is made of, and the three passes
that read only entry pictures — the thumbnail track, the film strip's own decode, the
one-read scan — ask it instead of asking the key flag. A field-coded half is sent and
nothing is read back; the packet behind it is always its other half and goes in next; only
then is the decoder drained. The disc measured here goes from 0 held pictures to 5564 at
0.50 s apart, with 929 scene marks, and the strip answers every cell from the track
instead of decoding it. Both halves of the pair land in one picture, so the count is
pictures and not fields.

Material that codes no fields is untouched, by construction rather than by intent: the
question is asked of the packet, and a packet that opens a whole frame answers no. Over 12
broadcast recordings and 6 reference discs — MPEG-2 broadcast, MPEG-2 DVD, H.264 and VC-1
Blu-ray, a recorder's BDAV — not one key packet is a field picture, and the pass sends
exactly what it sent before. Broadcast MPEG-2 is the near miss worth naming: it codes
field pairs too, but its parser joins the pair into one packet, so the packet holds a
whole frame's worth and the old rule was right about it.

### Refinement — the mark is an I picture, the cut is just before it

What scene detection finds is "the I picture that first showed the new image"; the cut itself is
inside the preceding GOP. So just before jumping, that one GOP is fully decoded and the place
where consecutive pictures differ most is located (`thumbs::refine()`, about 95 ms). Measured, it
moves 0 to 0.47 s earlier.

There was a trap here. **Refinement always moves earlier, so searching onward from the result
comes back to the same scene.** "Next scene" does nothing. Fixed by checking per candidate
whether it really advanced, and moving to the next candidate if not.

## The seek index (`seek_index.rs`)

Two passes stand between opening a recording and being able to work on it, and both give
**exactly the same answer every time the same file is opened**.

- **The access-point index** (`index::PacketScan`) — every packet read once, in decode order.
  Open GOPs and leading pictures can be learned nowhere else. About a second per gigabyte from
  cache, far worse from a disk.
- **The thumbnail track** (`thumbs::build`) — every key picture decoded once: the pictures the
  hover, the strip and the scroll search show, and the scene index that falls out of comparing
  them. Around 15 seconds for half an hour of 1440x1080 MPEG-2.

The same answer does not need working out twice. **Both are written to one file and kept** —
that is the seek index. On 30 minutes of Nihonkai TV (3.7 GB):

| | First time | Second time |
|---|---|---|
| The walk (3607 access points) | 3.35 s | 0.09 s |
| The thumbnail track (3607 pictures, 602 scenes) | 15.4 s | 0.12 s |
| Total | 18.1 s | 0.13 s |

The file is 37 MB, of which the index itself is 133 kB; the rest is all JPEG.

**This is not a proxy.** Nothing is re-encoded and nothing is made to stand in for the
recording; the pictures still come from the recording itself. All the index says is **where in
the file they are**, which is the part that was being worked out from scratch every time.

### What makes the substitution invisible

**The seam is `index::IndexSource` itself.** A held index hands back what the walk would have
handed back, so nothing below `scan_with` can tell which one answered. That the two agree is
checked on every run by `tests/run_index_tests.sh`: the access-point count, the open-GOP count,
the mean GOP, the plan for the same cut, and the scene list.

**Never pick up a stale one.** The hash in the filename is taken from **the path, the size, the
modification time and the format version** (the same FNV-1a as `proxy::cache_path`), so a file
re-recorded under the same name gets its own index. If one that does not fit is read anyway, the
open fails, the index is deleted and the recording is read instead: being one open slower beats
quietly using the wrong answer.

Writing goes to `.part.scix` and is renamed into place at the end. Close the application while
37 MB is being written and **the half-written file never looks like a finished one**.

Old ones are cut off at **32 files or 1 GB, whichever runs out first** (`prune`). More files and
a smaller budget than the proxy's eight and 4 GB, because one is three orders of magnitude
smaller — about 40 MB per half hour, so a gigabyte holds more than twenty. The index for a
recording finished last week is still worth keeping, which is exactly the point. (The budget
later went up to 2 GB, when a film's index grew; see above.)

**Neither limit takes the index of a recording that is in the list** (0.8.20). The list is
indexed from the top down, so with thirty-odd hour-long recordings in it the top rows' indexes
were deleted while the rows were still there, and each took half a minute to read again when it
was opened for cutting. The GUI remembers every recording the list has held in the session —
told by `list_rows` as rows arrive, so a row still waiting its turn counts — and hands their
indexes to `prune` to spare. They still count towards both limits (0.8.21): counted only where
they fell in the newest-first order, an old one left room for a full 32 files and 2 GB of others
on top of it, and the cache could reach nearly twice its size. What is over now comes off the
recordings the list has not held.

### Byte offsets — taking the guesswork out of seeking

The index also carries the **byte offset** of every access point (`AccessPoint::pos`).

It matters because MPEG-TS has no seek table: given a timestamp, libavformat **bisects the file
on byte position**. The landing is near the target rather than on it, and in decode order an I
picture sits *before* its leading pictures, so overshooting by a little means missing the entry
point entirely. Without an index the remedy is to aim `seek_margin` seconds early and read
forward, paying a few GOPs of decoding every time the pointer moves — and sometimes that was
still not enough.

Given the byte there is nothing to guess. `index::seek_to_entry` jumps there with
`AVSEEK_FLAG_BYTE`, and the next packet out of the demuxer is the one wanted. On 30 minutes of
Nihonkai TV with the index already held, `--preview` (including process startup):

| Time | Timestamp seek | Byte seek |
|---|---|---|
| 300.5 s | 0.23 s | 0.12 s |
| 900.25 s | 0.25 s | 0.14 s |
| 1500.125 s | 0.26 s | 0.16 s |
| 1799.9 s | 0.30 s | 0.17 s |

Startup is 0.09 s of that, so the picture itself goes from **around 0.15 s to around 0.05 s**.
That the JPEG is byte-identical either way is checked by `run_index_tests.sh`.

**Only the stream containers.** MP4 and Matroska demuxers walk a sample table of their own,
which moving the file position does not touch — and both carry a real seek table, so a timestamp
seek is exact there already. `Source::byte_seekable` draws that line (`mpegts`, `mpeg`, and raw
elementary streams). The old path comes back with `SMARTCUT_BYTE_SEEK=0`.

## Proxy editing (`proxy.rs`)

**Off by default. 環境設定 turns it on, and `SMARTCUT_PROXY=1` is what it starts at.**

The idea is that continuing to decode the loaded recording as it is, is **too expensive just to
look at pictures**, so right after opening, the whole thing is decoded once and rewritten small.
From then on the preview, the filmstrip, playback and scene search read from that file. Cutting
and export keep reading the recording itself — the proxy is **for looking, not for cutting**.

What changed is what "too expensive" was made of. Three reasons were given, and
[the seek index](#the-seek-index-seek_indexrs) removed two of them for orders of magnitude less.

| Why it is expensive | The index | The proxy |
|---|---|---|
| MPEG-TS seeks by byte position, lands past the target, and has to go back `seek_margin` and try again | **Gone.** It holds the byte offset, so there is nothing to guess | Gone |
| The packets are walked again on every open to reach the same pictures | **Gone.** It is written down | Gone |
| 1440x1080 MPEG-2 is simply heavy to decode per picture | Remains | **Gone.** The pictures are small, all-keyframe, and carry no B pictures |

For that third one the proxy costs 85 seconds and 2.3 GB per half-hour recording. But decoding
one picture of broadcast 1440x1080 MPEG-2, with an index in hand, is **50 milliseconds** — not
heavy enough to be worth that price. So it is off by default, and kept for when the material
really does get heavy: 8K, high bit depth. What follows is the record for when that day comes.

### Two conditions for the substitution to be invisible

**The clocks must match.** Each proxy picture carries the original picture's display time on the
same basis as `crate::scan`. A proxy time **is** a source time; there is no conversion table, so
there is nothing to get wrong and nothing that can drift out of sync when the cuts move.

> This one bit once. Containers have opinions of their own about where a timeline begins. MP4
> advertises its own `start_time`, writes an edit list, and sometimes quietly shifts everything so
> the first sample lands at 0. Some of that is undone on reading back, and whatever is not leaves
> **every proxy picture uniformly 10 ms early**. That is a third of a frame, so a wrong picture
> does not look wrong. Now the container's claims are ignored entirely and **the first proxy
> picture's time on the recording's side is written into a side table**, with the whole timeline
> translated to match.

**The access points must match.** A keyframe is forced at every access point of the original
recording and nowhere else (`sc_threshold` and `x264-params scenecut=0` stop the encoder from
deciding for itself; `min-keyint=1` stops it refusing a forced one for arriving too soon after the
last). As a result the proxy's index lands on the same pictures, and the thumbnail track built
from it sits on the same key pictures as one built from the original. On 30 minutes
of Nihonkai TV, `frame I:3607` — exactly the recording's 3607 access points.

> **A picture is matched, not an instant.** An index says when each access point is, and that time
> is not always the moment the picture is shown: a container's own seek table is written on the
> clock the file keeps before its edit list moves it. On the 29.97 fixture here every entry but the
> first came out two frames early, and on the open-GOP one five. Taken at its word, the keyframe
> was forced onto the picture two before the access point — which is not an access point at all, so
> the proxy had entry points the recording does not have and was missing the ones it was standing
> in for. What an index names is a key picture and nothing else is, so that is what is asked of a
> picture: an I picture, with the next point still within half a group of it.

**The recording can change shape partway through.** A scaler is built for one size and one pixel
format and takes nothing else, and this pass built one from the first picture and kept it for the
file. A broadcast that runs across a programme boundary carries 1440x1080 on one side of it and
720x480 on the other, and there the first picture of the second shape ended the build. The shape
the scaler was built for is kept beside it now, and a picture that stops matching gets a scaler of
its own. What comes out does not change size — a stream is one size or it is not a stream — so the
later shape is fitted into what the first picture settled, which stretches it where the two do not
share an aspect. A proxy of the wrong shape is worth more while a cut is being placed than no
proxy at all. (`preview.rs` builds a scaler for every picture it is asked about, and was never
exposed to this.)

### The thumbnail track comes free on this pass

The pass that builds the proxy is decoding the whole recording anyway, so **handing the pictures
that land on access points to `thumbs::Collector`** yields the thumbnail track and the scene
index at the same time. 602 scenes on a 30-minute recording, identical to the dedicated pass.

From the second time on the proxy is in the cache, so the track is rebuilt by scanning **the
smaller file** — 1 second for 2.8 minutes of BS Fuji, the same material that took 10 seconds to
build.

> This used to say: "The track itself is not saved: it is JPEGs, 37 MB for a 30-minute recording,
> and reading it back is about as much work as rebuilding it." That was true while rebuilding
> meant a pass over a small proxy. The moment the proxy stopped being built by default,
> "rebuilding it" went back to 15 seconds against the recording, against 0.12 seconds to read it
> back. It is now written out alongside [the seek index](#the-seek-index-seek_indexrs).

| Material | Proxy build | Result |
|---|---|---|
| BS Fuji, 2.8 min (300 MB, anime) | 7.1 s | 52 MB / 960x540 / 4995 pictures |
| Nihonkai TV, 30 min (3.7 GB) | 85.5 s | 1503 MB / 960x540 / 54089 pictures |

Size varies 3× with the material — 1.1 GB/hour for anime, 3.0 GB/hour for live action. Flatter
pictures compress smaller, so **the cache is bounded by bytes, not by file count**; see
[the cache](#the-cache).

What it costs comes back frame by frame, though the amount coming back got smaller once there
was an index. On 30 minutes of Nihonkai TV, `--preview 900.25`, including process startup and
with the index already held:

```
from the recording   0.14s   <- 0.09 s of that is process startup; the picture itself is 0.05 s
from the proxy       0.10s
```

Before the index the same table read "from the recording 3.05 s (2.8 s of it the packet scan) /
from the proxy 0.10 s". **Most of what the proxy was buying was the scan**, and what is left is
one picture's decode. The filmstrip decodes 41 frames at once, so if anywhere, that is where it
still tells.

### Separating the reading side from the writing side

For a long time this pass **did everything on one thread**. libavcodec uses one thread unless
told otherwise, so decoding was slow to start with, and that same thread also carried the scaling
and the handoff to the encoder. Of four cores, effectively two were working.

Only two things changed. **Pass the core count to the decoder** (`crate::video_decoder`; MPEG-2
gets slice threading and H.264 frame threading — the codec chooses), and **move scaling, encoding
and muxing to another thread** (`proxy::write_side`, a synchronous channel of depth 8). The
reading and writing sides do about the same amount of work — on 6.5 minutes of terrestrial, 18
seconds of decoding against 13 of scaling plus 6 of encoding — so what used to add up in series
now overlaps, and **the same material went from 40.3 s to 23.3 s**.

The writing side finishes when the channel closes. If `stop` is raised part-way, the sender is
dropped, the thread joined, the partial file deleted and `cancelled` returned, so **an interrupted
proxy never looks like a finished one**.

### Does it have to be H.264?

No. But **H.264 was not the cause of the cost either**, so it was measured before deciding. 2.8
minutes of 1440x1080 MPEG-2 on the 4-core VM; decoding alone is 3.4 s, which is the floor:

| Encoder | Added cost | Per hour | SSIM |
|---|---|---|---|
| libx264 `veryfast` CBR (old) | 4.2 s | 0.29 GB | 0.9913 |
| libx264 `ultrafast` CRF (new) | 3.7 s | 1.25 GB | 0.9946 |
| mpeg2video `-g 15` qscale | 2.4 s | 0.39 GB | 0.9825 |
| mpeg2video all-intra | 2.4 s | 2.7 GB | 0.9816 |
| MJPEG q=3 | 3.6 s | 3.2 GB | 0.9827 |

(SSIM is measured against **the source scaled to the same size**, so it isolates the coding loss.
Resolution loss is separate, and larger.)

Intra-only (MJPEG, all-intra MPEG-2) is attractive because any frame can be decoded on its own,
and that part is real. But **it was not faster**. The cost on this path is the sheer pixel count,
not motion search, and scaling is effectively free (1800 frames of 1440x1080→960x540 in 0.2 s on
one thread). In exchange the size grows 3–10× and the quality loses to H.264. Lowres decoding
(`AVCodecContext.lowres`) was tried too: 1.18 s → 1.13 s. MPEG-2's cost is in bitstream parsing,
not the IDCT.

**Both of the things that worked were inside H.264:**

1. **`veryfast` → `ultrafast`.** What a slow preset buys is bits, not pictures. A proxy is a
   temporary file that will be gone this week, so this leans the opposite way from a delivery
   encode: **spend disk, buy time**. Measured on 30 minutes of live action, `ultrafast` gives
   85.5 s / 1503 MB against `veryfast`'s 132.3 s / 719 MB. The size halves, but the wait when you
   open the file getting 1.5× longer hurts more. The size is absorbed by the cache budget.
2. **CBR → CRF.** The old setting targeted an average bitrate of `width × height × fps × 0.06`
   (930 kbps at 960x540). On top of that **an IDR is forced at every access point of the original
   recording**, so an I picture every 0.5 s eats most of the budget and everything else starves.
   Do the same forcing under a fixed quantiser and **the only price is size**.

### How the encoder is chosen

It tries `h264_nvenc` → `h264_videotoolbox` → `h264_amf` → `h264_qsv` → `libx264` → `mpeg4` and
**uses whichever opens**. Hardware is tried first for the reasons in
[licence and patents](#licence-and-patents), and `mpeg4` is always present in libavcodec, which
makes it the last resort.

**"It opened" is not "it works".** A hardware encoder that is merely present in the build will
open on a machine with nothing behind it, and **refuse only when the first picture is handed
over** — by which time the file is part-written and there is no route to the next candidate. So
one throwaway picture is pushed through first, and the encoder that accepted it is re-opened for
the real run.

> The last resort had a trap of its own. **MPEG-4 part 2 writes its own time base into the
> bitstream in 16 bits** (`vop_time_increment_resolution`), so MPEG-TS's 90 kHz is too large and
> **it will not open at all** — that is, on exactly the material this tool exists for, the last
> resort was inoperative from the start. It is now given 60 kHz and the packets that come out are
> converted back to 90 kHz. Real broadcast timestamps divide evenly; when they do not, the error
> is under a microsecond.

The width is 1280 and the quality CRF 22 (`SMARTCUT_PROXY_WIDTH` and `SMARTCUT_PROXY_QUALITY`
change them, and `SMARTCUT_PROXY_ENCODER` picks the encoder itself). Quality is expressed in x264
CRF, and `quality_for` maps it onto each other encoder's scale — a fixed quantiser for hardware
encoders (`constqp`, `global_quality`, `cqp`), qscale for the MPEG family. **Whichever you get, it
is one knob meaning one thing.**

Width matters because the preview requests **the stage's real pixel count** (`stageWidth`). It
used to ask for a fixed 960, but with a 720-wide proxy `encode_jpeg` capped there, and a wider
stage got the browser to stretch it — **the proxy's width was the ceiling on picture quality**,
which is what "far too low quality" really was. It matters far more than the coding loss. The same
ceiling is why 960 was later raised to 1280: on a screen with a device pixel ratio above 1 the
stage asks for the full 1920, and 960 was again the number it got back.

The cap is measured in **square-pixel width**, not coded width. 1440x1080 broadcast material is
displayed 16:9, so keeping all 1080 lines needs 1920 across; stop at 1440 and the height has to
drop to 810, throwing away a quarter of it. The proxy has square pixels, so there the two agree
(1920 is the number `stageWidth` caps at).

**The proxy's own cap counts the same way.** `SMARTCUT_PROXY_WIDTH` is first capped at the
material's square-pixel width (1920 for 1440x1080 broadcast material; capping at the coded width
of 1440 was a counting error, and asking for 1920 built only 1440x810), and above that sits an
absolute **1920x1080** (`proxy::MAX_WIDTH` / `MAX_HEIGHT`). Since the stage caps at 1920, a larger
proxy **pays build time and disk only to be scaled down before anyone sees it**. The cap applies
to the picture itself, so material taller than 16:9 — 4:3 at 2880x2160, say — hits the 1080 height
first and the width comes down to 1440 to match.

| Width | Build | Size |
|---|---|---|
| 960 | 7.0 s | 48 MB |
| 1152 | 8.2 s | 61 MB |
| 1280 | 9.1 s | 87 MB |

1280 is the default: the time in that table is **paid the moment you open a file**, and this is
the last row where the picture is still improving faster than the wait grows. On a slow disk, use
`SMARTCUT_PROXY_WIDTH=960`; with cores to spare, go up towards the 1920 cap.

The output is written with **square pixels** — broadcast 1440x1080 is 16:9 on screen, so scaling
it as-is would hand a squashed picture to the timeline. The scaling itself evens out interlacing
combs, so the proxy needs no deinterlacer. B pictures are not used, since with decode order
matching display order there is one fewer thing between the pointer and the picture.

Audio is not put in the proxy. Playback audio is read from the recording directly, and speed is
not a problem there.

### The cache

`<cache>/dev.smartcut.app/proxy/<name>-<hash>.mp4`. The hash is taken from **path, size, mtime,
width and quality**, so a file re-recorded under the same name, or a change of width or quality,
gets its own proxy. Writing goes to `.part.mp4` and is renamed at the end, so an interrupted proxy
never looks finished; it counts as complete only with its `.marks` sidecar present too.

Old ones are pruned at **8 files or 4 GB, whichever comes first**. A file count alone is not a
limit, because one proxy's size moves with the recording's length and the requested quality, so
the same "8 files" can be 300 MB or 8 GB. At the 1280 default a 30-minute recording builds a
2.3 GB proxy, roughly 4 GB per hour of programme, so 4 GB is two 30-minute programmes.

The newest one is never pruned even over budget, because that is the one being edited. **That is
also why the budget has to clear one proxy on its own.** At 2 GB with a 1280-wide proxy it no
longer did, and every file but the newest was deleted as soon as it was written — reopening
yesterday's recording would rebuild it from the recording every time.

### Editing works without a proxy

Which is now the default. Set `SMARTCUT_PROXY=1` and then have no encoder open, or an unwritable
cache, and each of those only leaves the preview slow; editing itself still works. When the build
fails the reason is shown under the strip and it falls through to
[the seek index](#the-seek-index-seek_indexrs) path. The same applies while it is building: the
track cannot speak yet, so the recording answers with its own pictures.

### Five reasons it froze while building

"You can edit while it builds" was the claim, but in practice **moving the strip while the proxy
was building froze it solid**. There were five reasons, each independent.

The first three stopped the window locking up, but **it still "froze"**. Measured, it had not
stopped: one strip update took 1.5–1.9 s, and right-drag search asks for a redraw every 70 ms, so
the pictures were always more than a second behind. On a 24-minute recording, when the playhead had
reached 23 seconds the strip was still showing around 5. And the preview during a search was drawn
from `hover_thumb` (the track's holdings), which is empty until the build finishes, so **not one
picture moved**. Not stopped, but indistinguishable from stopped.

**1. Decoding ran on the window's thread.** Tauri's `#[tauri::command]` runs **on the thread that
paints the window** unless it is `async`. `thumbs_at`, `preview` and `scene_search` were all
synchronous functions, so the webview could not repaint a single pixel until a decode finished.
With a proxy that is tens of milliseconds and goes unnoticed; without one it is a seek plus a GOP
decode from the recording, while the encoder occupies all four cores. Every command that touches
pictures now goes through `off_thread()` (`spawn_blocking`), as do `open_source`, which reads the
index, and `make_plan`, which may go and read the first picture.

**2. A wide window decoded "everything the window spans".** `shots_at()` treats evenly spaced times
as one run and **seeks once, then keeps decoding forward**. For one-frame steps that is right. But
"GOP · 3 min" asks for 13 times 14 seconds apart, and the same rule would decode three whole
minutes to keep 13 pictures. Broadcast material has an access point every 0.5 s and a seek lands on
one, so **past 2 seconds it is cheaper to seek again**. That cap was added to the run-breaking
condition.

**3. Redraw requests piled up faster than decoding.** Right-drag scroll search calls for a strip
redraw every 70 ms, and playback calls for one every frame. When one takes a second the queue only
grows, and the pictures that come back are from a position long since passed. Wheel decoding
already had a "one at a time, newest request wins" mechanism, so the strip got the same one
(`askStrip`).

**4. The thumbnails being built were not handed over until the end.** The proxy pass decodes the
recording's access points in order from the start, and the thumbnail track accumulates in
`thumbs::Collector` as a by-product. But the track only entered `Thumbs` **after the pass
finished**, and for the one or two minutes before that the strip, the scroll search and the
keyframe cards all decoded from the recording on the grounds that "we have nothing" — **not using
pictures that were already in hand**.

Now they are collected every 0.5 s via `Collector::take_new()` and appended (`share` in
`proxy::build`, `hold()` on the GUI side). Anything already passed answers instantly from memory,
and since `hover_thumb` can answer, the pictures move during a search too. What has been handed
over does not remain in `Built::track`, so the head and tail are stitched back together at the
end — and the stitched track matches a one-pass track built from the cache in both picture count
and scene count.

That is why `Track` carries `covered`, meaning **how far it can speak for**. `nearest()` returns
its last held picture when asked past the end, so without it a picture from a different time
appears where nothing has been decoded yet. `thumbs_at` was already checking the time difference
against its holdings; `hover_thumb` was not.

**5. The GOP strip was decoding the insides of GOPs.** "GOP · 6 s" asks for 13 times 0.5 s apart.
That is tighter than #2's 2-second cap, so it becomes one run and decodes six whole seconds to keep
13 pictures — 180 pictures of 1440x1080 MPEG-2, 1.8 s. But in GOP mode the cells are **by
definition all access points**, and an access point's picture can be decoded on its own
(`thumbs::build` has always relied on this). So **when every requested time is an access point,
non-key packets are not handed over** (`keys` in `preview::walk`). 13 pictures decoded, 0.24 s.

The discarding happens at the packet stage, not through `skip_frame`, for the same reason as the
note in `thumbs::build`: a field-coded entry point is one packet holding an I top field plus a
**P** bottom field, so `AVDISCARD_NONKEY` would halve the picture. That the resulting JPEGs do not
differ from a full decode by a single byte is confirmed by `examples/keysdiag.rs`.

While building, the strip is now **0 seconds for anything already passed and 0.24 s beyond it**.
`examples/proxydiag.rs` runs a build while hammering the strip and measures both.

## Two languages, settled before the first paint (`i18n.js`, `lang.rs`)

The program was written in Japanese throughout — the wording follows TMPGEnc MPEG Smart Renderer 6,
which is where the shape of these screens comes from — and the strings stayed where they were used.
That is fine until the same sentence has to exist twice, at which point **the place a line is
written down has to stop being the place it is printed**.

So every line either window shows lives in one catalogue (`gui/src/i18n.js`), under a name, and is
fetched with `t("row.sub", { len, frames, ... })`. Nothing else about the code changed: the callers still
build their sentences where they built them, they merely ask for the words rather than holding
them. The markup asks for itself — `data-i18n` on an element is its text, and `applyStatic()` fills
in every one of them, with `-html`, `-title`, `-aria` and `-ph` for the markup, the tooltip, the
screen-reader name and the placeholder of the few that need one of those instead.

A name with nothing to fill it is left standing rather than blanked. A line printing `{clip}` is a
bug you can see and read; a line that quietly lost half its sentence is one you cannot. Japanese is
what a missing line falls back to, since it is the language every string is guaranteed to exist in.

### Where the answer comes from, and when

**Synchronously, before anything is drawn.** What the user chose in Preferences if they chose
anything, and otherwise what `navigator.languages` says the machine is set to, in order, passing
over any language the program has no words for — a machine set to German should come out in English
rather than in whatever its first entry happened to be. An answer that arrived a tick later would
mean every window painting in Japanese and then correcting itself, which is exactly the flicker a
preference is supposed to spare you.

The one asynchronous part is a **second opinion** (`confirmWithOs`), because the webview's idea of
the machine is not the same answer on every platform: WebKitGTK's comes from the process locale and
WebView2's from the browser's preferred languages, and neither need agree with what the desktop is
set to. The backend can read `LC_ALL`, `LC_MESSAGES` and `LANG` directly — the order the C library
reads them in, with `C` and `POSIX` passed over as naming no language — so it gets the last word.
Only ever while the preference is "Automatic", though: a user who chose English on a Japanese
machine meant it.

### Both windows, one choice

The preference lives in the webview's own store (`localStorage`, `smartcut.lang`) rather than in a
file behind a command. Both windows are the same origin, so the editor reads what the list window
wrote without anything crossing the wire, and a preference this small is not worth a round trip on
every window that opens.

A window already up does not read the store again, so changing the language emits `lang-changed` and
the editor follows. What is carried is the language this window **resolved to**, not the preference:
"Automatic" is answered from the webview's own idea of the machine, and this window may already have
been put right by the backend's.

Redrawing is `onLangChange`. The static markup is not its business, since `applyStatic` has run by
then, and what is left is everything built out of `t` at the moment it was shown. Most of it is
simply drawn again. The sentences that were **stored** rather than drawn — what a commercial
detection found, how a clip's index was come by — are worked out again from what they were worked
out from, which is why a row remembers where its note came from. A note the editor wrote is left
alone, since the list does not hold what it was made of. And the editor window's *title* is the list
window's doing, since it names the clip and only the list knows how to name it, so the list window
puts that right too, through `retitle_editor`.

### The half that is Rust's

Most of what is read is the webview's. What is left is what only that side can say: why a recording
would not open, why a share is not there, and the phase names that go under a progress bar while a
pass runs.

`lang.rs` keeps one `AtomicU8` — one user looking at one program, so a language is not a property of
a window or of a call — and `set_lang` is **told, never asked**, the same way `DIRTY` is. It starts
at whatever the machine is set to, so that anything said before the frontend has finished starting
up is already right, and the frontend settles it for good the moment it knows.

The strings themselves stay at the point they are printed, in a `tr!` / `trf!` macro pair rather
than in a table somewhere else that goes stale: a sentence and its translation read together.
`format!` wants a literal, so the choice is made around the call rather than inside it, and both
wordings name the same holes and are filled from the scope the way `format!` does — which makes **a
translation that forgets one a compile error** rather than a blank on screen.

### Preferences and About

The two panels under the program's name in the corner of the list window, where the things that are
about the program rather than about one clip already live.

**Preferences** is the language and, so far, nothing else: Japanese, English, or Automatic, which is
the default. A change takes effect at once in both windows and is remembered for next time.

**About SmartCut** prints what a bug report has to carry, all of it asked of the backend because
that is the only side that knows any of it: the version stamped into the binary at build time, the
cutting engine's own (the same number today, one workspace and one version, and named separately
anyway because the engine is also the CLI's), **the libav numbers of the libraries this process
actually loaded** and the licence they came under, and the platform. A copy the frontend held would
go stale the first release that forgot to update it, and the report would then be wrong about the
build it was reporting.

Those lines are also **the one part of either window whose text can be selected**. Everything else
has selection off, apart from the fields that are there to be typed into, because a window that
highlights whatever you drag across looks broken — and a version read off the screen and typed back
in is a version that comes back wrong.

## Engine-side additions the GUI needed

- `preview::frame_at()` — returns the picture at time T as a JPEG. The webview cannot play MPEG-2
  TS, so the scrubbing pictures are made here. An open GOP can only be decoded from its head, so it
  seeks to the preceding access point.
- `preview::shot_at()` / `shots_at()` — returns, besides the JPEG, that picture's real time and type
  (I / P / B). The strip pulls several consecutive pictures out of one seek, but breaks the run when
  two times are more than 2 seconds apart, where seeking again is cheaper than decoding through.
  When every request is an access point, the packets in between are not handed over.
- `thumbs::build()` / `build_with()` / `refine()` — the thumbnail track and the scene index.
  `build_with` takes the same three things the proxy build does — progress, handoff and cancellation
  — because the pass that makes the index runs for 15 seconds too, and the strip needs something to
  show meanwhile.
- `seek_index::SeekIndex` — saving and loading the access-point index and the thumbnail track. It
  implements `IndexSource`, so a loaded one goes straight into `scan_with()`.
- `index::seek_to_entry()` — seeks directly to an access point's byte offset. Returns `None` where
  it cannot, and the caller falls back to a timestamp seek.
- `proxy::build()` / `open()` — building and opening the proxy. The build takes three things:
  progress, handoff and cancellation. The handoff (`share`) passes accumulated thumbnails over
  **while it is still building**, and the cancellation exists to throw away a pass still running for
  a previous file when a new one is opened.
- `cut_with_progress()` — a progress callback. Export is moved off the UI thread with
  `spawn_blocking`.

## Where it got stuck

- **Double-clicking a row stopped opening the editor — but only while something was being read.**
  Progress events arrive twice a second per clip and repaint the row each time. Assigning
  `textContent` builds a fresh text node whether or not the text changed, so the node under the
  pointer was swapped out between the two halves of a double click. WebKit fires **no `dblclick` at
  all** when the two clicks have different targets — and since the first click still selects, the row
  looks responsive and simply never opens. Fixed by writing only when the value actually changed
  (`setText`); losing the pointless DOM churn came free.
- **The screen does not update in a VM.** WebKitGTK's compositor draws nothing without a GPU and
  never updates after the first paint, which looks exactly like a freeze.
  `WEBKIT_DISABLE_COMPOSITING_MODE=1` fixes it. This UI does not need compositing, so the app sets it
  by default.
- **Clicking the filename prefix froze the window.** The same freeze from the other end, and this
  one waits for a text field: with GTK's XIM input-method module in the window, WebKitGTK stops
  painting the moment an `<input>` takes focus. The program is alive underneath — scripts run,
  clicks land, the screen behind the stale pixels goes on changing — and a resize brings it all
  back at once, which is what says it is the painting and not the program. The output settings
  screen is where it showed, because its prefix field is the first one in the program you can click
  into. XIM is not chosen: it is what GTK falls back to when `GTK_IM_MODULE` is unset, because
  `im-xim.so` claims ja:ko:th:zh — so a Japanese desktop with no IME set up is exactly the machine
  it lands on. The app now defaults `GTK_IM_MODULE=gtk-im-context-simple`, that being the one module
  built into GTK: naming one that is not installed falls back to XIM again, not to simple. It
  cannot compose Japanese, and on these machines nothing could — there was no IME to lose. An
  explicit `GTK_IM_MODULE` is left alone.
- **`sync.sh`'s `--delete` was deleting the GUI build artifacts**, because the exclusion was only
  `rust/target`. Fixed to exclude `target/` generally.
- **Real material (a byte-sliced TS) produced `no pictures decoded`.** Nothing before the file's
  first access point can be decoded, so an interval's start is now clamped to it. That fix took the
  copy ratio from 96.5% to 99.6%.
- **A seek could land one GOP late, and that silently returned the wrong picture.** MPEG-TS seeks by
  byte position, so it can land past the target, and crossing a sequence header additionally makes
  the first GOP undecodable. Both produce the same symptom: the picture you asked for does not come
  out. Nothing on screen looks wrong — the frame number and the picture simply disagree. Now, if the
  first picture is past the target, it goes back `seek_margin` and retries, and
  `tests/run_preview_tests.sh` verifies "does the time you asked for come back". It was found because
  scene refinement never did anything (`seen=1`).
- **On pulldown material, "tolerance of one frame interval" is wrong.** Under 2:3 pulldown one
  picture is two or three fields, so the interval alternates between 33.4 ms and 50.1 ms. Assuming
  29.97 fps and picking "the nearer" grabs the wrong side of the gap. It now actually compares the two
  neighbours and returns the nearer, and the GUI snaps the playhead to the returned picture's real
  time so that counter and picture cannot disagree. Since 0.8.7 such material is shown as woven
  frames instead, which sit on the grid; see
  [repeated fields](#repeated-fields-are-shown-as-the-frames-they-make-weavers).
- **Which side of a seam a frame belongs to.** An interval is `[a, b)`, so the picture at `b` is the
  first one the cut took. But the output-time to source-time conversion answered a seam with "the end
  of the preceding interval", and **exactly one frame of the material just cut stayed on screen**. The
  engine was discarding it correctly, so the frame count and the output were right — only the display
  was off, which is the hard kind to find. Fixed by settling the boundary as "a seam is the head of
  the following interval".
- **Dropping cost more than keeping.** The first playback implementation encoded a JPEG even for
  pictures it was too late for, and then threw it away. Encoding is an order of magnitude above the
  3 ms decode, so "drop it" was the most expensive path in the program — measured at 0.3× speed.
  Adding a place to decide **before** encoding (`Pace::Show` / `Skip` / `Stop` on `play_from()`) was
  the entire fix: 10.01 seconds of material in 10 seconds, exactly real time. **A discard path is
  pointless unless it is cheaper than the keep path.**
- **"Audio playback error: The requested device is no longer available" — the DAC that is currently
  making sound is reported as unplugged.** cpal's default output on Linux is ALSA's `default`, and
  what that points at depends on the machine's `alsa.conf`. On a PipeWire desktop without
  `pipewire-alsa`, `default` points at **the bare sound card**, which PipeWire is holding, so it
  returns `EBUSY`. cpal maps `EBUSY` to `DeviceNotAvailable`, hence the wording about removal — while
  it is in fact plugged in and other applications on the desktop are playing through it.
  `aplay -D default` fails with the same `EBUSY`, which makes it quick to rule out an
  application-specific cause. When `default` cannot be opened, `pipewire`, `pulse` and `sysdefault`
  are now tried **by name** (`playback_audio::open_output`): a sound server's PCM is the very device
  other applications are already using. Enumeration only happens after a failure, because cpal
  **opens every PCM** the ALSA hints list in order to enumerate devices, which is not work for the
  path that succeeds. To fix the machine instead, `sudo apt install pipewire-alsa` fixes where
  `default` points. **Windows has no equivalent tolerance** — that story is under "Where it got stuck"
  in [Distribution](distribution.md#where-it-got-stuck).
- **A seam's thumbnail must not come from the scan results.** Strip cells are fast because they are
  filled with already-scanned key pictures, but **a cut seam is not a GOP head**. Show "the nearest key
  picture" there and half the time you get the last GOP that was supposedly cut — the material you
  removed appears to be sitting on the seam. Seam cells and keyframe cards now decode that exact time
  (`exact` in `thumbs_at`). There are at most a handful of seams on screen, so it is only a few extra
  decodes. It is easy to spot: **only the seam cell's timecode breaks the 0.50-second spacing** (for
  example …51.21 → 51.71 → 52.07), which is proof that it stands on the cut position itself rather
  than on a GOP head.
- **`[IN, OUT)` cannot be expressed at the end.** A half-open interval is right in the middle of a
  recording and wrong at its end: **there is nowhere to put OUT past the last picture**, so "cut to the
  end" left the final picture hanging off the output as a one-frame interval. Fixed by snapping IN and
  OUT to the end of the timeline when they are on the first or last picture. Not a settings problem;
  the representation was simply not expressive enough at the edges.
- **The timeline's origin is the first access point, not 0 seconds.** Nothing before it can be decoded
  and the planner rounds it up, so it never reaches the output. Yet the on-screen timeline counted from
  0, so the counter said `54111` while `54091` frames were written — 20 frames out. Fixed by putting
  the origin on the first access point.
- **Focus left on a `<select>` steals the arrow keys.** After choosing a spacing, `←` and `→` changed
  the spacing instead of stepping frames. Excluding `SELECT` in keydown does not stop the browser's
  default behaviour, so `blur()` on `change` is needed to give the keyboard back.
- **A `max-height` on the segment list makes the editor dance vertically.** The list's height changes
  with the number of cuts, and the strip, the seek bar and the button row all move with it. The height
  is fixed now. Kinder to hands that remember coordinates, and to `xdotool`.
- **Automated interaction on a VM is unreliable.** DOM updates do not reach X, so screenshots go stale
  and coordinates derived from them are wrong. Resizing the window by 1px forces a repaint, so that has
  to be interleaved before every check. It does not happen on real hardware, but it is worth knowing
  when driving the GUI mechanically with `xdotool`.

## Still to consider

Things that have **not been decided against, only not done yet**. What follows is why, and
where to start if they are taken up.

### Playback in stage one

`再生` is one of the two things still switched off in stage one, and unlike 無劣化点へ吸着
(which has nothing to snap to) it is not impossible in principle. It decodes continuously,
so an approximate seek leaves its start a second or two adrift — but it could be started
with that drift accepted. It gains the least, which is why it is last. The track list and
the detection were held back for the same reason and are both done; see
[It comes up in three stages](#it-comes-up-in-three-stages).

### Building the track over VC-1 is slow

Eight minutes of 1080p VC-1 takes 47 s to walk and decode into a thumbnail track — a tenth
of real time — so a 2 h 20 m film would take a quarter of an hour, and **until the pass has
been there the strip is answered by decoding**, at a quarter to three quarters of a second a
refresh. Two things make it: VC-1 costs more to decode than MPEG-2, and a disc carries about
twice the entry points a broadcast does.

That is now the whole of what is left of "the strip does not keep up on a disc". Once the
pass has been past, [the byte budget](#the-cap-on-held-pictures-is-a-size-not-a-count) holds
every entry point and [the gate weighs the window against
itself](#a-windows-spacing-is-not-the-recordings), so no cell decodes at all — but the pass
is a quarter of an hour, and the recording is being edited during it.

Nothing tells the strip where the pass has got to, either. `hover_thumb` stops asking past
`Track::covered` and shows the time instead; `thumbs_now` does not, so a cell beyond it finds
no held picture near enough and decodes — which is the right picture at the wrong price, and
at the fastest search speed it is easy to outrun a pass that is still reading. Whether those
cells would read better empty, the way they do [before the walk has
finished](#it-comes-up-in-three-stages), has not been tried.

Nothing obvious is being thrown away any more. The pictures the floor used to drop before
encoding them — 874 of 2793 on the disc measured — are now kept, and they were decoded either
way, because scene detection compares *every* entry picture. What is left is the decode
itself, and whether libavcodec's VC-1 decoder makes any use of the cores it is given here is
not something anyone has looked at.

### The disc path has been measured, not watched

The strip reads the same `Source` whether the recording is a file or a title inside an
`.iso`, so what is written above holds for both — and it has now been **measured** on the
images themselves rather than on `.m2ts` pieces cut out of them: a 2 h 20 m VC-1 title out of
a 30 GB image, and a series disc's episodes out of a 34 GB one, which is where [a window's
spacing is not the recording's](#a-windows-spacing-is-not-the-recordings) came from. The dev
VM has 3 GB free, so this was run on the machine the images are on, against binaries built on
the VM.

What has still not been done is **watching it** — the numbers say a refresh costs nothing on
a disc now, and nobody has held the right button down over a real one and looked. The cost
that is left is the round trip and the pictures themselves: a reel of thirty cells is a third
of a megabyte of JPEG through the bridge, fourteen times a second, and that has never been
measured on either kind of material.

### Making a disc says where it has got to (`Told`)

**Report: on Windows the gaps between "written", "index" and "image" are very long.** They
are, and three quarters of the first gap was a pass that said nothing at all.

Measured on the VM, over a 617 MB stream written into a `BDAV` folder:

| after the cut is written | read | written | reports |
|---|---:|---:|---:|
| `bdav::stamp` — the arrival times | 1233 MB | 617 MB | **0** |
| `read_clip` — the entry points | 623 MB | — | **5** |
| `udfw::write` — the image | 617 MB | 617 MB | **591** |

Three different ways of being wrong about the same thing.

**The stamping pass said nothing** because the progress callback was only ever handed to the
pass behind it. It is the larger pass of the two — it reads the stream to find the clock
references, then reads it again to write the times out — so on a disc's worth of recordings
the bar sat at 0% through most of the step and then jumped. It now reports from both of its
passes, and the step is split three parts to one between them, which is what the figures
above say they cost.

**The entry point pass counted packets**, one report in every 2048, chosen when the packets
in question were a broadcast recording's and a couple of thousand of them was a dozen reports
a second. A packet out of a Blu-ray's stream is a whole picture, and the same rule came to
five reports for the whole of a 617 MB clip: a bar that stands still and then jumps. It counts
bytes now.

**The image said something every megabyte**, which on a 20 GB disc is twenty thousand messages
for a bar with a hundred steps. Every one of them crosses from Rust into the window, and the
window this program is looked at through is not the same one on both platforms.

So how often a pass says where it is stopped being each pass's own guess: [`Told`] passes on a
fraction only when it has moved **a five-hundredth** of the whole since the last one. The bar
has a hundred steps, so that is smooth, and it is a bound rather than a rate that depends on
what the pass happens to be reading. The three passes above now report 500, 70 and 295 times,
and the reports are evenly spread: over a whole `bdav::write` the largest gap between two of
them is 1.2% of the step.

**What has not changed is the work.** Making a disc out of a written stream reads it four times
over and writes it twice: the stamp's two reads and one write, the entry point pass's read, and
the image's read and write. The one that could go is the stamp's first read — the clock
references it is looking for go past the cutter as it writes, and a cut that wrote the arrival
times as it went would leave nothing to survey. That is a change to the cutter, not to the
disc, and it has not been made.

### What an event is for, and what a window's own thread is for

Two things the disc pass turned up are not about discs at all.

**A picture is not a message.** Playback sent every picture out as an event, and
an event is JSON, so a picture had to be written out in base64 first and parsed
back at the other end. At the stage's playback width that is **99 KB of JPEG
written out as 132 KB of text, thirty times a second** — 4 MB/s of string for
the window to take apart, which was the largest sustained thing this program
asked a window to do. The pictures go down a `Channel` now, which hands a large
payload over as bytes: nothing to encode, a quarter less to carry, and the
decode is the browser's own. The instant goes in front of the picture in the
same message, because the large ones are fetched by the window in its own time
and two fetches can finish in the other order — a picture older than the one on
the stage is dropped.

`img-src` gains `blob:`, which is the window's own bytes under its own origin
and less than the `data:` that was already allowed. Without it the stage stayed
black while the counter under it went on counting, which is the shape of bug
that gets shipped.

**Nor is a picture an answer.** The film strip asks for thirty cells at a time,
and each came back as a data URL inside the JSON: 0.21 MB of JPEG written out
as 0.28 MB of text for the window to parse and decode, as often as four times a
second while somebody drags. The editor's pictures are now kept where the
window can fetch them — a `shot://` scheme of their own, about two kilobytes of
addresses in the answer instead of 0.28 MB of text.

**The address is what is in the picture**, a 64-bit hash of the JPEG, and that
is the part that matters. A drag is the same reel shifted a cell at a time, so
most of what a refresh asks for is what the refresh before it asked for — and a
held picture is the same bytes every time. Same bytes, same address: nothing is
stored twice, and the response says the address is immutable, so a window whose
engine caches a custom scheme need not ask twice either. Addressing them by a running number instead, which is
where this started, meant a refresh stored thirty fresh copies of pictures it
already had, and a minute of dragging pushed the editor's own mark cards out of
the 32 MB the store keeps — cards that are asked for once and then looked at
for the rest of the session. What goes when the room runs out is now what was
least recently asked for, and with the addresses keyed to content the room
stops being asked for at all: eighty drags across a recording left resident
memory where it started.

The strip, the stage and the scrub stand-in go this way. The clip list's own
posters do not: a row holds its picture for as long as the row exists, and a
cache that may drop it is the wrong place to keep it.

**A command that is not `async` runs on the thread the window is drawn on.**
Seven of them touched paths somebody had chosen. `resolve_paths` is the one
that showed: it is what every way of adding clips goes through, and what it
does to each input is a `stat`, and for a folder a walk of it, and for a disc a
read of its index. Dropping a folder froze the window until the folder had been
read; dropping one on a share that had gone to sleep froze it until the share
woke up. Those seven answer off that thread now. What is left on it is what
belongs there: window titles, flags, the preferences, this program's own
configuration file, and `hover_thumb`, which answers a pointer out of pictures
already in memory and would be slower for a thread hop rather than faster.

### The cards had nothing to show until the walk landed

**Report: the keyframe thumbnails are slow to appear when the cut editor
opens.** They were not slow; there was nothing for them to show.

The editor opens on the container's own answer — the length, the picture size,
the sound — and starts the walk that finds the access points behind it. That is
the whole point of the outline: the timeline, the scrubber and the cards can be
up while a recording is still being read, and the guide says so. But a card
wants the frame at its mark's own instant, and the pass that answers that reads
the recording the window has open, which is opened by the walk. Until the walk
landed the ask came back empty, the cards dropped what they had asked for, and
they sat blank for the length of it — a second a gigabyte on a local disc and
rather more over a share, which is where these recordings live.

The film strip already had an answer for those seconds: `glimpses`, a container
seek per cell, which lands *near* the instant rather than on it. The cards use
it now. Measured on the four-core VM over a 3.75 GB recording with nine marks,
from the press that opens the editor:

| | cards filled |
|---|---:|
| before | 2.2 s (when the walk landed) |
| with a guess to stand in | **1.5 s** |

and over a share the gap is the whole length of the walk rather than three
quarters of a second. The guess is kept as well as painted, because the walk
landing renders the list again and a card that has something in it must not go
back to blank on the way to having the right thing in it; `pointsArrived` then
replaces each guess with the frame the card says it is showing.

**What it must not do is ask for the exact frame anyway.** `shots_at` over a
source with no access points has nothing to seek by and walks the file from the
beginning: on that recording one card took **8.2 seconds** and ten took 432,
against 0.50 s once the points are known. Nothing reaches that today — the pass
refuses when nothing is open rather than decoding blind — but it is the reason
the cards ask for a guess rather than for the real thing early.

### The film strip on material whose key pictures are far apart

**Report: the film strip scrolls more slowly than on an ordinary recording
when the GOPs are long, and on H.264 of that kind it does not move at all.**
Two faults meeting in the same place, and neither of them the strip's.

#### The container's seek table counts in decode order

An MP4 or a Matroska file carries a table of its own key pictures, and reading
it is what lets such a recording open without the walk over the packets. MP4
keeps that table in the sample table, whose timestamps are *decode* times, and
libavformat hands an entry over as it stands — so on anything carrying B
pictures every access point came out the reorder delay early. Two frames,
0.083 s, on the 23.976 fps recording measured here.

Nothing downstream can tell. An instant two frames before an access point is
not an access point, and it is not a held picture either, so `thumbs_at` fell
through to a decode — and a decode of an instant inside a GOP begins at the
access point before it. On material whose GOPs run four seconds, that was what
every other cell of every refresh cost:

| | cells a refresh has to decode |
|---|---:|
| before | 511 / 1198 (42%) |
| after | **0 / 1198** |

(`examples/scixdiag.rs`, `GOP・6 秒`, 40 refreshes over a 24-minute recording.)

It had never shown on the material this program was built for: a transport
stream carries no table at all and is walked, and the HEVC recording sitting
beside the H.264 one here happens to have a table that stops 14 s short of the
end, which `covers` declines. So the broken path was the one that only web
material takes.

The proxy pass had met it already and worked around it where it stood: forcing
a key frame at each of the source's access points, it matches the *pictures*
rather than the times, having found the same two frames on 29.97 material and
five on the open-GOP fixture ([Two conditions for the substitution to be
invisible](#two-conditions-for-the-substitution-to-be-invisible)). What is
mended here is the index itself, so nothing downstream has to know.

The table is read back now before it is believed: seek to an entry, read what
the picture it lands on says its own time is, and shift the whole table by the
difference. At eight entries rather than one, because what is wanted is what
*this* table's timestamps mean — a table that gives no single answer to that is
one nothing here can mend, and is declined so that the caller walks the packets
instead. See `index.rs::table_shift`, and `indexdiag --walk`, which holds every
source up against the walk picture by picture and is what `run_index_tests.sh`
now asks.

The first entry is measured apart from the rest. The first picture waits only
the codec's own delay where every other one waits for its leading pictures too:
on the open-GOP fixture the head stands two frames from its entry and all the
rest stand five, and a single shift put one or the other five frames out. What
is left over is material whose pictures do not come at one rate — the delay is
a whole number of pictures and this measures it in seconds — where four entry
points of 1467 end up more than half a frame from their picture, against all
1467 of them before.

Those few are found again where a cut can land on them. `index::refine_leading`,
which reads the points around each boundary, matches a point to a picture by
either clock, and where neither finds one within half a frame, by the byte the
table names for it: an MP4 hands each packet over at the byte its table gives.
Until 0.8.36 it matched by time alone. A variable-rate H.264 MP4 with B
pictures — a phone's recording re-encoded with its timing kept — had 4 of its
22 points a sixtieth of a second off, and of five cuts near them four stopped
with "passed without being met" and one wrote 654 frames for 653. A point either
clock finds is read as it always was.

#### A cell could not be shorter than one GOP

The strip draws one picture per cell and cuts the cells on the recording's own
access points, which is right twice over on the material it was written for:
those are the only places a cut is free, and the pictures at them are the ones
already held, so a cell costs nothing to fill. Where a GOP was longer than the
cell the menu asked for, the cell simply grew to hold it, and the window
covered rather more than it said.

On broadcast material that reads as the menu being approximate. On a recording
off the web it stops being an approximation:

| Material | Access points | `GOP・6 秒` covered | now |
|---|---|---:|---:|
| broadcast recording | every 0.50 s | 7.5 s | 7.5 s |
| Blu-ray, fast cutting | 0.067–0.80 s | 9.0 s | 9.0 s |
| a recording off the web | every 3.96 s | 59 s | **6.2 s** |
| one from a streaming service | every 33.37 s | 500 s | **6.4 s** |

The strip scrolled at the rate those windows imply — sixty times slower than
the same menu on a broadcast recording, which is what the report is about.

A GOP longer than **a third of the window** — three cells, which is already the
whole of what the menu asked for — is divided by time instead: into as many
equal cells as fit, laid from the boundary, so that the access point is still a
cell of its own and the cells between it and the next are the length the menu
named. Short GOPs are untouched at every setting, which is why the first two
rows of that table do not move: what changed is only the material the old rule
could not describe.

What those cells cost is a decode. Filling a reel of them is one pass over the
stretch it covers — 15 cells 0.4 s apart took 0.4–0.6 s on the four-second
material and 1.0–1.8 s on the thirty-three-second one — which is far too dear
to pay per pointer notch, for the reason `moving` gives. So while the hand is
on the playhead those cells are not decoded: they show whatever has already
been decoded for them (`reelShots` — the marks a GOP is divided on are its own,
so a reel redrawn further along asks for most of the same instants again), and
failing that the picture from the access point they stand after, which is the
stand-in the stage itself puts up during a search. The `▲` under a cell's time
says which cells really are access points; it appears only on a reel that holds
both kinds, every cell of an ordinary reel being one.
