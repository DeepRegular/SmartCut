#!/usr/bin/env bash
# Smart rendering, codec by codec.
#
# Smart mode re-encodes the frames a boundary falls inside and copies every
# other frame. Whether that can be done at all turns on one thing: a packet
# the encoder makes has to cover exactly the samples the frame it replaces
# covered. AAC's encoder delays its output by a whole frame, so its packets
# land on the recording's own grid and always did. **Every other encoder
# here delays by part of a frame** -- AC-3 by 256 samples of 1536, MP2 by
# 481 of 1152 -- and its packets used to be discarded, which left those
# codecs copied, boundaries and all.
#
# They are fed a lead-in now (see `audio::lead_in`), so this asks the same
# three questions of each codec:
#
#   * were the boundary frames re-encoded at all,
#   * is what lies past the cut inside the last of them silent, and
#   * is the sound still where it was -- which is the question a lead-in got
#     wrong would answer badly, since a patch built from the wrong samples
#     lands the whole frame somewhere else.
set -u
cd "$(dirname "$0")/.."
BIN=rust/target/release/smartcut
FX="${TMPDIR:-/tmp}/smartcut-fixtures"
OUT="${TMPDIR:-/tmp}/smartcut-audio-smart"
mkdir -p "$OUT" "$FX"
[ -x "$BIN" ] || { echo "build first: (cd rust && cargo build --release)" >&2; exit 2; }

pass=0; fail=0
ok()   { printf "  ok    %-46s %s\n" "$1" "${2:-}"; pass=$((pass+1)); }
bad()  { printf "  FAIL  %-46s %s\n" "$1" "${2:-}"; fail=$((fail+1)); }
same() { if [ "$2" = "$3" ]; then ok "$1" "$2"; else bad "$1" "want [$2], got [$3]"; fi; }

# How many samples each codec puts in a frame, which is the unit everything
# below is measured in.
frame_of_aac=1024; frame_of_ac3=1536; frame_of_eac3=1536; frame_of_mp2=1152

# A tone that never stops, so that anything left past the cut is audible.
# Two channels of it, at a level nothing here can mistake for silence.
if [ ! -f "$FX/tone.ts" ]; then
  echo "generating the tone fixture ..."
  ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i "testsrc=size=640x360:rate=30:duration=20" \
    -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=20" \
    -filter_complex "[1:a]aformat=channel_layouts=stereo,volume=0.5[a]" \
    -map 0:v -map "[a]" -c:v mpeg2video -g 15 -keyint_min 15 -b:v 2000k \
    -c:a pcm_s16le -f nut "$FX/tone.nut" || exit 2
  ffmpeg -hide_banner -loglevel error -y -i "$FX/tone.nut" \
    -c:v copy -c:a aac -b:a 192k -f mpegts "$FX/tone.ts" || exit 2
fi
# And the impulse fixture the sync suite uses, in a transport stream so that
# every codec below can be written into one.
if [ ! -f "$FX/clicks.nut" ]; then
  echo "generating the click fixture ..."
  ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i "testsrc=size=640x360:rate=30:duration=30" \
    -f lavfi -i "aevalsrc=if(lt(mod(t\,0.5)\,0.002)\,0.9\,0):s=48000:d=30" -shortest \
    -c:v mpeg2video -g 15 -keyint_min 15 -b:v 2000k \
    -c:a pcm_s16le -f nut "$FX/clicks.nut" || exit 2
fi

# The fixture written with one codec's sound, in whichever container the
# name asks for.
clip() { # <source.nut> <codec> <out.ts|out.mp4>
  local fmt=mpegts
  [ "${3##*.}" = mp4 ] && fmt=mp4
  ffmpeg -hide_banner -loglevel error -y -i "$1" -c:v copy -c:a "$2" -b:a 256k \
    -ac 2 -ar 48000 -f "$fmt" "$3"
}

echo "running audio smart rendering tests ..."
for codec in aac ac3 eac3 mp2; do
  eval "frame=\$frame_of_$codec"
  src="$OUT/tone-$codec.ts"
  clip "$FX/tone.nut" "$codec" "$src" || { bad "$codec fixture" "ffmpeg"; continue; }

  # One range, both edges off the SOUND frame grid on purpose, and on
  # pictures: a range's sound runs from its first picture to the end of its
  # last, so an edge between pictures would move the sound's end and this
  # test would measure that instead. Where the pictures sit depends on the
  # codec (its priming moves the file's start), so the edges are the 39th
  # and 348th picture of this fixture, about 1.3 s and 11.6 s in.
  pic0=$(python3 -c '
import json, subprocess, sys
r = lambda *a: json.loads(subprocess.run(["ffprobe", "-v", "error", "-of", "json", *a, sys.argv[1]],
                                         capture_output=True, text=True).stdout)
start = float(r("-show_entries", "format=start_time")["format"]["start_time"])
pts = min(float(p["pts_time"]) for p in r("-select_streams", "v:0", "-read_intervals", "%+2",
                                           "-show_entries", "packet=pts_time")["packets"])
print(f"{(pts - start) % (1 / 30):.6f}")' "$src")
  edges=$(python3 -c "o=$pic0; print(f'{o + 39/30:.4f}-{o + 348/30:.4f}')")
  for mode in copy smart; do
    SMARTCUT_DEBUG=1 "$BIN" "$src" --keep "$edges" --audio-mode "$mode" \
      -o "$OUT/$codec-$mode.ts" >"$OUT/$codec-$mode.log" 2>&1 \
      || bad "$codec $mode ran" "$(tail -2 "$OUT/$codec-$mode.log")"
  done

  # --- were the boundary frames re-encoded at all -------------------------
  prepared=$(sed -n 's/.*audio 0x[0-9a-f]*: \([0-9]*\) frame(s) prepared.*/\1/p' \
    "$OUT/$codec-smart.log" | head -1)
  if [ "${prepared:-0}" -ge 2 ]; then
    ok "$codec: the boundary frames are re-encoded" "$prepared frames"
  else
    bad "$codec: the boundary frames are re-encoded" \
      "${prepared:-none} -- $(grep -m1 'note:' "$OUT/$codec-smart.log")"
  fi
  same "$codec: and nothing said it could not be" "0" \
    "$(grep -c "copied, boundaries and all" "$OUT/$codec-smart.log")"

  # --- is what lies past the cut silent -----------------------------------
  # The last frame of the cut reaches past the range's end, and what fills
  # the rest of it is the material the cut was made to get rid of. Copied,
  # that is the tone still going; patched, it is silence. Measured over the
  # last eighth of a frame, which is inside the masked stretch wherever the
  # cut landed inside it.
  tail_n=$((frame / 8))
  # How long the cut's sound is, in samples. Decoded rather than asked of
  # the container: what is being measured is where the last frame ends, and
  # a transport stream's own duration is a timestamp rather than a count.
  len=$(( $(ffmpeg -v error -i "$OUT/$codec-copy.ts" -vn -ac 2 -ar 48000 \
              -f s16le - | wc -c) / 4 ))
  copy_tail=$(python3 tests/bd_audio.py peak "$OUT/$codec-copy.ts" 2 \
    "$((len - tail_n))" "$len")
  smart_tail=$(python3 tests/bd_audio.py peak "$OUT/$codec-smart.ts" 2 \
    "$((len - tail_n))" "$len")
  # And the sound a whole frame earlier, which is inside the range and must
  # be the recording's own either way.
  kept=$(python3 tests/bd_audio.py peak "$OUT/$codec-smart.ts" 2 \
    "$((len - frame * 3))" "$((len - frame * 2))")
  if [ "$copy_tail" -gt 1000 ] && [ "$smart_tail" -lt 300 ]; then
    ok "$codec: past the cut is silenced" "copy $copy_tail -> smart $smart_tail"
  else
    bad "$codec: past the cut is silenced" "copy $copy_tail -> smart $smart_tail"
  fi
  if [ "$kept" -gt 1000 ]; then
    ok "$codec: and what is kept is not" "peak $kept"
  else
    bad "$codec: and what is kept is not" "peak $kept"
  fi

  # --- the fade at a seam -------------------------------------------------
  # Asked of the same tone, which is what makes the shape of the fade
  # readable: level, down to nothing at the join, and back to level. See
  # `audio_fade.py` for what is actually measured, and why the frame at the
  # join is the one worth a test of its own.
  "$BIN" "$src" --cut 8-12 --audio-fade 1.0 -o "$OUT/$codec-fade.ts" \
    >"$OUT/$codec-fade.log" 2>&1 \
    || bad "$codec fade ran" "$(tail -2 "$OUT/$codec-fade.log")"
  res=$(python3 tests/audio_fade.py "$OUT/$codec-fade.ts" 1.0)
  if [[ "$res" == OK* ]]; then
    ok "$codec: the seam fades away and comes back" "${res#OK|}"
  else
    bad "$codec: the seam fades away and comes back" "${res#BAD|}"
  fi

  # --- is the sound still where it was ------------------------------------
  # The impulses say so to the sample. A patch built from the wrong samples
  # -- which is what a lead-in of the wrong length produces -- moves the
  # frame it replaces, and a moved impulse is what shows up here.
  #
  # In an MP4, because that is the container the impulse suite measures
  # against: a transport stream carries a clock that starts where the
  # broadcaster left it, and `audio_sync.py` reads a file's own start as
  # priming to be added to every click. Which it is, in an MP4. In a
  # transport stream it is 1.4 seconds of nothing to do with the sound, and
  # every click comes out that much late. What is being asked here is about
  # the frames, not the container, and it is asked of every codec alike.
  csrc="$OUT/clicks-$codec.mp4"
  clip "$FX/clicks.nut" "$codec" "$csrc" || { bad "$codec click fixture" "ffmpeg"; continue; }
  "$BIN" "$csrc" --keep 1.3-5.7 --keep 9.1-14.3 --keep 21.7-27.9 --audio-mode smart \
    -o "$OUT/clicks-$codec-cut.mp4" >"$OUT/clicks-$codec-cut.log" 2>&1
  res=$(OUT="$OUT/clicks-$codec-cut.mp4" SRC="$csrc" SMARTCUT_FRAME="$frame" \
        RANGES="1.3-5.7,9.1-14.3,21.7-27.9" python3 tests/audio_sync.py)
  if [[ "$res" == OK* ]]; then
    ok "$codec: the sound is where it was" "${res#OK|}"
  else
    bad "$codec: the sound is where it was" "${res#BAD|}"
  fi
done

# --- MP3: what the first copied frames look for in front of them ----------
# At a rate with room behind the frame in front of them, and at one without.
for rate in 64k 192k; do
  src="$OUT/mp3-$rate.mkv"
  ffmpeg -nostdin -y -v error -f lavfi -i testsrc2=s=160x120:r=25:d=20 \
    -f lavfi -i "anoisesrc=r=48000:d=20:c=pink:seed=3,volume='0.2+0.7*abs(sin(2*t))':eval=frame" \
    -c:v libx264 -preset ultrafast -g 12 -c:a libmp3lame -ac 2 -b:a "$rate" "$src" \
    || { bad "mp3 $rate fixture" "ffmpeg"; continue; }
  for how in "--audio-fade 0" "--audio-fade 0.1" "--sound-only"; do
    # shellcheck disable=SC2086
    "$BIN" "$src" --keep 1.013-3.3 --keep 4.21-6.04 --keep 6.5-9.777 --keep 11.1-13.35 \
      --keep 15.03-18 $how -o "$OUT/mp3-$rate-cut.mkv" >"$OUT/mp3-$rate.log" 2>&1 \
      || bad "mp3 $rate $how ran" "$(tail -2 "$OUT/mp3-$rate.log")"
    res=$(python3 tests/mp3_seams.py "$src" "$OUT/mp3-$rate-cut.mkv")
    if [[ "$res" == OK* ]]; then
      ok "mp3 $rate $how: copied frames keep their sound" "${res#OK|}"
    else
      bad "mp3 $rate $how: copied frames keep their sound" "${res#BAD|}"
    fi
  done
done

# --- MP3 decoded: the first frames of a range, from their own bytes -------
# A VBR track, whose small frames point back over many, and a slow one.
for enc in "-q:a 4" "-b:a 32k"; do
  src="$OUT/mp3-afresh.mkv"
  # shellcheck disable=SC2086
  ffmpeg -nostdin -y -v error -f lavfi -i testsrc2=s=160x120:r=25:d=20 \
    -f lavfi -i "aevalsrc='0.35*sin(2*PI*(300+40*t)*t)+(0.1+0.4*gt(mod(t,1.3),0.8))*(random(0)-0.5)':d=20:s=48000" \
    -c:v libx264 -preset ultrafast -g 12 -c:a libmp3lame -ac 2 $enc "$src" \
    || { bad "mp3 $enc fixture" "ffmpeg"; continue; }
  "$BIN" "$src" --keep 1.013-3.3 --keep 4.21-6.44 --keep 6.6-8.81 --keep 11.1-13.35 \
    --keep 15.03-17.3 --sound-only -o "$OUT/mp3-afresh.wav" >"$OUT/mp3-afresh.log" 2>&1 \
    || bad "mp3 $enc to .wav ran" "$(tail -2 "$OUT/mp3-afresh.log")"
  res=$(python3 tests/mp3_afresh.py "$src" "$OUT/mp3-afresh.wav" 5)
  if [[ "$res" == OK* ]]; then
    ok "mp3 $enc decoded: every range opens on its own sound" "${res#OK|}"
  else
    bad "mp3 $enc decoded: every range opens on its own sound" "${res#BAD|}"
  fi
done

# --- MP3 that stops before the pictures: its last frame in its own place --
# A frame is kept back for the next one's bytes, and with no next one it was
# written at the end of the file, 28 s behind the pictures beside it.
src="$OUT/mp3-stops.mkv"
# The two encoded apart: in one go ffmpeg stores the encoder's last four frames
# as late as that itself.
ffmpeg -nostdin -y -v error -f lavfi -i testsrc2=s=160x120:r=25:d=60 \
  -c:v libx264 -preset ultrafast -g 12 "$OUT/mp3-stops-v.mkv" &&
  ffmpeg -nostdin -y -v error -f lavfi -i "sine=r=48000:d=20" \
    -c:a libmp3lame -ac 2 "$OUT/mp3-stops-a.mkv" &&
  ffmpeg -nostdin -y -v error -i "$OUT/mp3-stops-v.mkv" -i "$OUT/mp3-stops-a.mkv" \
    -map 0:v -map 1:a -c copy "$src" || bad "mp3 that stops fixture" "ffmpeg"
for ext in mkv mp4 avi; do
  "$BIN" "$src" --keep 5.2-15.1 --keep 17.3-58 -o "$OUT/mp3-stops-cut.$ext" >"$OUT/mp3-stops.log" 2>&1 \
    || bad "mp3 that stops to .$ext ran" "$(tail -2 "$OUT/mp3-stops.log")"
  late=$(ffprobe -v error -show_entries packet=stream_index,dts_time,pos -of csv=p=0 "$OUT/mp3-stops-cut.$ext" | python3 -c '
import sys
r = [l.strip().split(",")[:3] for l in sys.stdin]
r = sorted((int(p), int(i), float(t)) for i, t, p in r if t != "N/A" and p not in ("N/A", ""))
seen, late, sounds = -1.0, 0.0, 0
for _, i, t in r:
    if i == 0:
        seen = max(seen, t)
    else:
        sounds += 1
        late = max(late, seen - t)
print(round(late, 2) if sounds > 100 else "none")')
  if [ "$late" != none ] && python3 -c "import sys; sys.exit(not float(sys.argv[1]) < 2)" "${late:-99}"; then
    ok "mp3 that stops, .$ext: stored beside its pictures" "$late s behind at the most"
  else
    bad "mp3 that stops, .$ext: stored beside its pictures" "$late s behind"
  fi
done

# --- Opus decoded: a quiet range after a loud one opens quiet -------------
# An Opus frame is coded as what changed since the one before it. Copied after
# a cut it follows the end of the range before instead: loud there, quiet here,
# and the first of the quiet range came out many times too loud. Half a second
# of noise and tone, one of a steady quiet tone, over and over; every range ends
# in the one and opens in the other.
for enc in "-ac 2 -b:a 96k" "-ac 1 -b:a 24k -application voip" "-ac 2 -b:a 96k -frame_duration 10" \
           "-ac 2 -b:a 96k -frame_duration 60"; do
  src="$OUT/opus-afresh.mkv"
  # shellcheck disable=SC2086
  ffmpeg -nostdin -y -v error -f lavfi -i testsrc2=s=160x120:r=25:d=32 -f lavfi -i \
    "aevalsrc='if(lt(mod(t,1.5),0.5),0.45*sin(2*PI*900*t)+0.35*sin(2*PI*5300*t)+0.3*(random(0)-0.5),0.02*sin(2*PI*700*t)+0.01*sin(2*PI*6100*t))':d=32:s=48000" \
    -c:v libx264 -preset ultrafast -g 12 -c:a libopus $enc "$src" \
    || { bad "opus $enc fixture" "ffmpeg"; continue; }
  keeps=()
  for k in $(seq 0 9); do
    # From 0.8-ish into one period to 0.3 into the one after.
    keeps+=(--keep "$(awk -v k="$k" 'BEGIN { a = k * 3 + 0.8 + k * 0.04; printf "%.3f-%.3f", a, k * 3 + 1.8 }')")
  done
  "$BIN" "$src" "${keeps[@]}" --sound-only -o "$OUT/opus-afresh.mka" >"$OUT/opus-afresh.log" 2>&1 \
    || bad "opus $enc ran" "$(tail -2 "$OUT/opus-afresh.log")"
  res=$(ffmpeg -nostdin -v error -i "$OUT/opus-afresh.mka" -ac 1 -ar 48000 -f s16le - | python3 -c '
import array, sys
y = array.array("h", sys.stdin.buffer.read())
def rms(a): return (sum(v * v for v in y[a:a + 240]) / 240) ** 0.5
at, seams = 0.0, []
for k in range(9):
    at += 1.0 - k * 0.04
    s = int(at * 48000)
    # What is left of the loud end is over a frame past the seam at the most.
    quiet = sorted(rms(s + n) for n in range(9600, 14400, 240))[10]
    seams.append(max(rms(s + n) for n in range(int(sys.argv[1]), 7200, 240)) / max(quiet, 1))
worst = max(seams)
print(("OK" if len(y) > 300000 and worst < 2 else "BAD") + "|%.1f times its level at the worst of 9 seams" % worst)' \
    "$(case "$enc" in *60*) echo 4800;; *) echo 1200;; esac)")
  if [[ "$res" == OK* ]]; then
    ok "opus ${enc#-ac } after a loud end opens quiet" "${res#OK|}"
  else
    bad "opus ${enc#-ac } after a loud end opens quiet" "${res#BAD|}"
  fi
done

echo
echo "$pass passed, $fail failed"
[ "$fail" -eq 0 ]
