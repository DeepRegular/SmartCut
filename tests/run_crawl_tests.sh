#!/usr/bin/env bash
# Whether a broadcast's crawl (文字スーパー) is in the cut.
#
# Its packets carry no time. Up to 0.9.17 the cut declared the stream, counted
# it as carried and wrote none of it: every caption packet without a time was
# passed over. On synthetic material throughout -- see `crawl.py`.
set -u
cd "$(dirname "$0")/.."
BIN="${SMARTCUT_BIN:-rust/target/release/smartcut}"
WORK="${TMPDIR:-/tmp}/smartcut-crawl"
mkdir -p "$WORK"
[ -x "$BIN" ] || { echo "build first: (cd rust && cargo build --release)" >&2; exit 2; }

pass=0; fail=0
make() { # name size GOP
  ffmpeg -nostdin -y -v error -f lavfi -i "testsrc2=s=$2:r=25:d=60" \
    -f lavfi -i "sine=d=60" -c:v mpeg2video -g "${3:-12}" -bf 2 -b:v 1M -c:a mp2 -f mpegts "$WORK/$1.plain.ts"
  python3 tests/crawl.py add "$WORK/$1.plain.ts" "$WORK/$1.ts"
}
# What the crawl of the cut $1 says, its management data left out: each
# statement's kind and the second it goes up in. Every packet has to have been
# sent with no time, as a broadcast sends it, and the first has to be
# management data.
said() {
  python3 tests/crawl.py read "$1" | awk '
    $2 != "0xbf" { print "timed"; exit }
    NR == 1 && $3 != "management" { print "unmanaged"; exit }
    $3 != "management" { printf "%s%s@%d", n++ ? " " : "", $3, $1 + 0.5 }'
}
check() { # name wanted out args...
  local name=$1 want=$2 out="$WORK/$3"; shift 3
  "$BIN" "$@" -o "$out" >"$WORK/log" 2>&1 </dev/null
  local got; got=$(said "$out" 2>&1)
  if [ "$got" = "$want" ]; then
    printf "  ok    %-34s %s\n" "$name" "$got"; pass=$((pass+1))
  else
    printf "  FAIL  %-34s %s (want %s)\n" "$name" "$got" "$want"; fail=$((fail+1))
  fi
}
make a 720x480; make b 640x360
A="$WORK/a.ts"; B="$WORK/b.ts"

echo "文字スーパーが出力に入っているか"
check "one range"               "line@3" one.ts "$A" --keep 3-10
check "one range, .m2ts"        "line@3" one.m2ts "$A" --keep 3-10
check "the muxer's own tables"  "line@3" muxer.ts "$A" --keep 3-10 --tables muxer
# The line is up when the second range opens, and is put up again there.
check "a range opening on it"   "line@3 clear@7 line@7" up.ts "$A" --keep 3-10 --keep 14.3-20
# Too far on for the look back: what the first range left up comes down.
check "a range long after it"   "line@3 clear@7" far.ts "$A" --keep 3-10 --keep 50.3-55
check "a join"                  "line@3 clear@7 line@13" join.ts "$A" --keep 3-10 --join "$A"
check "a join of another size"  "line@3 clear@7 line@13" conform.ts "$A" --keep 3-10 --join "$B"
check "a cut of a cut"          "line@1" again.ts "$WORK/one.ts" --keep 2.2-6
# The line it opens on lies inside the cut's first picture.
check "a cut opening on it"     "line@0" open.ts "$A" --keep 8-14
check "and a cut of that"       "line@0" open2.ts "$WORK/open.ts" --keep 1-4
# A disc is written without it, map and all, and with the captions beside it.
python3 tests/add_captions.py "$WORK/a.plain.ts" "$WORK/c.plain.ts" >/dev/null
python3 tests/crawl.py add "$WORK/c.plain.ts" "$WORK/both.ts"
texts() { # name wanted FILE
  local got; got=$("$BIN" "$3" 2>&1 </dev/null | grep -oE '^(caption|crawl)' | paste -sd' ')
  got="$(ffprobe -v error -show_entries stream=index "$3" | grep index= | sort -u | wc -l) streams, $got"
  if [ "$got" = "$2" ]; then
    printf "  ok    %-34s %s\n" "$1" "$got"; pass=$((pass+1))
  else
    printf "  FAIL  %-34s %s (want %s)\n" "$1" "$got" "$2"; fail=$((fail+1))
  fi
}
rm -rf "$WORK/disc"
"$BIN" "$WORK/both.ts" --keep 3-12 --bdav "$WORK/disc" >"$WORK/log" 2>&1 </dev/null
"$BIN" "$WORK/both.ts" --keep 3-12 -o "$WORK/both.m2ts" >/dev/null 2>&1 </dev/null
DISC_CLIP=$(find "$WORK/disc" -name "*.m2ts" | head -1)
texts "both kinds of text, .m2ts" "4 streams, caption crawl" "$WORK/both.m2ts"
texts "a disc keeps the captions only" "3 streams, caption" "$DISC_CLIP"
# What is sent well inside a GOP is not timed in front of the range.
make long 640x360 300
check "a GOP of 12 s"           "line@5" longcut.ts "$WORK/long.ts" --keep 1-10

echo "合格 $pass / 不合格 $fail"
[ "$fail" -eq 0 ]
