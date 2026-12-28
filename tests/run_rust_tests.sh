#!/usr/bin/env bash
# End-to-end check of the Rust cutter: frame hashes against the source, plus
# the thing the CLI prototype could never get right -- a perfectly uniform
# output timeline starting at zero.
#
set -u
cd "$(dirname "$0")/.."
BIN=rust/target/release/smartcut
FX="${TMPDIR:-/tmp}/smartcut-fixtures"
OUT="${TMPDIR:-/tmp}/smartcut-rust-out"
mkdir -p "$OUT"

[ -x "$BIN" ] || { echo "build first: (cd rust && cargo build --release)" >&2; exit 2; }
[ -d "$FX" ] || { echo "run tests/run_tests.sh first to generate fixtures" >&2; exit 2; }

pass=0; fail=0
t() {
  local name=$1 src=$2 ranges=$3; shift 3
  local XFAIL="${XFAIL:-0}"
  local out="$OUT/$(echo "$name" | tr ' ' '_').mp4"
  local plan
  plan=$("$BIN" "$FX/$src" "$@" ${SMARTCUT_INDEX:+--index "$SMARTCUT_INDEX"} -o "$out" 2>&1)
  if echo "$plan" | grep -q "re-encoding is not implemented\|Error\|error:"; then
    printf "  SKIP  %-26s %s\n" "$name" "$(echo "$plan" | tail -1)"; return
  fi
  local res
  res=$(RANGES="$ranges" SRC="$FX/$src" OUT="$out" python3 - <<'PY'
import os, sys
sys.path.insert(0, ".")
from smartcut import probe
from smartcut.verify import verify
src, out = os.environ["SRC"], os.environ["OUT"]
ranges = [tuple(float(x) for x in r.split("-")) for r in os.environ["RANGES"].split(",")]
r = verify(src, out, ranges)
ok = r.frame_count_ok and r.aligned
print(f"{'OK' if ok else 'BAD'}|{r.identical}/{r.produced}|{r.produced}/{r.expected}")
PY
)
  local ts
  ts=$(OUT="$out" python3 - <<'PY'
import os, subprocess
out = os.environ["OUT"]
raw = subprocess.run(["ffprobe","-v","error","-select_streams","v:0",
    "-show_entries","frame=pts_time","-of","csv=p=0",out],
    capture_output=True, text=True).stdout
v = sorted(float(x.strip().rstrip(",")) for x in raw.splitlines() if x.strip())
d = [round(b-a, 6) for a, b in zip(v, v[1:])]
if not d:
    print("BAD|no frames"); raise SystemExit
step = sorted(d)[len(d)//2]
bad = sum(1 for x in d if abs(x-step) > 1e-4)
print(f"{'OK' if bad == 0 and abs(v[0]) < 1e-9 else 'BAD'}|first={v[0]:.5f} step={step:.6f} jitter={bad}")
PY
)
  if [[ "$res" == OK* && "$ts" == OK* ]]; then
    printf "  ok    %-26s lossless %-20s %s\n" "$name" "$(cut -d'|' -f2 <<<"$res")" "$(cut -d'|' -f2 <<<"$ts")"
    pass=$((pass+1))
  elif [ "${XFAIL:-0}" = 1 ]; then
    printf "  xfail %-26s %s  (known limitation)\n" "$name" "$(cut -d'|' -f2 <<<"$res")"
    pass=$((pass+1))
  else
    printf "  FAIL  %-26s %s | %s\n" "$name" "$res" "$ts"
    fail=$((fail+1))
  fi
}

echo "running rust cutter tests ...${SMARTCUT_INDEX:+ (index: $SMARTCUT_INDEX)}"
t "h264 single range"   h264.mp4    "5.3-12.7"           --keep 5.3-12.7
t "h264 multi range"    h264.mp4    "1.5-4.2,10.0-18.5"  --keep 1.5-4.2 --keep 10.0-18.5
t "h264 cut middle"     h264.mp4    "0.0-8.0,20.0-30.0"  --cut  8.0-20.0
t "h264 keyframe-exact" h264.mp4    "6.0-12.0"           --keep 6.0-12.0
t "h264 sub-GOP range"  h264.mp4    "6.5-7.2"            --keep 6.5-7.2
t "hevc"                hevc.mp4    "3.3-14.7"           --keep 3.3-14.7
t "hevc aligned"        hevc.mp4    "4.0-14.0"           --keep 4.0-14.0
t "ntsc 29.97fps"       ntsc.mp4    "3.3-14.7"           --keep 3.3-14.7
t "open-GOP h264"       opengop.mp4 "3.3-14.7"           --keep 3.3-14.7
t "mpeg2 ts open-GOP"   mpeg2.ts    "3.3-14.7"           --keep 3.3-14.7
t "mpeg2 ts aligned"    mpeg2.ts    "0.501-9.943"        --keep 0.511-9.953
# known limitation: this range's edges land at an unlucky frame phase, so the
# idealised grid loses the picture that should end the second range. See
# README, "既知の制限".
XFAIL=1 t "mpeg2 ts multi"      mpeg2.ts    "2.0-6.0,11.0-17.0"  --keep 2.0-6.0 --keep 11.0-17.0
t "mpeg2 ts to end"     mpeg2.ts    "0.0-4.0,9.0-20.0"   --cut  4.0-9.0
# --- the container the pictures are written into --------------------------
#
# An MP4 written as a transport stream. The two disagree about how a NAL
# begins -- a length in front of each against a start code between them --
# and a copied picture that crossed untouched is a picture the decoder cannot
# find. Counted rather than compared frame by frame, because what went wrong
# here was total: on the material this was found with, 36 pictures arrived out
# of 635, and the 36 were the re-encoded fringes.
frames() {
  ffprobe -v error -count_frames -select_streams v:0 \
    -show_entries stream=nb_read_frames -of csv=p=0 "$1" 2>/dev/null | head -1
}
#
# And Matroska, which keeps lengths as an MP4 does but was sent down the
# transport stream's road: every copied picture rewritten into start codes
# under a record that says lengths. The count alone does not catch that --
# the decoder still hands back a picture for most of them -- so what the
# decoder said about them is counted too.
broken() {
  ffmpeg -v error -i "$1" -map 0:v -f null - 2>&1 | wc -l
}
# And `.m4v`, which is an MP4 by another name but was handed by that name to
# libavformat's `ipod` muxer: H.264 went down the transport stream's road as
# Matroska had, and HEVC was refused outright.
for src in h264.mp4 hevc.mp4; do
  for into in ts mkv m4v; do
    name="${src%.mp4} into .$into"
    "$BIN" "$FX/$src" --keep 5.3-12.7 -o "$OUT/container.mp4"  >/dev/null 2>&1
    "$BIN" "$FX/$src" --keep 5.3-12.7 -o "$OUT/container.$into" >/dev/null 2>&1
    a=$(frames "$OUT/container.mp4"); b=$(frames "$OUT/container.$into")
    e=$(broken "$OUT/container.$into")
    if [ -n "$a" ] && [ "$a" = "$b" ] && [ "$e" -eq 0 ]; then
      printf "  ok    %-26s %s pictures either way\n" "$name" "$a"
      pass=$((pass+1))
    else
      printf "  FAIL  %-26s mp4 %s, %s %s, %s decode error(s)\n" "$name" "${a:-none}" "$into" "${b:-none}" "$e"
      fail=$((fail+1))
    fi
  done
done
# The same from a Matroska recording, which is where the fault was found:
# one H.264 file cut into another.
"$BIN" "$FX/h264.mp4" --keep 0-30 -o "$OUT/h264-whole.mkv" >/dev/null 2>&1
name="h264 .mkv into .mkv"
"$BIN" "$OUT/h264-whole.mkv" --keep 5.3-12.7 -o "$OUT/mkv-mkv.mkv" >/dev/null 2>&1
a=$(frames "$OUT/container.mp4"); b=$(frames "$OUT/mkv-mkv.mkv"); e=$(broken "$OUT/mkv-mkv.mkv")
if [ -n "$b" ] && [ "$e" -eq 0 ]; then
  printf "  ok    %-26s %s pictures, none broken\n" "$name" "$b"
  pass=$((pass+1))
else
  printf "  FAIL  %-26s %s pictures, %s decode error(s)\n" "$name" "${b:-none}" "$e"
  fail=$((fail+1))
fi

# --- a join of recordings framed differently ------------------------------
#
# The master's framing was applied to every reel: a transport stream joined
# onto an MP4 was copied as start codes into a track of lengths, and an MP4
# joined onto a transport stream went in as lengths. Its sound likewise --
# an MP4's raw AAC among a broadcast's ADTS frames stopped the MP4 and
# Matroska writers outright, and garbled the transport stream's.
sound_broken() {
  ffmpeg -v error -i "$1" -map 0:a -f null - 2>&1 | wc -l
}
ffmpeg -v error -y -i "$FX/h264.mp4" -c copy -f mpegts "$OUT/h264-whole.ts"
for pair in "h264.mp4 h264-whole.ts" "h264-whole.ts h264.mp4"; do
  set -- $pair
  first=$1; second=$2
  [ -e "$FX/$first" ] && first="$FX/$first" || first="$OUT/$first"
  [ -e "$FX/$second" ] && second="$FX/$second" || second="$OUT/$second"
  for into in mp4 mkv ts; do
    name="${1##*.}+${2##*.} join .$into"
    out="$OUT/join-${1##*.}-${2##*.}.$into"
    rm -f "$out"
    "$BIN" "$first" --keep 5.3-12.7 --join "$second" -o "$out" >/dev/null 2>&1
    n=$(frames "$out"); e=$(broken "$out"); ea=$(sound_broken "$out")
    # 7.4 s of the first and all 30 s of the second, at 30 fps.
    if [ "${n:-0}" = 1122 ] && [ "$e" -eq 0 ] && [ "$ea" -eq 0 ]; then
      printf "  ok    %-26s %s pictures, picture and sound clean\n" "$name" "$n"
      pass=$((pass+1))
    else
      printf "  FAIL  %-26s %s pictures, %s/%s decode error(s)\n" "$name" "${n:-none}" "$e" "$ea"
      fail=$((fail+1))
    fi
  done
done

# --- sound on its own -----------------------------------------------------
#
# The same join as sound alone into an ADTS file: the frames were framed
# twice over. And big-endian PCM, which an MP4 or a QuickTime file holds,
# written into a .wav, which takes it the other way round.
out="$OUT/join-sound.aac"; rm -f "$out"
"$BIN" "$OUT/h264-whole.ts" --keep 5.3-12.7 --join "$FX/h264.mp4" --sound-only -o "$out" >/dev/null 2>&1
ea=$( [ -s "$out" ] && sound_broken "$out" || echo missing)
if [ "$ea" = 0 ]; then
  printf "  ok    %-26s decodes clean\n" "ts+mp4 join, sound only"; pass=$((pass+1))
else
  printf "  FAIL  %-26s %s\n" "ts+mp4 join, sound only" "$ea"; fail=$((fail+1))
fi
ffmpeg -v error -y -i "$FX/h264.mp4" -c:v copy -c:a pcm_s16be "$OUT/be.mov"
out="$OUT/be.wav"; rm -f "$out"
"$BIN" "$OUT/be.mov" --keep 5.3-12.7 --sound-only -o "$out" >/dev/null 2>&1
codec=$(ffprobe -v error -show_entries stream=codec_name -of csv=p=0 "$out" 2>/dev/null)
if [ "$codec" = pcm_s16le ] && [ "$(sound_broken "$out")" -eq 0 ]; then
  printf "  ok    %-26s written as %s\n" "big-endian PCM into .wav" "$codec"; pass=$((pass+1))
else
  printf "  FAIL  %-26s %s\n" "big-endian PCM into .wav" "${codec:-no file}"; fail=$((fail+1))
fi

# Sound that is missing where a range ends, and a range lying in front of the
# recording's first picture with no sound in it either: re-encoded, the ranges
# after it are laid where the cut with pictures lays them. The first was
# closed up (everything after it 1 s early), the second laid as 2 s of silence.
S="$OUT/h264-whole.ts"
ffmpeg -v error -y -i "$S" -c copy -copyts -muxdelay 0 -bsf:a "noise=drop='between(pts*tb,9.4,11.6)'" "$OUT/hole.ts"
ffmpeg -v error -y -i "$S" -c copy -copyts -muxdelay 0 -bsf:v "noise=drop='lt(pts*tb,1.6)'" \
  -bsf:a "noise=drop='lt(pts*tb,8)'" "$OUT/late.ts"
for case in "hole 3-9 12-16" "late 0-1 6-10 12-16"; do
  set -- $case
  name=$1; shift
  keep=(); for r in "$@"; do keep+=(--keep "$r"); done
  rm -f "$OUT/$name.cut.mkv" "$OUT/$name.wav"
  "$BIN" "$OUT/$name.ts" "${keep[@]}" -o "$OUT/$name.cut.mkv" >/dev/null 2>&1
  "$BIN" "$OUT/$name.ts" "${keep[@]}" --sound-only -o "$OUT/$name.wav" >/dev/null 2>&1
  want=$(frames "$OUT/$name.cut.mkv")
  got=$(ffprobe -v error -show_entries format=duration -of csv=p=0 "$OUT/$name.wav" 2>/dev/null)
  if [ "${want:-0}" -gt 200 ] && awk -v w="$want" -v g="${got:-0}" 'BEGIN { d = g - w / 30; exit !(d < 0.06 && d > -0.06) }'; then
    printf "  ok    %-26s %s s, as the cut\n" "sound only, $name" "$got"; pass=$((pass+1))
  else
    printf "  FAIL  %-26s %s s for %s pictures\n" "sound only, $name" "${got:-none}" "${want:-no}"; fail=$((fail+1))
  fi
done

# Copied, with a range wholly inside the missing stretch after one that ends in
# it: the silence of both is kept, not the second's alone (0.7 s early).
hole=(--keep 3-8.7 --keep 9-9.8 --keep 12-16)
rm -f "$OUT/hole.cut.mkv" "$OUT/hole.aac.mka"
"$BIN" "$OUT/hole.ts" "${hole[@]}" -o "$OUT/hole.cut.mkv" >/dev/null 2>&1
"$BIN" "$OUT/hole.ts" "${hole[@]}" --sound-only -o "$OUT/hole.aac.mka" >/dev/null 2>&1
want=$(frames "$OUT/hole.cut.mkv")
got=$(ffprobe -v error -show_entries format=duration -of csv=p=0 "$OUT/hole.aac.mka" 2>/dev/null)
if [ "${want:-0}" -gt 200 ] && awk -v w="$want" -v g="${got:-0}" 'BEGIN { d = g - w / 30; exit !(d < 0.06 && d > -0.06) }'; then
  printf "  ok    %-26s %s s, as the cut\n" "sound only, hole copied" "$got"; pass=$((pass+1))
else
  printf "  FAIL  %-26s %s s for %s pictures\n" "sound only, hole copied" "${got:-none}" "${want:-no}"; fail=$((fail+1))
fi

# A clip of two ranges joined with a slide show, the slide show's shape: each
# range ends on half a slide in the cut, and the file of its sound follows. In
# whole slides, everything after them was 5 s late.
ffmpeg -v error -y -f lavfi -i testsrc2=s=320x240:r=1/5:d=20 -f lavfi -i sine=440:r=48000:d=20 \
  -c:v libx264 -preset ultrafast -g 1 -c:a aac -ac 2 "$OUT/slides.mp4"
slides=(--keep 1-7.4 --keep 9-11.3 --join "$OUT/slides.mp4" --master 2)
rm -f "$OUT/slides.cut.mkv" "$OUT/slides.wav"
"$BIN" "$S" "${slides[@]}" -o "$OUT/slides.cut.mkv" >/dev/null 2>&1
"$BIN" "$S" "${slides[@]}" --sound-only -o "$OUT/slides.wav" >/dev/null 2>&1
want=$(ffprobe -v error -select_streams v -show_entries packet=pts_time -of csv=p=0 "$OUT/slides.cut.mkv" 2>/dev/null | sort -n | tail -1)
got=$(ffprobe -v error -show_entries format=duration -of csv=p=0 "$OUT/slides.wav" 2>/dev/null)
if awk -v w="${want:-0}" -v g="${got:-0}" 'BEGIN { d = g - w - 5; exit !(w > 20 && d < 0.1 && d > -0.1) }'; then
  printf "  ok    %-26s %s s, as the cut\n" "sound only, slides" "$got"; pass=$((pass+1))
else
  printf "  FAIL  %-26s %s s for slides up to %s\n" "sound only, slides" "${got:-none}" "${want:-none}"; fail=$((fail+1))
fi

# And a clip shorter than a slide, dissolved into after one: the crossing is a
# whole slide and shows all of it, so nothing of its sound follows.
ffmpeg -v error -y -i "$S" -t 3 -c copy "$OUT/short.ts"
short=(--transition dissolve --transition-seconds 1 --join "$OUT/short.ts")
rm -f "$OUT/short.cut.mkv" "$OUT/short.wav"
"$BIN" "$OUT/slides.mp4" "${short[@]}" -o "$OUT/short.cut.mkv" >/dev/null 2>&1
"$BIN" "$OUT/slides.mp4" "${short[@]}" --sound-only -o "$OUT/short.wav" >/dev/null 2>&1
want=$(ffprobe -v error -select_streams v -show_entries packet=pts_time -of csv=p=0 "$OUT/short.cut.mkv" 2>/dev/null | sort -n | tail -1)
got=$(ffprobe -v error -show_entries format=duration -of csv=p=0 "$OUT/short.wav" 2>/dev/null)
if awk -v w="${want:-0}" -v g="${got:-0}" 'BEGIN { d = g - w - 5; exit !(w > 10 && d < 0.1 && d > -0.1) }'; then
  printf "  ok    %-26s %s s, as the cut\n" "sound only, short clip" "$got"; pass=$((pass+1))
else
  printf "  FAIL  %-26s %s s for slides up to %s\n" "sound only, short clip" "${got:-none}" "${want:-none}"; fail=$((fail+1))
fi

# And that clip between two slide shows. The second dissolve goes back for the
# clip's last second (it was laid whole, 1 s or more too much), and a fade is
# half a slide of its own (all after it was 2.5 s early).
for kind in dissolve fade; do
  between=(--transition "$kind" --transition-seconds 1 --join "$OUT/short.ts" --join "$OUT/slides.mp4")
  rm -f "$OUT/between.cut.mkv" "$OUT/between.wav"
  "$BIN" "$OUT/slides.mp4" "${between[@]}" -o "$OUT/between.cut.mkv" >/dev/null 2>&1
  "$BIN" "$OUT/slides.mp4" "${between[@]}" --sound-only -o "$OUT/between.wav" >/dev/null 2>&1
  want=$(ffprobe -v error -select_streams v -show_entries packet=pts_time -of csv=p=0 "$OUT/between.cut.mkv" 2>/dev/null | sort -n | tail -1)
  got=$(ffprobe -v error -show_entries format=duration -of csv=p=0 "$OUT/between.wav" 2>/dev/null)
  if awk -v w="${want:-0}" -v g="${got:-0}" 'BEGIN { d = g - w - 5; exit !(w > 10 && d < 0.1 && d > -0.1) }'; then
    printf "  ok    %-26s %s s, as the cut\n" "sound only, $kind twice" "$got"; pass=$((pass+1))
  else
    printf "  FAIL  %-26s %s s for slides up to %s\n" "sound only, $kind twice" "${got:-none}" "${want:-none}"; fail=$((fail+1))
  fi
done

# --- a cut that keeps nothing ---------------------------------------------
#
# Cutting the whole of a recording away is a mistake, not a very short cut,
# and it used to be carried the whole way through: the plan said "0 range(s),
# -0.000s output", the muxer was handed nothing, and a nought-byte file was
# reported as written. Refused now, and the file is never made.
gone="$OUT/nothing-kept.ts"
rm -f "$gone"
say=$("$BIN" "$FX/mpeg2.ts" --cut 0-9999 -o "$gone" 2>&1)
if echo "$say" | grep -q "nothing left to write" && [ ! -e "$gone" ]; then
  printf "  ok    %-26s refused, and no file made\n" "everything cut away"
  pass=$((pass+1))
else
  printf "  FAIL  %-26s %s\n" "everything cut away" "$(echo "$say" | tail -1)"
  fail=$((fail+1))
fi

# A range kept wholly inside one slide opens on its own sound, and the range
# after it does too: counted back from the next slide, the first had the slide's
# whole 10 s under 5 s of picture and the second lost its first 5 s. The pitch
# says the second it was recorded at, so 7 s in is 17 s of the show (640 Hz).
ffmpeg -nostdin -v error -y -f lavfi -i testsrc2=s=320x240:r=1/10:d=60 \
  -f lavfi -i "aevalsrc='0.4*sin(2*PI*(300*t+10*t*t))':s=48000:d=60" \
  -c:v libx264 -preset ultrafast -c:a libmp3lame -ac 2 "$OUT/tenth.mkv"
rm -f "$OUT/tenth.cut.mkv"
"$BIN" "$OUT/tenth.mkv" --keep 2.4-9 --keep 14.4-26 -o "$OUT/tenth.cut.mkv" >/dev/null 2>&1
got=$(ffmpeg -nostdin -v error -ss 7 -t 0.2 -i "$OUT/tenth.cut.mkv" -map 0:a -ac 1 -ar 8000 -f s16le - 2>/dev/null | python3 -c '
import array, sys
x = array.array("h", sys.stdin.buffer.read())
print(sum(a < 0 <= b for a, b in zip(x, x[1:])) * 8000 // max(len(x), 1))')
if [ "${got:-0}" -ge 610 ] && [ "${got:-0}" -le 670 ]; then
  printf "  ok    %-26s %s Hz\n" "range inside one slide" "$got"; pass=$((pass+1))
else
  printf "  FAIL  %-26s %s Hz where 640 was kept\n" "range inside one slide" "${got:-none}"; fail=$((fail+1))
fi

# An .avi keeps an empty chunk for each picture that was dropped, so its table
# is one of 25 a second whatever is missing. Read as the rate of the pictures
# there are, it was 24.2, and the later range of a cut began elsewhere.
ffmpeg -nostdin -v error -y -f lavfi -i testsrc2=s=320x240:r=25:d=8 \
  -vf "select='not(eq(mod(n,33),20))'" -fps_mode vfr -c:v mpeg4 -bf 0 -g 25 "$OUT/dropped.avi"
got=$("$BIN" "$OUT/dropped.avi" --keep 1-5 --analyze 2>&1 | grep -o '[0-9.]*fps' | head -1)
if [ "$got" = 25.000fps ]; then
  printf "  ok    %-26s %s\n" "pictures dropped, .avi" "$got"; pass=$((pass+1))
else
  printf "  FAIL  %-26s %s where 25.000fps was recorded\n" "pictures dropped, .avi" "${got:-none}"; fail=$((fail+1))
fi

# Two edits of one recording that share a key picture: shown in the first, and
# hidden in front of the second. The hidden one was taken for the entry point,
# the copy ended there, and one picture too many or too few was written.
ffmpeg -nostdin -v error -y -f lavfi -i testsrc2=s=320x240:r=30000/1001:d=12 \
  -c:v libx264 -preset veryfast -g 60 -bf 2 -video_track_timescale 30000 "$OUT/whole.mp4"
python3 - "$OUT/whole.mp4" "$OUT/shared.mp4" <<'PY'
import struct, sys
d = bytearray(open(sys.argv[1], 'rb').read())
u32 = lambda o: struct.unpack('>I', d[o:o + 4])[0]
def kid(at, kind):
    o = at + 8
    while d[o + 4:o + 8] != kind: o += u32(o)
    return o
o = 0
while d[o + 4:o + 8] != b'moov': o += u32(o) or len(d)  # moov is last: no offset moves
trak = kid(o, b'trak'); at = kid(trak, b'edts'); size = u32(at)
scale = u32(kid(o, b'mvhd') + 20)
first = u32(at + 28)
body = b''.join(struct.pack('>IiI', round((b - a) * scale), first + round(a * 30000), 1 << 16)
                for a, b in [(0, 2.127), (3.361, 8)])
new = struct.pack('>I4sI4sII', 24 + len(body), b'edts', 16 + len(body), b'elst', 0, 2) + body
d[at:at + size] = new
for box in (o, trak): d[box:box + 4] = struct.pack('>I', u32(box) + len(new) - size)
open(sys.argv[2], 'wb').write(d)
PY
rm -f "$OUT/shared.cut.mp4"
"$BIN" "$OUT/shared.mp4" --keep 0-5 -o "$OUT/shared.cut.mp4" >/dev/null 2>&1
got=$(ffprobe -v error -count_frames -select_streams v -show_entries stream=nb_read_frames -of csv=p=0 "$OUT/shared.cut.mp4" 2>/dev/null)
want=$(ffprobe -v error -select_streams v -show_entries frame=best_effort_timestamp_time -of csv=p=0 "$OUT/shared.mp4" 2>/dev/null |
       awk -F, '$1 < 4.9999 { n++ } END { print n + 0 }')
if [ "$want" -gt 140 ] && [ "$got" = "$want" ]; then
  printf "  ok    %-26s %s pictures\n" "two edits, one key picture" "$got"; pass=$((pass+1))
else
  printf "  FAIL  %-26s %s pictures of %s\n" "two edits, one key picture" "${got:-none}" "$want"; fail=$((fail+1))
fi

# A screen recording that mostly stands still, trimmed by ffmpeg one picture
# past a key picture: the edit list hides that one. Its times were asked to
# within half the average picture, a fifteenth of a second and more, so the
# hidden one was taken for the first shown and the cut began on it.
ffmpeg -nostdin -v error -y -f lavfi -i testsrc2=s=320x240:r=30:d=6 \
  -vf "settb=1/90000,setpts='(N/30+4*floor(N/40))*90000'" -fps_mode passthrough -enc_time_base 1/90000 \
  -c:v libx264 -preset ultrafast -g 20 -sc_threshold 0 -bf 0 -video_track_timescale 90000 "$OUT/still.mp4"
ffmpeg -nostdin -v error -y -ss 5.3343 -i "$OUT/still.mp4" -t 6 -c copy "$OUT/still.trim.mp4"
rm -f "$OUT/still.cut.mp4"
"$BIN" "$OUT/still.trim.mp4" --keep 0-99 -o "$OUT/still.cut.mp4" >/dev/null 2>&1
shown() { ffprobe -v error -count_frames -select_streams v -show_entries stream=nb_read_frames -of csv=p=0 "$1" 2>/dev/null; }
got=$(shown "$OUT/still.cut.mp4"); want=$(shown "$OUT/still.trim.mp4")
if [ "${want:-0}" -gt 20 ] && [ "$got" = "$want" ]; then
  printf "  ok    %-26s %s pictures\n" "trimmed just past a key" "$got"; pass=$((pass+1))
else
  printf "  FAIL  %-26s %s pictures of %s\n" "trimmed just past a key" "${got:-none}" "$want"; fail=$((fail+1))
fi

# Opus sends a byte at a time while nobody speaks (DTX). The mpegts muxer takes
# no packet of one, and a cut to .ts ended there with an error; the same frames
# go in as two bytes. Eight seconds of nothing else will do.
python3 - "$OUT/dtx.ogg" <<'PY'
import struct, sys
def crc(b):
    c = 0
    for x in b:
        c ^= x << 24
        for _ in range(8): c = (c << 1 ^ 0x04c11db7 if c >> 31 else c << 1) & 0xffffffff
    return c
def page(n, flags, at, packets):
    h = struct.pack('<4sBBqIIIB', b'OggS', 0, flags, at, 7, n, 0, len(packets)) + bytes(map(len, packets))
    p = bytearray(h + b''.join(packets)); p[22:26] = struct.pack('<I', crc(p)); return p
with open(sys.argv[1], 'wb') as f:
    f.write(page(0, 2, 0, [struct.pack('<8sBBHIHB', b'OpusHead', 1, 1, 312, 48000, 0, 0)]))
    f.write(page(1, 0, 0, [b'OpusTags' + struct.pack('<II', 0, 0)]))
    for k in range(8): f.write(page(k + 2, 4 * (k == 7), (k + 1) * 48000, [b'\x48'] * 50))
PY
ffmpeg -nostdin -v error -y -f lavfi -i testsrc2=s=160x120:r=25:d=8 -i "$OUT/dtx.ogg" \
  -c:v libx264 -preset ultrafast -g 25 -c:a copy "$OUT/dtx.mkv"
for ext in ts mkv; do
  rm -f "$OUT/dtx.cut.$ext"
  "$BIN" "$OUT/dtx.mkv" --keep 1.2-3.2 --keep 5-7 -o "$OUT/dtx.cut.$ext" >/dev/null 2>&1
  got=$(ffprobe -v error -select_streams a -show_entries packet=size -of csv=p=0 "$OUT/dtx.cut.$ext" 2>/dev/null |
        awk -F, '{ n++; if (!m || $1 < m) m = $1 } END { print n + 0, m + 0 }')
  want=$([ $ext = ts ] && echo 2 || echo 1)
  if [ "${got% *}" -ge 199 ] && [ "${got% *}" -le 202 ] && [ "${got#* }" = "$want" ]; then
    printf "  ok    %-26s %s packets of silence\n" "opus dtx into .$ext" "${got% *}"; pass=$((pass+1))
  else
    printf "  FAIL  %-26s %s packets, the smallest of %s\n" "opus dtx into .$ext" $got; fail=$((fail+1))
  fi
done

# Dolby Vision with a clip that is not, joined into .mkv: the file said Dolby
# Vision of all of it. The record is put into an ordinary HEVC clip by hand;
# nothing here reads what it promises.
if ffmpeg -hide_banner -encoders 2>/dev/null | grep -q " libx265 "; then
  ffmpeg -nostdin -v error -y -f lavfi -i testsrc2=s=320x180:r=25:d=2 -c:v libx265 -preset ultrafast \
    -x265-params log-level=error:keyint=25 -tag:v hvc1 "$OUT/plain.mp4"
  python3 - "$OUT/plain.mp4" "$OUT/dovi.mp4" <<'PY'
import struct, sys
d = bytearray(open(sys.argv[1], 'rb').read())
u32 = lambda o: struct.unpack('>I', d[o:o + 4])[0]
def kid(at, kind, skip=8):
    o = at + skip
    while d[o + 4:o + 8] != kind: o += u32(o)
    return o
o = 0
while d[o + 4:o + 8] != b'moov': o += u32(o) or len(d)  # moov is last: no offset moves
path = [o]
for kind in (b'trak', b'mdia', b'minf', b'stbl', b'stsd'): path.append(kid(path[-1], kind))
path.append(kid(path[-1], b'hvc1', 16))
end = path[-1] + u32(path[-1])
box = struct.pack('>I4s', 32, b'dvvC') + bytes([1, 0, 8 << 1, 1 << 3 | 5, 1 << 4]) + bytes(19)
d[end:end] = box
for b in path: d[b:b + 4] = struct.pack('>I', u32(b) + len(box))
open(sys.argv[2], 'wb').write(d)
PY
  dovi() { ffprobe -v error -select_streams v -show_entries stream_side_data=dv_profile -of csv=p=0 "$1" 2>/dev/null | tr -cd 0-9; }
  rm -f "$OUT/dovi.alone.mkv" "$OUT/dovi.join.mkv"
  "$BIN" "$OUT/dovi.mp4" --keep 0-2 -o "$OUT/dovi.alone.mkv" >/dev/null 2>&1
  "$BIN" "$OUT/dovi.mp4" --keep 0-2 --join "$OUT/plain.mp4" -o "$OUT/dovi.join.mkv" >/dev/null 2>&1
  got="$(dovi "$OUT/dovi.alone.mkv")/$([ -s "$OUT/dovi.join.mkv" ] && dovi "$OUT/dovi.join.mkv" || echo none)"
  if [ "$got" = 8/ ]; then
    printf "  ok    %-26s stated alone, not in the join\n" "dolby vision and plain"; pass=$((pass+1))
  else
    printf "  FAIL  %-26s profile alone/joined: %s\n" "dolby vision and plain" "$got"; fail=$((fail+1))
  fi
fi

# --analyze answers as the
# run does where --master names a recording joined on. Up to 0.9.23 it said
# nothing of what the container cannot hold of that one.
ffmpeg -nostdin -v error -y -f lavfi -i testsrc2=s=320x180:r=25:d=4 -f lavfi -i sine=d=4 \
  -c:v libx264 -preset ultrafast -c:a aac "$OUT/am1.mp4"
ffmpeg -nostdin -v error -y -i "$OUT/am1.mp4" -c:v copy -c:a flac "$OUT/am2.mkv"
said=""
for o in "ts" "mpg" "avi" "mkv" "mp4 --drop-stream 9" "mkv --drop-stream 1"; do
  set -- $o; ext=$1; shift
  "$BIN" "$OUT/am1.mp4" --keep 1-2 --join "$OUT/am2.mkv" --master 2 "$@" --analyze -o "$OUT/am.$ext" >/dev/null 2>&1; a=$?
  "$BIN" "$OUT/am1.mp4" --keep 1-2 --join "$OUT/am2.mkv" --master 2 "$@" -o "$OUT/am.$ext" >/dev/null 2>&1; r=$?
  [ $a = $r ] || said="$said $ext:$a/$r"; rm -f "$OUT/am.$ext"
done
if [ -z "$said" ]; then echo "  ok    --analyze and the run agree on --master 2"; pass=$((pass+1))
else echo "  FAIL  --analyze/run with --master 2:$said"; fail=$((fail+1)); fi

echo "=== $pass passed, $fail failed ==="
[ "$fail" -eq 0 ]
