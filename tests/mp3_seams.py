#!/usr/bin/env python3
"""Whether each MP3 frame a cut copied still finds its own sound.

    mp3_seams.py RECORDING OUTPUT

An MP3 frame keeps the beginning of its sound in the frames before it, up to
511 bytes back. The first frames after a seam point back at frames the cut
took away; whatever stands there instead is played as sound. So: for each
frame of OUTPUT that is one of RECORDING's, the bytes it points back at are
the ones it pointed back at there. Both 48 kHz stereo, without checksums.
"""
import subprocess
import sys

RATES = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320]
HEAD = 4 + 32


def frames(path):
    d = subprocess.run(
        ["ffmpeg", "-nostdin", "-v", "error", "-i", path, "-map", "0:a:0", "-c", "copy",
         "-write_xing", "0", "-id3v2_version", "0", "-f", "mp3", "-"],
        stdout=subprocess.PIPE, check=True).stdout
    out, at = [], 0
    while at + HEAD <= len(d):
        if d[at] != 0xFF or d[at + 1] != 0xFB:
            sys.exit(f"BAD|{path}: no frame at byte {at}")
        size = 3 * RATES[d[at + 2] >> 4] + (d[at + 2] >> 1 & 1)
        out.append(d[at:at + size])
        at += size
    return out


def pointed_at(all_frames):
    gone, out = b"", []
    for f in all_frames:
        back = f[4] << 1 | f[5] >> 7
        out.append(gone[-back:] if back else b"")
        gone = (gone + f[HEAD:])[-511:]
    return out


source, cut = frames(sys.argv[1]), frames(sys.argv[2])
theirs = dict(zip(source, pointed_at(source)))
copied = lost = 0
for f, found in zip(cut, pointed_at(cut)):
    if f in theirs:
        copied += 1
        lost += found != theirs[f]
print(f"{'BAD' if lost or not copied else 'OK'}|{copied} copied, {lost} without their sound")
