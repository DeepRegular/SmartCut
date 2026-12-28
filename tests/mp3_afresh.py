#!/usr/bin/env python3
"""Whether MP3 sound a cut decoded is, right up to its seams, the recording's.

    mp3_afresh.py RECORDING OUTPUT.wav RANGES

An MP3 frame's sound begins in the frames before it. Decoded from too close in
front of a range, its first frames are played from what the decoder still held
of the range before. So the recording is decoded in one go, each range of
OUTPUT (sample for sample, not coded again) is found in that by its middle,
and followed from there to both ends: end to end, the ranges have to account
for every sample. RANGES is how many there are, all of about one length.
"""
import subprocess
import sys

import numpy as np


def sound(path):
    raw = subprocess.run(
        ["ffmpeg", "-nostdin", "-v", "error", "-i", path, "-map", "0:a:0",
         "-af", "pan=mono|c0=c0", "-c:a", "pcm_f32le", "-f", "f32le", "-"],
        stdout=subprocess.PIPE, check=True).stdout
    return np.frombuffer(raw, dtype="<f4")


whole, cut, ranges = sound(sys.argv[1]), sound(sys.argv[2]), int(sys.argv[3])
ours = np.zeros(len(cut), dtype=bool)
n = 1 << int(np.ceil(np.log2(len(whole) + 4096)))
spectrum = np.fft.rfft(whole, n)
for k in range(ranges):
    mid = int((k + 0.5) * len(cut) / ranges)
    piece = cut[mid:mid + 4096]
    at = int(np.argmax(np.fft.irfft(spectrum * np.conj(np.fft.rfft(piece, n)), n)[:len(whole)]))
    lo, hi = min(mid, at), min(len(cut) - mid, len(whole) - at)
    # 16-bit samples of the same decode: within a step or two of each other.
    wrong = np.nonzero(np.abs(cut[mid - lo:mid + hi] - whole[at - lo:at + hi]) > 1e-3)[0]
    before = wrong[wrong < lo]
    after = wrong[wrong >= lo]
    ours[mid - lo + (before[-1] + 1 if len(before) else 0):mid - lo + (after[0] if len(after) else lo + hi)] = True
lost = 1e3 * float(np.count_nonzero(~ours)) / 48000
print(f"{'BAD' if lost > 1.0 * ranges else 'OK'}|{lost:.1f} ms of {len(cut) / 48000:.1f} s not the recording's")
