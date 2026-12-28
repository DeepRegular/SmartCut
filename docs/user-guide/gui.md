# Using the GUI

[← Documentation](../README.md) ・ [← SmartCut](../../README.md) ・ [日本語](gui.ja.md)

A walk through the screens in the order you meet them. The shape of the job is
**bring them in → cut → write them out**, and this page follows it from an empty
list to a finished export.

- Installing it is covered in the [README](../../README.md#download).
- To do the same things from a terminal, see [Using the command line](cli.md).
- If you start wondering *why* it can cut where it cuts, that is
  [the algorithm](../technical/algorithm.md).

> The screenshots on this page are not real broadcast material. They use a
> practice recording that
> [`tests/make_demo_media.sh`](../../tests/make_demo_media.sh) builds out of
> nothing but ffmpeg's own test sources: 1440x1080, 3 minutes 45, with two
> commercial blocks in it.

---

## First: four screens, and the windows beside them

The screens are laid out in the order you use them.

| Screen | Where | What you do there |
|---|---|---|
| **Input** | List window, first tab | Line the recordings up |
| **Cut editor** | **Its own window** | Open one recording, cut it, press **OK** to go back |
| **Output settings** | List window, second tab | Where files go, what format, what happens to the sound. **Applies to the whole list** |
| **Export** | List window, third tab | Write the list out, top to bottom |
| **Batch tool** | **Its own window, its own process** | Queue up saved projects and write them out, top to bottom. Closing the main window does not stop it. See [Working through a batch](batch.md#an-overnight-queue-of-projects) |

The cut editor is a separate window because the three tabs above it are
settings you decide once for the whole list, and cutting is done one recording
at a time: it needs a moment where you can say "this one is finished". That
moment is the **OK** button.

The batch tool has no tab, because it is about a queue of lists rather than
about this one; it is opened from the **Batch tool** button under **Add files**
on the input screen, or the `Batch tool…` item on the menu. Its
own process, because a queue lined up at midnight has to go on being written
after the window it was lined up in is closed.

Two more windows are tools rather than screens. The **magnifier** shows
part of the cut editor's picture at the recording's own pixels, holds no
settings and no edit of its own, and closes with the editor
([Looking closely](#looking-closely)). **Between the clips** settles how the
clips of a joined file meet
([Transitions between the clips](#transitions-between-the-clips)).

Each window keeps its own size and its own place. Widening the
list window does not touch the editor's; each one comes back at the size and in
the spot you last closed it at, and one left maximized comes back maximized.

If a remembered spot is off the screen the next time — a monitor unplugged, the
settings carried to another machine — that window opens where it used to open
instead.

---

## 1. Line the recordings up

![The input screen just after starting](../images/usage-empty.png)

You start with an empty list. One row of that list is called a **clip**, and one
clip is one recording file.

### Adding recordings

| How | |
|---|---|
| **Drag and drop** | Anywhere on the window. Drop a folder and the supported files inside it come in |
| **＋ Add files** | The button at the top right. You can pick several |
| **Command-line arguments** | `smartcut recording1.ts recording2.ts`. A saved project (`.scproj`) opens the same way |

These are the files it can read:

```
.ts  .m2ts  .mts  .m2t  .mp4  .mkv  .mov  .m4v      (video files)
.webm                                               (VP9 and AV1)
.vob .mpg   .mpeg .m2p                              (what is inside a DVD)
```

Drop anything else and it says it ignored them; the list does not change.

These are containers. A bare video stream with no container around it has no
times of its own to cut by. Under its own extension — `.m1v`, `.m2v`, `.h264`,
`.hevc` — it is not on the list above and is ignored like anything else. Saved
under one that is — an MPEG-1 stream as `.mpg`, an MPEG-4 Part 2 stream as
`.m4v` — it comes in as a row and is refused when it is opened, with a
message that says it is a bare stream and how to put it into a container.

**VC-1 in an `.mkv` is refused as well**, with a message saying why: libavformat
reads only decoding times for it there, so no picture can be found to start a
cut from. The message gives the way out, which is to remux it into an `.m2ts`
first with FFmpeg making the times up
(`ffmpeg -fflags +genpts -i in.mkv -c copy out.m2ts`).

**A program stream holding two recordings one after the other is refused too.**
Two `.mpg` files joined end to end (`cat`, `copy /b`), the `.VOB` files of a
DVD whose set holds more than one title, and a DVD recorder's `.VRO` each start
their clock again partway through, and cannot be cut as one recording. The
message names the byte where the clock starts again. Open the files as they
were before they were joined, or the DVD's folder (or its `.iso`) rather than
its `.VOB` files: a disc is read title by title and opens as before.

### Discs: Blu-ray and DVD

**A disc can be opened as it is.** A folder holding a `BDAV`, `BDMV` or
`VIDEO_TS` directory works, and so does an `.iso` file. An `.iso` does not need
mounting — the streams inside it are read where they lie.

**A disc becomes one row per recording on it, not a single row.**

Dropping one opens **Reading a disc**, which asks two questions.

![Reading a disc](../images/usage-disc.png)

**① Which clips do you want?**
Everything on a disc recorded from television is offered.
A pressed disc is a different matter. A season set holds twelve episodes among
some fifty logos, warnings and menu loops — and on the disc, all sixty-odd of
them are called `000NN`.

So **anything over five minutes is ticked for you**, and the rest is behind
*Show the short clips too*. Each row shows how long the clip runs and how much
of the disc it takes, which is usually enough to tell an episode from a logo.

**② Which tracks do you want?**
Open a row's *tracks* and you see what that clip carries: the video, the audio
tracks with their languages, the subtitles and the menus. The video cannot be
left out. **The subtitles travel with the cut** — whether they end up inside it
or beside it is [an output setting](#the-settings). A **menu** cannot travel:
its buttons point into a timeline the cut has just taken apart. Nor can the
**text subtitles** a disc writes as text, because the typeface they are drawn
with is a file on the disc rather than part of the stream. Both are listed as
`a cut cannot carry this` rather than offered as a choice.
*Use these tracks for every clip like this one* copies your answer across the
whole disc, which is what you want for a season set.

**What the rows are called:**

| Kind of disc | The name on the row |
|---|---|
| Blu-ray recorded off television (BDAV) | the **programme name** — the disc's own index carries the name, the recording time and the chapters |
| Pressed Blu-ray (BDMV) | the disc name plus a clip number (there are no programme names on it) |
| DVD-Video | the disc name plus a title number |

**Opening is instant.** A disc carries its own list of the places playback can
start from, so SmartCut reads that rather than examining the whole recording.
Even an 81 GB title of 2 hours 34 is on the list in under a second.

**The chapters the disc set are on the timeline from the start**, because on a
Japanese recording the chapter marks are frequently the commercial breaks
themselves. The ones in what is kept go out with the cut even when the cut
editor was never opened on it.

**A recorder's title arrives with what its playlist does not play already
cut.** The clip a recorder writes begins a second or so into the programme
before and runs on into the next one, and where the recorder left a break out
it still holds the moment either side of it. The playlist steps over all of
that, and so does the row: those stretches are its first cuts, put on the
pictures, and a cut written without opening the editor keeps what the disc
plays and no more. They put no chapter where they are, and no mark. **Undo** in the cut
editor brings them back, as one step. A row duplicated, put back with **Undo
remove**, or left in the cut editor for another row before it had been read
through keeps them too, and so does one put back with **Cancel** after the
window had been asked for another row that had not come up yet or would not
open (up to 0.8.33 that row lost them, and was written whole without a word). A `.keyframe` and a `Trim` file beside the recording
are read as soon as the editor opens, before the recording has been read
through, and when those cuts arrive a mark or a cut end within half a picture
of one of their edges is put onto it. A pressed disc, a DVD and a disc made
with an authoring tool play the whole clip, and arrive with nothing cut.

Where the recorder stopped and started inside a clip, the time from the last
picture before the seam to the first picture a copy can start from after it is
not written. The disc's own table says nearly every stretch runs on a little
past its last picture, so this is up to two seconds on most discs, and more
where the table is wrong about a stretch. The
chapters, the lengths and the frame counts in the list and the editor leave it
out as well, so they match the file that is written. So do a file of the sound
only, the check after writing, the disc gauge and **Divide clip**. A range that
ends in that time ends at the last picture before it. A join with a dissolve,
a wipe or a slide puts the chapters of the clips after it where the file has
them, whichever seam the crossing lies near.

Cuts are written **beside the disc** unless the output settings say otherwise,
because there is nowhere to write inside a disc.

Encrypted discs cannot be opened, DVD and Blu-ray alike.

### What happens the moment a file lands

![The list part-way through reading](../images/usage-loading.png)

**The row is filled in immediately.** The length, the resolution, the frame
rate, the codec and whether there is sound all come from what the file says
about itself, which takes about thirty milliseconds however long it is. The
picture on the left arrives at the same time. Drop in twenty recordings and the
last row is never left as a path and an empty square for minutes.

Behind that, the **preparation** runs.

| What the row says | What is happening |
|---|---|
| `Reading` | Building the index used for seeking and cutting — the window calls it the seek index (about 1 second per GB) |
| `Thumbnails` | Building the filmstrip pictures and finding the scene changes (one or two seconds per GB, longer on 4K) |
| `Queued` | Its turn has not come yet |
| `Indexed in 2s` | The index was built just now |
| `Index from an earlier run` | An index from last time could be reused, so the reading pass was skipped |

The top right of the window shows which clip each job is on. Above, the second
recording is being read while the first one's thumbnails are built, and the last
two are still waiting — **and all four rows already show what they are, with a
picture.**

When the reading finishes, its answers replace the first ones on the row. The
only figure that tends to disagree is the length: what is inside a DVD does not
record its own length, so the first answer can be wrong.

**Nothing here makes the editor wait.** A recording that is still being read
opens on a double-click like any other — see
[Usable from the moment it opens](#usable-from-the-moment-it-opens).

**And nothing here makes the rest of the machine wait either.** The preparation
uses every core there is, but it asks for them from behind everything else: if
another program wants a core it gets one first. On an idle machine the
preparation is no slower for it.

### Working the list

![The input screen with four clips](../images/usage-list.png)

Each row shows the filename; the length in frames, the time range, the
resolution, the frame rate and the codec; and under those, how many keyframes
and cuts you have put down, then what the commercial, blank and silence
detections found. The keyframe count comes first, so it stands in the same
place on a row nothing was detected on. On the right, `Smart` means smart
rendering applies to this material, and `CM 2` means two commercial blocks were found.

**The length is the length after cutting.** On a row with cuts in it, what was
recorded follows on the same line under `before cutting`. The total across the
top is the same: once anything has been cut, it is what will be written, with
what was recorded in brackets after it. The recording's own length is in the
quick properties at the foot of the screen either way.

| | |
|---|---|
| **Double-click** / `Enter` | Open that recording in the cut editor |
| `F2` | Rename the clip |
| `Ctrl+A` | Select all |
| `Ctrl+D` | Detect commercials in the selection |
| `Ctrl+B` / `Ctrl+Q` | Detect blank / silent stretches in the selection |
| `Delete` / `Backspace` | Remove it from the list (**the file itself is not touched**) |
| `Ctrl+Z` / **Undo remove** | Put removed rows back where they were, with their cuts, marks and detections. **Remove all** comes back too. The last 20 removals are kept; opening a project or starting a new one forgets them. A row whose file has been added to the list again since stays out. After a **Divide clip** the button reads **Undo divide**, and makes the parts one row again |
| `↑` `↓` | Move the selection. Hold `Shift` to extend it |
| **Drag a row** | Reorder. `Esc` cancels |
| `Ctrl+↑` `Ctrl+↓` | Move the selected rows up / down, as **Move up** and **Move down** do |
| **Click where there is no row** | Clear the selection |
| **Double-click where there is no row** | Add files, as **Add files** does |
| **Right-click** | The commands for that row, as a menu |
| `Ctrl+I` / **Media info** on the right-click menu | What the file holds (see [What is in the file](#what-is-in-the-file)) |
| **⧉ Duplicate clip** | Put the same recording in the list twice. Cuts and marks come with it |
| **÷ Divide clip…** | Make the row into equal parts, a part every so long, or every so many bytes; see [Dividing a clip into parts](batch.md#dividing-a-clip-into-parts) |

**What you add arrives selected**, and whatever was selected before is not. Drop
three recordings onto a list of twenty and you can detect, reorder or rename
those three without finding them again.

**The picture on the left follows the cuts.** Recordings tend to start on black
or on the tail of the previous programme, so the picture is taken a little way
in — and, once there are cuts, a little way into *what survives*. A row whose
commercials have been cut never goes on showing one of them.

**Rows can be dragged into a different order.** The export runs down the list,
so move whatever you want written first to the top. Where that order itself means
something, **Number** in the output settings carries it into the filenames.

**The name has the width of the row**, on a line of its own above everything
else read out of the recording. Where it still does not fit, the end of it is
cut off — which on a broadcast recording is where the episode number is — so
the whole of it is a hover away. The two lines under it are the same: where the
codec or the tail of a detection's sentence is cut off, hover the line.

**`Edited` is the badge for a row that has been settled in the cut editor.** A
row that has only been read and detected does not carry it: a detection is
SmartCut's answer rather than a decision anybody made, so the number of marks
on a row says nothing about whether you have been through it. On twenty
recordings it is the one thing separating the work that is done from the work
that is waiting. Cancelling out of the editor leaves the row as it was found,
and the badge is written into the project, so it is still there next week.

**A clip can be renamed:** `F2`, the **Rename clip** button, or the right-click
menu. The name on the row becomes a field where it stands. `Enter` keeps it,
`Esc` drops it, and emptying it goes back to the name the row arrived with.

The name is used wherever the row is named — the list, the cut editor's header,
and **the file a cut of it is written to**. Characters a filesystem will not take
(`? : /` and the like) become their full-width forms. On a BDAV disc it is the
programme name too, unless the output screen has been given one.

**Duplicating** is for a two-hour recording that contains two programmes: the
same file on two rows, each written out over a different range. The output
filenames get `_1` and `_2` appended.

**A recording renamed or moved after it was added** leaves its row pointing at
a name nothing answers to. Asking for the cut editor is where that is found
out: the row turns red and says the file is no longer there. Put the name back
and double-click the row again, or take the row out and add the file again.

**Quick properties**, along the bottom, describes whichever single clip is
selected. With several selected, it says how many and shows the Audio line.
Drag its top edge to make it taller or shorter; the height is kept for the
next session, and a double-click on the edge puts it back.

The **Audio:** line in quick properties gives the codec and sample rate and
then, underlined, **what that row's sound will be written as** — say
`aac, 48000 Hz, Stereo (default)`. Clicking the underlined words opens the
choices, and the answer belongs to that *row*. A recording with more than one
sound track has a line for each — `Audio 1:`, `Audio 2:` — and each track is
chosen on its own.

- The `(default)` entry is what the output settings' channel count comes to
  for this recording: `Stereo (default)` for a 5.1 recording when the output
  settings say 2ch, `5.1ch (default)` when they say `Same as the input`.
- Below it are the shapes the recording can be folded into — 7.1ch, 5.1ch,
  Stereo, Mono. Nothing wider than the recording is offered, and where there is only
  one answer (a mono recording) the words are greyed.
- Sound the programme description marks as dual mono — two languages in one
  track, one on each side — is named `Dual mono` and offered no fold: one
  channel of it is both languages at once.

**It answers for every row chosen**, so twelve episodes are a select-all and
one choice. With several rows selected there is a line for the first tracks of
all of them, one for the second tracks, and so on; where they disagree it says
so, and picking one gives them all that answer.

It is per row because it is the one question the list cannot have a single
answer to. Everything on the output settings screen describes the file being
made; this describes a recording. A 5.1 film sitting in a list beside a stereo
broadcast, folded to stereo while the broadcast is left alone, is an ordinary
evening's work.

**The cut editor plays and meters the row the way it is written.** A 5.1
recording set to Stereo here is heard folded to stereo in the editor, on two
bars. It can be changed with the editor open; while playing, the change is
heard about a second later. A fold asked for by the output settings is heard
the same way.

Where a recording has more than one sound track, the editor plays the first of
the tracks being written: the one a player starts on when it opens the output.
A track switched off in **Tracks** is not heard, and with every track off there
is no sound and the volume controls are greyed out.

**Picking anything but the default writes that track afresh** —
nothing else can change the channel count, since copying and smart rendering
both carry the recording's own frames. A note beside the choice says so. It is
greyed while the output settings copy the sound outright.

A joined run takes **the master clip's answer**: a file declares its sound
once.

### What is in the file

**Media info** on a row's right-click menu, or `Ctrl+I` with the row selected,
lists what the recording's file holds.

![Media info](../images/usage-mediainfo.png)

| Section | What it gives |
|---|---|
| General | Container, file size, duration, bit rate, start time, the broadcast's service name and the like |
| Video | Codec, profile, level, resolution, aspect ratios, frame rate, scan, colour and the like |
| Audio | Codec, sample rate, channels, language and the like |
| Subtitles and data | Codec, language, flags and the like |

Codec and format names are given as FFmpeg writes them. **Copy as text** puts
the lot on the clipboard, ready to paste into a bug report.

### Detecting commercials

![Commercial detection running](../images/usage-detect.png)

`Ctrl+A` then `Ctrl+D` (or the **Detect commercials** button on the right) runs
detection over everything selected. **Dropping in a night's recordings and
pressing `Ctrl+D` once** is exactly what this was built for.

**It can be pressed while the list is still being read.** A recording that is
not ready yet keeps the detection and starts it as soon as its own read
finishes, so `Ctrl+A` then `Ctrl+D` straight after the drop is enough.

Progress appears on the row: `Detecting commercials 84% — Looking for the logo`.
Rows whose turn has not come say `Commercial detection queued`, and rows still
waiting to be read say `Commercial detection after the read`.

**A booking can be taken back** from the right-click menu, for every selected
row at once: **Cancel commercial detection**, **Cancel black detection** and
**Cancel silence detection**. The middle one is named for what the blank pass
looks for, as **Detect black** is. A row that had been detected before goes
back to what that detection found. A pass that has already started is not a
booking any more; **Stop analysis** is what stops it.

**A row that has been detected is not offered the same detection again.** The
same question read again is the same answer minutes later, so **Detect
commercials** on the row's menu and down the side is greyed once every selected
row has an answer, and with a mix selected only the rows still without one are
booked. The blank and silence passes work the same way, and a row detected from
inside the cut editor counts as detected, with one exception: a commercial pass
the editor ran with short inserts included is not the list's question (the
list's pass never looks for them), so that row is still offered it here.

**What a detection has to say is a badge beside the row's state.** Dashed
`CM booked` while it waits, solid `Detecting CM` while the pass runs, and then
`CM 5` or `No CM`. The three tell apart by shape, so which rows are still owed
one is something the list is scanned for rather than read for.

There is one badge per detection: `Blank booked`, `Detecting blank`, `Blank 6`
and `No blank` for the pictures, and the same four for the sound. The picture
badges are named after what is being looked for: with the default, black only,
they read `Black booked`, `Detecting black`, `Black 6` and `No black`. A recording
that has never been through one of them carries no badge for it at all —
`No blank` means the pass was made and found nothing, and no badge means it was
never made.

What was found is remembered, so a row put back in the list, or one detected
from inside the cut editor, wears its badges without being asked again.

The bar under a row can only serve one of the passes on it. The pictures pass
and the detection land on a row together, the moment its read finishes, and the
bar goes to the pictures — which is why the badge is the one that speaks for
the detection.

**Detection only places marks. The cutting is up to you.** Open the cut editor
and the start of each commercial block, and each return to the programme, is
already there as a keyframe. See [Commercial detection](cm-detection.md).

To stop, press **Stop analysis**. It stops at once, in the middle of a read or
of a detection, and the button says **Stopping…** until it has. Where
recordings are still waiting, it then becomes **Resume analysis**, which goes
on with them; a recording stopped part way through starts again from the top.

Running a whole evening's worth at once is covered in
[Working through a batch](batch.md).

### Detecting blank pictures and silence

**Detect black** (`Ctrl+B`) and **Detect silence** (`Ctrl+Q`) on the right read
every selected recording: the first for where the picture is flat, the second
for where the sound is under a level. Both are separate passes from the
commercial detection, and separate from each other.

**The first button is named after what the pass has been told to look for.**
Black out of the box, so *Detect black*; *Detect white* or *Detect blank* where
Preferences says white alone or both. The row's own menu, the cut editor's
`≡` menu and what a row says it found all follow it, so nothing ever reports
"none" about a shade it never looked for.

As with the commercials, a row that has an answer greys the button for it;
changing what the pass is told to look for in Preferences offers it again.

**Changing that answer clears what the rows are showing.** `Black: 3 stretches`
is an answer to the question that has just been withdrawn, so it is forgotten
where it cannot stand: a pass that looked for both shades still answers for
either of them on its own and stays. The silence answers are untouched.

**They run apart.** The blank pass decodes every picture, so half an hour of
broadcast takes twenty seconds to a minute; the silence pass reads the sound
alone and is done in seconds. Asking for one of them never means waiting for
the other.

A recording still being read can be booked too: `Ctrl+A` then `Ctrl+B` sets
every selected row going as its own read finishes, and a booked row wears a
dashed badge until its turn comes.

Progress appears on the row — `Black detection 33%`, `Silence detection 60%` —
and what each found stays there on its own line: `Black: 1 stretch`,
`Silence: 4 stretches`. A recording with no sound answers the silence pass with
`Silence: Cannot detect: no audio` rather than with nothing found.

The answers are kept, so opening the cut editor afterwards shows the bands and
the marks without asking for anything.

---

## 2. Cut

Double-click a row and it opens in its own window.

![The cut editor](../images/usage-editor.png)

### Usable from the moment it opens

The editor does not wait for the recording to be read. **What you can do grows
in three stages.**

| When | What becomes available |
|---|---|
| **The moment it opens** (30 ms) | Length, resolution, fps, audio, codec; the timeline, the scrubber, keyframes, **cutting itself**, track choices, commercial detection |
| **When the reading finishes** (about 1 s per GB) | How many lossless points there are, `Snap to lossless`, a frame-accurate preview, the export plan, playback |
| **When the thumbnails are built** (one or two seconds per GB, longer on 4K) | Every picture in the filmstrip, the scene changes, the scrubber's hover preview |

**Only two things wait.** `Snap to lossless` has nothing to snap to yet, and
`Play` has no exact place to start from yet. Everything else works from the
first stage. Commercial detection started this early finds what it would find
from the list: it listens to the sound first, and by the time it looks for the
logo the reading has nearly always finished. Where it has not, the result is
shown but not kept as the recording's.

![The cut editor before the recording has been read](../images/usage-stages.png)

While the band underneath reads `Reading the recording. What copies losslessly
is known once it has been read`, you are in the first stage: the two **Scene**
buttons are still greyed, but the preview is there and **you can already make
cuts.** The
filmstrip fills in from one end as the reading goes on. The marks down the left
came from the `.keyframe` file beside the recording; they do not wait for the
reading either.

**The pictures at this stage were found by approximate seeking.** There is no
index yet to give exact positions, so the filmstrip's cells are cut on an even
grid and some of them stay empty. While you are moving the playhead the strip
keeps to the quick way and **completes itself the moment you stop** — which is
why it can look thin while you search and fill in when you let go.

**The keyframe cards down the left side are the same.** Until the reading
finishes they hold a picture found near the mark; once it finishes, each card
settles on the frame at the mark's own time.

Once the reading finishes, both settle down to exact. **Cuts made earlier stay
exactly where you put them.** The only thing that changes is what they cost: a
join that is not on a lossless point shows up in the plan as a few re-encoded
frames, and `Snap to lossless` can take those to zero once it lights up.

Some files do not state how long they are: a `.webm` a browser recorded, an
`.mkv` cut short, a bare `.m2ts` taken off a recorder's BD-RE. Their length is
known only once the reading finishes, so the `.keyframe`, Trim and commercial
detection files under the recording's name are read then. Saving the marks
(`Ctrl+H`) and reading them from a file (`Ctrl+L`) wait for it too, on every
visit and not only the first, and pressed sooner they say so on the info bar
— or, where the reading has failed, why (`Cannot open: …`).
Opened again, or with a project loaded, such a recording comes back with
its cuts, its IN and OUT and its playhead where they were saved.

`Ctrl+H` and `Ctrl+L` also wait on a recording whose first picture the opening
read could not find (one cut into a stream with no key picture near its head):
until the reading finds it, frame 0 is the clock's zero rather than that
picture, and the marks would be written late or read early by the difference.
Where the reading fails, the info bar says why (`Cannot open: …`) instead of
asking you to wait.

A row whose recording will not open at all -- the file has been replaced by
something that is not a recording -- says so on the info bar, and the window
goes on showing the recording that was up before, with everything that belongs
to it: its marks, its chapters, and the mark file `Ctrl+H` writes them to.
Up to 0.8.31 the name beside it was already the failed row's, so `Ctrl+H`
wrote the recording on screen's marks over that row's `.keyframe`; up to
0.8.32 it still did where the failed row was the same file as the one on
screen, on a second row renamed to a name of its own.

**The window also stays that row's editor.** What you cut there after the
failure is that recording's, and **OK** keeps it on its row; **Cancel** (or
`Esc` and discarding) puts that row back as it was when you opened it, and
the row that failed is left as it was. The list's **Editing** badge is on the
row on screen, not on the one that failed. Where that row was divided, put
back together or taken out of the list while the next one was being opened,
and that one then fails, the window closes instead. Up to 0.8.32 the window belonged to no row once an
open had failed: every cut made after it went nowhere, **OK** closed the
window with them gone, and nothing was said.

**The same goes while the next row is still being opened.** An open that
takes long -- a recording on a share that has stopped answering -- leaves the
window showing the row before it for as long as it takes, and a cut made there
meanwhile is that row's: **OK** keeps it on its row, and **Cancel** (or `Esc`
and discarding) puts that row back as it was when you opened it, cuts made
before the next row was asked for included. The row still being opened is
left as it was. Everything else on screen stays that row's as well:
**Turn the chapters into keyframes** puts down its chapters, not those of the
row being opened, a cut made there puts no mark at the edges of its
playlist's cuts, and **Cancel** deals with a commercial detection that
finished on it just before the next row was asked for as it would have had the
next row not been asked for. No commercial detection can
be started from the window meanwhile, and the answer of one still running when
the next row was asked for is not used. One the list finishes on that row
meanwhile is kept for the row, and the window shows it the next time the row
is opened. A row renamed in the list meanwhile is renamed in the window's
header where it is the row on screen, and the row being opened comes up under
its new name. A commercial, black or silence detection that the next row's open
stopped takes its count down, and says nothing of having been stopped where the
window has come back round to its row by then. `Esc` asks before it throws away
cuts made on the row while its own marks were still being put down. A cut made
while the row's mark file is still being read stays on that row when the next
row is asked for before the reading ends; up to 0.8.45 it went nowhere. Up to
0.8.34 renaming the row being opened put its name over the recording on
screen and renaming the row on screen did not reach the window, a stopped
detection's count stood on the status line for good, and those cuts could go
without the question. Up to 0.8.33 the chapters and the marks went by the row being opened, a
detection that had finished in the last moment before the next row was asked
for could go with the cuts thrown away, and the list's finding could be replaced by
the window's earlier one. Up to 0.8.32 **OK** lost a cut made then, and **Cancel** left
the row on screen with the cuts it had before.

### What is where on the screen

| Where | What |
|---|---|
| Top line | The recording's whole path. Where the folders will not fit, they are cut short with `…` and the filename is kept whole; hover over it for the rest. A renamed row, or a programme on a disc, has its name in front |
| Info bar | Lossless points, resolution, fps, scan type, audio, codec. **Tracks** on the right, and just left of it whatever the window has to say: a file it read, how far a detection has got — cut short with `…` when it will not fit, and whole when you hover over it; the three detections are in the `≡` menu at the end of the edit buttons |
| Left column | The **keyframes** — your marks, each with a thumbnail. Click one to jump there; the column stays where it is scrolled to. A mark a detection put down carries `Black`, `White` or `Quiet` under its time |
| The large picture | The preview. At its foot, in the middle: frame number, timecode, what kind of frame it is, and the current selection. In its top corners, indicators for the frame on screen (below). The **View** menu on the bottom line turns either off |
| Beside it, on the left | The **audio level meter**: what is being heard while something plays, and the sound under the playhead while nothing does. **Preferences → Windows** turns it off |
| The band under it | The **filmstrip**: the frames around you, laid out as pictures. The `Window` menu on the right sets how much of the recording the band shows. `Auto`, the default, sizes it from the recording's keyframe spacing so that one GOP is about one picture wide (between 2 and 60 s); a cell is as wide as the stretch it covers. The line down the middle is where you are — except at `Frame by frame`, where a cell is one frame and the frame on screen is boxed in blue instead. Hover over the `?` at the left of the line under it for how it is worked |
| The scrubber | **Green is the output itself.** `▼` are keyframes, a dull red line inside the green is a join left by a cut, the fine ticks below are scene changes, and the two rows under those are the blank and the silent stretches. **The playhead is the `◎` and a bright red line running the whole height of the track** — the `◎` sits inside the green and the line is what lines it up against everything drawn above and below it. With **the waveform** switched on in Preferences (it is off by default), it runs right under the green: anywhere quieter than the silence detection's level gets a green mark along its bottom edge, so the quiet at a commercial junction shows before anything has been detected. It is made along with the thumbnails and kept in the cache |
| The button row | **Cut** in the middle, `[ IN` to its left and `OUT ]` to its right, and outwards from there: go to, one frame, lossless point, start and end |
| The edit row | **Cut outside**, **Snap to lossless**, undo, redo, clear all and the `≡` menu. At the end of the button row where they fit there, and centred on this row where they do not |
| The band and lines below | **The export plan**. The band is the output on the scrubber's scale: cyan is copied, orange is re-encoded, and each orange stretch sits right under the red line of the join it belongs to, so a join that costs nothing has none. Hover over one for its times and frame count. On the line right under the band: the frame you are on, how many there are, the time, the selection, and what commercial detection found. Where they will not fit, the detection and then the selection are cut short with `…`; hover over either for the whole of it (the detection is in the clip list too). Click the frame number on this line (not the one over the picture), or press `J` (`Ctrl+J`), to type a frame number or a time (`00:01:23.45`) and go there with `Enter`. `Esc` closes the box without going anywhere. The line under that is what will be copied and what will be rebuilt; `▸ Segments` at its right unfolds it segment by segment, and the `?` beside that explains the lossless percentage and breaks down the plan on screen |
| The bottom line | On the left, what the cut costs, and beside it **View** — a menu of what is shown: the counter, the indicators, the waveform and the subtitles — then the playback buttons (`◀◀` rewind, `▶` play, `▶▶` fast forward, `⟲` loop) and the volume. **OK** and **Cancel** on the right |

The indicators in the picture's top corners are there only on a frame they apply to:

| Mark | Where | On |
|---|---|---|
| `[` | Top left | The first frame of the selection (IN) |
| `]` | Top right | The last frame of the selection (OUT) |
| `⚑` | Top left | A frame with a keyframe on it |
| `Black` `White` `Quiet` | Top left | A frame inside a stretch a detection found |
| `Black{` and so on | Top left | The frame a stretch begins on, the brace on the side the stretch lies. A stretch one frame long is `{Black}` |
| `}Black` and so on | Top right, before `]` | The frame a stretch ends on |

The tags come from the stretches themselves, whether or not their ends were
made into keyframes. Where a stretch ends is what **A blank stretch ends on**
in Preferences says.

Where there is black either side of the picture with room for them — a 4:3
recording, or a window wider than the picture — the indicators go there, level
with the top of the picture. Where there is not but there is black above it — a
window taller than the picture — they go just above its corners. Where there is
neither, they sit on its corners, and the
box behind each is see-through, so a station logo or a clock in the corner still
shows. **Indicators** in the **View** menu turns them off — the same answer as
**Show the selection, keyframe and blank or quiet stretch indicators over the
picture in the cut editor** in Preferences, on out of the box, and apart from
**Counter**.

> **What a "lossless point" is.** Video is built of **key frames**, which are
> whole pictures on their own, and frames that hold only the difference from
> their neighbours. Cut in the middle of the difference frames and the picture
> has to be rebuilt from scratch. **Cut on a key frame and it does not.**
> SmartCut calls those places — the ones where the stream can simply be cut —
> lossless points.

> **Material whose key frames are far apart.** A broadcast recording puts one
> every half second. A recording off the web, or one from a streaming service,
> can put several seconds between them — thirty-three, on one measured here.
> The filmstrip cuts a stretch that long into cells rather than drawing it as
> a single one, so the band covers the time `Window` says whatever the
> material is. A long cell carries its picture at its left edge and shows the
> cell's own ground to the right of it. A `▲` beside a cell's time marks the
> cells that are lossless points; the rest are decoded as you go, so while you
> drag they carry the picture from the lossless point behind them and fill in
> properly the moment you let go.

> **Material carrying 2:3 pulldown.** Film and animation made at 24 frames a
> second go out at 29.97 by showing some pictures for three fields rather than
> two — the RFF flag — so four pictures fill five frames. SmartCut shows those
> five frames, as a television or a DVD player does, and two of every five are
> woven from the last field of one picture and the first of the next: a moving
> edge combs on them, which is how the recording really looks. The output is
> still cut picture by picture, and every picture carries the RFF flag the
> recording gave it, those re-encoded at a seam included — up to 0.8.6 those
> came out two fields each. An IN placed on one of the woven frames starts the output
> with the picture that begins there, a field (a sixtieth of a second) after the
> frame on screen. Up to 0.8.6 the four pictures were shown as they were, so one
> frame in five had no picture of its own: the filmstrip drew it black in
> `Frame by frame` mode and stepping went straight past it.

**Every number on this screen is on the output's clock.** What you cut does not
go grey — it disappears. The scrubber shrinks, the filmstrip closes over the
hole, and the frame counter counts the length that will actually be written.

### Moving around

| | |
|---|---|
| **Click** the filmstrip | Go to that frame |
| **Right-drag** the filmstrip | Search back and forth. Right of centre is forwards, left is back, and further out is faster |
| **Middle-click** the filmstrip | Jump to a scene change: the next one from the right half of the strip, the one before from the left half |
| **Wheel** | One frame per notch. Hold `Shift` to hop from lossless point to lossless point. A touchpad's sideways swipe steps the same way, right being later. Anywhere in the window, not only over the filmstrip, and over the magnifier too; over the marks down the left or over the plan it scrolls those instead |
| **Drag** the scrubber | Move the playhead. Grab near the IN or OUT mark and you move that mark instead. A drag during playback carries on playing from where it lets go. Only the scrubber down to the foot of the IN and OUT tabs answers; the scene changes, the detection rows and the times under it are there to be read |
| **Hover** the scrubber | Shows the frame at that moment in a small picture (down to the foot of the IN and OUT tabs) |
| `Space` or **▶** | Play from here, picture and sound. Press again to stop. The picture runs at the recording's own frame rate; where the machine cannot decode and draw that many, it shows fewer rather than falling behind the sound |
| **◀◀** **▶▶** | Rewind and fast forward. Each press doubles the speed, 2 to 16, and once more stops it; the speed it is running at is in the button's top corner. No sound |
| `←` `→` | Back and forward one frame. Hold to repeat |
| `Shift+←` `Shift+→` | One second |
| `PageUp` `PageDown` | Back and forward by however far the [preferences](#cut-editor) say. A key whose unit is **%** carries a speed rather than an amount, and scrolls for as long as it is held. `Shift`, `Ctrl` and `Shift+Ctrl` each carry their own answer |
| `↑` `↓` | Previous / next **scene change** |
| `Shift+↑` `Shift+↓` | Previous / next **lossless point** |
| `Ctrl+←` `Ctrl+→` | Previous / next **keyframe** — the marks down the left. The one landed on is picked out in that column too |
| `S` / `Shift+S` | Next / previous scene change |
| `◀\|` `\|▶` | Previous / next **lossless point** |
| `\|◀` `▶\|`, `Home` `End` | Start / end |

### Listening to a seam over and over

The playback buttons are on the bottom line, to the right of **View**: rewind,
play, fast forward and **Loop** (`⟲`), with the **volume** to the right of them.

With **Loop** lit, playback that reaches the end of the selection goes back to
where it started and plays again. What repeats is the **selection**: it starts at
the playhead where that stands inside it, and at the IN mark where it does not.
On a recording with nothing marked the selection is the whole of it.

Straight after a cut the selection stands collapsed on the seam it just made.
Press `Space` there and what repeats is **half a second around the join** — the
run-up as well as what follows, which is what a join has to be heard as. For a
longer listen, put IN and OUT either side of the seam and that stretch is what
repeats.

The **volume** is the preview's alone — what gets written is untouched. ♪ silences
it and brings it back (so does `M`), and the wheel over the slider moves it. Both
are remembered, so the next clip opens at the level you were working at. On a
recording with no sound, neither is available.

### Watching the level

The meter stands the height of the picture, on its left. While something is
playing it shows what is actually being heard; while nothing is, it shows the
frame under the playhead. The scale is dBFS, 0 at the top being the point
where it would clip: green to -18, amber to -6, red above that, and the thin
line above each bar is the last peak.

**A commercial junction is a second of near silence.** Stepping a frame at a
time with an eye on the meter is how to find the frame that silence begins at,
which is frequently clearer than anything in the picture.

**There is a bar per channel the recording carries** — one for mono, two for
stereo, six for 5.1, eight for 7.1. Eight is the most it draws; a recording
with more than that is metered on its first eight. The bars share the width of
the column, so they thin out as the count rises. The count does not change on a machine that can only play
two of them: what the meter reports is the sound in the recording, not the
downmix the hardware made of it.

On a recording with no sound the scale stands empty. **Preferences →
Windows** puts the whole column away, and an editor already open follows at
once.

### Seeing the waveform

![The waveform under the scrubber](../images/usage-wave.png)

Turn on **Show the waveform under the cut editor's timeline** in Preferences,
or **Waveform** in the **View** menu at the foot of the editor, and the sound's
outline is drawn right under the scrubber's green band (off by default). It is
on the scrubber's scale, with what is cut away closed up.

A stretch quieter than the silence detection's level gets a green mark at the
foot of the waveform, so a commercial junction's quiet shows before anything has
been detected: a quick way to find roughly where to start stepping with the
meter.

On a recording with more than one sound track, the waveform and the silence
detection both read the first track, whether or not it is switched off in **Tracks**.

### Looking closely

![The magnifier](../images/usage-zoom.png)

`Z`, or **Magnifier** in the ≡ menu, opens a window of its own. Click the cut
editor's picture and that part of it is magnified there, from 2x to 8x — the
menu is at the foot of that window. Holding the button down and moving takes
the aim with it.

**The magnified picture is dragged about.** At 8x the window holds a couple of
hundred of the recording's own pixels, so following an edge across a frame is
one drag in there rather than a dozen clicks out here.

The wheel over the magnifier steps through the frames as it does over the cut
editor, a frame a notch and a lossless point with `Shift`, so the comb can be
followed from frame to frame without the hand going back to the other window.

**What it shows is the recording's own pixels.** The preview has been scaled to
the width of the stage, and scaling is what takes the comb out of interlaced
material: the fine teeth along a moving edge are single lines, and they do not
survive being resized. The magnifier reads the frame again at the size the
recording holds it, so what is on the screen is what is in the file. The corner
of that window says which frame, how far it is magnified, and which pixel is in
the middle of the view.

The picture holds still while something is playing — reading a frame at full
size thirty times a second would be the playback it is there to watch — and
catches up when playback stops. The window closes with the cut editor.

### Showing the subtitles

![The preview with the subtitles drawn over it](../images/usage-subs.png)

The subtitles are chosen in the lower half of the **View** menu on the bottom line. They are off to begin
with; choose a track and it is drawn over the preview. **It is there to place a cut by.** Whether a
seam lands in the middle of a line, and how far a subtitle runs either side of a
commercial break, are not things the picture alone will tell you.

- A broadcast's **ARIB captions** are drawn as characters, at the position, size and
  colour the broadcaster asked for, so they stay sharp however big the window is.
  The ones a broadcaster sends **as dots** rather than as characters — the arrow that
  carries a sentence onto the next line, the brackets a speaker's name sits in, the
  `ü` in a German line — are drawn from those dots, in the cell a character would
  have taken.
- A broadcast's **crawl** can be chosen the same way. It is sent with no time of its
  own, so it is shown at the picture it arrived with, which can put it a second or
  so off.
- A disc's subtitles — **PGS** and a DVD's **subpictures** — are pictures, and what
  the disc drew is what is put on screen.
- Where a recording carries more than one (a bilingual broadcast, Japanese and English
  on a disc), the one chosen is the one drawn.
- The frame number and time stay at the **foot** of the picture whether subtitles are
  showing or not. They share that corner with a caption, and they are drawn over it, so
  where the playhead is never goes missing. Where the caption is the one you want to
  see whole, turn **Counter** off in the same menu — the line under the plan's band still
  says where you are, and the answer is remembered for the next clip.
- Playback keeps up with them.
- **A recording that carries no subtitles has no subtitles in the menu**, only
  **Counter** and **Indicators**.

None of this changes what is written. This chooses what is **on screen**; which
subtitles go into the output is answered by **Tracks** and by the output settings.

### Finding blank pictures and silence

**Detect black** (`Ctrl+B`) and **Detect silence** (`Ctrl+Q`), in the `≡` menu
at the end of the edit buttons, read the recording that is open. The first is named after
**The blank pass looks for** in Preferences, as the list's button is. If the
list has already been over it, what was found is on the timeline when the
window opens. They are two passes: running one leaves what the other found where
it is.

Once the recording has been detected, here or from the list, the line is greyed,
and so is **Detect commercials** (`Ctrl+D`) in the same menu. Changing what the pass is told
to look for in Preferences offers it again; for the commercials, that is **Also
find the short inserts**.

Each stretch is drawn as a band under the timeline — blue-grey for black and
white, green for silence — in its own row under the scene changes, which are
the fine orange ticks.

**Both ends of a stretch are marked.** Where the material before it stops being
worth keeping and where what follows begins are two different pictures, and a
fade puts them a second apart, so the start and the end are both keyframes.
Each detection has its own pair of keys for walking those ends: `Alt+↑` and
`Alt+↓` for the blank stretches, `Alt+Shift+↑` and `Alt+Shift+↓` for the silent
ones. A fade to black and a silence are rarely in the same place, which is why
one pair of keys does not walk both.

Whether a detection marks anything is a preference, one for each of the two.
Off, it leaves the band and nothing else. A recording that came up with a mark
file of its own gets the band and nothing else as well: a `.keyframe` beside a
recording is somebody's own answer about where its breaks are, and a detection's
marks are not mixed into it.

To mark a band you have looked at, pick **Turn the blank stretches into
keyframes** or **Turn the silent stretches into keyframes** from the same menu.
Both ends of every stretch on screen go down as marks, with no second pass over
the recording, and `Ctrl+Z` takes them back off.

What either pass found is saved with the [project](projects.md). Open one
again and the bands are back without the recording being read a second time.

The marks it does put down are told apart in the keyframe column: under the
time on the card, a small `Black`, `White` or `Quiet`, with a brace on the side
the stretch lies — `Black{` where it begins, `}Black` where it ends. A mark
carries one only where it stands on the end of a stretch, and two where it
stands on the end of both — a junction is frequently a fade to black and a
silence at once. Deleting the mark at one end leaves the other's tag as it was.

A black stretch at a junction is often only two to four pictures long, which is
why every picture is decoded to find them. **Out of the box neither pass
reports anything that short:** both minimums are three seconds, which is the
length of a gap that was left on purpose rather than a fade the programme cut
on. For the junctions themselves, say 2 and pick pictures.

**The pictures pass looks for black alone out of the box.** White is asked for
in Preferences, and whatever is asked for is what the button in the list and
the line in this window's menu are named after. Half an hour of broadcast takes twenty seconds
to a minute — on a recording held over a share it is the reading that decides.
The silence pass reads the sound alone.

How long a stretch has to last, and what counts as silence, are in Preferences:
three seconds for either pass out of the box, and -50 dB for the sound.

### Marks and cuts are two different things

- A **keyframe** is a *mark*, not an edit. `⚑ Keyframe` (or `K`) puts one on
  the frame you are on. Marks are listed down the left with a thumbnail each;
  click one to jump there, or click its `×` to remove it.
- In that column, `Ctrl`-click gathers marks one at a time and `Shift`-click
  gathers a run of them. `Del` then removes the lot in one go, and `Ctrl+Z`
  puts them all back. Click the empty space below the cards to let the
  selection go. The column stays where it was scrolled to, and the card that
  moves up into the gap (below the whole run, for a handful; the new last
  card, where nothing was below) is picked out, so `Del` again takes the
  marks one after another.
- A **cut** is the edit. Set IN and OUT, press `✂ Cut`, and that range leaves
  the output.

Marks can also arrive without your placing any: from a detection, from a
`.keyframe` or a saved detection next to the recording, and from the chapters
the recording came with — the ones the recorder set, for a recording opened off
a **disc**, and the file's own chapter list for an `.mp4` or an `.mkv` that has
one. Chapters are put down only the first time the recording is opened, and not
where a mark file next to it was read instead.

### Reading the marks in, and writing them down

![The ≡ menu, open](../images/usage-marks.png)

**≡**, at the end of the edit buttons (**Cut outside** to clear all), holds everything to do with
the marks.

| Line | What it does |
|---|---|
| **Read a keyframe list…** | Reads a `.keyframe` from wherever it is (`Ctrl+L`) |
| **Read cuts from an AviSynth Trim…** | Reads a `Trim` line (`Ctrl+Shift+L`). It arrives as cuts, not as marks |
| **Read a saved detection…** | Reads a detection saved earlier (`Ctrl+Alt+O`). The band and the marks come back as they were |
| **Read keyframes from a CUE sheet…** | Puts a mark where each track of a `.cue` begins. Marks, not cuts |
| **Save the keyframe list…** | Writes the marks beside the recording (`Ctrl+H`) |
| **Save the cuts as an AviSynth Trim…** | Writes the surviving ranges as `Trim` calls (`Ctrl+Shift+H`) |
| **Save the detection…** | Writes the detection now on screen (`Ctrl+Alt+H`). Greyed where nothing has been detected |
| **Turn the chapters into keyframes** | Puts the disc's or the file's own chapters back after a clear. Greyed where the recording has none |
| **Turn the detection into keyframes** | Marks the detection now on screen. Greyed where nothing has been detected |
| **Turn the blank stretches into keyframes** | Marks both ends of every blank stretch now on screen. Named after the shades actually there — *black* or *white* where only one of them is |
| **Turn the silent stretches into keyframes** | Marks both ends of every silent stretch now on screen. Greyed where nothing has been detected |
| **Remove every keyframe** | The marks alone. The cuts stay |
| **Magnifier** | Opens the magnifier window, or closes it (`Z`) |

There are three shapes to write, and the picker opens with the recording's own
path already in it.

| Shape | What is in it | Name |
|---|---|---|
| **Keyframe list** | The marks alone, one frame number per line | `recording.keyframe` |
| **AviSynth Trim** | The ranges that survive, as `Trim` calls | `recording.ts.trim.avs` |
| **Saved detection** | The blocks found, and how they were found. JSON | `recording.cm.json` |

Typing `.keyframe`, `.avs` or `.json` over the name in the picker overrides the
line that was picked, and a file being read is taken for what its own extension
says it is.

**A CUE sheet is read and never written.** It is how other tools hand over the
places they divide a file at — LosslessCut exports its segments as one, and a CD
ripper writes one beside a disc image. Each track's `INDEX 01` becomes a mark,
counted from the recording's first picture the way a keyframe list is (a track
with only an `INDEX 00` starts there). The timeline stays whole: a sheet says
where the tracks begin, not which of them to keep. Only the tracks under the
sheet's first `FILE` line are read, because the times start again under each
one. A sheet saved in Shift_JIS reads the same as one in UTF-8.

`Ctrl+H`, `Ctrl+Shift+H` and `Ctrl+Alt+H` write all three straight to those names
with no picker. They ask before writing over a file that is already there; a
preference turns that question off.

**A detection reads the recording for minutes.** Saving one means opening the
same answer again without that wait. A detection is also kept in SmartCut's own
cache and comes back on its own the next time the recording is opened, so the
file is for carrying one to another machine, or handing it to somebody else.

Opening a recording in the cut editor picks up whichever of them is beside it.
**A keyframe file arrives as marks and cuts nothing. A Trim file is the cut
itself, so the recording opens with the material already taken out. A saved
detection arrives as the band and the marks together.** When more than one is
there, a preference says which is read; any of them on its own is read whatever
that preference says.

**Where one of them was read, a detection is not mixed into the marks.** A
`.keyframe` beside a recording is your answer about where its breaks are and a
detection is the program's, and marks from both in one column cannot be told
apart afterwards. The detection is still shown, as the band under the timeline
and the line beside it, and **≡** → **Turn the detection into keyframes** puts
its marks down if you want them.

A detection can be left at the band every time, too: the preference **Turn a
detection into keyframes**, on out of the box.

**Neither waits for the analysis.** The marks are in the list the moment the
window opens, and pressing one goes there. A long recording takes a while to
analyse; the marks are usable before it does.

The numbers in both count from the recording's first picture, so a list read
back after cutting still lands on the same frames of the recording. A `Trim` is
read the way AviSynth reads one: a second number of 0 runs to the end, as in
`Trim(300,0)`, and a negative one is a length, as in `Trim(300,-10)`.

### Selecting with IN and OUT

![A commercial block selected](../images/usage-selection.png)

Click the keyframe at the head of the commercial block and press `I`. Then click
the keyframe where the programme comes back, press `←` to step one frame off it,
and press `O`. That puts the block exactly inside the selection. `[` and `]` are
the same two keys under the hand that is already on the bracket keys.

Stepping that one frame off is what `Ctrl+Del` below saves you: mark the two
frames you want to *keep* and it takes out what lies between them.

- **Nothing is selected when a recording opens**; the readout says
  `Selection —`. `I` on its own selects from there to the end, and `O` on its
  own from the start to there.
- **IN to OUT includes the OUT frame.** Select five frames and five frames go.
- **Setting one end leaves the other alone**, because you place IN and OUT one
  at a time as you close in. Only when the two cross does the one you just
  placed win, and the other retreats to the end of the timeline.
- **IN and OUT on the same frame select that one frame.**
- The selection is shown under the preview and on the line under the plan's band, as
  `Selection 1800 - 3599 : 00:01:00.06`.

**On a recording whose pictures do not come at a steady rate** (a screen
recording, or a phone recording that holds a picture in the dark), "one frame"
means one picture once the recording has been read through. `←` `→`, the wheel
and `◀` `▶` go to the next picture rather than a fixed step. OUT's picture is
taken out up to where the next picture begins, however long it is held: `✂ Cut`
and `Cut outside` ask the preview where that is, which starts as soon as OUT is
put down, so a cut pressed straight after `O` may take a moment, and OK waits
for it. `I` or `O` pressed straight after a jump goes onto the picture shown
there.

**Where the pictures stop for a moment**, as they do in a broadcast recording
with bad reception, a cut whose OUT is on the last picture before the gap or in
the gap runs on to the first picture after it, and the sound of the gap goes
with it. Otherwise the picture just cut away would be back on screen until then.
That is done where the gap is 0.2 seconds or shorter, or where the sound broke
off as well. A still held longer than that with its sound unbroken is part of
the programme: the cut ends where you put OUT, and the rest of the still and its
sound are kept. On a variable frame rate OUT's picture always goes for as long as
it is shown, up to the next one, whatever the length or the sound.

### Making the cut

![After the cut](../images/usage-cut.png)

`✂ Cut` — or `Del` — takes the selection out of the output. The screen is
rebuilt immediately, and the lines below tell you what will be written:

```
Output 00:02:44.94 (2 ranges, 1 cut) — copied losslessly 164.94s (100%) / re-encoded 0.00s
copy 00:00:00.00 → 00:01:00.05 (1800 frames)
copy 00:02:00.11 → 00:03:45.00 (3143 frames)
```

**If the badge at the bottom left reads `Video completely lossless`, not one
frame of this output will be rebuilt.** Cut the second commercial block the same
way and it becomes `3 ranges, 2 cuts`.

The percentage is never rounded up to 100%. Two rebuilt frames out of 40,000 read
99.9%, not 100.0%, and the badge gives the exact count. The `?` at the right of
the plan says as much, with the numbers of the plan on screen.

The breakdown, segment by segment, starts folded: `▸ Segments` at the right of
the plan opens it, and it stays open for the next clip until it is folded again.

**Only three lines of the breakdown are visible at once.** More cuts mean more
lines, and the rest are read by scrolling. When there is more below, a slim bar
appears down the right-hand edge and the bottom line sinks into shadow.

A cut clears the selection. IN and OUT are no longer drawn on the picture or the
timeline, the readout says `Selection —`, and a second `Del` takes nothing.
Mark IN or OUT again for the next range.

A selection of everything that is left cannot be cut: there would be nothing to
write. The info bar says so and nothing is taken out.

`Ctrl+Del` is the same cut moved one picture in at each end: **the two frames
the marks are on stay, and everything between them goes.** With IN on 2392 and
OUT on 5990 it takes out 2393 to 5989. Mark the last frame of the programme and
the first frame of its return -- both worth keeping -- and the block between
them leaves in one press, with no stepping a frame in from either mark first.

**A join left by a cut becomes a keyframe of its own**, because that is exactly
the place you will want to check afterwards. The scrubber keeps a red line
there, and so does the film strip, over its pictures.

### Cutting again, and cutting the other way round

| Button | |
|---|---|
| **Cut outside** | Drop everything **outside** the selection. One press for lifting a single stretch out. Nothing is selected afterwards |
| **Snap to lossless** | Move both ends of the selection to the nearest lossless point. OUT is the last frame the selection takes, so it goes one frame before the point, and the programme comes back on the point itself. **Press it and the re-encoding goes to zero** |
| **↺ Undo** | Step back to before the last edit (a hundred deep, `Ctrl+Z`) |
| **↻ Redo** | Put the edit back (`Ctrl+Y`) |
| **Clear all** | Remove every cut and every keyframe, and leave nothing selected, as when the recording opened. Undo takes it back |

**Undo brings the selection back with the cut.** Cut, look at the join, decide
it was three frames out: one press of Undo and the range you cut by is still
marked. Move the end and cut again. The playhead comes back too, to the frame
you were looking at.

Undo covers more than cutting. Marking a keyframe, deleting one, clearing them
all, Clear all: every one of them is a step back. **So is putting IN or OUT
down** — by key, by button, by dragging a tab along the scrubber, or by
Snap to lossless. Finding the head of a break means putting IN on it, stepping
about and putting it somewhere better, and Undo walks back through those the
way it walks back through cuts. A tab dragged from one place to another is one
step, not one per pixel.

### When re-encoding is needed

![A cut that needs re-encoding](../images/usage-reencode.png)

**When a cut point lands between key frames, the piece around it is rebuilt.**
The orange part of the band, and the `re-encode` lines, are those frames.

Above, **21 frames** out of 453 — leaving 95.4% of the length a byte-for-byte
copy.

Commercial boundaries in a broadcast recording sit in silence, and silence is
usually a lossless point as well, so **removing commercials often comes out
completely lossless.** It is cutting at an arbitrary moment that costs those
twenty-one frames, and `Snap to lossless` takes them back to zero.

### Choosing which tracks are written

![The track menu](../images/usage-tracks.png)

**Tracks**, on the info bar. A broadcast recording contains more than a picture
and a sound, and this is where you say which of it goes into the output.

**Everything is on by default.** The case this menu exists for is switching off
the second language on a bilingual broadcast. A track nobody asked about is
still a track that was in the recording, and dropping it silently would mean the
program deciding what the recording is for.

- **A second sound track is named as the broadcaster named it.** A recording in two
  languages and one carrying commentary for a viewer who cannot see the picture both
  arrive as two stereo tracks at the same rate, and most of the commentary ones say
  Japanese on both — the language code alone does not tell them apart. So the row
  carries the broadcaster's own word for the track beside the code, `eng 英語` or
  `jpn 音声解説`, wherever the broadcast gave one.
- **A broadcast's captions can only be kept when writing a `.ts`, a `.m2ts` or a
  BDAV disc,** and its crawl only in a `.ts` or a `.m2ts`: a disc is written
  without it. A line already on screen
  where a kept range begins is put up again at its first frame, as the preview
  shows it. One still on screen where a range ends is not taken down there.
- **The crawl is a track of its own, not part of the captions.** It belongs to
  the hour rather than to the programme — an earthquake warning is not a line of
  dialogue — so it is listed and switched separately. A 4K broadcast's subtitles,
  which are XML rather than ARIB characters, are a track of their own too.
  A crawl still on screen where a range ends is taken down where the next one
  begins, since the station's next may be hours away.
- Data broadcasting is not a track this menu switches: it is one standing
  answer, in [the preferences](#output-settings), because it can only go into
  a `.ts`. It appears here as `data broadcast — answered in the preferences`. For a recording off a disc, a
  menu and the text subtitles drawn with the disc's own typeface really cannot be
  carried, and say so here. So do the subtitles of a file SmartCut has no way to
  carry — SubRip, ASS, `mov_text` or WebVTT in an `.mkv` or an `.mp4`, a DVB
  broadcast's, a DVD's remuxed into an `.mkv`: `not carried: a subtitle stream`.
- **A Blu-ray's subtitles are a choice here like any other track.** A DVD's are
  not: they go wherever the output settings send them, and the list says so on a
  line of its own — `inside the cut or beside it, as the output settings say`.
- Programme information, the station name and the broadcast clock are not tracks
  and so are not listed, but they are carried across when writing a `.ts`.

This choice is a fact about *this clip*, so it travels back with the edit and is
saved in the project.

### Choosing the thumbnail

A file manager or a player shows a picture for each file, and left to itself
picks one: often the first frame, which on a broadcast recording is black or
the end of whatever came before. **Use this frame as the thumbnail** in the `≡`
menu (or `P`) sets the picture at the playhead instead. **Go to the thumbnail
frame** finds it again and **Clear the thumbnail** takes it off.

- It is written into **`.mp4`, `.m4v` and `.mkv`** as the file's cover — the
  `covr` image of an MP4, an attachment named `cover.jpg` in Matroska. A
  `.webm`, a `.ts`, a `.m2ts` and a disc have no place for one, and FFmpeg
  writes no `covr` into a `.mov`; those are written as before.
- Any frame of the recording will do, including one that is cut out.
- An interlaced recording gives its cover from one field, so there is no comb.
- An HD recording's colours are converted from BT.709 to the BT.601 a JPEG is
  read with, as the preview and the filmstrip convert them. Up to 0.8.44 all
  three took the samples as they were, and showed HD a little off in colour.
- Joining clips into one file, the first clip that has a thumbnail gives it.
- It is part of the edit and is saved in the project; the quick properties
  show it as a `Thumbnail:` line, at its time in the output (`✂` if a cut
  takes that frame).
- `Ctrl+Z` does not take it back: **Clear the thumbnail** does.

### Saving a frame as a picture

**Save this frame as an image…** in the `≡` menu (or `Shift+P`) writes the
frame at the playhead to a file of its own: PNG, JPEG or BMP, as the name you
give it ends.

- It is decoded again out of the recording, never the proxy, at the size the
  recording is shown at: every sample across, in square pixels. 1440×1080 at
  16:9 is saved as 1920×1080, and a 16:9 DVD as 853×480.
  Where an `.mp4` or `.mkv` states a shape of its own over the pictures', that
  is the shape used, as it is in the editor.
- An interlaced recording is saved from one field, as the thumbnail is, so
  there is no comb.
- The colours go through the matrix the recording declares (BT.709 for HD).
  HDR is saved as it is coded, not tone-mapped, and looks as flat as it does in
  the editor.
- The name offered is the recording's, with the frame's time in the recording.
  The folder and the type are the ones used last.

### Finishing with a recording

- **OK** — take the cuts and marks back to the list and close. A commercial
  detection the list finishes on the recording at that moment is kept for its
  row and does not hold the window open; up to 0.8.45 the window stayed up.
- **Cancel** (`Esc`) — throw away what was done here and close. It asks first
  where anything was done.

Either way the list window has stayed where it was, ready for the next
recording.

---

## 3. Output settings

![The output settings screen](../images/usage-output-settings.png)

**These settings apply to every clip in the list.**

The top half is the **Output format**: pick a clip and it shows **what that
recording will become under the current settings** — video, audio, how many
ranges, how long the output is, and the path it will be written to. **Write the
list as one file** is up there as well, because whether the list comes out as
one file is the shape of the output rather than anything about what the files
are called.

**Two things can come out of a run**, chosen by the two tabs just under this
screen's own tab:

| | |
|---|---|
| **Files** | Ordinary video files |
| **BDAV disc** | A folder a recorder or a player opens as a list of programmes ([below](#writing-a-bdav-disc)) |

What is set on either tab stays there when you switch.

### The settings

| Field | |
|---|---|
| **Write the list as one file** | In the **Output format** panel above. Off, the run writes one file per row, which is what it has always done. On, the whole list becomes a single output, in the order the rows are in, named after the first row. See [Joining the list into one file](#joining-the-list-into-one-file) |
| **Master clip** | Under the box, and only while it is ticked. Which row the joined file takes its shape from: its frame size, its rate, its codec, its sound tracks. Where rows do not match it, a line for each says which row and what differs |
| **Between the clips** | In the **Output format** panel above, and only while the list is being joined. `Transition…` opens a window of its own. See [Transitions between the clips](#transitions-between-the-clips) |
| **Output folder** | Empty means alongside the input. Use `Browse`, or type a path (an SMB path is fine) |
| **Subfolder** | A folder of that name under the output folder, which is where the run writes. Offered where there is more than one file, and not for a join, which is one file. The name is filled in the first time you look: the disc's name, or the project's, or else today's date. Emptied, the run writes straight into the folder above. **A folder of that name already there gets a branch number** — `night`, then `night-2`, `night-3` — so a second run never lands on the first one's files. The field keeps the name you gave; `already there → night-2` beside it says where the run will actually write |
| **Filename prefix** | `cut_` by default, in front of the name. What it starts as is a [preference](#output-settings) |
| **Number** | Puts the row's number in the list behind the prefix, in 2 to 4 digits. **On by default**, so `cut_01_recording.ts`; turned off, `cut_recording.ts`. For a list whose order means something and a folder that sorts by name |
| **Container** | The file format. `Same as the input`, or a specific one. A container that cannot hold the recordings in the list is greyed out (see [Why some choices are greyed out](#why-some-choices-are-greyed-out)). **Sound only, no pictures**, at the foot of the list, writes an audio file and no video at all — see [Writing the sound only](#writing-the-sound-only) |
| **Audio** | `Smart rendering (default)` / `Copy through` / `Re-encode everything` |
| **Audio codec** | `Same as the input`, or AAC, AC-3, DTS, linear PCM |
| **Audio channels** | `Same as the input`, or 1ch, 2ch, 5.1ch, 7.1ch. One answer for the list; to set it per row, use the **Audio:** line in the quick properties. AC-3 and DTS go no further than 5.1ch, so for a 7.1 recording they are greyed out until 5.1ch or fewer is chosen |
| **Sample rate** | `Same as the input`, or 96 / 48 / 44.1 / 32 kHz |
| **Bit depth** | `Same as the input`, 16 or 24 bit (only meaningful for linear PCM, a recording's own plain PCM in a `.mkv` or `.mov` included, float and 8-bit samples too) |
| **Audio bitrate** | For frames that are rebuilt. `Leave it to the engine` is the safe answer |
| **A disc's subtitles** | Shown only for a recording off a disc. `Inside the cut (PGS)` by default — one file, with its subtitles in it — or beside the cut: `.idx / .sub`, the pair every player and subtitle tool reads, or `.sup`, the display sets themselves. **The line says which destination leaves them untouched**, and that is a different one for a DVD than for a Blu-ray. Written to a disc, they always go inside the cut, whatever this says |
| **Write the keyframes to a separate .keyframe file** | Puts a `.keyframe` file next to the video, under the same name |
| **Preset** | At the right-hand end of the same line. Keep the output settings under a name and bring them back by picking it → [Presets](#presets) |

**Check each file against the recording once it is written**, which reads each
written file back against its recording, is in the preferences, under
[Output settings](#output-settings) ([Checking what was written](#checking-what-was-written)).

A `.keyframe` file is **frame numbers and nothing else, with no header**, counted
on the clock of the file that was written. If a `.keyframe` file sits next to a
video under the same name, SmartCut loads it when that video is opened.

This setting is about the export. The cut editor can write the same file beside
the *recording*, and that one is counted on the recording's clock.

### Presets

Output settings you use again and again can be kept under a name — "TS as it
is", "MP4 for the phone", "AC-3 to 2ch AAC" — and brought back in one pick.

| To | Do this |
|---|---|
| Save one | Set the screen up, press `Save…`, type a name and press `Save`. A name already taken asks before it is replaced |
| Use one | Pick it from the list. The settings on screen are replaced there and then |
| Delete one | Pick it from the list and press `Delete` |

The output folder, the subfolder, the disc title and the master clip are not
part of a preset. They are questions about one list, so picking a preset leaves
them alone. Everything else goes in, including which of the two tabs — file or BDAV — is
chosen.

At startup and when a project is opened, no preset is chosen. The list shows a
name only once one is picked or saved, and goes back to `(choose a preset)` as
soon as anything on the screen is changed. The name box of `Save…` starts with
the preset last picked or saved, so saving a touched-up preset over itself is
just `Save`.

Presets are kept with the preferences, so every project can use them. What a
project keeps is the settings a preset put in force, not the preset.

### The three audio modes

| Mode | What happens |
|---|---|
| **Smart rendering** (default) | Rebuilds only the few frames a boundary falls inside, so nothing from the far side of a cut is heard. **Cut in silence and the result is byte-identical to a copy** (in MP3, the data the first frame after the seam needs is added to the unused end of the frame before it; in Opus, the first one or two frames after it are rebuilt) |
| **Copy through** | Lossless to the byte, but a little of the cut-away side survives at the join. MP3 can drop out for about 0.1 seconds there, or play a short noise |
| **Re-encode everything** | Cuts to sample precision, at the price of rebuilding the whole track |

![The audio settings, under Re-encode everything](../images/usage-output-audio.png)

**The five rows for codec, channels, rate, bit depth and bitrate appear only
under `Re-encode everything`.** They all describe an encode, and the other two
modes do not run one over the whole track. Their values are kept while they are
hidden.

**Changing what the sound is made of rebuilds the whole track.** The only frames
that can be copied are frames in the recording's own shape. Any one of these
makes the whole track a re-encode:

- a different codec (AAC → AC-3, say)
- a different channel count (5.1 folded to stereo — a downmix)
- a different sample rate (a resample)

Choose by what you need. **AAC** is what a broadcast carries and plays straight
off a phone. **AC-3** is what a disc player or an AV receiver handles most
reliably; **DTS** likewise. **Linear PCM** is uncompressed, so if the material
is going on to be edited further, there is no second generation of loss.

**Audio that came off a disc.** Blu-ray LPCM is smart rendered, the same as AAC.
DTS-HD and TrueHD are lossless, so no mode rebuilds a frame of either: they are
copied whichever mode is set, boundaries and all, and the [run log](#the-run-log) says so.

### Joining the list into one file

Tick **Write the list as one file** and the run stops being one output per row.
The whole list is written into a single file, in the order the rows are in and
under the first row's name — two halves of a film, twelve episodes, the same
broadcast recorded twice off two tuners.

Everything that can be copied is still copied. Joining twenty recordings costs
what cutting twenty of them costs, and each of them is still cut where you cut
it: a list with commercials taken out of every row comes out as one file with
all of them gone.

**The master clip is what the file is shaped like.** A file has one answer for
how big its pictures are, how often they come and what they are coded as, and a
list of recordings has as many answers as it has rows. So one row supplies them
all, and the picker under the box is where you say which. The first row is the
answer if you say nothing.

That includes the shape the pictures are shown at. Where the master is an `.mp4`
or `.mkv` whose container states a shape over its pictures' own, that is the
shape, and a `.ts` or a disc, which has nowhere to state it but in the pictures,
has the copied pictures rewritten to say it (H.264, HEVC and MPEG-2).

A row that matches the master is smart-rendered exactly as it would be on its
own. **A row that does not is decoded and written afresh to fit** — another
size is scaled, another frame rate is converted by holding or passing over
pictures, another sound is re-encoded. Only that row's pictures are. A sound
track is described once for the whole file, so one row whose sound is unlike the
master's has that track re-encoded from end to end, the master's own stretch
included. The rows whose pictures are written afresh, and why, are listed under
the master clip on the output settings screen; where only sound differs, it says
on how many. For pictures written afresh the output screen says it again under
the picture:

```
holiday.mp4 — its pictures are not the shape of the master (episode01.ts), so every one of them is written afresh (frame size 1440x1080 → 1920x1080  /  frame rate 25 → 29.97)
```

Where the master's sound is TrueHD or DTS, a row whose sound is another codec
cannot be joined: that sound is carried through as it is, never rewritten, and
there is nowhere in it for another codec's. Such a list is refused before
anything is written. Make that row the master, or set **Audio** to
`Re-encode everything` and name a codec with `Audio codec`.

Three things a joined run does differently, all for the same reason — the file
has one of each of them:

| | |
|---|---|
| **Sound tracks** | The master's. A row with fewer carries silence on the ones it has not got; a row with more has the spare ones left out |
| **The subtitles a disc draws** | The master's only. A display set puts something on screen and a later one takes it off, and two recordings cannot share one screen |
| **Programme information** | The master's. The tables a Japanese broadcast carries describe the master's programme, which is the one the file is named after |

A BDAV disc is never joined: what a disc holds is recordings, each with its own
entry in the index, and a disc of one recording made of twenty is a disc that
has lost nineteen names. The box is not on screen in BDAV mode.

### Transitions between the clips

With the list being joined, a **Between the clips** row appears in the output
format panel. `Transition…` opens the **Between the clips** window; the line
beside the button says how many joins already carry an effect, so you know
before you press it.

![The seam window](../images/usage-cross.png)

**It is a window because an effect cannot be judged from its settings.** What
`Dissolve, 1.4s, Sine in-out` does to your two particular recordings is not
something the words can tell you. This window composites the seconds either
side of the join exactly as the output will composite them, and plays them
with their sound. Like the cut editor, it is left with OK or Cancel.

**It follows the list while it is open.** Move a row, add one or take one out,
and the joins it offers change with it; a setting not yet confirmed stays with
the join it was made on. A join that is no longer in the list when OK is
pressed is not written onto whichever join now stands in its place. It
follows the cut editor the same way: a cut made there moves the clip's end
in this window as soon as it is made. Up to 0.8.33, unless the list was on
**Output settings**, it could show the old ends until the editor was left.

| Field | |
|---|---|
| **Which join** | Which join is being described. The two thumbnails are the clips either side of it; click them to choose among all the joins in the list |
| **Effect** | `None`, a fade through black or white, a dissolve, or a wipe or slide from any of the four sides |
| **Duration** | Up to thirty seconds, by the slider or typed |
| **Easing** | How fast it runs at each point of itself: twelve curves, each in In, Out, In-out or Out-in. `None` is a straight line |
| **Image over it** | A still drawn over the crossing — a title, a card. It fades up over the first quarter of the crossing, stands at full strength across the middle half, and fades down over the last quarter, so it is never cut on or off |
| **The sound** | What happens to the sound at this join. **The clip before, fading out** is how long the sound that is ending takes to leave; **the clip after, fading in** is how long the sound that is starting takes to come back. Tenths of a second, up to ten; 0 is no fade |
| **What it does** (the small picture) | How the two clips are put together halfway through. Which way a wipe travels, and whether a slide moves the picture behind it, are things the name only half says |
| **Apply to every join** | Puts the settings on screen on every join in the list. Twelve episodes want the same crossing twelve times |
| **Clear them all** | Takes every transition off |
| **Previewed length** | How much of the output the preview covers: three seconds either side of the effect, and the effect itself |
| **Transition length** | How long the effect really runs. Where there is less material either side of the join than it asked for, it is held to what there is |

#### The preview

Three seconds either side of the join, **composited the way the output will
composite them**. Drag the scrubber and the picture follows; `▶` (play) runs
it in real time with its sound. The bar under it is in three parts: the clip
before on the left, the clip after on the right, and the coloured stretch
between them is what the effect covers. With `None` chosen that stretch is a
single line, because a cut takes no time.

The frame is **the master clip's shape**, because that is the shape the joined
file is written in: a 4:3 clip joined onto a 16:9 master is shown inside the
16:9 frame, as the file will have it, even where neither clip at this join is
the master. Choose another master clip while the window is open and the preview
is composited again at the new one's shape. Up to 0.8.39 the preview took the
shape of the clip before the join.

The playback controls sit in the middle of the bottom row, the row with OK:

| Button | Key | |
|---|---|---|
| `\|◀` `▶\|` | Home / End | To the start / the end |
| `◀` `▶` | ← / → | Back / on one frame; hold to keep stepping |
| `▶` | Space | Play and stop |
| `⟲` | | Loop (below) |
| `♪` | M | Mute |

What you hear is what the output will carry. Where there is more than one sound
track, it is the one the joined file starts on, and a clip with no track in that
place is silent. The two clips are not mixed (see below).

`⟲` (loop) starts again from the top when it reaches the end. A crossing is a
second or two, and it gets watched over and over.

**The length of the file depends on which kind you pick**, and the line above
OK says which you are getting:

- A **fade** takes half its time from the clip before and half from the clip
  after, so the file is as long as it would have been without one.
- A **dissolve, wipe or slide** has both clips on screen at once for the whole
  of it, so the file comes out that many seconds shorter at each join.

**A transition is the one thing here that is not smart rendering.** It asks for
pictures that are in neither recording — a frame half of one and half of the
other — so every frame it covers is written afresh. Two seconds is two seconds
of encoding per join and nothing anywhere else, which is why it is offered at
the joins and nowhere else.

The sound is not mixed across a crossing. The clip before plays through it and
hands over to the clip after part way through, which keeps both of them in step
with their own pictures.

Where it hands over depends on the kind. Through a **dissolve, wipe or slide**
the clip before is heard for the whole stretch the two share, and the clip
after takes over as the effect ends. Through a **fade** it changes at the
colour — the middle of the effect. Either way, whatever is on screen has
brought its own sound with it.

**The captions change over where the pictures do.** Through a **dissolve,
wipe or slide**, a broadcast's captions and a 4K recording's subtitles are the
clip after's from the effect's first frame: the line it has up there comes up
at once, what it says during the effect comes at its own time, and the clip
before's line goes when the clip after's first one comes. Where the clip after
says nothing during the effect, the clip before's lines run on as they would.
Through a **fade** the two follow one another, as the pictures do. Up to 0.8.35
the clip after's lines waited for the effect to end, and one said and gone
during it was lost. A disc's subtitles, which only the master carries, do the
same where the master is the clip after; up to 0.8.36 they too waited for the
effect to end. The preview in this window shows no captions; play the
written file to see them.

If the change is abrupt, **The sound** takes it down into the join and brings it
back out.

**The two ends are asked for apart**, because a join is two questions: how the
programme that is ending should end, and how the one that is starting should
start. A programme that ends on its own theme wants a long way down and nothing
at all on the way up — three seconds out and none in, and that is what it does.
The fade at the cuts *inside* one recording is a single answer for the run and
lives in [preferences](#how-cuts-are-made); this one is per join.

Nothing to do with the transition above it. A join with no crossing over it can
carry a fade, and a dissolve can carry none: a crossing takes material off both
clips to happen in, and a fade is written over material that is staying, so it
changes no length.

**It needs sound this program is writing.** Copying carries the recording's own
frames through, and there is nothing in them to rewrite — set **Audio** on the
output screen to smart rendering (the default) or to a whole re-encode.

**The preview carries it.** Press `▶` and the sound goes down and comes
back on the same curve the file is written with — how many seconds is right
is not a thing anybody can settle by reading, which is the argument this whole
window is built on.

A broadcast recording's sound often stops a fraction of a second (half of one,
typically) before its pictures do. The fade out ends with the sound, there
being none left to fade; the gap is filled from the next clip, which is what a
join does there whether or not a fade was asked for.

### Writing the sound only

**Sound only, no pictures**, at the foot of the container list, turns the
output into an audio file. The ranges that were cut, the order the clips were joined in and the
fades at the seams are all in it exactly as they are in a video output. The
only difference is that there are no pictures.

**Nothing is read or written for them either.** This is a writer of its own
rather than a video run with the sound extracted afterwards: two recordings
of eleven minutes take under a second, where writing the video takes four.

The extension follows **what the sound is**: `.aac` for a broadcast's own,
`.ac3` for AC-3, `.eac3` for E-AC-3, `.mp2`, `.mp3` and `.dts` for those,
`.wav` for linear PCM (a disc's own, or **Audio codec** set to it), and
`.mka` for anything with no file of its own, such as TrueHD or FLAC. A 4K
broadcast's LATM-framed AAC has no file of its own either and is written as
plain AAC in an `.aac`, which re-encodes the whole track.

With **Write the list as one file**, it is the **master clip**'s sound that is
written -- a row whose sound is unlike it is made over into it -- so the
extension is the master's: a list whose first row carries a broadcast's AAC and
whose master carries AC-3 gives an `.ac3`. Up to 0.8.31 it followed the first
row, and that file was refused as unable to hold the sound. The name is still
the first row's.

The audio settings work as they always do. Left at smart rendering, only the
frames a boundary falls inside are rebuilt and the rest are the recording's
own; change the channels or the rate and the whole track is re-encoded, the
same as in a video run.

**One sound track.** A bilingual recording's second is left out, and a
recording in the join that has no sound at all is left out of the file, with a
line on the export screen saying so.

**A recorder's title leaves out what the video leaves out.** Where the recorder
stopped and started inside a clip, the time no picture is written for (see
[Discs](#discs-blu-ray-and-dvd)) is not in the sound either, so the file is as
long as the video would be. Up to 0.8.23 that time was written as silence,
18.9 seconds of it at one seam.

**It keeps time with the video.** Where a recording's pictures begin after its
sound, as when the camera came on partway through a recorded call, the sound
starts at the first picture, as it does in a video output. If that leaves out more
than two seconds, the export screen says so. Where the sound begins after the
pictures, silence is put in front of it. DTS, FLAC copied into a `.mka` and a few others can hold
no such silence; the export screen then says how late the sound starts. Choose
`Linear PCM` as the **Audio codec** for a `.wav`, which always keeps the time.

It belongs to the file output. Switch to the disc tab and the recordings are
written with their pictures, whatever the container list says; the choice is
still there when you switch back.

### Why some choices are greyed out

**Combinations that cannot legally be written are greyed out.** Choose 44.1 kHz
and `Linear PCM` goes grey; change the container to MP4 and it comes back.

They are greyed rather than removed from the list, because a list that has
quietly got shorter cannot tell you what is missing.

The decision does not come from a table in the window. It comes from the engine
that does the writing — so **what you can choose is what this build can actually
produce.** An export never fails at the last moment.

**The container list works the same way.** A container is greyed out when it
cannot hold the recordings in the list: a `.ts` or a `.m2ts` cannot carry VP8,
VP9 or AV1 pictures, and a `.mov` cannot carry those or lossless sound. `Same as
the input` is never greyed — each recording goes back into the kind of container
it came out of. A `.mkv` holds nearly everything SmartCut writes, so it is the
one to reach for when the container you wanted is grey. What it cannot hold is
mostly found in a QuickTime `.mov`: uncompressed pictures, QuickTime Animation,
and signed 8-bit or 64-bit floating point PCM. The `.mkv` is grey for those too,
and such a recording stays a `.mov`.

**Values larger than the material are greyed out too.** Channels, sample rate
and bit depth can all be written larger than the recording once you are
re-encoding. But being writable and carrying more information are different
things:

- 6 channels made from 2 is two channels' worth of sound spread over six
- 48 kHz made from 44.1 kHz is the same waveform drawn with more points
- 24 bits made from 16 is the same numbers with eight zero bits under them

The only thing that grows is the file. So those three rows offer the recording's
own value and below.

**For a list, "the recording's value" is the smallest one in it.** With a stereo
recording and a 5.1 recording in the same list, the ceiling is 2ch — offering
5.1 would mean the stereo one got spread out.

### Writing a BDAV disc

![The output settings screen, writing a disc](../images/usage-output-bdav.png)

A night's cuts can go out as files, or **as a disc**:

```
BDAV/
  info.bdav              which programmes are on it, and what the disc is called
  PLAYLIST/00001.rpls    one recording: from when to when, and its name
  CLIPINF/00001.clpi     that recording's own index
  STREAM/00001.m2ts      the picture and sound themselves
```

That folder is **exactly what a recorder writes to a BD-RE**, and an authoring
tool or ImgBurn will burn it as it stands.

Writing a disc adds these fields:

| Field | |
|---|---|
| **Disc title** | The name a recorder shows over the list of what is on the disc. Filled in with the series the recordings are episodes of — the programme name with the episode number, the episode's own title and the broadcast's marks taken off it. Where they are not all one series — several programmes, or two seasons of one — there is no such name, and the moment the disc is being made stands there instead: `2026-09-11 00:15`. Where the disc goes into a folder you chose (the output folder itself, or a subfolder you typed) and a disc with a name is already there, the field shows that disc's name instead, and a run adds to the disc under it. Where the disc there has no name — a recorder's disc nobody named — the field is left empty, and the disc stays without a name unless you type one. Typed over from any of these. The name is settled when a run starts: renaming a row, or typing a programme name, while the disc is being written does not change it (it used to give the disc the moment the run ended instead); a name typed into this field during the run is still the one written |
| **Programme name** | **Per clip**, not per list: what this recording is called in the disc's index. Filled in from what the recording says about itself, and typed over from there. Emptied, it goes back to what the recording said |
| **Channel** | Per clip. What the channel calls itself, and beside it the three digits a viewer knows it by — 0, or empty, where the recording does not say, which is what a terrestrial recording writes there. The name stays empty for a `.ts` that `ffmpeg` wrote: the `Service01` there is the tool's own placeholder, not a station |
| **Recorded** | Per clip. When the programme went out, as `2026-08-17 01:00:00`. Slashes, a missing seconds field and single digits are understood and put back in that shape; anything that cannot be read as a moment stops the run rather than being written as no moment at all |
| **About** | Per clip, and several lines of it: the sentence a listing carries and the cast and staff under it. This is what a recorder shows when the programme is selected in its list |
| **Image** | Whether to wrap the finished disc in a `.iso` (`None` / `UDF 2.50` / `UDF 2.60`). The folder is written either way, and the image goes beside it under the same name. The image holds the disc, `BDAV`, and nothing else that is in the folder. Where that `.iso` is the image a row of the list is read out of, the run is refused before anything is cut, since the new image would replace it |
| **Disc kind** | Under the image, and only there when one is being made. What the image says may be done to the disc it is burned onto. *Nothing writes to it again* is the default and is the truth about a BD-R, or a BD-RE you only play. *The recorder may go on editing it* is what a recorder writes on a BD-RE, and what it wants to see before it will add a recording to the disc or take one off — pick it if the disc is going back into the recorder. The image is then laid out as a recorder lays out a BD-RE, and is the size of the whole disc (25 or 50 GB); the part with nothing in it takes no room where the image is saved. Laid out that way, a single-layer disc holds 24.12 GB of files and a dual-layer one 48.34 GB, and that is what **Disc used** and **Transcode** weigh the list against (a single layer reads 22.5 GiB); an XL disc holds what a dual layer does. The kind set when the run starts is the one the run uses throughout, for **Transcode**, the check after the cutting and the image; changed during the run, it applies to the next one. An image turned on only during the run is still made, of the kind shown here when it is made; **Transcode** priced that run's disc without one |
| **Remove the folder once the image is written** | Under the image, and only there when one is being made: the same thirty gigabytes twice over is not what most runs want to be left with. The folder is still written and the image still made of it — this happens afterwards, and only where the image was written. `BDAV` goes, and the folder above it only where that leaves it empty, so a disc written into a folder of your own leaves the rest of it alone. Where a `.iso` of that name is already there and the subfolder holds no disc to add to, the run is refused before it starts, since the old image would be replaced by the new disc's: move it away or choose another subfolder to keep it, or delete it if it is no longer wanted |
| **Disc** | The disc this is going to be burned onto (25GB / DL 50GB / XL 100GB / XL 128GB). The gauge below is drawn against it |
| **Transcode** | Where the list does not fit the disc chosen above, the pictures are transcoded smaller until it does. **Where it fits, nothing is done to them.** The sound, the subtitles and the programme information are untouched; only the pictures give anything up. Turning it on adds a second row to the gauge -- "before" and "after" -- showing what the disc comes to afterwards and what share the pictures are written at. MPEG-2 recordings only; anything else takes its full room, the pictures re-encoded at its cuts included (up to 0.8.35 those few were written at the share, the only pictures of such a recording that came out worse). Where the list cannot be made to fit, the note under the gauge says what share the pictures would have had to come to, against the 35% that is as far as they go; where none of it is MPEG-2, it says only how much too much it is, and that what is not MPEG-2 cannot be transcoded. The run starts by saying what share the pictures are written at only where some of them can be. Up to 0.8.35 a list with no MPEG-2 in it was told it would not fit even at 35%, and the run said it was writing the pictures at 35% of their size. The pictures do not always go as small as they are asked to -- short ranges at a hard share can stay several points above it -- and where they do not, the [run log](#the-run-log) says so, with how many MB more than planned the pictures it rewrote came to (the disc as a whole may still fit); once the disc is written, the output screen says what the disc came to, against the disc chosen when the run started -- with an image of the *Nothing writes to it again* kind, what the image came to once it is made -- and, where that is over, by how much and why: the pictures would go no smaller; or the list was priced to fit as it was, so they were written as they were; or none of the recordings written is MPEG-2, so there was nothing to transcode; or, with **Transcode** off, that turning it on can write them smaller. An image whose files alone fit is said to be over by its own file system, which the estimate does not count. Up to 0.8.34 an image was weighed by its folder, so one over the disc was said to fit where its files did, and with **Transcode** on a list priced to fit was told to turn it on, as was a list with no MPEG-2 in it. What happens inside is in [Fitting a disc](../technical/transrate.md) |
| **Disc used** | What the list comes to against the disc, a band per recording. The white line is the edge of the disc and the faint one before it is the hundredth held back; anything past the line is drawn in red. The figures are an estimate made before anything is written, and on whole recordings it lands within about one per cent. What a cut keeps is priced from the bytes the recording holds over those stretches, read off its index, so a busy stretch counts as busy and a quiet one as quiet; a list of many very short ranges can still come out a little larger than drawn, since the pictures re-encoded at each range's ends are not in the estimate. They are counted in GiB, the way the file manager beside the window counts, which is why a single-layer disc reads 23.3 GiB here and "25GB" on the control above -- that one is the name on the box. Where the disc folder already holds a disc, the list is added to it: what is already written there is measured rather than estimated, drawn first as a grey hatched band, and the list is weighed against the room left, by **Transcode** too |
| **Disc folder** | Replaces "Output folder", and **cannot be left empty** — a disc is one place, and the recordings in a list can have come from four. SmartCut makes one more folder under it, named by "Subfolder", and writes `BDAV` in there |

**The programme information comes with the recording.** This is the point of
writing a disc rather than a folder. `00001.m2ts` is not a name anybody wants a
recording called, and the index beside it is where everything a person reads
lives: the programme's name, the channel it came off, the night it was recorded,
and what the broadcaster said it was about. All of it is filled in from what the
recording already knows.

- A recording read off a disc keeps everything its playlist said.
- A broadcast recording is read for its own programme information.
- A cut this program made earlier still carries all of it.

**And all of it can be typed over**, because a recording that has been through
tools that kept none of it has nowhere else to get it from, and a name nobody
can correct is a name that is wrong forever. What the fields show is what will
be written. Emptying one leaves the field on the disc blank — which is a thing a
real disc does: an authoring tool's disc names the programme and the date and
leaves the channel and the description empty. The one exception is the name,
which fills itself back in, since a nameless row in a recorder's list is the one
outcome nobody wants.

The count beside each text field is how much room the index has left for it, in
bytes of the ARIB code a playlist is written in rather than in characters: 255
for the name, 20 for the channel and 1200 for the description. It turns colour
where what has been typed no longer fits, because what does not fit is cut off
on the way onto the disc.

**The chapter points are the cuts.** One at the start of every kept range —
which is where the commercial breaks were — plus any marks put down in the cut
editor, and for a recording opened off a disc, the disc's own chapters in what
is kept. On a disc that is the list a viewer actually uses, which is why the
`.keyframe` sidecar is not offered here: the same list would be written twice,
and a player only looks at one of the two. The stretches a recorder's playlist
leaves out (see [Discs](#discs-blu-ray-and-dvd)) are cuts that put no chapter
down, and a chapter in the last half second of a recording is left off, since
skipping to it lands on the end.

**A recording the disc cannot describe is refused before the run starts.** A
disc's index has a coding type for MPEG-1 and -2, H.264, HEVC and VC-1
pictures and for the sound a broadcast or a disc carries; Opus, for one, is
not among them. The run does not start: it names the row and opens the output
settings on it. For sound, choose another **Audio codec**, or switch the track
off in the cut editor.

**A second run adds to the disc.** The numbering carries on from what is already
there, and nothing already on the disc is removed or rewritten, so a disc can be
filled over a week. The disc keeps its name unless you type another into
**Disc title**.

**SmartCut does not burn discs.** What it hands you is the image; the burner is
whatever you already use.

There is a great deal more of this in [Writing a disc](../technical/bdav.md).

---

## 4. Export

![The export finished](../images/usage-export.png)

`Start export` writes the list out from the top down. Each row carries its own
progress and result, and above them are the overall state, the elapsed time and
the time remaining. At the end it says `4 of 4 written`.
A row still being read when `Start export` is pressed, or one that could not be
read, is not written; it is named under the bar and again at the end.

**Anything the run has to say that is not its state gets a line of its own under
the bar** — the folder it was given a branch number for, a disc index or an image
that would not write, a folder taken away once the image held it. It stays up
after the run, and the next run puts it down as it starts.

**A disc index that cannot be written takes recordings back off the disc.** The
index is written once all the recordings are, one recording at a time; where one
of them cannot be indexed — the disk filled up, say — that recording and every
one after it are taken off the disc again (the ones before it stay). Their rows
then read `Taken off the disc: the disc index could not be written for it` and
count as failed in the summary. Up to 0.8.35 they kept saying `Done`, and the
summary counted them as written.

**Writing a `.ts` takes two passes.** After the video and the sound are written,
the finished file goes through once more so the broadcast's own programme
information can be put back. The state line says so while it does —
`Finishing "…": putting the broadcast's own tables back…` — and the bar runs across
both passes, so it never stands still. A clip written onto a disc is the same.

While it writes, that same button reads `Stop export`. Pressing it **finishes
writing the clip currently in progress**, then stops. It never leaves a
half-written file behind. While it writes, no project can be opened or started.

A recording is waited for before it is written when a cut you made in the editor
is still being worked out, when the editor has not finished reading it, or when
its file has changed since it was added and is being read again. The state line
says which, and `Stop export` ends the wait.

Closing the list window while it writes asks first. Quit then, and a file being
written is left unfinished and the rest are not written.

A clip whose output would be the file of another recording in the list is not
written, and its row says so. It happens when the output folder is another
recording's folder and the prefix is empty, say: written anyway, that recording
would be cut short before its own turn came.

A row that failed gives the reason in short; where it is cut off, hover over it
for the whole of it.

`Add to batch` puts the list in the queue instead of writing it now, with no
picker. **What goes into the queue is a copy of the list, written into a folder
of the queue's own** — never into the output folder — under the name of the
project you have open, or of the list's first row where there is none. The copy
belongs to the queue and goes when the job goes.

**Registering is also saving.** The project you have open is written as well,
the way `Ctrl+S` writes it; an untitled list has the copy instead, and the `*`
in the title bar comes off for it either way. The press also starts the
[batch tool](batch.md#an-overnight-queue-of-projects) if one is not already up,
and the job goes to the end of its queue.

**Stopping part way through a disc takes back what was written to it.** The pass
that builds the index reads every stream back, which is minutes of work nobody
wants after saying stop, so it does not run — and without an index, a written
stream is one no programme points at, skipped by the next run's numbering and
carried into any image made of the disc afterwards. Pressed once the index is
being written, `Stop export` leaves the disc finished in its folder, and the
image alone is not made.

### Checking what was written

With **Check each file against the recording once it is written** on in the
preferences (under Output settings), every file is decoded from end to end as soon as it is
written, and lined up against the ranges of the recording it was cut from, one
frame at a time. Six things are checked:

| Check | Passes when |
|---|---|
| Frame count | The file holds as many frames as the kept ranges do |
| Lossless copies | Every frame the plan copied is the recording's own, bit for bit |
| Re-encoded frames | Every re-encoded frame is recognisably the frame at that place in the recording (luma PSNR of 25 dB or more) |
| Decode errors | No more frames fail to decode than failed in the recording |
| Length | The pictures run as long as the recording's own pictures do in the kept ranges |
| Gaps | The file has no more time without a picture than the recording has there |

Each sound track is also measured against the pictures, over the ranges as
they are written: on a recorder's title, less the time at a seam that no cut
writes. Where the recording's own track has no sound for a while inside the
ranges, that much is allowed for, and where its sound runs on past the last
picture, the file's has to as well. One that runs more
than half a second long or short is mentioned — the row says
`(see the sound)` — and so is one laid out more than half a second past the last
picture, whatever its length; but neither fails the check: a broadcast track that
starts part way through a programme is common and not a fault.

The row says `Done / checked` when all is well; hover over it for the
figures. A file that fails is marked as an error on its row, with what did not
match. The file itself is left where it was written.

The check takes about as long as the writing did, since both the recording and
the file are decoded, which is why it is off unless asked for. `Stop export` during a
check ends it at once, and the row is left as written but not checked.

Where a file cannot be lined up frame for frame, what can be checked is:

| When | What is checked |
|---|---|
| The pictures were written smaller to fit a disc | The frame count and decode errors. A rewritten frame is never the original |
| Clips are joined with a transition between them | That the pictures decode, and the length of the sound. A transition's frames belong to neither recording |
| A joined clip was rewritten to the master clip's format | That the pictures decode, and the length of the sound |
| Only the sound is written | That the sound runs as long as the kept ranges |

In the two cases of a join, a decode error is reported but does not fail the
check: it cannot be told apart from the recording's own reception errors. Only
a file whose pictures do not decode at all fails.

**An AV1 recording cut into `.mp4` can end up re-encoded whole.** An MP4 file
describes its AV1 settings once, and where the re-encoded frames and the copied
ones would need two different descriptions, the file is written a second time
with all of its video re-encoded. The plan on the output screen does not show
this, so once the file is written the output screen says it, and so does the run
log. The check then holds the file to that second writing, so a file with no
copied frames is not failed for the copies the first plan promised.

### The run log

Every run is written down as a plain text file: the output settings, each
clip's kept ranges and where it went, what became of it, what the check found,
and what the engine said along the way. With the FFmpeg log turned on in the
preferences, FFmpeg's own lines go in too.

Once a run starts, `Open run log` appears under `Start export` and stays there
after the run; it opens that run's file. Earlier ones are in the folder `Open the run log folder` opens,
under **Logging** in the preferences, named for when the run started:
`run-20260930-202022.log`. The newest 100 are kept.

| System | Where the logs are |
|---|---|
| Linux | `~/.local/share/dev.smartcut.app/logs/runs/` |
| Windows | `%LOCALAPPDATA%\dev.smartcut.app\logs\runs\` |

Read one when a run did not do what you expected, and attach it to a bug
report. Jobs run by the batch tool leave one file each.

### The picture here is the frame that gets re-encoded

![The frames that get re-encoded](../images/usage-export-reencode.png)

The large picture is not a representative frame. It is **a frame that will be
re-encoded** — the only place in the output whose quality is this program's
doing.

`Re-encode 1 of 2` on the picture says which of those places it is, and the
**Re-encoded:** line under the picture says how many places and frames there are
in all.

For a clip whose cuts all landed on lossless points, you get an ordinary
representative frame instead, with `Nothing re-encoded — the whole clip is
copied losslessly` written underneath.

Not when **Transcode** is ticked: the seams cost nothing and every
frame is still written back smaller, so the line reads `The whole clip is
transcoded to fit the disc` instead. Only for MPEG-2 recordings — anything
else is copied at its own size, and says so.

Nor for a clip that is not the master's shape in a joined run. Every frame of
it is written afresh, so there are no seams to show: you get the representative
frame with `Written afresh at the master's shape`, and the line underneath says
what differs — the frame size, the rate, the codec, and the rest. A phone's
upright clip joined with one filmed sideways is such a clip too: the one that is
not turned as the master is comes out the way up you see it, between black
bars. **Which clips
this will happen to, and what about each of them differs, is on the output
settings screen before the run**: the count beside the master picker, and a
line under it for each row that does not match.

**A scan that is read differently is not one of those.** Whether a recording
is interlaced or progressive is not a field the stream states: it is
libavformat's reading of the pictures it probed, and a Japanese broadcast
carries progressive-coded frames inside a 1080i stream constantly. The same
programme two weeks running comes back one way and then the other — and a
single recording holds both kinds of picture anyway (two measured over a
minute each: 31% against 69%, and 72% against 28%). Every picture carries its
own, so they are copied together and the [run log](#the-run-log) says the difference was seen.

While the list is being written the picture follows along. When the run ends it
**stays on the last frame encoded** rather than going back to the top.

---

## Saving your work

![The SmartCut menu](../images/usage-menu.png)

The **SmartCut** button at the top right saves and opens projects (`Ctrl+S` /
`Ctrl+O`). A project holds the list itself: the paths, the cuts and marks you
put in, the track choices, and the output settings.

**New project** in the same menu (`Ctrl+N`) empties all of it.

The menu carries more than projects. **Batch tool…** opens the second window
that writes queued projects out one after another (see
[Working through a batch](batch.md#an-overnight-queue-of-projects)), and
**Preferences…**, **About SmartCut** and **Quit** are here too.

A `.scproj` file is a few hundred bytes to a few kilobytes, and it opens on another
machine.
See [Projects](projects.md).

Changes that have not been saved are written somewhere safe a few seconds after
they are made, so a crash does not take them with it: the next start offers them
back under **Recover work** ([Autosave and recovery](projects.md#autosave-and-recovery)).

## Preferences

![Preferences](../images/usage-prefs.png)

**Preferences…**, in the same menu. Nothing settled here goes into a project:
it is the program's own set of answers, and it is still in force the next time
you start it.

The seven groups are the list down the left. There is no OK: every change takes
effect as you make it.

### Windows

| Setting | What it does |
|---|---|
| **Language** | English, Japanese, or follow the system (the default), which is Japanese on a system set to Japanese and English on any other. A change takes effect in both windows at once |
| **Draw the frame number and clock over the picture in the cut editor** | The box at the foot of the cut editor's picture. The same answer as **Counter** in its **View** menu |
| **Show the selection, keyframe and blank or quiet stretch indicators over the picture in the cut editor** | The indicators in the top corners of the cut editor's picture. On out of the box. The same answer as **Indicators** in its **View** menu |
| **Show the audio level meter in the cut editor** | The meter to the left of the cut editor's picture. This is the only place it is switched on and off |
| **Show the waveform under the cut editor's timeline** | The waveform right under the scrubber. Off by default. While it is on, the sound is read along with the thumbnails to make it. The same setting as Waveform in the cut editor's View menu |
| **Show the subtitles in the cut editor from the start** | Opens a recording that carries subtitles with the first track already chosen. It can still be switched while cutting |

### Cut editor

![Preferences, the cut editor group](../images/usage-prefs-edit.png)

| Setting | What it does |
|---|---|
| **PageUp / PageDown** | What those keys do. Four answers — plain, `Shift`, `Ctrl`, `Shift+Ctrl` — each a number and a unit: **frames**, **seconds**, or **% of top scroll speed**. The first two are amounts, one per press. A percentage is a speed: a share of the fastest scroll here, which is sixty times the recording's own speed. 25 is fifteen times, so a second of holding covers fifteen seconds of the recording, whatever is open. Out of the box: 15 frames, 30 with `Shift`, 25% with `Ctrl` and 50% with both. A step of 0 is a key that does nothing |
| **When more than one is there, read** | Which file is picked up when a recording has more than one of a `.keyframe`, a `.trim.avs` and a `.cm.json` beside it |
| **Turn a detection into keyframes** | On out of the box. Off, a detection leaves the band and the sentence and nothing else, and ≡ → **Turn the detection into keyframes** places the marks. Where a mark file beside the recording was read, a detection is not marked whatever this says |
| **Also find the short inserts (a channel's own ident)** | Off out of the box. Some subscription channels drop two to nine seconds of their own animated ident into a programme, where the terrestrial broadcast had its commercials; a break that short is not looked for otherwise. What finds one is the sound — an insert is cut in, so the programme's audio stops for it. **A programme's own full-screen caption card takes the corner just as thoroughly**, and some programmes lay one over silence: measured over twenty episodes of one such programme, about a quarter of what came out was a caption card. Only the cut editor's **Detect commercials** asks this; the clip list's own pass does not |
| **Counts as blank after** | Shorter stretches are left out. The unit is pictures or seconds; 3 s out of the box, which reports the long gaps and not the two-to-four-picture black a broadcast junction is laid on. For those, say 2 and pick pictures |
| **The blank pass looks for** | Black and white, black alone, or white alone. **Black out of the box**, that being where a junction is laid; the button in the list, the line in the editor's menu and what a row says it found are all named after this answer — *Detect black*, *Black: 1 stretch*. White belongs as often to the programme — a title sequence cuts on a flash — so on some material it is dozens of stretches nobody asked about. A shade that was not looked for was not written down either, so changing this clears what the rows are showing, and detecting again reads the recording |
| **Counts as black below / Counts as white above / ...over this much of the picture** | What makes a picture a black one or a white one: how dark or how bright a pixel has to be, and how much of the frame has to be that. 4%, 99% and 98% out of the box. The two levels run from broadcast black at 0% to white at 100%, so 0% counts only a pixel that is black itself, and the same numbers mean the same thing on eight-bit and ten-bit material. Set **Levels are given as** to the luma value to type the two levels as eight-bit luma instead, black 16 and white 235: 4% is 24 and 99% is 232, black counting that value and below and white that value and up. A ten-bit recording takes the same numbers and is compared at four times them. A channel that fades through a very dark grey rather than to black is caught by raising the first to 9 or 11; a recording with a station logo, burnt-in text or a clock standing in a corner wants the third down around 95. Raising the third finds fewer black pictures but not always fewer stretches: credits on black lower it for as long as a card is up, which cuts a long stretch in two there, and if both halves are long enough the count goes up. Judge a setting by what the stretches it finds are, not by how many there are. Up to 0.8.5 the levels were a share of 0..255, so anything at 6% or under was below broadcast black (16) and found nothing; a level set then is carried over onto the new scale. The outermost 2% of each edge is left out of the judgement whatever these say — broadcast pictures carry a line or two of rubbish down the edges. Changing any of them leaves every saved detection unable to answer, so the rows drop their results and a fresh detection reads the recording again |
| **A blank stretch ends on** | The picture after it (out of the box) or its own last picture. Cut at a stretch's two marks and the first answer takes the black out exactly; other tools call the last black picture the end of the stretch, so a reading held up against one is a frame out every time — pick the other answer to match. The band under the timeline follows it too. Silences are unaffected: the sound comes back on a sample, and there is no picture between the two answers. Marks already down do not move |
| **Turn a blank detection into keyframes** | On out of the box. Off, the band under the timeline is all that is left. Where a mark file beside the recording was read, what the window opens holding is not marked whatever this says. Either way, `≡` → **Turn the blank stretches into keyframes** puts the marks down afterwards |
| **Counts as silence after** | The same for the sound, and the same 3 s. A pause in dialogue runs 0.1 to 0.4 s and a junction's silence about a second, so anything much shorter comes back as dozens of stretches |
| **Silence is quieter than** | -50 dB out of the box, measured sample by sample. Lower finds only what is truly silent. A stretch begins and ends on the sample the sound stopped or came back on, rather than on the frame that sample is in |
| **Turn a silence detection into keyframes** | As for the blank pass, and on out of the box. Its line in the `≡` menu is **Turn the silent stretches into keyframes** |
| **Let the save shortcut write over a file without asking** | `Ctrl+H`, `Ctrl+Shift+H` and `Ctrl+Alt+H` then write over a file of the same name in silence |

### Output settings

**Filename prefix** and **Put the row's number in the list behind the prefix**
(with its digits) are what the fields of the same name on the output screen start
as; the number is on by default. Changing one here puts it into the settings in
force as well. A project that is opened brings its own and wins.

**Keep the data broadcast (.ts only)** carries the pages behind the d button
into the cut. Only a `.ts` that keeps the broadcast's own tables can hold one, so
a disc and an `.mp4` never get it whatever this says. **On** to begin with: a cut
is meant to be the recording, shorter. Clear it for the runs where size matters
more than the pages — a carousel is between a hundredth and a fifth of the file
depending on the station. Unlike the three above it is only here: it is a
standing answer, not something a project carries.

**Write chapters into MP4 and MKV** gives an `.mp4`, `.m4v`, `.mov`, `.mkv`
or `.webm` a chapter list: one chapter where each kept range begins, and one on
every keyframe that survives the cut — an input's own chapters among them, since
they arrive as keyframes. The same points a disc's playlist gets (see
[Writing a BDAV disc](#writing-a-bdav-disc)). Joined files get one where each
clip begins as well. **On** to begin with. A cut that keeps one range and
has no marks in it gets no chapter list at all, since a single chapter covering
the whole file tells a player nothing. A disc gets its chapters whatever this
says, and a `.ts` has nowhere to put them. Only here, like the box above.

**Check each file against the recording once it is written** reads every file
back once it is written and lines it up against its recording, frame by frame.
Off by default. It too is only here, and neither a project nor a preset keeps
it: whether to check is not a question that changes from one list to the next.
See [Checking what was written](#checking-what-was-written).

**Notify the desktop when an export finishes** puts up a desktop notification
when the list's export ends, and when the batch tool's whole queue does. Nothing
is sent while the SmartCut window is the one in front, or for a queue that was
stopped. On by default.

**Carry the output settings over to the next start** remembers them and puts
them back at the next start and on **New project**: the folder, the file name
prefix, the container, what is done to the audio, and which of file output and
BDAV output you were on. A project that is opened brings its own settings and
wins.

Three things are never carried: the disc title, the name of the folder made
under the output folder, and the master clip. All are read off whatever is in the
list, and carrying any of them to another recording would mean answering for a recording this
session has not seen.

**Back to the defaults** puts the output settings back where they started.

### How cuts are made

| Setting | What it does |
|---|---|
| **Tidy the start of each range (steadier joins)** | Re-encodes up to the first two seconds of a range that begins on an open GOP. The join is steadier; that much less of the output is copied losslessly. The same thing as the CLI's `--clean-joins` |
| **Build a proxy before cutting** | Re-encodes the whole recording and cuts against the lighter copy. Costs minutes and gigabytes per hour, and only pays where decoding one picture is itself slow. The width is a setting of its own |
| **Fade the sound at each seam** | Takes the level down into a join and brings it back out over that many seconds; 0 is no fade, which is the default. The same thing as the CLI's `--audio-fade` |

A fade turns the step in the sound into a pause. What it costs is the programme:
that many seconds either side of every join are quieter than they were recorded.
**It needs sound this program is writing.** Smart rendering and a whole re-encode
both write it; a track set to be copied is copied, and the [run log](#the-run-log) says so. Sound
carried through whole because re-encoding it would lose what makes it lossless —
TrueHD, DTS-HD MA — is not faded either.

The beginning and the end of the output are left alone. A fade is for a place
where two pieces meet, and the start and end of a file are not such places.

### Scratch files

![The scratch files tab](../images/usage-prefs-data.png)

Where the seek indexes, proxies and detections — commercials, blank and
silence — go. The default is the cache directory the platform gives this
program; **Browse…** changes it. A folder that cannot be written to is refused
on the spot and the old one stays in force.

Only what is written after the change goes to the new folder. What is already
cached stays where it is.

How many files and how many bytes there are shows by kind, and **Delete all**
removes them. Nothing there is worth keeping: it is what another pass would
build again, never a cut or a project. Only files SmartCut named itself are
removed, so a folder of your own chosen as the cache keeps everything else in it.

Apart from what a project has saved, the black/white and silence findings are
kept in this cache and nowhere else, so once it is emptied the clip list offers
those two detections again on rows where they had been greyed as done.

### Logging

**FFmpeg log** lets FFmpeg's own messages through to standard error and into
the [run log](#the-run-log). Silent by default: almost none of them are faults,
and this program says what it needs to say in its own words. Turn it on to quote
them in a bug report. It is the same setting as the `SMARTCUT_FFMPEG_LOG`
environment variable.

**Open the run log folder** shows the folder the run logs are kept in.

The proxy and the FFmpeg log can also be set from the environment (see
[Building](../technical/building.md)). The environment is the value each of
them starts at; a preference settled here beats it.

### Updates

**Check for a new version at startup** looks up the latest release on GitHub a
few seconds after the start. When there is a newer one, the **SmartCut** button
at the top right gets a blue dot and its menu offers the update. Nothing is
downloaded until you ask for it. **Check now** asks there and then.

The Windows installer and portable versions, the Linux tar.gz and the AppImage
update themselves this way. The deb is updated by APT and the Flatpak by
`flatpak update`.

## About

![About](../images/usage-about.png)

**About SmartCut** gives the versions: the program and the cutting engine, the
FFmpeg libraries actually loaded and their licence, and the platform. The text can be
selected and copied, so you can quote it straight into a bug report.

---

## Keyboard reference

### List window

| | |
|---|---|
| `Ctrl+A` | Select all |
| `Ctrl+D` | Detect commercials in the selection |
| `Ctrl+B` | Detect blank stretches in the selection |
| `Ctrl+Q` | Detect silent stretches in the selection |
| `Ctrl+N` | New project |
| `Ctrl+S` / `Ctrl+Shift+S` | Save project / save as |
| `Ctrl+O` | Open project |
| `Enter` / double-click | Open the cut editor |
| `F2` | Rename the clip |
| `Delete` / `Backspace` | Remove from the list |
| `Ctrl+Z` | Put back what was removed from the list |
| `↑` `↓` (`Shift` to extend) | Move the selection |
| `Ctrl+↑` `Ctrl+↓` | Move the selected rows up / down (in the batch tool, the selected jobs) |
| `Ctrl+I` | Media info for the selected clip |

### Cut editor

| | |
|---|---|
| `Space` | Play / stop |
| `M` | Silence the sound, or bring it back (playback carries on) |
| `←` `→` | One frame (hold to repeat) |
| `Shift+←` `Shift+→` | One second |
| `PageUp` `PageDown` | By the amount set in the preferences, or a scroll while held where that amount is a speed (`Shift`, `Ctrl` and `Shift+Ctrl` carry their own) |
| `↑` `↓` | Previous / next scene change |
| `Shift+↑` `Shift+↓` | Previous / next lossless point |
| `Alt+↑` `Alt+↓` | Previous / next end of a blank stretch |
| `Alt+Shift+↑` `Alt+Shift+↓` | Previous / next end of a silent stretch |
| `Ctrl+←` `Ctrl+→` | Previous / next keyframe |
| `Home` / `End` | To the first / last frame |
| `J` / `Ctrl+J` | Type a frame number or a time to go to |
| `I` or `[` / `O` or `]` | Start / end the selection here |
| `K` | Mark this frame as a keyframe |
| `P` | Use this frame as the output file's thumbnail |
| `Shift+P` | Save this frame as an image |
| `Insert` | Put a keyframe on this frame, or take away the one on it |
| `Del` | Cut the selection — or, with the keyboard in the column of marks, remove the marks chosen there |
| `Ctrl+Del` | Cut the inside of the selection, keeping the two marked frames |
| `S` / `Shift+S` | Next / previous scene change |
| `Ctrl+Z` | Undo |
| `Ctrl+Y` / `Ctrl+Shift+Z` | Redo |
| `Ctrl+D` | Detect commercials |
| `Ctrl+B` | Detect blank stretches |
| `Ctrl+Q` | Detect silent stretches |
| `Z` | Open the magnifier, or close it |
| `Ctrl+L` | Read a keyframe list from a file |
| `Ctrl+Shift+L` | Read a Trim line from a file |
| `Ctrl+Alt+O` | Read a saved detection from a file |
| `Ctrl+H` | Write the keyframe list beside the recording |
| `Ctrl+Shift+H` | Write the Trim line beside the recording |
| `Ctrl+Alt+H` | Write the detection beside the recording |
| `Shift+Enter` | Keep what was done here and close (the same as OK) |
| `Esc` | Throw away what was done here and close (the same as Cancel). Both ask first where anything was done |

---

## When something goes wrong

| What you see | What to do |
|---|---|
| **Dropping a file does nothing** | Check the extension is one of `.ts` `.m2ts` `.mts` `.m2t` `.mp4` `.mkv` `.webm` `.mov` `.m4v` `.vob` `.mpg` `.mpeg` `.m2p`. Dropping a folder brings in the supported files inside it |
| **"`Not connected to \\nas\rec`"** | Open that share in your file manager first. SmartCut does not mount anything itself |
| **Captions are missing from the output** | A broadcast's captions can only be kept when writing a `.ts`, a `.m2ts` or a BDAV disc. Check the container in the output settings |
| **The editor's picture is coarse or slow to appear** | It is still being read. Once the reading finishes the preview is frame-accurate, and once the thumbnails are built the filmstrip fills completely ([Usable from the moment it opens](#usable-from-the-moment-it-opens)). The index is built once only |
| **I want zero re-encoding** | Select the range and press `Snap to lossless`. If that still does not reach zero, this material cannot put the cut points on key frames |
| **A run failed, or what it wrote looks wrong** | Press `Open run log` on the output screen and read what that run said. Attach the file to a bug report ([The run log](#the-run-log)) |
| **An unsupported codec or layout** | See [known limitations](../technical/validation.md#known-limitations) |

---

To do the same things from a terminal, see [Using the command line](cli.md).
How the GUI itself is built is in the [design notes](../technical/design.md).
