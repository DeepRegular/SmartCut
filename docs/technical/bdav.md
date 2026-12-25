# Writing a disc

[← Documentation](../README.md) ・ [← SmartCut](../../README.md) ・ [日本語](bdav.ja.md)

**The other direction from [reading a disc](disc.md).** A night's cuts can
leave here as a folder of `cut_*.ts`, or as a disc: a `BDAV` directory a
recorder or a player opens as a list of programmes, each with the name it went
out under, the channel it came off, the night it was recorded, what the
broadcaster said it was about, and a chapter point at every place a commercial
break was taken out.

```
BDAV/
  info.bdav              which playlists there are, and what the disc is called
  PLAYLIST/00001.rpls    one recording: which clip, from when to when, and its name
  CLIPINF/00001.clpi     that clip's own index: what it carries, and every entry point in it
  STREAM/00001.m2ts      the transport stream itself
```

Where a night's recordings will not fit one disc, the pictures can be written
back smaller until they do. That is [Fitting a disc](transrate.md) rather than
this page, and nothing on this page changes for it: the pictures simply arrive
smaller.

What comes out is a folder, not an image. Burning it, or wrapping it in a UDF
image, is what ImgBurn and `genisoimage` are for, and a disc that has to be
built before it can be looked at is a disc nobody checks before they burn it.

## The stream is written by the cut

Nothing here writes video. Asked for a `.m2ts`, libavformat writes Blu-ray's
own framing — the same 188 byte packets with four bytes of arrival time in
front of each — and the recording's own tables go back into it exactly as they
go into a `.ts` ([`si.rs`](../../rust/crates/core/src/si.rs), and
[Broadcast TS](broadcast-ts.md)). So a recording written onto a
disc is the same smart-rendered cut as one written into a file: over 99% of it
copied byte for byte, with the same handful of re-encoded frames at each seam.

Four things are different, and each of them is a thing a *disc* needs.

### The PIDs are Blu-ray's

A cut into a `.ts` puts every stream back on the PID it arrived on. The tools
downstream of a broadcast recording look for the sound and the captions where
the broadcast put them, and a fresh numbering makes the output look like
something else entirely.

A `.m2ts` cannot do that. Its programme map is on PID 0x0100 whatever else is
on it, and a Japanese broadcast puts its pictures there often enough for the
two to meet — at which point the muxer stops the cut outright:

```
[mpegts] PID 256 cannot be both elementary and PMT PID
```

So the streams of a `.m2ts` are numbered the way a Blu-ray numbers them:

| | |
|---|---|
| 0x1001 | the clock |
| 0x1011 | the pictures |
| 0x1100 | the sound |
| 0x1110 | the captions a broadcast sends |
| 0x1200 | the subtitles a disc draws |
| 0x001F | what the stream says about itself |

The recording's own tables still describe each of them — the map that goes
into the file is the broadcast's, with each stream named by where it went
rather than by where it came from — so a Japanese player still finds AAC
declared as AAC, and the captions declared as a data stream with the
component tag they arrived with.

**The two kinds of subtitle do not share a run.** 0x1200 upwards is the range
Blu-ray keeps for the graphics it draws itself, and that is what goes there: a
presentation graphics stream, declared as one. A broadcast's own captions are
not that — they are a data stream in a private format — and putting them in
the graphics range, which is what this did before, had them announced as
something nothing can read them as. A recorder's own disc puts its captions at
0x1110, inside the range the sound is numbered from, and this now does the
same.

**A stream is asked about by which one it is, not by the number it arrived
on.** `Pids` was a map from the recording's own PID to the one the stream was
written on, which answers perfectly for a recording that has PIDs and answers
nothing for one that has not. A Matroska file has none — libavformat leaves
every stream's id at nought — so the pictures and the sound both asked about
stream 0, both were handed 0x1011, and the muxer refused two streams on one
PID with `Invalid argument` and no more. **Every disc and every `.m2ts`
written out of a `.mkv` failed that way**, while a `.ts` out of the same file
was fine, because a `.ts` keeps what the recording had and a recording with
nothing has nothing to keep. It is numbered by position now, which is what the
table above was always describing; a disc written from a recording that does
have PIDs comes out byte for byte as it did before.

**The clock gets a PID of its own.** libavformat writes the clock reference
into the adaptation field of the pictures, which is where a broadcast carries
it; every reference disc here — a recorder's own and an authoring tool's alike
— gives it 0x1001, and each disc's clip index says so. So the reference comes
out of the picture it was riding in and goes into a packet of its own, arriving
at the same moment; the six bytes it vacates become stuffing, so the adaptation
field is the length it was and the payload behind it has not moved a byte. It
costs one packet per reference, which is a third of a percent of a disc.

### The tables go out at the rate a disc's do

libavformat repeats the list of programmes and the map every tenth of a
second, which is the ceiling rather than the target — and asking for the
ceiling is how it gets missed. The muxer writes the pair when the next *frame*
falls due after the interval, and the arrival times below stretch the wait
further. Measured on two discs written that way, the pair came every 100
milliseconds on average and as much as 147 apart. The recorder's own disc runs
at 36 and never reaches 100; the authoring tool's at 80 and never reaches 81.

Asked for every fiftieth of a second — which on a broadcast recording means
"every frame" — the same material came out at 33 on average and 79 at most. It
costs the pair twice over per frame, which is 0.4% of a disc.

That is not a guarantee of 100 milliseconds. The pair is written between
pictures, never inside one, so a large picture still holds the next pair back
for as long as the picture takes to send. On recordings of two other stations
the longest gaps were 115 and 117 milliseconds, with roughly one gap in thirty
over 100; a third station's longest was 80.

The list of programmes is also written again rather than left alone, because
it has an entry the muxer will not write: **programme nought**, which is not a
service but the PID the stream describes itself on. Both reference discs name
0x001F there. The same pass makes the list and the map agree on which service
this is, which the muxer does not guarantee.

### The arrival times are written again, at a rate

Every packet of a Blu-ray carries the moment it arrived, in the 27 MHz the
clock counts in, and a player uses those to feed its decoder at the rate the
recording was made at.

libavformat writes that field, and asked for a stream whose rate it was not
told it writes **nonsense** in it — a counter that steps *backwards* by
194,189,274 ticks every packet:

```
228516354, 34327080, 913879629, 719690355, 525501081, …
```

Told a mux rate it writes a clean one, at the cost of padding the stream with
null packets up to that rate, which on a 12 Mbit/s recording is half the disc
spent on nothing.

So [`bdav::stamp`](../../rust/crates/core/src/bdav.rs) writes them again, over
the stream where it lies: nothing is written beside it, so a disc run needs no
room for a second copy of the recording, and a killed run leaves no
`<clip>.m2ts.ats` behind (up to 0.8.44 the stream was written out again under
that name and renamed over the old one). A stamp that fails part way leaves a
stream with no clip index, which is taken off the disc as any recording that
cannot be indexed is. **A
recording is delivered at a constant rate**, and where there was nothing to
deliver the recorder wrote nothing and the times jump. That is exactly the
shape a real disc's arrival times have: on both reference discs every step is
either the rate's own step — 1571 ticks on one, 1593 on the other — or a
jump, and never anything between. Both discs declare a `TS_recording_rate`
that is that step read back as a rate; 27 MHz over 1571 ticks, times a packet,
is 3,231,064 bytes a second, which is the number on the first of them.

**A recorder need not declare the step it used.** The BD-REs a recorder wrote
in 2026, measured here later, step every 2031 ticks and declare 3,525,000
bytes a second -- which is the step 1440, a rate two fifths faster than
anything on the disc actually arrives at. Nothing on them arrives faster than
the declared rate allows, and that is the only thing the field can be read as
promising: a ceiling. The two discs above declare theirs exactly at the step
because the tool that wrote them chose to. Working backwards from
`TS_recording_rate` to the step is right on those two and wrong on a
recorder's own.

The clock references say when the packets carrying them arrive, and they are
what the schedule is pinned to. Working backwards from the end, a packet
arrives one step before the packet after it, and a packet carrying a clock
reference arrives at the moment its clock says — unless the burst that
follows it will not fit at the rate, in which case it has to begin earlier and
the reference moves earlier with it. The gaps then fall where the stream had
nothing to send.

**Where in a run the gaps fall is a choice, and the recording does not say.**
All that is known is the clock references; between two of them there is room
the packets in between do not need. Packing each of them as late as it will go
puts all of that room in one lump at the front of the run, which measured on a
recording written that way is a stream that runs for 22 milliseconds and then
stops for 18. A real disc stops far more often and for far less. So the room
is dealt out through the run instead, in stretches of about half a millisecond
— with every gap still a whole number of steps and no packet arriving sooner
than one.

**Half a millisecond, because four was still four times the lumpiest disc.**
Four was the first answer, and it was measured against the *stops*: it puts
this material's own stop every 4.4 milliseconds, which sits between the
authoring tool's 1.3 and the recorder's 0.52 near enough. What it did not
match is how long the stream runs between them, which is the same fact from
the other side and the one a player's buffer meets — a median run of 24
packets and a longest of 3,234, against 19 and 19 on the authoring tool's disc
and 5 and 85 on the recorder's. At half a millisecond the same recording runs
a median of 3 packets and stops every 0.49, both of them between the two
discs.

**A moved reference is rewritten.** A clock reference *is* the arrival time of
the byte carrying it; a packet delivered at a different moment from the one
its reference claims would have a player's clock stepping about by the
difference every time one arrived. So the value goes back into the stream as
the schedule's own, and the two agree by construction.

What that costs is that the data sits in the decoder's buffer for as long as
the reference moved, so the rate is chosen to keep the move small: the
slowest rate that moves no reference by more than a fifth of a second, found
by searching between 25.8 and 48 Mbit/s, and the fastest where no rate does.
A stream that even 48 Mbit/s would have to move by more than a second is
refused. Until 0.8.3 it was written: a cut that averages above 48 Mbit/s, a
UHD Blu-ray's say, had its first reference dragged tens of minutes ahead of
its picture, and past zero it wrapped round to the far end of the clock.

**A fifth of a second, because a tenth does not reach the rate a disc is
written at.** At a tenth, six recordings off one broadcast came out between 32
and 35 Mbit/s — no reference disc's rate, and a different one on each
recording, since each is searched for on its own. Solving two of those same
streams again at 25.8 Mbit/s costs 0.079 and 0.070 seconds of further
movement, all of it inside a fifth; and at a fifth every one of them settles
on 25.8 Mbit/s, which is one rate for the whole disc and the same
3,231,064 the reference disc carries. The lead it is paid for with is 0.66
seconds, against the 1.12 the reference disc asks of the same buffer.

Interpolating between the clock references instead — which is what this did
before, and looks reasonable — puts the *muxer's* bursts into the arrival
times: libavformat writes a clock reference every twenty to thirty
milliseconds and whatever the picture needed in between, so a 258 kB frame
came out claiming to arrive at 137 Mbit/s. Measured on a 24 minute recording,
**59% of the packets arrived faster than the rate the index declared**, which
is the one mistake in this file that matters. On the same recording written
the way above, none of them do and the decoder's lead sits between 0.42 and
0.66 seconds from one end to the other.

### A `.m2ts` written on its own

A `.m2ts` cut to a file of its own, outside a disc's folder, has the same four
bytes in front of every packet and got the same backward counter from
libavformat. Through 0.8.40 it kept it: cut from a broadcast with two ranges,
776,511 of 779,470 packets arrived before the one in front of them, by up to
14.4 seconds.

[`m2ts::restamp`](../../rust/crates/core/src/m2ts.rs) writes them again once the
file is complete, after the tables have gone in. It does less than
`bdav::stamp`, because there is no clip index here declaring a rate for the
times to keep to:

- A packet carrying a clock reference arrives at that reference.
- The packets between two references are spread evenly over the time between
  them, where the two are no more than a quarter of a second apart. Further
  apart than that, the pictures have dropped out or one is being held, and what
  lies between is the last picture and then seconds of sound. There each PES
  packet begins to arrive 0.3 seconds before it is due and is through within a
  tenth of a second, sooner or longer only where it is too large for that.
- The packets before the first reference and after the last carry on at the
  rate of the nearest pair. With one reference, they all arrive with it. Where
  that rate would bring something behind the last reference in after it is due,
  what lies there is timed by when it is due, as above.
- Every 188-byte packet, the clock references included, is left as it was, and
  so are the two copy-permission bits above the time.

This is the interpolation the previous section turned down for a disc, and it
has the same bursts in it. That matters where an index promises a rate and a
player holds the stream to it; a file on its own makes no such promise.

A stream with no clock reference, or whose references step backwards, has
nothing to stamp from. It is left as written with a note, rather than failing a
cut that is otherwise complete. So is a file the pass could not read or write
through: the cut or the sound is already written, its 188-byte packets are not
touched, and an I/O error here is a note, not a failure that removes the
output.

Which `.m2ts` is a disc's clip is decided by the run, not by its path. A disc
made with `--bdav`, or by the window's disc export, tells the cut so, and
`bdav::stamp` writes those clips' times afterwards; this pass leaves them
alone, and `--bdav` output is byte-identical to 0.8.40. Any other `.m2ts` is
restamped wherever it was named, a `-o …/BDAV/STREAM/00001.m2ts` typed by hand
included: nothing else stamps that file or lists it in a disc's index.

### The stream is padded to where a recorder stops

A Blu-ray reads and writes a stream 32 source packets — 6144 bytes — at a
time, and every stream file on every reference disc is a whole number of them,
each one ending in the null packets that made it so. What libavformat leaves
is whatever its last flush came to: of six streams measured, none were a whole
number and the shortfall ran from 1920 to 3456 bytes.

**A recorder stops further out than that.** All eight recordings on a
recorder's own disc are a whole number of 196,608 bytes — 32 aligned units, or
two of the 64 kB error-correction blocks a Blu-ray is written in — and not one
of them is merely a multiple of 6144. It is the other half of laying out the
image: an extent that is a whole number of those blocks can begin on one, and
a file whose *length* is not leaves every extent after the first straddling a
block boundary however carefully the image is laid out. So the tail is padded
to 1024 source packets, with null packets arriving at the rate everything else
did. At worst that is 1023 of them — 196 kB on a recording of four gigabytes.

The image is rounded out the same way, to a whole 64 kB cluster: every
reference image comes to one exactly.

### The index is read back off the file

Every number in `CLIPINF` and `PLAYLIST` is read off the stream that was
written rather than carried forward from the recording it was cut from. A cut
is not its source: it is shorter, its timestamps start elsewhere, and where
its pictures sit in the file is the muxer's business. So the pass opens the
finished `.m2ts` and asks it — which is the same walk over every packet that
the editor makes when a recording is opened, and costs about a second a
gigabyte.

## What a clip index says

`00001.clpi` is five sections behind a header of addresses. Three carry
something:

| | |
|---|---|
| **ClipInfo** | that this is a transport stream of a recording, the rate it is written at — read off the schedule that wrote it, so the index and the stream cannot disagree — how many source packets it holds, and which network, transport stream and service it came off |
| **SequenceInfo** | which PID carries the clock, the packet its first reference is in, and the first and last moment a picture is shown |
| **ProgramInfo** | which PID the map is on, and what each stream is: the coding, and a shape and rate for pictures, a channel arrangement and rate and language for sound, a language for [the subtitles a disc draws](disc.md#the-subtitles-a-disc-draws) |
| ClipMark | empty: on a disc of recordings the chapter points belong to the playlist |
| MakersPrivateData | empty by definition |

The coding of each stream is taken from the map the file itself carries rather
than from the codec libavformat named, so the index and the map cannot
disagree — which is the failure that would have a player hand AAC frames to a
decoder that was told they were private data.

**And the map is made to say what the index says.** libavformat's `.m2ts` mode
declares some streams as private data (`0x06`) in the map it writes: MPEG-1
pictures, ADTS AAC, and MPEG audio outside a broadcast's own tables. The clip
index gave them their real codings all along, so every disc cut from an `.mp4` or
`.mkv` with AAC said `0x0F` in its index and `0x06` in its stream. `bdav::stamp`
now reads the first packet of each stream the map calls private data and names
it there as the index does: `0x01` for MPEG-1 pictures, `0x0F` for ADTS AAC,
`0x04` for MPEG audio, `0x11` for LATM. Captions and data broadcasts stay `0x06`,
which is what they are. Only the map's packets change, one byte per stream and
the checksum; the number of packets, their arrival times and the EP map are as
they were.

**A stream the index has no coding for is refused before the run.** There are
five codings for pictures and a handful for sound; a transport stream holds
more than that, Opus among them, so a cut onto a disc used to go ahead and be
refused by the index once it had been written — and in the window, with every
recording of the run after it. The command line now asks before the cut and
before a slot on the disc is taken (`disc_can_hold`; with `--master N`, of the
recording the output is shaped like), and the window asks of every row before
anything starts (`disc_cannot_hold`). Each track is asked about as it will be
written (`carry::on_a_disc_as`): the codec `--audio-codec` names, linear PCM as
Blu-ray's, a DVD's LPCM copied as Blu-ray's, and a track switched off not at
all.

**The language of a sound track goes in only where there is one.** A broadcast
does not say, and a track whose language is unknown was going out as three
zero bytes — a language field filled in with nothing, in an entry a byte
longer than any reference disc writes. Every one of them stops after the
channel arrangement and the rate and pads to an even length; so does this,
where there is nothing to say. A cut off a disc does know the language, since
it is in the index it came from, and there the field goes in.

**The channel arrangement is the clip's and not its opening's.** A cut that begins a
moment before its programme did opens on the sound of the programme before it, and the
probe that describes a track reads those first frames: a stereo programme was going onto
a disc whose index said mono. Smart rendering now writes that opening in the track's own
shape, so the clip does not disagree with itself; and the index is measured rather than
taken from the opening either way, four places through the stream, because a copy
rewrites nothing — [the opening is not the
recording](audio.md#the-opening-is-not-the-recording).

**The scan is the sequence's and not its first picture's.** The field order
libavformat reports for MPEG-2 is its first picture's, and a broadcast sending
film with repeated fields codes that picture as a whole frame. A 1080i programme
that opens on film, or a cut that does (on a commercial, say), went into the
index as 1080p at 29.97, which is not a format a recorder writes. An MPEG-2
stream whose sequence header calls the sequence interlaced is now indexed as
1080i or 480i, and the registration the cut writes onto the pictures in the
stream's own map says the same, so the two cannot disagree (`bdav::read_clip`).

**Which network the recording came off** sits in the same block as the
transport stream and the service. It was written as 4 — satellite — until a
recorder's own discs were read: the authoring tool's two are both of a
satellite broadcast, where 4 is the answer, and copying it wrote "satellite"
onto every terrestrial recording this ever put on a disc. The recorder's discs
carry the network they came off, and so does this.

A recording that came off no network has nothing to put in the block, and it is
left clear: the flags off and the three ids at zero. That is what a cut out of
an `.mp4` or an `.mkv` is, though the muxer that writes it names a network, a
transport stream and a service of its own: network 0xFF01, the first id kept
for private use, and 1 and 1. Up to 0.8.30 those were read back off the cut and written
into the clip index as the recording's, on every disc made from such a file.
They are now left out (`clpi` in [`bdav.rs`](../../rust/crates/core/src/bdav.rs)).
The tool's name goes into the same block either way.

A `.ts` the muxer wrote -- a broadcast copied with `ffmpeg -c copy`, or an
`.mp4` cut into a transport stream -- carries the same three in its own tables,
and a cut of it keeps them as the recording's. The disc's stream has no way to
state network 0xFF01 (its table names Japan's networks only), so read back off
the cut the network is nought and the stream and the service are still 1 and 1.
Up to 0.8.31 that went into the clip index as a recording's ids; it is now left
out as well. A real service that happens to sit on stream 1 is still named.
The service name such a muxer writes, `Service01`, is not taken for the channel
either ([a file another tool multiplexed](broadcast-ts.md#a-file-another-tool-multiplexed-does-not-name-its-channel-in-arib)):
the playlist's channel goes out empty, as it does for a recording that names none.

### The entry point map

This is what makes a disc seekable. Without it a player has to read forward
looking for a picture it can decode, which on a two hour recording is the
difference between a chapter skip landing at once and landing eventually.

Each entry point is written twice over, coarsely and finely, because
thirty-two bits per entry is not enough for both a time and a position:

```
coarse:  18 bits  which fine entry this is about
         14 bits  the time, above bit 19
         32 bits  the source packet
fine:     1 bit   an angle change point, which a recording has none of
          3 bits  how far past the entry its picture ends
         11 bits  the time, bits 9 to 20
         17 bits  the source packet, low bits
```

A player reconstructs one by taking the coarse entry's high bits and the fine
entry's low bits, so a coarse entry is written afresh whenever the high bits
change — every twelve seconds of time or every 131,072 packets of position,
whichever comes first. On a half-hour recording that is about 3,100 fine
entries and 200 coarse ones.

**Twelve seconds and not six.** The coarse time is fourteen bits above bit 19,
and a player puts the two halves back together with the lowest of those
fourteen *dropped* — the fine entry's eleven bits cover bit 19 as well. So a
coarse entry is only worth writing when bit 20 changes. Writing one when bit
19 did, as this used to, wrote twice as many as a disc needs: 369 against the
reference disc's 186 over the same length. Nothing read them wrongly; the map
was a kilobyte fatter than it had to be.

**Where the picture ends.** The three bits between the angle-change flag and
the time say how far past an entry the picture it names ends, which is what a
player reads to fetch one picture and no more — how a fast forward is done.
Both reference discs fill it in on every entry; this used to write zero, which
says the picture is shorter than the field can express. What the units are is
not written down anywhere this project can reach, so they were measured — and
the steps turn out **not to be even**. The first three are 682 source packets
apart, which is close enough to 128 kB of stream that an even 128 kB reads
right all the way to the third; above that they stretch, to four and a half of
that step, to seven, to ten. Measured against the whole of one disc: each of
its 1019 entries was read back out of the stream — from the entry to the first
packet of the picture after it, which is where the picture it names ends — and
every one of the 1019 falls in the bucket the disc's own field names. An even
128 kB carried upwards, which is what this wrote before 0.5.13, puts 75 of
them a bucket too high, all of them pictures over 393 kB, which on an
interlaced broadcast is an ordinary size for one. The two largest steps are
the only ones no disc here exercises; they are
[`sorshi/bdav`](https://github.com/sorshi/bdav)'s, which arrived at the same
table from the other direction, against a different tool's output.

**A picture coded as two fields can be two packets of the stream.** A
recorder's 1080i H.264 puts both fields of a picture in one PES packet, but
the cut of it that goes onto a disc here is written through libavformat, which
gives each field a packet of its own, half a frame apart. Taken as the next
picture, the second field made every entry on such a disc say its picture
ended where its first field did, and a fast forward fetched half of it. A PES that
follows an entry by less than three quarters of a frame is now counted as the
rest of the entry's picture (`read_clip`), since the next picture in decoding
order is never shown sooner than a whole frame after a key one. Measured on a
recorder title cut onto a disc: 231 of 231 entries end where the picture does,
against 157 before. Every other disc this writes is byte for byte what it was.

**The times here are not the playlist's tick.** An entry point map carries
`PTS_EP_start`, which is the picture's own presentation time stamp —
thirty-three bits at 90 kHz, the number the stream itself carries — and it is
the one place in a disc's index that counts in that clock rather than in the
playlist's half of it. Written in the playlist's 45 kHz, as this did before
0.5.4, every entry sat at half the time it belonged to: a player seeking into
one of these discs landed twice as far in as it was asked, and this program
reading its own disc back planned a cut against times half the truth, which on
a short recording put a boundary between two pictures and left the segment with
none. `tests/bdav_index.py` had checked the entries against the same mistake
and so agreed with it; it reads the stamp as the stamp now, and follows every
one of them into the stream to check that the packet it names begins a picture
at the time it claims.

The positions come from the byte offset the packet scan recorded for each
access point, divided by 192.

## What the playlist says

`00001.rpls` is one PlayItem — one clip, from its first picture to its last —
with everything a recorder knows about the recording in front of it and its
chapter points behind it.

**What a recorder writes down, and where.** The description a playlist opens
with is a fixed 1502 bytes on both of the discs this was written against, and
the four things in it are at the same offsets on both:

```text
 50  when it was recorded    7 bytes, binary coded decimal, century first
 57  how long it ran         3 bytes, binary coded decimal, hours first
 64  the channel's number    2 bytes  -- the three digits a viewer knows
 67  the channel's name      1 + 20   -- ARIB text
 88  the programme's name    1 + 255  -- ARIB text
344  what it was about       2 + …    -- ARIB text, lines and all
```

The fields fit each other exactly: 68 + 20 is 88, and 89 + 255 is 344, which
is how the layout can be read off two discs rather than guessed at.

**How long it ran is the slot and not the cut.** One reference disc says half
an hour against twenty-four minute recordings, the other a quarter of an hour
against twelve and a half minute ones — and thirty minutes against the two
half-hour programmes at the end of it. That is the listing's own length, which
is the field a broadcast's event carries beside the moment it began, in the
same three bytes of binary coded decimal; a disc that wrote one and not the
other would be throwing half a descriptor away. Nothing types it: it comes
from the recording, or from the playlist of the disc the recording came off. The
description is the only one counted in two bytes, because it runs to hundreds
of them — the recorder's disc read here carries between 471 and 596 bytes of
it per recording, and there is room to 1546 for more.

A recorder fills all four in. The authoring tool's disc writes the name and
the date and leaves the channel and the description empty, which is what it
knows: it was handed a file, not a broadcast.

**The name is ARIB text.** Not UTF-8: a recorder writes the eight-unit code of
ARIB STD-B24, and a name written there as UTF-8 is a name a recorder draws as
mojibake. [`arib.rs`](../../rust/crates/core/src/arib.rs) reads that code for
the disc reader and now writes it as well — which is a smaller thing than
reading it, because a writer only has to be read correctly. Two graphic sets
are enough for a name, the alphanumerics and the kanji set that holds the kana
too, and both are already invoked when the text begins; so the whole of the
state is a locking shift between them, and no escape sequence appears in the
output at all. The half width of the alphanumerics and the normal width of the
kanji go in as a recorder writes them, because that is what makes a name read
on a television the way it read on air.

A 4K recording names itself in UTF-8, boxed markers and all, as the Unicode
glyphs (`🈑` and the like). One the eight-unit code has a cell for goes into that
cell; up to 0.8.10 the listing markers of row 90 were written as 〓 when they
arrived as glyphs rather than as the bracketed word. The ones that came into
Unicode for the 4K and 8K services — `🆞` and its neighbours — have no cell at
all, and are spelled in brackets, `[4K]`, the way a listing spells the markers
the code does have.

**Six characters the code has cells for were written as 〓.** `〜` `‖` `—` `¢`
`£` `¬` are JIS X 0208's own forms of six cells. The EUC-JP table a UTF-8 world
has maps those cells to the Windows code page's twins instead — `～` `∥` `―`
`￠` `￡` `￢` — and has no entry for the JIS forms, so up to 0.8.25 a name typed
with the wave dash some input methods give went onto the disc with a geta mark
in its place. Each goes into its cell now (`arib::widen`), in the disc's name,
the programme's and the channel's alike, and in a `.ts`'s tables where
SmartCut writes a name of its own. Read back they come out as the twins, which
is what every name read off a broadcast decodes to already, so a disc appended
to keeps its name byte for byte. A name without any of the six is written
exactly as before. What only JIS X 0212 or a vendor's extension has — an
accented letter, `∑` — has no cell in this code and is still 〓.

The field is a length byte and 255 bytes at most, which a Japanese title
reaches at about 85 characters. What does not fit is cut at a character, never
inside one: half a JIS pair is a different character rather than a shorter
name.

Which is a thing somebody typing a name should be able to see coming, so the
screen counts the room left in each of the three text fields as they are typed
-- in bytes of this code, since that is what the field is measured in, and not
in characters. The channel's twenty are the tightest of them: a name like
`NHK総合・東京` is seventeen.

**The chapter points are the cuts.** One at the start of every kept range,
which is where the commercial breaks were, plus whatever marks were put down
in the editor. That is the one thing on a recorder's disc a viewer uses every
time.

Not where a recorder's own playlist stepped over something (see
[what the playlist plays](disc.md#what-the-playlist-plays-and-what-it-steps-over)):
nobody cut there. And not in the last half second of the recording, the rule a
file's chapter list is held to (`cut::chapter_points`), now applied where the
playlist is written (`rpls`) so that every caller's marks are held to it. A
recorder's playlist ending on an item of a picture or two put a chapter 0.07
seconds before the end of the disc's recording, where the same cut written to
a file had none.

A mark opens with what kind of mark it is and then the maker who wrote it,
which is the pair a playlist of several clips has to be read past to reach the
play item. Both are copied whole out of the authoring tool's disc. A recorder
writes 4 on each of its chapter points and one 1 where the viewer stopped
watching, each under its own maker number, and for a day this wrote 4 with a
maker of nought to match it -- until a disc written that way came back from a
real recorder listed and unplayable. See
[what a recorder accepts from a stranger](#what-a-recorder-accepts-from-a-stranger).

## The lead a disc gives a decoder

A stream cannot show its first picture the moment its clock starts: the
buffer that picture comes out of has to be filled first, and the lead is how
long the stream waits. Both reference discs wait 0.44 and 0.46 seconds. Left
to itself, the mpegts muxer waits for the reorder delay and nothing more,
which on one recording was 0.05 seconds — not time enough to fill anything.

The muxer adds its `max_delay` to every presentation time and takes it off
again for the clock reference it writes, so that setting *is* the lead and
nothing else. It is set to 0.4 seconds, which comes out at 0.48. Only on a
disc's own stream: a `.ts` cut is meant to be the recording it came from, and
this would be a shift the recording does not have.

## Where all of that comes from

This is the reason the feature exists. A stream says nothing about what
programme is in it; the disc's index is where that lives, and it has to be
*filled in* from somewhere. Three somewheres, in this order:

| | |
|---|---|
| **What was typed** | the output settings screen offers the disc's name once and, per clip, all four of the things a playlist says about a recording: the programme's name, the channel and its number, the moment it went out and what it was about. A field nobody can correct is a field that is wrong forever, and a recording that has been through tools that kept none of this has nowhere else to get it from. Each field shows what will be written, whichever of the three answers below it came from; emptied, it is written empty -- which is what the authoring tool's disc does with the channel and the description -- except the name, which fills itself back in |
| **The disc it came off** | a recording read off a BDAV disc arrives with everything its playlist said: the name, the moment it was recorded, the channel and its number, and what the broadcaster said the programme was — [`disc::Entry`](../../rust/crates/core/src/disc.rs) carries all of it |
| **The broadcast itself** | [`si::programme`](../../rust/crates/core/src/si.rs) reads the recording's own tables: the short event descriptor for the name and the sentence under it, the extended event descriptors for the cast and the staff, the event's start time for the moment, and the service description for the channel |

Each field is taken on its own rather than as a set, so a disc that named the
programme and not the channel still takes the channel from the stream.

**The disc's own name is counted, like every other name.** A length byte in
`info.bdav` at offset 64 and then that many bytes of ARIB — the same shape the
playlist gives the programme's name. Written without the byte, as this did
before, a recorder reads the first byte of the text as the length, and the
first byte of a name that begins in kanji is a shift — so a disc called
`星降る夜の郵便局` goes out as eighteen bytes behind a shift of 0x0F, is read as
fifteen bytes of name, and comes up in a list as `星降る夜の郵便`.

The reader had the same byte off in the other direction: a recorder writes the
name straight in kanji, so the length in front of it was decoded as the first
half of a character and every pair after it split across two. The same name
read back as `〓厩澆詭襪陵絞惷`, and so did every real disc's.

Both halves are fixed, and the two discs below are what say so: the length
byte is exactly the number of bytes that follow it on each.

**The disc's own name is not one of the fields.** Nothing carries it: a
recording knows what programme it is, and a disc of six of them is a thing
nobody has named yet. It used to be filled in with the channel the first
recording came off, which is right for an evening scraped off one channel and
wrong for the disc most people make -- six weeks of one series, labelled in a
recorder's list with the name of a transponder. So it is now read out of the
programmes instead: [`series::of`](../../rust/crates/core/src/series.rs) takes
the episode number, the episode's own title and the broadcast's marks off one
name, and `series::shared` answers where a run of them all say the same thing --
`星降る夜の郵便局`, out of six recordings that each called themselves that and
then said which episode they were -- and answers with nothing where they do
not. Several programmes have no shared name to find, and neither do two
seasons of one, because the season is part of the name; the screen then falls
back on the moment the disc is being made, `2026-09-11 00:15`, which is a true
thing to say about a disc when there is nothing else true to say. Cutting a
mixture back to the letters its titles happen to share was tried first and
taken out again: a disc of six programmes labelled with a name most of them do
not have reads, in a recorder's list, exactly like a disc of six episodes of
that one. Either way it is a filled-in field like the others, and typing over
it is what settles it.

What counts as a mark is a matter of where it stands. A `【…】` goes wherever it
is found -- it holds a block's name or an episode's -- except one of three
characters or more written between two letters, which is the title's own:
`雨の日は【青い傘】で出かける` keeps its brackets. Where what follows it begins an
episode -- a number, `第`, `最終…`, `前編` -- it is a mark after all, and
`硝子の塔【最終回】第12話` is still `硝子の塔`. So is one with the episode inside
it: `硝子の塔【第1話】決戦` loses its brackets as it always did, since keeping
them would leave half a bracket once the episode is cut off. And a `▼` left
hanging at the end once the episode after it is gone is taken off with it. Up to
0.8.35 the first lost its bracketed words and the second stayed on the disc's
name.

**A disc that already has a name keeps it.** The series names a new disc only.
A run that adds to a disc with no title given, `--disc-title` on the command
line or typed on the settings screen, writes the name `info.bdav` already
holds, whether a recorder or an earlier run put it there (`bdav::kept_title`).
Up to 0.8.24 every run named the disc again after what it added, so a name
given once was gone at the next run that did not repeat it. A disc whose
`info.bdav` holds no name at all — a recorder's disc nobody named — keeps that
too: up to 0.8.29 it was named after the first recording added to it. The
series names only a folder with no `info.bdav` yet. The settings screen asks
only where the disc goes into a folder you chose, the output folder itself or
a subfolder named by hand; the subfolder the screen fills in follows the
disc's name, so what is in it is a disc of that name or a new one.

The third source has two shapes to read, because this program writes one of
them. A broadcast recording carries an event information table and a service
description on their own PIDs; a cut this program has already made carries a
partial transport stream's single table instead, with the same facts in it —
and a cut of a cut should not lose what it was carrying.

**The description is assembled the way a recorder assembles it.** The short
event descriptor holds one sentence; the extended event descriptors hold a
list of named items — the cast, the staff, the episode's own summary — spread
over as many descriptors as they need, with an item continued into the next
one carrying an empty name. What goes onto the disc is the sentence, and then
`【item】text` a line at a time, which is what the recorder's own disc has in
that field.

### The channel's number

**The three digits a viewer knows the channel by**, and on satellite they are
the service's own identifier: a service numbered 161 is channel 161, and every
BS and CS service is numbered in that range.

A terrestrial service is not. Its identifier is 1024 and up, and the three
digits are built from two things — the button on the remote control, and which
of that station's services this is. The button is in the network information
table and nowhere else, in the transport stream information descriptor (0xCD);
the service is the bottom three bits of the identifier. 011 is the first
service behind button 1, 012 the second. A terrestrial recording used to write
0 here, which is the field saying it does not know; the table is now read, and
the number comes out.

Read off a recorder's own disc, which is what settled the arithmetic: a
service numbered 0x1820 behind button 1, written into the playlist as 11 —
and the same descriptor lists 0x1820 through 0x1823, which are 011 to 014.
Checked back against three broadcasts from a region where the buttons are not
the obvious ones: NHK総合 comes out 031 there and not 011, because the local
commercial station holds button 1, and the recorder's own disc of that station
says 011.

**The button travels with the cut.** The same descriptor goes into the table a
partial transport stream carries, which is where a recorder's own disc has it,
so a cut of a cut still knows what channel it came off. The name goes in
either way.

## What is copied rather than understood

Two places still carry fields whose meaning is not written down anywhere this
program can reach: the six bytes in front of the date in a playlist, and four
in `info.bdav`.

**Both discs have the same values in all of them** — a Japanese recorder's,
written in 2010, and an authoring tool's, written in 2026 — so what is written
here is those values, and it is marked as such in the code. Copying a constant
that two unrelated tools agree on and a player has demonstrably accepted is
worth more than writing a zero into a field whose name is unknown. Everything
else — the addresses, the lengths, the times, the counts, the PIDs, the names,
the description — is this program's own and is written from what the stream
actually contains.

The same principle put the offsets in the reader: they are the ones read off
discs real tools wrote, rather than a specification this project does not
have. Two discs are what turned the middle of a playlist from a run of
unknown bytes into the table above: the fields the authoring tool left empty
are the ones the recorder fills in.

## Adding to a disc

A run writes onto the disc rather than over it. The numbering continues past
the highest number the disc uses anywhere — a stream in `STREAM`, a clip index
in `CLIPINF`, a playlist in `PLAYLIST`, the recorder's own virtual playlists
(`.vpls`, its edits) among them — the table in `info.bdav` is written from
every playlist in `PLAYLIST` rather than only from the ones just made, and
nothing this writes ever removes a recording somebody else put there. An
evening's second batch belongs beside the first, which is how a recorder
behaves and what makes a disc worth filling over a week.

Each number is taken by creating its stream, empty, before it is handed out.
Read and not reserved, as it was until 0.8.3, two runs into one folder at
once — two command lines, or one beside the window's export — were given the
same number and wrote over each other's recording.

The disc's own name is the one exception: it is one name for the disc, so a
name given for the run, on the screen or with `--disc-title`, replaces it.
Given none, the disc keeps the one it has.

What a run adds it also takes back when it does not finish. A slot is reserved
before the cut that fills it, and the index is written once at the end over
what the run finished; stop the run and that pass does not happen, so what is
left is a stream no playlist names, one the next run's numbering walks past.
An image made of the disc meanwhile leaves out a stream that has no clip index
yet, and says so: it is another run's reserved or unfinished recording, and up to
0.8.44 the image carried it. Those streams -- and the
stream of a recording whose cut failed while the rest of the list went on --
are removed at the end of the run. Only the numbers the run itself was given
are ever named, so nothing another run put on the disc is touched. The same
goes for the index: a recording that cannot be indexed — the disk filled
while its arrival times were rewritten, say — is taken off the disc with those
after it, and the ones before it are still put in the table. Where that is
the run's first recording, so that the run adds nothing, `info.bdav` is left
as it was. Up to 0.8.34 it was written again all the same, in this program's
own form, so a failed run onto a recorder's disc still replaced the
recorder's table, and a failed run into a new folder left a table naming the
disc after the recording that failed, a name the next run then kept. The
command line also takes away the folders it made for the disc, as long as
they are empty and no other run's recording is in `STREAM`, so a run into a
new folder that fails at the index leaves nothing behind; up to 0.8.34 it
left `BDAV` with its three folders empty, an `info.bdav` that listed
nothing, and the parent folders the run had made
([`--bdav`](../user-guide/cli.md#writing-a-disc-bdav)).
The window marks the rows of the recordings taken off as failed. The error
names only the first, so it asks the folder which of the run's numbers still
have both a stream and a clip index (`bdav_indexed` in
[`lib.rs`](../../gui/src-tauri/src/lib.rs)); up to 0.8.35 those rows said they
were done and the summary counted them as written.

## The image

A folder is what a recorder writes to a disc and what an authoring tool will
burn, but it is not what most people hand to a burner. So the disc can be
wrapped in an image as it is finished: `disc/` becomes `disc.iso`, and the
folder stays -- the image is made *of* it, and deleting somebody's disc
because they asked for an image of it is not this program's decision to make
on its own.

Asked for by the run, though, it is: the checkbox under the image setting, or
`--iso-only` on the command line, takes the folder away once the image holds
all of it. Always in that order -- the folder is written, the image is made of
it, and only then does the folder go, so an image that failed leaves the disc
exactly where it is. What goes is `BDAV`, and the folder above it only where
that leaves it empty (`bdav::remove_disc`): a disc written straight into a
folder of somebody's own is one thing in it, and the rest is not ours to take.

Nor is it ours to put on the disc. The image holds `BDAV` and nothing beside it,
which is what a recorder's disc holds at its root: a disc written into a folder
that also holds the recording it came from used to carry that recording into the
image as well -- gigabytes, and on an image for a recorder to go on editing,
enough to outgrow the disc. What is imaged and what `--iso-only` takes away are
now the same thing.

**An image already at that name is replaced only when it is of the same disc**
(`udfw::not_this_disc`): every stream and clip index it holds has to be in the
folder still, the indexes byte for byte, so an image made again of a disc that has
grown passes and an image of some other disc does not. One that cannot be read is
refused as unreadable rather than as another disc's. The command line asks this
before the cut, and `--analyze` does too (`udfw::refused`, the rule the image
writer itself goes by): asked only once the image was due, a run had cut the whole
recording and written it onto the disc before it was refused. The image is written
as `<disc>.iso.part` and renamed into place, and the run writing it **holds a lock
on the `.part`** until then: two runs into one disc may both ask for the image,
and the second used to take the first's `.part` away while the first renamed the
second's half-written file into place — and, with `--iso-only`, removed the folder
on the strength of it. A `.part` somebody holds is now refused; one left by a
killed run holds no lock and is cleared.

**A run that is to take its folder away is checked once more before anything is
cut** (`bdav::image_in_the_way`). With `--iso-only`, or *Remove the folder once
the image is written* in the window, a disc lives on only in its image; and the
next run under the same name -- a series written week by week, which is what the
window names its folder after -- starts a disc afresh at 00001 and names its image
as the last one was. `not_this_disc` refuses an image of another disc, but only
once the cut and the index are written, and an image of the same list again it
replaced without a word. So where `<disc>.iso` is there and the folder holds no
numbered stream, clip index or playlist, the run is refused. Nothing is renamed
around it: whether that image is still wanted is for its owner to say, by moving
it or deleting it. A folder that holds a disc is added to as before, and its image
made again. Where that image is the one the recording is read out of, the run is
refused as that, by the check before this one: told to move or delete the image,
the user would have been told to move or delete the source. The window makes the
same check before the cut too (`imageIsRead` in
[`app.js`](../../gui/src/app.js)), image-only or not. Before, a run that was not
image-only found out only once the disc was written, and one that was was told to
move or delete its own source. It goes by name, so a row reached under
another spelling -- a share by its mount, a link -- is still caught by file only
after the cut.

The image is a **UDF** filesystem, at revision 2.50 or 2.60 as the output
settings screen asks. [`udfw.rs`](../../rust/crates/core/src/udfw.rs) writes
it, and there is no specification in this project to write it from: every
offset, every constant and every field was read off the two images the disc
work was done against, and what comes out is read back by
[`udf.rs`](../../rust/crates/core/src/udf.rs), which is the reader those two
images are already opened with.

```text
  0..15   nothing: the system area an ISO9660 volume would use
 16..18   BEA01, NSR03, TEA01 -- "there is a UDF volume in here"
 32..47   the volume descriptors: primary, implementation use, partition,
          logical volume, unallocated space, terminating
 64..65   the logical volume integrity descriptor, and a terminator
    256   the first anchor, which is the one descriptor at a fixed place
    288   the partition, and inside it the metadata partition and the files
   then   the second anchor, a reserve copy of the volume descriptors, and a
          third anchor in the last sector
```

**The file entries live in a metadata partition**, which is what UDF 2.50
added and what both reference images use: a partition whose blocks are the
contents of an ordinary file on the partition beside it, so that the
directory tree is in one place on the disc and the file data stays where the
burner laid it down. It is also what decides how an entry names its data. A
short allocation descriptor means "the partition this descriptor is recorded
on", so a directory -- whose contents are in the metadata partition too --
uses short ones, and a file uses long ones and names the partition its bytes
are actually on.

Three details are worth writing down, because getting any of them wrong
produces an image this program reads and everything else refuses -- or one
that reads until the day a cluster of it goes bad:

* **Every descriptor records the block it is written at.** A reader that
  finds one claiming to be somewhere else is right to stop, and other readers
  do. The reader here never looked, which is exactly why the first images it
  happily opened were rejected by everything else.
* **A file identifier carries the number of the file it names**, in the six
  bytes a long allocation descriptor keeps for the implementation, and the
  file's own entry has to agree. Both reference images do this. The check in
  `udfw.rs` is that the identifier this writes for a directory called `BDAV`
  comes out **byte for byte identical** to the one on the reference image,
  checksum and cyclic redundancy check included.
* **The metadata partition's second copy is described from beside itself.**
  The copy goes at the end of the partition, and the entry that describes it
  used to be written at block 1, beside the original's at block 0 -- so one
  unreadable 64 KB cluster took the directory tree and the spare copy of it
  together, which is the single thing the spare exists to survive. It now
  goes a cluster in front of the copy it describes. Every reference image
  does the same, a recorder's and a burner's alike; `run_udf_tests.sh` is
  what noticed that ours did not.

* **There are three places an anchor may be**, and a reader may look in any of
  them: block 256, the last block, and 256 back from the last. A burner writes
  the first two, which is what this wrote. A recorder writes all three, and
  puts the middle one in the block immediately in front of the reserve
  descriptors — which is what fixes the size of the image, since the middle
  anchor and the last are 256 apart by definition. Its own disc is 11,826,176
  blocks to a reserve sequence at 11,825,920; this now lays out the same way,
  and the third anchor costs one block.

A file longer than 1,073,676,288 bytes is written as several extents, because
that is what a 30 bit length field with a 2 KB block comes to, **rounded down
to a whole 64 kB cluster**. A gigabyte less one block is 524,287 blocks, which
is what a burner writes and what this wrote — and which is odd, so a four
gigabyte recording came out as five extents of which only the first began on a
cluster and the four after it each straddled one. A recorder's own image uses
524,256 blocks, which is 16,383 clusters exactly, and every extent on all
eight of its recordings begins and ends on one. The other half of that is the
stream file's own length, which is padded to the same 64 kB above.

**A file so large that its extents no longer fit in one block is refused**,
rather than written as though it were whole: an extent is a gigabyte and a
long allocation descriptor is sixteen bytes, so a block holds the description
of about 114 GB, and the padding step used to `resize` a file entry past that
back down to a block and finish the image without a word. An image that says
it is done and is not is the worst answer available here.

**What the image says may be done to the disc** is one number in the partition
descriptor, and it is a statement about the medium rather than about the
files. Read-only is what every image written from a folder says — this one and
everybody else's — and it is the truth about a disc nothing is going to write
to again, so it is the default. A recorder writes *overwritable* on a BD-RE,
and that is what it wants to see before it will add a recording to a disc or
take one off; a disc burned from a read-only image plays on the recorder and
cannot be edited on it. So the choice is offered, in the output settings and
as `--iso-access`, and only the person burning it knows which disc it is going
on. The write-protect flags on the domain identifier go with it: set on a
read-only image, as both reference images set them, and clear on an
overwritable one, as a recorder's own BD-RE has them; until 0.8.1 they were set
on both, and an overwritable image said one thing in its partition and the
other in its domain.

**An overwritable image is laid out as a recorder lays out a BD-RE**, because
the number alone is not enough to write to. Until 0.8.4 it was the read-only
image with the number changed, and it said the disc had no room: a partition
exactly as long as what was in it, no record of which blocks were free, and a
metadata partition with no room for another file entry. Measured on four BD-REs
a recorder wrote, which agree in everything but the counts, it now has:

| | read-only | overwritable |
|---|---|---|
| Image | as long as its contents | the whole disc: 11,826,176 sectors, or twice that where a single layer will not hold it |
| Partition | what is in use | from 288 to 288 short of the end |
| Space bitmap | none | at partition block 4128, one bit a block, set where free; each file used in 32-block units |
| Metadata partition | as large as its entries | 4096 blocks, with a bitmap file of its own |
| Metadata mirror | behind the files | its file entry at partition block 11,809,504 on a single-layer disc, the mirror itself 32 blocks on |
| Files | from the end of the metadata | from partition block 32768 |
| Integrity sequence | 2 blocks | 32 blocks |
| Free space in the integrity descriptor | 0 | what the two bitmaps leave free |

The last two anchors and the reserve descriptors go where the disc's end is,
so the image is the disc's size; what nothing is written to is left as a hole,
which takes no room on Linux and macOS and is asked for on Windows (the file is
marked sparse). The layout was read back against the recorder's with the same
script that measured the recorder's, and agrees block for block in every place
listed above.

Laid out that way, a single-layer disc holds 11,776,736 blocks of files --
24,118,755,328 bytes -- and a dual-layer one 48,338,763,776, each file taking
whole 32-block (64 KB) units. A list past the single layer's room comes out at
the dual layer's size, 23,652,352 sectors or 48.4 GB, which a burner will not put
on a 25 GB disc; that used to happen without a word, and the run now says what
the disc comes to, how many megabytes that is past the 24.12 GB one layer holds,
and the size it became. The megabytes are there because a disc a few clusters over
read as "24.12 GB, more than the 24.12 GB", which looked like a mistake.
The estimate made before writing weighs the list against the same room
([Fitting a disc](transrate.md)).

**A file a UDF volume cannot name is named rather than dropped.** The names
written here are plain ASCII of 200 characters or fewer, which is what a disc
of recordings has — the files on one are `00001.m2ts` and `info.bdav` — but
`BDAV` is a folder anybody can put a file in. Anything else is left out of
the image, and now said so, with up to four of the names printed the way the
folder spells them. A dot-file is left out silently, being nobody's recording.
Files left out for another reason are named in a note of their own: a stream
with no clip index yet, a `.part` another run has not finished writing (or a
`.ats` that a version up to 0.8.44 left), the `<clip>.m2ts.si` a cut puts its
broadcast tables back under, a link to a folder, or something that is not a
file at all. Their names would do on a disc, and told
it was their names, somebody with a stamp pass's leftover in the folder went
looking for a name to change.
**A folder that held such a file is not taken away** after the image is made
(`--iso-only`, or **Remove the folder once the image is written** in the output settings): the file
would otherwise be in neither.

## What was checked

**Against two real discs.** The first is one a Japanese authoring tool wrote
from broadcast recordings in 2026: three programmes, 1.2 GB each, `info.bdav`
at 356 bytes and each `.clpi` at about 5 kB. Every structure here was laid
beside its bytes — the addresses, the section lengths, the 22 byte sequence,
the 26 byte program info, the 90 coarse and 1019 fine entry points of an eight
and a half minute recording, the 46 byte chapter marks, the ARIB text of the
name and of the disc's own title — and the arrival times were measured off its
stream, which is where the 1571 tick step and the `TS_recording_rate` of
3,231,064 come from.

The second is a Japanese recorder's own, written in 2010: six half-hour
recordings off one satellite channel, 3.6 GB each, with a 14 kB `.clpi` apiece
and six chapter marks per playlist. It is what settled the middle of the
playlist. Where the authoring tool wrote zeros it writes the channel's number
and name and several hundred bytes of what the programme was about, and the
two agree byte for byte on every field either of them fills in — which is what
makes the table above a layout rather than a guess. Both discs open in this
program's own reader, and the marks, the tracks and the names come back off
both.

**And four BD-REs a recorder wrote in 2026**, eight terrestrial programmes
apiece. These are what found the places where the two discs above agreed and
were both being *copied*: the clock's PID, the cadence of the tables,
programme nought in the list, the captions' PID, the network number, the
button on the remote, the audio language field, the file length and the
extents' 64 kB boundaries, and the third anchor. Each of those was a value the
authoring tool's two discs shared, and each was taken as settled on that
evidence. What the recorder's discs make possible is telling apart the things
two discs agreed on because that is how it is done, and the things two discs
agreed on because they happened to be of the same kind of material.

## What a recorder accepts from a stranger

**A recorder reading its own disc is not evidence about what it accepts from
somebody else's.** Its own discs carry an aggregate of things nothing here can
write -- its maker's private data in every index file, its own copy protection
-- and what it does with those is not what it does with a disc a stranger
burned.

Four fields were changed to match a recorder's own discs, on nothing more than
that the recorder wrote them: the clip index's version and application type,
the playlist's version, and the four bytes a chapter mark opens with. A disc
written that way came back from a real machine **listed and unplayable, with
no thumbnails**. The one disc known to play on that machine is the authoring
tool's, and an index laid beside it field by field differed in those four
places and in nothing else. All four are back to what the playable disc says.

None of them buys anything. Each was a guess at a field whose meaning is not
written down anywhere this project can reach, and the rule that came out of it
is the one above: **where a field's meaning is unknown, follow the disc that
has been seen to play, not the disc the player wrote.** Everything else the
recorder's discs settled -- the clock's PID, the cadence of the tables, the
alignment of the image -- is a thing that could be measured rather than
guessed, and those stay.

**Round trip.** [`tests/run_bdav_tests.sh`](../../tests/run_bdav_tests.sh)
writes a disc of two recordings, opens it with this program's own reader —
the same one a recorder's disc goes through — and then checks every number in
the index against the stream it is about with
[`tests/bdav_index.py`](../../tests/bdav_index.py), which stands in for the
player: that the clip index agrees with the file on the packet count, the
times, the clock PID and the streams; that **every entry point lands on a
picture at the time it claims** and says where that picture ends; that the
arrival times never step backwards, span the recording, and **never come
closer together than the rate the index declares**; that the stream is a whole
number of aligned units and the image a whole number of clusters; and that the programme's name, the channel and its
number, the moment it went out and what the broadcaster said it was about all
survive being written into a disc, read back out of it, and written into a
second one — the last two compared as the bytes that went in.

**The image, three ways.** Each revision is written, and then: this program's
own reader opens it and finds the disc; 7-Zip, whose UDF reader was written by
somebody else, agrees it is a UDF volume of that revision and unpacks it to a
tree `diff -r` finds identical to the folder it was made of; and a cut taken
out of the image comes out the same md5 as the same cut taken out of the
folder. Separately, an image of a 1.2 GB file was written and unpacked byte
for byte, which is the extent split above.

Sixty-five checks, all passing.
