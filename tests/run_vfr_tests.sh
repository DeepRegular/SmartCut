#!/usr/bin/env bash
# Variable frame rate: is every picture still where the recording had it,
# and does a range still last as long as it was asked for?
#
# A picture is on screen until the next picture replaces it. Where pictures
# come at a constant rate that is always one frame away, so the two facts
# about a picture -- when it arrives and how long it stays -- are the same
# number and nothing ever had to tell them apart. A variable-rate recording
# holds a picture for as long as nothing changed: a screen capture holds one
# for minutes, and a phone drops to half rate in the dark. There the two
# differ, and three things go wrong if only the first is counted.
#
#   * **Every seam loses the difference.** A segment that ended on a held
#     picture used to last until that picture's coded length ran out rather
#     than until the next picture arrived, so everything after the seam moved
#     early -- measured at 46 pictures of 505 on one recording and 598 of 628
#     on another, each a whole frame out.
#   * **A range ends early.** The last picture of a range is held to the end
#     of it, and a thirty-second range whose last picture arrived two seconds
#     before the end came out twenty-eight seconds long.
#   * **A range inside a hold has no picture of its own.** It used to stop
#     the run outright with `no pictures decoded`; what belongs there is the
#     picture that was already up.
#
# And a recording can vary the other way, which is what the recordings people
# actually have do: a 23.976 programme with a second or two of 59.94 in it for
# the credits. There the pictures of the fast stretch are 16.7 ms apart and a
# field of the output timeline was 20 ms, so two of them landed on the same
# place and the second was dropped -- and the timeline itself was built on the
# average of the two rates, which is a rate nothing in the recording was ever
# coded at. Measured on one: 11 pictures dropped from a three-range cut and
# 227 gaps wrong, the worst by 45 ms.
#
# The fixtures are made here, and the ranges are aimed at the holds rather
# than put at round numbers: a seam has to land on a held picture for any of
# the above to show at all.
set -u
cd "$(dirname "$0")/.."
FX="${TMPDIR:-/tmp}/smartcut-vfr-fixtures"
OUT="${TMPDIR:-/tmp}/smartcut-vfr-out"
CUT=rust/target/release/smartcut
mkdir -p "$FX"
rm -rf "$OUT"; mkdir -p "$OUT"

[ -x "$CUT" ] || {
  echo "build first: (cd rust && cargo build --release)" >&2; exit 2;
}
ffmpeg -hide_banner -encoders 2>/dev/null | grep -q " libvpx-vp9 " || {
  echo "needs ffmpeg with libvpx-vp9" >&2; exit 2;
}

pass=0; fail=0
ok()  { printf "  ok    %-26s %s\n" "$1" "$2"; pass=$((pass+1)); }
bad() { printf "  FAIL  %-26s %s\n" "$1" "$2"; fail=$((fail+1)); }

echo "generating fixtures in $FX ..."
# The control: the same picture at a constant rate, to say that none of what
# follows moved constant-rate material.
if [ ! -f "$FX/cfr.webm" ]; then
  ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i "testsrc2=size=320x240:rate=30:duration=60" \
    -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=60" \
    -shortest -c:v libvpx-vp9 -b:v 400k -g 60 -keyint_min 60 \
    -deadline good -cpu-used 6 -row-mt 1 -c:a libopus -b:a 64k "$FX/cfr.webm"
fi
# A second of motion, a second of a frozen picture, over and over. `select`
# throws away the frames of the frozen stretches and `fps` puts the last one
# back in their place, so what gets coded is a picture repeated; `mpdecimate`
# then takes the repeats out again and leaves the rest where they always
# were. What is left is a recording holding a picture for a second at a time.
# Holds that often are what puts one at a segment's end wherever the range
# bounds are put, which is the case the seam arithmetic was wrong about.
if [ ! -f "$FX/vfr.webm" ]; then
  ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i "testsrc2=size=320x240:rate=30:duration=60" \
    -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=60" \
    -shortest -filter:v "select=lt(mod(t\,2)\,1),fps=30" \
    -c:v libvpx-vp9 -b:v 400k -g 60 -keyint_min 60 \
    -deadline good -cpu-used 6 -row-mt 1 -c:a libopus -b:a 64k "$FX/held.webm"
  # An entry point exactly where the motion starts again, which is to say
  # exactly after a held picture. A copy can only end on an entry point, so
  # this is what puts a held picture at the end of a segment wherever the
  # range bounds fall -- and a held picture at the end of a segment is the
  # whole of what the seam arithmetic used to get wrong. Left to the
  # encoder's own spacing the entry points drift through the pattern and the
  # case turns up or does not, which is not a test.
  ffmpeg -hide_banner -loglevel error -y -i "$FX/held.webm" \
    -vf mpdecimate -fps_mode vfr -c:v libvpx-vp9 -b:v 400k \
    -force_key_frames "expr:gte(t,n_forced*2)" \
    -deadline good -cpu-used 6 -row-mt 1 -c:a copy "$FX/vfr.webm"
  rm -f "$FX/held.webm"
fi

# What the fixture came out as, and a hold well into it for the ranges to be
# aimed at. Asked rather than assumed: where the pictures land is the
# encoder's business and the test has no business guessing it.
read -r NPIC LONGEST HOLD_AT HOLD_FOR <<VFRPROBE
$(python3 tests/vfr_holds.py "$FX/vfr.webm")
VFRPROBE
echo "vfr fixture: $NPIC pictures, longest hold ${LONGEST}s, aiming at the ${HOLD_FOR}s one at ${HOLD_AT}s"
awk -v h="$LONGEST" 'BEGIN{ exit !(h > 0.5) }' || {
  echo "the fixture did not come out variable enough to test with" >&2; exit 2;
}

# A 23.976 recording with bursts of 59.94 in it, which is what a downloaded
# programme looks like: coded at 120 and thinned to every fifth picture, or
# every second picture for the last three tenths of every twenty seconds. The
# timestamps are left where they fall, so the container ends up declaring 24
# and averaging over it -- which is the only thing SmartCut can see before it
# writes a frame, and what it now acts on.
if [ ! -f "$FX/dense.mp4" ]; then
  ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i "testsrc2=size=320x240:rate=120:duration=40" \
    -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=40" \
    -shortest -filter:v "select=if(lt(mod(t\,20)\,19.7)\,not(mod(n\,5))\,not(mod(n\,2)))" \
    -fps_mode passthrough -c:v libx264 -preset veryfast -g 48 -keyint_min 48 \
    -sc_threshold 0 -b:v 600k -c:a aac -b:a 96k "$FX/dense.mp4"
fi

# The same shape in a container that will not say so, and rarer. Matroska
# carries one frame rate and libavformat reports it as both the declared rate
# and the average, so nothing about this file's own numbers gives it away --
# only a count of its gaps does. A tenth of a second of the fast stretch
# every thirty seconds puts those gaps at 0.9% of the whole, which is what a
# real recording of this shape measured (10 in 1446) and is under the share
# it takes to call a recording that merely *holds* a picture variable. The
# two sides of that question are asked differently for exactly this reason;
# a bar high enough for the one would drop pictures here.
#
# Built in two steps because both halves matter: the pictures are coded at
# 120 and thinned, and the WebM is written with the timestamps passed through
# and a millisecond time base -- without the second, ffmpeg's own encoder
# rounds the fast pictures onto a 41.7 ms grid and two of them collide, which
# is the very thing being tested for.
if [ ! -f "$FX/sparse.webm" ]; then
  ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i "testsrc2=size=320x240:rate=120:duration=60" \
    -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=60" \
    -shortest -filter:v "select=if(lt(mod(t\,30)\,29.9)\,not(mod(n\,5))\,not(mod(n\,2)))" \
    -fps_mode passthrough -c:v libx264 -preset veryfast -g 48 -keyint_min 48 \
    -sc_threshold 0 -b:v 500k -c:a aac -b:a 96k "$FX/sparse.mp4" \
    && ffmpeg -hide_banner -loglevel error -y -i "$FX/sparse.mp4" \
      -fps_mode passthrough -enc_time_base 1/1000 \
      -c:v libvpx-vp9 -b:v 500k -g 48 -keyint_min 48 \
      -deadline good -cpu-used 6 -row-mt 1 -c:a libopus -b:a 64k "$FX/sparse.webm" \
    || rm -f "$FX/sparse.webm"
fi

duration() { ffprobe -v error -show_entries format=duration -of csv=p=0 "$1"; }

# run <name> <fixture> <in> <out>
run() {
  local name=$1 src=$FX/$2 a=$3 b=$4 made=$OUT/${1// /_}.webm
  local err
  err=$("$CUT" "$src" --keep "$a-$b" -o "$made" 2>&1) || {
    bad "$name" "the cut failed: $(printf '%s' "$err" | tail -1)"; return;
  }
  ffmpeg -v error -c:v libvpx-vp9 -i "$made" -f null - 2>/dev/null || {
    bad "$name" "the output does not decode"; return;
  }
  local said
  said=$(python3 tests/vfr_placed.py "$src" "$made" "$a" "$b") || {
    bad "$name" "could not read the pictures back"; return;
  }
  case "$said" in
    ok\ *) ;;
    *) bad "$name" "${said#bad }"; return ;;
  esac
  local dur
  dur=$(duration "$made")
  awk -v d="$dur" -v a="$a" -v b="$b" 'BEGIN{ exit !(d >= (b-a) - 0.05 && d <= (b-a) + 0.10) }' || {
    bad "$name" "the cut lasts ${dur}s where $(awk -v a="$a" -v b="$b" 'BEGIN{printf "%.3f", b-a}')s was asked for"
    return
  }
  ok "$name" "${said#ok }, ${dur}s"
}

echo "running tests ..."
run "vfr mid-file"   vfr.webm 20 50
run "vfr from zero"  vfr.webm  0 20
run "cfr control"    cfr.webm 20 50

# The other way round: pictures closer together than the declared rate. The
# count is what matters here -- two pictures with nowhere to go used to become
# one -- and so is the spacing, which a timeline built on the average got
# wrong for every picture in the recording, not only the fast ones.
faster() {
  local name=$1 src=$FX/$2 a=$3 b=$4 made=$OUT/${1// /_}.${2##*.}
  [ -f "$src" ] || { printf "  SKIP  %-26s %s\n" "$name" "the fixture could not be made"; return; }
  local err said
  if err=$("$CUT" "$src" --keep "$a-$b" -o "$made" 2>&1); then
    said=$(python3 tests/vfr_gaps.py "$src" "$made" "$a" "$b")
    case "$said" in
      ok\ *) ok "$name" "${said#ok }" ;;
      *) bad "$name" "${said#bad }" ;;
    esac
  else
    bad "$name" "$(printf '%s' "$err" | tail -1)"
  fi
}

faster "faster than declared" dense.mp4  5 35
faster "rarer, and in a WebM" sparse.webm 5 55

# A range that *ends* inside a hold: its last picture stays up past the end
# of the range, so the range lasts as long as it was asked for only if that
# hold is counted.
run "ends inside a hold" vfr.webm 8 "$(awk -v a="$HOLD_AT" 'BEGIN{printf "%.3f", a+0.5}')"
# And one that *begins* inside a hold and runs long enough to have a copy in
# the middle, so both its seams sit on held pictures.
run "begins inside a hold" vfr.webm \
  "$(awk -v a="$HOLD_AT" 'BEGIN{printf "%.3f", a+0.4}')" \
  "$(awk -v a="$HOLD_AT" 'BEGIN{printf "%.3f", a+14.4}')"

# A range entirely inside one hold has no picture of its own. What belongs
# there is the picture that was already up, shown for the whole of it.
INSIDE_A=$(awk -v a="$HOLD_AT" -v h="$HOLD_FOR" 'BEGIN{ printf "%.3f", a + h * 0.25 }')
INSIDE_B=$(awk -v a="$HOLD_AT" -v h="$HOLD_FOR" 'BEGIN{ printf "%.3f", a + h * 0.75 }')
made=$OUT/inside.webm
want=$(awk -v a="$INSIDE_A" -v b="$INSIDE_B" 'BEGIN{ printf "%.3f", b-a }')
if err=$("$CUT" "$FX/vfr.webm" --keep "$INSIDE_A-$INSIDE_B" -o "$made" 2>&1); then
  n=$(ffprobe -v error -select_streams v -count_frames \
      -show_entries stream=nb_read_frames -of csv=p=0 "$made")
  d=$(duration "$made")
  if [ "$n" = "1" ] && awk -v d="$d" -v w="$want" 'BEGIN{ exit !(d >= w-0.05 && d <= w+0.10) }'; then
    ok "range inside one hold" "1 picture held for ${d}s (${want}s asked for)"
  else
    bad "range inside one hold" "$n picture(s), ${d}s, ${want}s asked for"
  fi
else
  bad "range inside one hold" "$(printf '%s' "$err" | tail -1)"
fi

# A constant rate with a dropout in it (pictures 101 to 127 of 240 missing).
# A cut that ends in the dropout ends on the picture after it: opened inside,
# the range after it put the last picture cut away back up for as long as the
# dropout ran. A range named with `--keep` opens on what is on screen there.
# lost.ts lost its sound there too. hole.ts has it whole, as a still has: a cut
# ends where it was asked to, none of that sound goes with it, and the picture
# on screen there is up for the rest of the stretch.
hole() {  # file, the sound's filter
  [ -f "$FX/$1" ] || ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i "testsrc2=size=320x240:rate=30000/1001:duration=8" \
    -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=8" \
    -vf "select='not(between(n,101,127))'" -af "$2" -fps_mode passthrough -shortest \
    -c:v libx264 -preset veryfast -g 30 -bf 2 -c:a aac "$FX/$1"
}
hole hole.ts anull
hole lost.ts "aselect='not(between(t,3.37,4.27))'"
HOLED=$(ffprobe -v error -select_streams v -count_frames \
        -show_entries stream=nb_read_frames -of csv=p=0 "$FX/hole.ts" | head -1 | tr -d ,)
RUN=$(awk -v n="$HOLED" 'BEGIN{printf "%.3f", (n+27)*1001/30000}')
over() {  # name, option, range, pictures, seconds, file
  local made="$OUT/hole.ts" n d
  if ! err=$("$CUT" "$FX/${6:-lost.ts}" "$2" "$3" -o "$made" 2>&1); then
    bad "$1" "$(printf '%s' "$err" | tail -1)"; return
  fi
  n=$(ffprobe -v error -select_streams v -count_frames \
      -show_entries stream=nb_read_frames -of csv=p=0 "$made" | head -1 | tr -d ,)
  d=$(duration "$made")
  if [ "$n" = "$4" ] && awk -v d="$d" -v w="$5" 'BEGIN{ exit !(d >= w-0.1 && d <= w+0.1) }'; then
    ok "$1" "$n pictures, ${d}s"
  else
    bad "$1" "$n picture(s) for $4, ${d}s for $5"
  fi
}
over "a cut up to a dropout" --cut 3.003-3.369367 $((HOLED-11)) "$(awk -v r="$RUN" 'BEGIN{print r-1.267}')"
over "a cut ending inside one" --cut 3.003-3.8 $((HOLED-11)) "$(awk -v r="$RUN" 'BEGIN{print r-1.267}')"
over "its sound whole, up to it" --cut 3.003-3.369367 $((HOLED-10)) "$(awk -v r="$RUN" 'BEGIN{print r-0.366}')" hole.ts
over "its sound whole, inside" --cut 3.003-3.8 $((HOLED-10)) "$(awk -v r="$RUN" 'BEGIN{print r-0.797}')" hole.ts
over "a cut wholly inside one" --cut 3.5-3.8 $((HOLED+1)) "$(awk -v r="$RUN" 'BEGIN{print r-0.3}')"
over "--keep opening inside one" --keep 3.369367-7 83 3.64
over "the same, its sound whole" --keep 3.369367-7 83 3.64 hole.ts

# A clip split between two pictures: the second edit opens inside a picture,
# which libavformat stamps ahead of the last one of the first. Written so, the
# times went back once, and everything after the joint was shown out of place.
if [ ! -f "$FX/split.mov" ]; then
  ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i "testsrc2=size=320x240:rate=25:duration=5" \
    -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=5" \
    -c:v libx264 -preset veryfast -g 250 -bf 2 -video_track_timescale 12800 -c:a aac "$FX/whole.mov"
  python3 - "$FX/whole.mov" "$FX/split.mov" <<'PY'
import struct, sys
d = bytearray(open(sys.argv[1], 'rb').read())
u32 = lambda o: struct.unpack('>I', d[o:o + 4])[0]
def kids(at, kind):
    o, end, found = at + 8, at + u32(at), []
    while o < end:
        if d[o + 4:o + 8] == kind: found.append(o)
        o += u32(o)
    return found
o = 0
while d[o + 4:o + 8] != b'moov': o += u32(o) or len(d)  # moov is last: no offset moves
moov, edits = o, [(0.64, 2.126), (1.7, 4.6)]
scale = u32(kids(moov, b'mvhd')[0] + 20)
for trak in reversed(kids(moov, b'trak')):
    clock = u32(kids(kids(trak, b'mdia')[0], b'mdhd')[0] + 20)
    old = kids(trak, b'edts'); at = old[0] if old else trak + 8 + u32(trak + 8)
    size = u32(at) if old else 0
    first = max(0, struct.unpack('>i', d[at + 28:at + 32])[0]) if old else 0
    body = b''.join(struct.pack('>IiI', round((b - a) * scale), first + round(a * clock), 1 << 16) for a, b in edits)
    new = struct.pack('>I4sI4sII', 24 + len(body), b'edts', 16 + len(body), b'elst', 0, len(edits)) + body
    d[at:at + size] = new
    for box in (moov, trak): d[box:box + 4] = struct.pack('>I', u32(box) + len(new) - size)
open(sys.argv[2], 'wb').write(d)
PY
fi
for ext in mp4 mov mkv ts; do
  name="a clip split inside a picture, .$ext"; made="$OUT/split.$ext"
  if ! err=$("$CUT" "$FX/split.mov" --keep 0.5-99 -o "$made" 2>&1); then
    bad "$name" "$(printf '%s' "$err" | tail -1)"; continue
  fi
  # As FFmpeg shows them: count, times that do not go on, widest gap.
  got=$(ffmpeg -nostdin -hide_banner -copyts -i "$made" -map 0:v:0 -vf showinfo -fps_mode passthrough -f null - 2>&1 |
        grep -o ' pts_time:[0-9.-]*' | cut -d: -f2 |
        awk 'NR>1{ if($1<=p) b++; if($1-p>w) w=$1-p } {p=$1} END{printf "%d %d %d", NR, b, w*1000+0.5}')
  set -- $got
  if [ "$1" -gt 90 ] && [ "$2" = 0 ] && [ "$3" -le 45 ]; then ok "$name" "$1 pictures, widest gap ${3}ms"
  else bad "$name" "$1 pictures, $2 going back, widest gap ${3}ms"; fi
done

# **A recording that mostly stands still, coded in key pictures alone or in
# open GOPs.** Its average frame is several of the pictures that come while
# something moves. Within half of one lay the key picture before the entry
# point, and the copy began there, a picture early and late against its sound;
# within a quarter of one lay an open GOP's last leading picture, which went in
# as well and put the ones after it on the wrong instants.
echo "mostly still: every picture a key, and open GOPs"
still() {  # file, pictures a second, seconds held every 50, encoder options
  [ -f "$FX/$1" ] || ffmpeg -nostdin -hide_banner -loglevel error -y \
    -f lavfi -i testsrc2=s=320x180:r=30:d=10 -frames:v 240 \
    -vf "settb=1/30000,setpts='(N/$2+$3*floor(N/50))*30000'" \
    -fps_mode passthrough -enc_time_base 1/30000 -video_track_timescale 30000 "${@:4}" "$FX/$1"
}
still keys.mov 30 3 -c:v mjpeg -q:v 4
still keys.mp4 30 3 -c:v libx264 -preset veryfast -g 1 -pix_fmt yuv420p
still open60.mp4 60 4 -c:v libx264 -preset veryfast -g 20 -bf 2 -x264-params open-gop=1:scenecut=0 -pix_fmt yuv420p
[ -f "$FX/keys.mkv" ] || ffmpeg -nostdin -hide_banner -loglevel error -y -i "$FX/keys.mov" -c copy "$FX/keys.mkv"
# Bounds between two pictures, so that no rounding decides.
for job in "keys.mov 0.29 99 mov" "keys.mov 0.29 99 mkv" "keys.mp4 0.29 99 mp4" "keys.mkv 0.29 99 mkv" \
           "keys.mp4 0.39 3.19 ts" "open60.mp4 0.59 14.01 mp4" "open60.mp4 0.59 14.01 mkv"; do
  set -- $job
  name="$1 from $2, .$4"; made="$OUT/still.$4"; rm -f "$made"
  want=$(ffprobe -v error -select_streams v:0 -show_entries packet=pts_time -of csv=p=0 "$FX/$1" |
         awk -F, -v a="$2" -v b="$3" '$1>=a && $1<b' | wc -l)
  said=$("$CUT" "$FX/$1" --keep "$2-$3" -o "$made" --verify 2>&1); rc=$?
  got=$(ffprobe -v error -select_streams v:0 -count_frames -show_entries stream=nb_read_frames -of csv=p=0 "$made" 2>/dev/null | tr -d ',\r' | head -1)
  if [ "$rc" = 0 ] && [ "$got" = "$want" ] && ! grep -q "MISMATCH" <<<"$said"; then ok "$name" "$got pictures, the source's"
  else bad "$name" "${got:-no} pictures for $want: $(grep -m1 'MISMATCH\|^Error' <<<"$said")"; fi
done

# A recording of key pictures only whose last one has no length of its own is as
# long as that picture's time, cut to a microsecond: a copy to the end stopped
# at that picture, or took it, by how the time happened to round.
for step in "N/60+4*floor(N/50)" "N/30+9*floor(N/50)" "N/60+3.7*floor(N/37)"; do
  for ext in mov mp4; do
    ffmpeg -nostdin -v error -y -f lavfi -i testsrc2=s=160x120:r=30:d=8 -vf "settb=1/60000,setpts='($step)*60000'" \
      -fps_mode passthrough -enc_time_base 1/60000 -video_track_timescale 60000 \
      -c:v libx264 -preset ultrafast -g 1 "$OUT/keys.$ext"
    rm -f "$OUT/keys.cut.$ext"
    "$CUT" "$OUT/keys.$ext" --keep 0-999 -o "$OUT/keys.cut.$ext" >/dev/null 2>&1
    want=$(ffprobe -v error -count_packets -select_streams v -show_entries stream=nb_read_packets -of csv=p=0 "$OUT/keys.$ext")
    got=$(ffprobe -v error -count_packets -select_streams v -show_entries stream=nb_read_packets -of csv=p=0 "$OUT/keys.cut.$ext" 2>/dev/null)
    if [ -n "$got" ] && [ "$got" = "$want" ]; then ok "last of all keys, .$ext" "$got pictures"
    else bad "last of all keys, .$ext" "${got:-no} pictures of $want"; fi
  done
done

echo "=== $pass passed, $fail failed ==="
[ "$fail" -eq 0 ]
