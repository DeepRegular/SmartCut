# Known issues

[← Documentation](../README.md) ・ [← SmartCut](../../README.md) ・ [日本語](known-issues.ja.md)

What does not yet work as it should in SmartCut 0.9.24, and the way round it
where there is one. The release notes link here rather than listing these.

- A *joined recording* below is one file made by putting recordings end to end
  with `cat` or `copy /b`, or a recorder's clip with joins inside it.
- *A note* is a message shown with the result, in the export screen and in
  [the run log](gui.md#the-run-log).

---

## Joined recordings

- **Two overlapping recordings of one channel, joined**, where the overlap is
  shorter than about 1.1-1.5 s: the pictures at the join come out mixed up, a
  note calls it a damaged recording ("could not be placed"), and `--verify`
  says MISMATCH. Longer overlaps are kept once.
- Overlapping recordings that carry no broadcast time (TOT) keep the overlap
  twice. Cut the second copy out by hand.
- On a file of overlapping recordings, commercial, blank and silence results
  kept from 0.9.3 to 0.9.5 can be used as they are, although they can sit up to
  about 2 s from the join as it is now placed. The detections are greyed out in
  the ≡ menu. Press "Delete all" under
  [Preferences > Scratch files](gui.md#scratch-files), add the recording to the
  list again, and detect.
- A 0.9.2 project that cut the second copy of an overlap by hand now loses that
  stretch altogether, because the first copy is now dropped as well.
- On a file of overlapping recordings, a 0.9.5 project or queued job whose cut
  ends just after the join loses the pictures between the cut's end and the
  join, because 0.9.6 can place the join up to about 0.6 s later. The same goes
  for `--cut` and `--keep` on the command line.
- Joining recordings that were cut off partway through a packet loses one of
  the parts, with a note.
- One picture just before a join can come out broken, where the earlier
  recording ends partway through a picture, and up to about 0.6 s of sound
  before the join is silent or carries the later recording's opening sound.
  Where an overlap is dropped, the one or two B
  pictures that lead the later recording's first picture are lost instead.
- A `.ts` that carries its clock (PCR) only with the pictures, joined where the
  earlier recording's pictures stop before its sound does, loses the end of that
  sound without a note.
- Where the clock leaps forward at a join, the gap is read as one long still,
  and a re-encode next to it comes out very poor.
- Recordings named `.m2t`, `.tts`, `.trp` and the like do not wait for the
  read to finish, so cuts made on a joined one while it is still being read can
  move. Wait for the read to end before cutting.
- Sound-only output runs about 20 ms (one AAC frame) longer than the cut at
  each join.
- A range across a join has its closing transition cut down to half of the
  part after the join, with a note.

## Cutting and output

- A range of MPEG-2 re-encoded across a change between 4:3 and 16:9 plays one
  picture short in players built on FFmpeg, and `--verify` says MISMATCH.
  FFmpeg drops one picture at such a change in the source recording too.
- HE-AAC, or AAC that states its channels in a PCE, that changes channel count
  inside a range: part of the sound does not play once written to `.mp4`,
  `.mkv`, `.mov`, `.m4a` or `.mka`.
- In a `.ts` with B pictures whose picture clock jumps ahead at a pause, a range
  that opens after the pause can be refused: "the entry point at ... was
  not found" in the window, "... was passed without being met" on the command
  line.
- H.264 `.mxf` with B pictures made by ffmpeg: `--still` can give the
  neighbouring picture, and a cut can lose one.
- `.mkv` with B pictures made by ffmpeg's libxvid loses a picture at each seam.
  `--verify` shows it.
- An `.mp4` with pictures missing, and some other files like it, are read as
  variable frame rate. On the command line, a `--cut` that ends at a time inside
  the gap leaves the last picture you cut away on screen until the next one. End
  it at the time of the picture after the gap. The cut editor does this by itself.
- Updating from the 0.9.22 Linux tar.gz: if SmartCut's folder is moved or renamed
  after the update has been downloaded and before SmartCut is closed, a second,
  new copy appears in the old place and the one you moved stays old. Move the
  folder once the update is done. If you already have two, move any files you need
  into the new one and delete the old one. No settings or edits are lost.
- MP3 sound written with `Copy through` (`--audio-mode copy` on the command
  line) can drop out for about 0.1 s at a seam, or play a short noise there: the
  first frame after a cut keeps part of its data in the frame before. The default,
  smart rendering, does not have this.
- A `.mkv` whose copy was cut short (an interrupted copy or download of a
  finished file) still states its full length. Joined, it leaves a gap of up to
  a few seconds after its last picture. Cutting the file alone is right.
- Sound-only output to `.opus` or `.ogg`, or FLAC copied to `.flac`, of a
  range that opens inside a dropout in the sound: these formats cannot hold
  silence, so the range's head does not line up with the cut. (Mono or stereo Opus
  does line up in the file's first range, which gets silence in front.) A dropout stored
  as one long packet in an `.mp4` plays up to about 0.5 s of sound the cut
  removed, then falls back into step. A dropout stored as a gap in the
  timestamps (an OBS-style `.mkv`) makes everything from that range on run
  early by the length of the dropout. Copied Opus or Vorbis in `.ogg` or `.opus`
  has the same trouble with a dropout anywhere inside a range: it is closed up,
  the sound after it runs that much early, and the run says how much in a note,
  except for a dropout that reaches the end of a range.
  `.m4a`, `.mka` or `.wav` output lines up.
- An `.avi` written on the command line cannot say that a stretch has no sound.
  Where the sound starts after the pictures, or drops out inside a range, the
  sound after it plays that much early. The run says how much in a note, but
  `--verify` can still say OK. `.mkv`, `.mp4` and `.mov` keep the time.
- A `.mkv`, `.webm` or `.mp4` that states no length, and was opened in 0.9.19 or
  earlier, can still open with the wrong length: the scratch file the earlier
  version made is read again. Sound that runs on past the pictures is lost, or
  the recording is longer than it is and leaves a gap after it in a join. Take
  it off the list, press **Delete all** under **Preferences > Scratch files**,
  and add it again.
- In a join shaped like a slide show (one still every few seconds at a constant
  rate), a range of the slide show itself that starts or ends partway through a
  still, with a dissolve beside it, puts the sound of a sound-only file up to a
  few seconds off from there on. With a fade through black there, in the output
  with pictures, about a second of the sound at the crossing can be silent or
  come from the clip before.
- Theora pictures SmartCut re-encodes (seams, conformed clips, transitions) can
  show partly broken in players that decode with FFmpeg 7.1 on several threads,
  such as ffplay. The fault is in FFmpeg 7.1's Theora decoder; the file is
  written right, and players built on GStreamer, or ffmpeg with `-threads 1`,
  show it correctly.
- In a broadcast recording whose very first sound frame carries a time far too early,
  the editor shows an empty stretch at the head and the recording reads too long (12
  and 131 seconds in the two seen). Cuts made in the editor come out right.

## The GUI and previews

- H.264 `.mp4` or `.mkv` that send their SPS/PPS again midway can show some
  previews broken until the thumbnails have been made past that point.
- On a recording with damaged times, a seek index or proxy made by 0.9.0 or
  earlier can keep later fixes from applying. "Delete all" under
  [Preferences > Scratch files](gui.md#scratch-files) makes them again; on the
  command line, delete the file given to `--seek-index`.
- A recording still being written, read from a share that stops answering
  partway: what was read is taken as the recording's length. A cut to the end
  of the editor's timeline runs on to the recording's real end, and a row whose
  re-read in the list stopped short is written short. Once the share is back,
  add the recording to the list again.
- A recording that states a rotation (a phone held upright) is shown on its side
  in the editor, the thumbnails and `--still`, and in the seam window where it is
  the master clip. Output written to `.mp4`, `.mov` or `.mkv` plays the right way
  up.
- `--still` and `--preview` in the second half of a long still give the
  picture after it.
- On recordings with reception damage, the start of a commercial break can be
  found some tens of seconds out. Check the marks
  ([what to do when it gets one wrong](cm-detection.md)).
- On a recording of only a few minutes, commercial detection can take a corner
  with no logo in it for the station logo, and find a break in the wrong place
  or none at all. Check the marks, and put them right by hand. On the command
  line, `--detect-cm` without `--logo` goes by the silences alone.
- A broadcast recording that carries a small copy of the picture beside the HD
  one is now read in HD, but commercial, blank and silence results that 0.9.9 or
  earlier found on the small copy are still used. "Delete all" under
  [Preferences > Scratch files](gui.md#scratch-files) makes them be found again.
- A `.mkv`, `.webm`, `.mp4` or `.mov` with two video tracks is read by the
  larger one, except where the tracks state no length (a file written to a
  pipe, or a fragmented `.mp4`) or the larger lasts under half as long as the
  other: those are read by the track libav picks, as 0.9.9 did.
- 0.9.10 read a `.mkv` or `.webm` whose cover art is a video track by the cover.
  Commercial, blank and silence results it found that way are still used;
  "Delete all", as above, makes them be found again.

## `--verify`

- On constant-rate recordings of two pictures a second or fewer written to
  `.ts`, and at exactly two a second written to `.mp4` as well, `--verify` can
  call the sound OFF. The pictures can in fact sit off their sound by up to a
  quarter of their spacing, about 0.12 s at two a second.
- An `.mpg` holding two H.264 encodes spliced together: `--verify` calls a
  correct cut of a range in the second one MISMATCH, and previews and stills
  there can repeat a picture for a few frames. The cut itself is right.
- In a join shaped like a slide show, `--verify` can call a correct output OFF.

## Discs

- A disc holding only programmes listed as an un-numbered
  block「series」 is named after the block, not the series.
- Two recordings on one disc with the same programme name share their `.trim.avs`,
  `.keyframe` and other side files, so cuts saved for the first are loaded when the
  second is first opened. Check the second one's cuts before exporting.

## Formats that cannot be cut

- H.264 or HEVC in `.avi`.
- Bare streams with no container (`.h264` and the like).
- Xvid or DivX `.avi` with packed B pictures.

## Linux

- The Linux builds (tar.gz, deb, AppImage and Flatpak) cannot encode Theora.
  A Theora cut that needs a seam or a transition re-encoded fails with "no
  encoder for THEORA"; one that only copies works. The Windows build is not
  affected.

## Windows

- Choosing "Sleep" for when a batch is done can hibernate the computer instead.

---

What SmartCut can and cannot cut in general is in
[the known limitations](../technical/validation.md#known-limitations).
