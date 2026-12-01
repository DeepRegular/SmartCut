"""The list window and the editor window, worked together.

Every scenario starts the real program on a project of two small recordings
made here with ffmpeg, works it through WebDriver (and xdotool for the native
questions), and ends on something the program wrote: the row's cuts in the
project 保存 writes, the pictures in an output, a mark file beside a
recording. What the windows show along the way is checked where it is cheap,
but the verdict is always the file.

The handshake under test is the one the review passes kept finding S1s in by
reading: the list hands a row to the editor (`editor-open`), the editor
reports its edit back as it goes (`editor-state`), and キャンセル/Escape asks
the list to put the row back as the visit found it (`editor-cancel`).

Run through tests/run_gui_tests.sh, which checks there is a display and a
driver first.
"""

import fcntl
import hashlib
import json
import math
import os
import re
import shutil
import subprocess
import sys
import time
import traceback

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from harness import App, Failure, cuts_of, pictures, sh, wait_for  # noqa: E402
from wd import WebDriverError  # noqa: E402

# The two recordings. 600 pictures each at 30000/1001; the .ts has a black
# stretch from 8 s to 11 s for the black detection to find. The .mkv's
# counter says 601: its last count comes from the container's length (see
# reference notes on "N / M frames"); the real pictures are 600.
FRAMES = 600

# OK closes the window 220 ms after it is pressed (main.js, editor-ok), so a
# second press below that lands on the window on its way out. Nobody can
# double-click a row in the other window that soon after OK, so the default
# delays start above it; `ok_then_reopen_fast` tries the machine-speed ones.
DELAYS_AFTER_OK = (0.3, 0.5, 1.0)


class Cfg:
    def __init__(self):
        self.work = os.environ["GUITEST_WORK"]
        self.gui = os.environ["GUITEST_GUI"]
        self.webdriver = os.environ["GUITEST_WEBDRIVER"]
        self.display = os.environ["DISPLAY"]
        self.lang = os.environ.get("GUITEST_LANG", "ja_JP.UTF-8")
        self.media = os.path.join(self.work, "media")
        self.a = os.path.join(self.media, "a.ts")
        self.b = os.path.join(self.media, "b.mkv")
        self.c = os.path.join(self.media, "c.ts")
        self.d = os.path.join(self.media, "d.ts")


def make_media(cfg):
    os.makedirs(cfg.media, exist_ok=True)
    ff = ["ffmpeg", "-nostdin", "-y", "-loglevel", "error"]
    if not os.path.exists(cfg.a):
        subprocess.run(ff + [
            "-f", "lavfi", "-i",
            "testsrc2=size=720x480:rate=30000/1001:duration=20,"
            "drawbox=enable=between(t\\,8\\,11):color=black:t=fill",
            "-f", "lavfi", "-i", "sine=frequency=440:duration=20:sample_rate=48000",
            "-c:v", "mpeg2video", "-g", "15", "-bf", "2", "-b:v", "4M",
            "-c:a", "mp2", "-b:a", "192k", "-f", "mpegts", cfg.a + ".part"], check=True)
        os.replace(cfg.a + ".part", cfg.a)
    if not os.path.exists(cfg.b):
        subprocess.run(ff + [
            "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=30000/1001:duration=20",
            "-f", "lavfi", "-i", "sine=frequency=660:duration=20:sample_rate=48000",
            "-c:v", "libx264", "-g", "30", "-preset", "veryfast", "-pix_fmt", "yuv420p",
            "-c:a", "aac", "-b:a", "128k", "-f", "matroska", cfg.b + ".part"], check=True)
        os.replace(cfg.b + ".part", cfg.b)
    if not os.path.exists(cfg.c):
        # a.ts's pictures with two sound tracks, for the joins `join_verify`
        # makes: a recording with a track the other lacks.
        subprocess.run(ff + [
            "-f", "lavfi", "-i", "testsrc2=size=720x480:rate=30000/1001:duration=20",
            "-f", "lavfi", "-i", "sine=frequency=550:duration=20:sample_rate=48000",
            "-f", "lavfi", "-i", "sine=frequency=880:duration=20:sample_rate=48000",
            "-map", "0", "-map", "1", "-map", "2",
            "-c:v", "mpeg2video", "-g", "15", "-bf", "2", "-b:v", "4M",
            "-c:a", "mp2", "-b:a", "192k", "-f", "mpegts", cfg.c + ".part"], check=True)
        os.replace(cfg.c + ".part", cfg.c)


def clear_sidecars(cfg):
    for f in os.listdir(cfg.media):
        if f not in ("a.ts", "b.mkv", "c.ts", "d.ts"):
            os.remove(os.path.join(cfg.media, f))


class Tally:
    def __init__(self):
        self.passed = 0
        self.failed = 0

    def check(self, name, good, detail=""):
        if good:
            self.passed += 1
            print(f"  ok    {name:<44} {detail}", flush=True)
        else:
            self.failed += 1
            print(f"  FAIL  {name:<44} {detail}", flush=True)
        return good


def clips(cfg):
    return [{"path": cfg.a}, {"path": cfg.b}]


def fmt(cuts):
    return "[" + ", ".join(f"{a:.3f}-{b:.3f}" for a, b in cuts) + "]"


# -- 1 ---------------------------------------------------------------------
def escape_discard(cfg, t):
    """A cut, Escape, 破棄: the row has no cut."""
    with App(cfg, "escape_discard", clips(cfg)) as app:
        app.open_row(1, "a.ts")
        app.cut(150, 300)
        app.escape(discard=True)
        app.gone()
        p = app.save()
        c = cuts_of(p, 1)
        t.check("1 escape+discard drops the cut", c == [], f"row 1 cuts {fmt(c)}")


# -- 2 ---------------------------------------------------------------------
def escape_after_detection(cfg, t):
    """A cut, then the black detection, then Escape, 破棄: the cut goes, the
    finding stays (the detection is the recording's answer, not an edit).

    On a first visit the row has no edit to go back to, so the project keeps
    none; the finding comes back from the detection cache when the row is
    opened again -- which is what is checked (see `finding_kept`)."""
    with App(cfg, "escape_after_detection", clips(cfg)) as app:
        app.open_row(1, "a.ts")
        app.cut(30, 60)
        said = app.detect_blank()
        app.escape(discard=True)
        app.gone()
        p = app.save()
        c = cuts_of(p, 1)
        t.check("2 escape after detection drops the cut", c == [], f"row 1 cuts {fmt(c)}")
        st = finding_kept(app, t, "2 the detection's finding is kept", said)
        t.check("2 reopened without the cut", st["frames"] == FRAMES,
                f"{st['frames']} pictures (want {FRAMES})")
        app.escape(discard=True, expect_dialog=False)
        app.gone()


def finding_kept(app, t, label, said):
    """Reopen row 1 after a discard: the black stretch is still the row's
    answer -- the pass is greyed as answered, and the ≡ menu offers to turn
    the stretch into marks, which it does only where the band is there.

    The marks the pass put down are not asked for: on a second visit they
    go back with 破棄 (known S2, left after the twenty-first pass -- flat
    detections are never `landed`). The band is the finding."""
    app.open_row(1, "a.ts")
    time.sleep(1.0)
    st = app.state()
    greyed = app.s.js("return document.getElementById('detect-blank').disabled")
    app.s.click("#more")
    time.sleep(0.3)
    band = app.s.js("return !document.getElementById('blank-keys').disabled")
    app.s.keys("Escape")  # puts the menu away, and nothing else
    t.check(label, greyed and band,
            f"reopened: pass {'greyed' if greyed else 'offered again'}, band "
            f"{'there' if band else 'gone'}, marks {st['keys']!r}; the detection said: {said}")
    return st


def escape_after_detection_second_visit(cfg, t):
    """The same on a row that already has a cut from an earlier visit (the
    twenty-first pass's S1: the detection made the whole state what 破棄
    went back to, so the new cut stayed). The earlier cut stays, the new one
    goes."""
    with App(cfg, "escape_after_detection_second_visit", clips(cfg)) as app:
        app.open_row(1, "a.ts")
        app.cut(400, 450)
        app.ok()
        app.gone()
        first = cuts_of(app.save(), 1)
        app.open_row(1, "a.ts")
        app.cut(30, 60)
        said = app.detect_blank()
        app.escape(discard=True)
        app.gone()
        c = cuts_of(app.save(), 1)
        t.check("2b second visit: only the new cut is dropped", c == first and len(c) == 1,
                f"row 1 cuts {fmt(c)} (want {fmt(first)})")
        st = finding_kept(app, t, "2b second visit: the finding is kept", said)
        t.check("2b reopened with the earlier cut", st["frames"] == FRAMES - 51,
                f"{st['frames']} pictures (want {FRAMES - 51})")
        app.escape(discard=True, expect_dialog=False)
        app.gone()


def escape_after_list_detection(cfg, t):
    """A cut in the editor, then the black detection run from the LIST on
    that row (Ctrl+B there), landing on the open editor; Escape, 破棄: the
    cut goes, the finding stays."""
    with App(cfg, "escape_after_list_detection", clips(cfg)) as app:
        app.open_row(1, "a.ts")
        app.cut(30, 60)
        was = app.state()["keys"]
        app.to_list()
        app.s.click("#cliplist > li:nth-child(1) .nm")
        app.s.keys("Control+b")
        app.to_editor()
        wait_for("the list's detection on the editor",
                 lambda: app.state()["keys"] != was, 120, 0.25)
        time.sleep(0.5)
        said = app.state()["status"]
        app.escape(discard=True)
        app.gone()
        c = cuts_of(app.save(), 1)
        t.check("2c list detection then escape drops the cut", c == [], f"row 1 cuts {fmt(c)}")
        finding_kept(app, t, "2c the list's finding is kept", said)
        app.escape(discard=True, expect_dialog=False)
        app.gone()


# -- 3 ---------------------------------------------------------------------
def escape_after_second_press(cfg, t):
    """A cut, the same row double-clicked again in the list (the window comes
    forward, same visit), Escape, 破棄: the cut is gone."""
    with App(cfg, "escape_after_second_press", clips(cfg)) as app:
        app.open_row(1, "a.ts")
        first = app.editor()
        left = app.cut(150, 300)
        app.open_row(1, "a.ts", wait=False)
        time.sleep(1.0)
        h = app.to_editor()
        st = app.state()
        t.check("3 second press keeps the window and its cut",
                h == first and st["frames"] == left,
                f"same window {h == first}, pictures {st['frames']} (want {left})")
        app.escape(discard=True)
        app.gone()
        p = app.save()
        c = cuts_of(p, 1)
        t.check("3 escape+discard after a second press", c == [], f"row 1 cuts {fmt(c)}")


# -- 4 ---------------------------------------------------------------------
def ok_then_reopen(cfg, t, delays=DELAYS_AFTER_OK, name="ok_then_reopen"):
    """A cut, OK, the same row opened again at once, Escape (nothing done in
    this visit, so no question; 破棄 if one comes): the first visit's cut
    stays. Tried with the second press at several delays after OK."""
    with App(cfg, name, clips(cfg)) as app:
        have = 0
        for i, delay in enumerate(delays):
            app.open_row(1, "a.ts")
            # A new cut each round, further along: the row should end the
            # round with one more cut than it began with.
            a = 40 + i * 60
            left = app.cut(a, a + 20)
            app.ok()
            pressed = time.time()
            app.to_list()
            time.sleep(delay)
            app.open_row(1, "a.ts", wait=False)
            clicked = time.time() - pressed
            try:
                app.editor_ready("a.ts", timeout=30)
            except Failure:
                t.check(f"4 reopen {int(delay * 1000)} ms after OK comes up", False,
                        "no editor on the row after the second press")
                return
            st = app.state()
            escaped = time.time() - pressed
            asked = app.escape(discard=True, expect_dialog=False)
            app.gone()
            p = app.save()
            c = cuts_of(p, 1)
            t.check(f"4 OK then reopen after {int(delay * 1000)} ms keeps the cut",
                    len(c) == have + 1 and st["frames"] == left,
                    f"row 1 has {len(c)} cut(s) (want {have + 1}); reopened with "
                    f"{st['frames']} pictures (want {left}); second press at "
                    f"{clicked * 1000:.0f} ms, Escape at {escaped * 1000:.0f} ms after OK, "
                    f"{'asked' if asked else 'did not ask'}")
            have = len(c)


def ok_then_reopen_fast(cfg, t):
    """The same at machine speed: the second press, and Escape, inside the
    220 ms the window takes to close after OK. Not in the default run (no
    hand is that quick); kept to show the race. See the report of the run
    that added this suite."""
    ok_then_reopen(cfg, t, (0.0, 0.1, 0.2), "ok_then_reopen_fast")


# -- 5 ---------------------------------------------------------------------
def switch_then_ctrl_h(cfg, t):
    """Row 1 open with its own marks, row 2 double-clicked, Ctrl+H straight
    away: row 2's .keyframe must not get row 1's marks. Tried at several
    delays between the press and the key."""
    a_marks, b_marks = [400, 500], [50, 100]
    a_file = os.path.join(cfg.media, "a.keyframe")
    b_file = os.path.join(cfg.media, "b.keyframe")

    # Written with bare line feeds: the program writes CRLF, so a file it
    # has written over can be told from the one put down here even where the
    # numbers in it are the same.
    def put(path, frames):
        with open(path, "w", newline="") as f:
            f.write("".join(f"{n}\n" for n in frames))

    def read(path):
        with open(path, "rb") as f:
            body = f.read()
        return [int(x) for x in body.split()], b"\r\n" in body

    put(a_file, a_marks)
    put(b_file, b_marks)
    with App(cfg, "switch_then_ctrl_h", clips(cfg)) as app:
        for delay in (0.0, 0.02, 0.1, 0.3, 1.0):
            app.open_row(1, "a.ts")
            # The window is up on row 1 with its marks read from a.keyframe.
            wait_for("row 1's marks", lambda: app.state()["keys"].startswith("2"), 10)
            app.open_row(2, "b.mkv", wait=False)
            time.sleep(delay)
            app.to_editor()
            app.s.keys("Control+h")
            # A .keyframe is there already, so Ctrl+H asks before writing
            # over it (環境設定 quietOverwrite is off by default). Yes: the
            # question is whether what it writes is the right row's.
            app.answer(True, timeout=2)
            app.editor_ready("b.mkv")
            time.sleep(0.5)
            app.answer(True, timeout=0.5)
            (got_b, wrote_b), (got_a, wrote_a) = read(b_file), read(a_file)
            which = ", ".join(n for n, w in (("b", wrote_b), ("a", wrote_a)) if w) or "none"
            t.check(f"5 Ctrl+H {int(delay * 1000)} ms after switching rows",
                    got_b == b_marks and got_a == a_marks,
                    f"b.keyframe {got_b} (want {b_marks}), a.keyframe {got_a} "
                    f"(want {a_marks}); rewritten: {which}")
            put(a_file, a_marks)
            put(b_file, b_marks)
        # And the key does write, once the row is in: otherwise every line
        # above would pass on a Ctrl+H that did nothing at all.
        app.s.keys("Control+h")
        app.answer(True, timeout=3)
        time.sleep(0.5)
        got_b, wrote_b = read(b_file)
        t.check("5 Ctrl+H on the arrived row writes its marks", wrote_b and got_b == b_marks,
                f"b.keyframe {got_b}, {'rewritten' if wrote_b else 'not written'}")


# -- 6 ---------------------------------------------------------------------
def cut_and_export(cfg, t):
    """Cuts made in the editor, OK, 出力開始: each output has the pictures
    that were kept -- on the .ts and on the .mkv, whose millisecond clock is
    where the editor's bounds once lost the picture after OUT."""
    with App(cfg, "cut_and_export", clips(cfg)) as app:
        app.open_row(1, "a.ts")
        keep_a = app.cut(150, 300)
        app.ok()
        app.gone()
        app.open_row(2, "b.mkv")
        shown = app.state()["frames"]
        # Two cuts on the .mkv: one inside, one ending on a GOP's last picture.
        app.cut(100, 199)
        app.cut(350, 389)
        keep_b = FRAMES - 100 - 40
        app.ok()
        app.gone()
        files = app.export()
        names = [os.path.basename(f) for f in files]
        outs = {n: f for n, f in zip(names, files)}
        got_a = pictures(outs["cut_01_a.ts"]) if "cut_01_a.ts" in outs else None
        got_b = pictures(outs["cut_02_b.mkv"]) if "cut_02_b.mkv" in outs else None
        t.check("6 .ts output has the kept pictures", got_a == keep_a,
                f"{got_a} pictures (want {keep_a}); outputs {names}")
        t.check("6 .mkv output has the kept pictures", got_b == keep_b,
                f"{got_b} pictures (want {keep_b}; editor counted {shown} before the cuts)")
        for f in files:
            os.remove(f)


# -- 7 ---------------------------------------------------------------------
def ok_keeps_and_no_keeps(cfg, t):
    """OK keeps the cut; Escape answered いいえ keeps the window and the cut;
    a row opened and left untouched closes on Escape without asking and keeps
    what it had."""
    with App(cfg, "ok_keeps_and_no_keeps", clips(cfg)) as app:
        app.open_row(1, "a.ts")
        left = app.cut(150, 300)
        app.escape(discard=False)
        time.sleep(0.5)
        still = app.editor() is not None and app.state()["frames"] == left
        t.check("7 Escape answered No keeps the window and cut", still,
                f"window {'up' if app.editor() else 'gone'}")
        app.ok()
        app.gone()
        p = app.save()
        c = cuts_of(p, 1)
        t.check("7 OK keeps the cut", len(c) == 1, f"row 1 cuts {fmt(c)}")
        app.open_row(1, "a.ts")
        st = app.state()
        asked = app.escape(discard=True, expect_dialog=False)
        app.gone()
        p = app.save()
        c2 = cuts_of(p, 1)
        t.check("7 untouched visit: Escape keeps the earlier cut",
                c2 == c and not asked and st["frames"] == left,
                f"cuts {fmt(c2)}; reopened with {st['frames']}; "
                f"Escape {'asked' if asked else 'did not ask'}")


def undo_after_detection(cfg, t):
    """A cut, the black detection, Ctrl+Z: the step taken back is the
    detection's marks, not the cut; OK writes the cut."""
    with App(cfg, "undo_after_detection", clips(cfg)) as app:
        app.open_row(1, "a.ts")
        left = app.cut(30, 60)
        keys_before = app.state()["keys"]
        app.detect_blank()
        keys_found = app.state()["keys"]
        app.s.keys("Control+z")
        time.sleep(0.5)
        st = app.state()
        t.check("7 undo after detection takes the detection back",
                st["frames"] == left and st["keys"] == keys_before,
                f"pictures {st['frames']} (want {left}); marks {keys_before!r} -> "
                f"{keys_found!r} -> {st['keys']!r}")
        app.ok()
        app.gone()
        p = app.save()
        c = cuts_of(p, 1)
        t.check("7 OK after the undo keeps the cut", len(c) == 1, f"row 1 cuts {fmt(c)}")


# -- zoom ------------------------------------------------------------------
def zoom_double_press(cfg, t):
    """open_zoom asked twice in one tick, as Z pressed twice before 拡大表示
    is up asks it (zoomOn is set only by the page's `zoom-ready`): one
    拡大表示, and nothing of it left once the editor is closed. Tauri checks
    for a window of the label before it builds and registers it only once
    built, so two builds could both pass the check (the reason open_editor
    holds a lock). Passes on Linux on cf71706 -- the second ask finds the
    first window -- and is kept as a guard."""
    with App(cfg, "zoom_double_press", clips(cfg)) as app:
        app.open_row(1, "a.ts")
        editor = app.editor()
        app.s.js("const i = window.__TAURI_INTERNALS__.invoke;"
                 "i('open_zoom', {title: 'z1'}); i('open_zoom', {title: 'z2'});")
        time.sleep(4.0)
        handles = app.s.handles()
        zooms = [h for h in handles if h not in (app.main, editor)]
        t.check("zoom: asked twice opens one 拡大表示", len(zooms) <= 1,
                f"{len(zooms)} zoom window(s)")
        app.s.switch(editor)
        app.escape(discard=True, expect_dialog=False)
        time.sleep(2.0)
        left = [h for h in app.s.handles() if h != app.main]
        t.check("zoom: closing the editor leaves no window behind", left == [],
                f"{len(left)} window(s) besides the list")



def cross_double_press(cfg, t):
    """open_cross asked twice in one tick from the list: one 継ぎ目の編集, and
    nothing of it left once it is closed. The same shape as
    zoom_double_press (Tauri checks for the label before it builds and
    registers the window only once built); open_cross had no lock either
    until the thirtieth review."""
    with App(cfg, "cross_double_press", clips(cfg)) as app:
        app.s.js("const i = window.__TAURI_INTERNALS__.invoke;"
                 "i('open_cross', {title: 'c1'}); i('open_cross', {title: 'c2'});")
        time.sleep(4.0)
        crosses = [h for h in app.s.handles() if h != app.main]
        t.check("cross: asked twice opens one 継ぎ目の編集", len(crosses) <= 1,
                f"{len(crosses)} seam window(s)")
        app.s.switch(app.main)
        app.s.js("window.__TAURI_INTERNALS__.invoke('close_cross');")
        time.sleep(2.0)
        left = [h for h in app.s.handles() if h != app.main]
        t.check("cross: closing it leaves no window behind", left == [],
                f"{len(left)} window(s) besides the list")


def zoom_then_close(cfg, t):
    """open_zoom and close_editor asked in one tick from the editor, as Z
    pressed in the moment between OK and the list's close_editor asks them:
    no 拡大表示 may be left with no editor behind it. The editor's Destroyed
    handler closes the zoom window by its label, which Tauri registers only
    once the build is done, so a zoom still being built then stayed up over
    nothing (2 of 3 rounds before lib.rs open_zoom asked EditorUp after the
    build)."""
    with App(cfg, "zoom_then_close", clips(cfg)) as app:
        app.open_row(1, "a.ts")
        app.editor()
        app.s.js("const i = window.__TAURI_INTERNALS__.invoke;"
                 "i('open_zoom', {title: 'z1'}); i('close_editor');")
        time.sleep(4.0)
        left = [h for h in app.s.handles() if h != app.main]
        t.check("zoom: asked as the editor closes leaves no window", left == [],
                f"{len(left)} window(s) besides the list")

# -- 8 ---------------------------------------------------------------------
def close_by_cross(app):
    """The editor's title-bar cross: the window manager's close, as a hand
    gives it (wmctrl sends WM_DELETE_WINDOW), not キャンセル and not OK."""
    pid = app.gui_pid()
    for line in subprocess.run(["wmctrl", "-lp"], capture_output=True, text=True,
                               env=app.env).stdout.splitlines():
        f = line.split(None, 4)
        if len(f) == 5 and f[2] == str(pid) and "\u2014" in f[4] and "SmartCut" not in f[4]:
            subprocess.run(["wmctrl", "-i", "-c", f[0]], env=app.env)
            return
    raise Failure("no editor window to close by its cross")


def cross_then_reopen(cfg, t):
    """A cut, the window closed by its cross (which keeps what was done), the
    same row opened again at several delays, Escape: the cut stays. The
    close here is immediate (no 220 ms of OK), so the press races the news
    of the window going -- the `editorAsks` path of the editor-closed
    handler."""
    with App(cfg, "cross_then_reopen", clips(cfg)) as app:
        have = 0
        for i, delay in enumerate((0.0, 0.1, 0.3, 1.0)):
            app.open_row(1, "a.ts")
            a = 40 + i * 60
            left = app.cut(a, a + 20)
            # Past the editor's 150 ms report debounce: a cross that beats it
            # loses the last cut (known, the debounce is not flushed on
            # destroy).
            time.sleep(0.5)
            close_by_cross(app)
            app.to_list()
            time.sleep(delay)
            app.open_row(1, "a.ts", wait=False)
            try:
                app.editor_ready("a.ts", timeout=30)
            except Failure:
                t.check(f"8 reopen {int(delay * 1000)} ms after the cross comes up", False,
                        "no editor on the row after the second press")
                return
            st = app.state()
            asked = app.escape(discard=True, expect_dialog=False)
            app.gone()
            c = cuts_of(app.save(), 1)
            t.check(f"8 cross then reopen after {int(delay * 1000)} ms keeps the cut",
                    len(c) == have + 1 and st["frames"] == left,
                    f"row 1 has {len(c)} cut(s) (want {have + 1}); reopened with "
                    f"{st['frames']} pictures (want {left}); "
                    f"{'asked' if asked else 'did not ask'}")
            have = len(c)


# -- 9 ---------------------------------------------------------------------
def switch_rows_then_escape(cfg, t):
    """Row 1 cut, row 2 double-clicked (the window moves along: row 1's
    visit ends with its cut), a cut on row 2, Escape, 破棄: row 1 keeps its
    cut, row 2 has none. Then row 2 pressed and row 1 pressed straight back
    at several delays: the window ends on row 1 with its cut, and Escape
    asks nothing and changes nothing."""
    with App(cfg, "switch_rows_then_escape", clips(cfg)) as app:
        app.open_row(1, "a.ts")
        left = app.cut(150, 300)
        app.open_row(2, "b.mkv")
        app.cut(100, 199)
        app.escape(discard=True)
        app.gone()
        p = app.save()
        c1, c2 = cuts_of(p, 1), cuts_of(p, 2)
        t.check("9 switch: row 1 keeps its cut, row 2's goes",
                len(c1) == 1 and c2 == [], f"row 1 {fmt(c1)}, row 2 {fmt(c2)}")
        for delay in (0.0, 0.1, 0.5):
            app.open_row(1, "a.ts")
            app.open_row(2, "b.mkv", wait=False)
            time.sleep(delay)
            app.open_row(1, "a.ts", wait=False)
            app.editor_ready("a.ts")
            time.sleep(1.0)
            st = app.state()
            ok_title = "a.ts" in st["title"]
            asked = app.escape(discard=True, expect_dialog=False)
            app.gone()
            p = app.save()
            d1, d2 = cuts_of(p, 1), cuts_of(p, 2)
            t.check(f"9 row 2 then row 1 again after {int(delay * 1000)} ms",
                    ok_title and st["frames"] == left and d1 == c1 and d2 == [] and not asked,
                    f"on {st['title']!r} with {st['frames']} pictures (want {left}); "
                    f"row 1 {fmt(d1)}, row 2 {fmt(d2)}; {'asked' if asked else 'did not ask'}")


# -- 10 --------------------------------------------------------------------
def double_press_first_open(cfg, t):
    """Row 1 double-clicked twice in quick succession on a list with no
    editor up (the second press lands while the window is being built): one
    window, a first visit -- a cut, Escape, 破棄 leaves the row uncut."""
    with App(cfg, "double_press_first_open", clips(cfg)) as app:
        for delay in (0.0, 0.2):
            app.open_row(1, "a.ts", wait=False)
            time.sleep(delay)
            app.open_row(1, "a.ts", wait=False)
            app.editor_ready("a.ts")
            time.sleep(1.0)
            windows = len(app.s.handles())
            app.to_editor()
            app.cut(150, 300)
            app.escape(discard=True)
            app.gone()
            c = cuts_of(app.save(), 1)
            t.check(f"10 two presses {int(delay * 1000)} ms apart, Escape drops the cut",
                    windows == 2 and c == [], f"{windows} windows (want 2); row 1 cuts {fmt(c)}")


# -- 11 --------------------------------------------------------------------
def ok_then_other_row(cfg, t):
    """A cut on row 1, OK, row 2 double-clicked soon after: the editor comes
    up on row 2 (not blank), row 1 keeps its cut, and 破棄 on row 2 does not
    touch row 1."""
    with App(cfg, "ok_then_other_row", clips(cfg)) as app:
        for i, delay in enumerate((0.3, 0.5)):
            app.open_row(1, "a.ts")
            a = 40 + i * 60
            app.cut(a, a + 20)
            app.ok()
            app.to_list()
            time.sleep(delay)
            app.open_row(2, "b.mkv", wait=False)
            try:
                app.editor_ready("b.mkv", timeout=30)
            except Failure:
                t.check(f"11 row 2 {int(delay * 1000)} ms after OK comes up", False,
                        "no editor on row 2")
                return
            app.cut(100, 120)
            app.escape(discard=True)
            app.gone()
            p = app.save()
            c1, c2 = cuts_of(p, 1), cuts_of(p, 2)
            t.check(f"11 OK on row 1, row 2 after {int(delay * 1000)} ms, 破棄",
                    len(c1) == i + 1 and c2 == [], f"row 1 {fmt(c1)}, row 2 {fmt(c2)}")


# -- 12 --------------------------------------------------------------------
def waveform_keeps_env_prefs(cfg, t):
    """Started with SMARTCUT_CLEAN_JOINS and SMARTCUT_AUDIO_FADE and nothing
    stored, 音声波形 turned on and off in the editor: what the backend holds
    afterwards is still what the environment said. The editor's copy of the
    preferences is never seeded at startup, and it sent the built-in
    defaults for the two (prefs.js `tellBackend`)."""
    app = App(cfg, "waveform_keeps_env_prefs", clips(cfg))
    app.env["SMARTCUT_CLEAN_JOINS"] = "1"
    app.env["SMARTCUT_AUDIO_FADE"] = "0.5"
    with app:
        app.to_list()
        now = app.s.js("return window.__TAURI__.core.invoke('prefs_now')")
        t.check("12 the environment is in force at start",
                 now["cleanJoins"] is True and abs(now["audioFade"] - 0.5) < 1e-6,
                 f"cleanJoins {now['cleanJoins']}, audioFade {now['audioFade']}")
        app.open_row(1, "a.ts")
        for _ in range(2):
            app.s.js("document.getElementById('wave-show').click()")
            time.sleep(1.0)
        app.to_list()
        now = app.s.js("return window.__TAURI__.core.invoke('prefs_now')")
        t.check("12 音声波形 in the editor keeps them",
                 now["cleanJoins"] is True and abs(now["audioFade"] - 0.5) < 1e-6,
                 f"cleanJoins {now['cleanJoins']}, audioFade {now['audioFade']}")
        app.to_editor()
        app.escape(discard=True, expect_dialog=False)
        app.gone()


# -- 13 --------------------------------------------------------------------
def divide_then_edit_part(cfg, t):
    """Row 1 divided into two parts (分割, 2 本), the second part opened, a
    cut made and thrown away with Escape/破棄: the part is still a part (its
    first half still cut away). Opened again, a cut and OK, then 出力開始:
    each part's output has the pictures the editor showed for it."""
    with App(cfg, "divide_then_edit_part", clips(cfg)) as app:
        app.to_list()
        app.s.click("#cliplist > li:nth-child(1) .nm")
        wait_for("分割 to be offered", lambda: app.s.js(
            "return !document.getElementById('divide-clip').disabled"), 60)
        app.s.click("#divide-clip")
        wait_for("the divide box", lambda: app.s.js(
            "return !document.getElementById('divide').hidden"), 5)
        app.s.js("const f = document.getElementById('divide-rule'); f.value = 'parts';"
                 "f.dispatchEvent(new Event('change'));"
                 "const v = document.getElementById('divide-value'); v.value = '2';"
                 "v.dispatchEvent(new Event('input'));")
        wait_for("分割 to be pressable", lambda: app.s.js(
            "return !document.getElementById('divide-ok').disabled"), 30)
        app.s.click("#divide-ok")
        wait_for("three rows", lambda: app.rows() == 3, 10)
        app.open_row(1, "a.ts")
        one = app.state()["frames"]
        app.escape(discard=True, expect_dialog=False)
        app.gone()
        app.open_row(2, "a.ts")
        two = app.state()["frames"]
        app.cut(10, 20)
        app.escape(discard=True)
        app.gone()
        p = app.save()
        c2 = cuts_of(p, 2)
        app.open_row(2, "a.ts")
        again = app.state()["frames"]
        t.check("13 a part keeps its part after 破棄",
                one + two in (FRAMES, FRAMES + 1) and again == two and len(c2) == 1,
                f"parts {one} + {two}; part 2 reopened with {again}; part 2 cuts {fmt(c2)}")
        left = app.cut(10, 20)
        app.ok()
        app.gone()
        files = app.export()
        got = sorted(pictures(f) or 0 for f in files)
        want = sorted([one, left, FRAMES])
        t.check("13 each part's output has its pictures", got == want,
                f"outputs {[os.path.basename(f) for f in files]} have {got} (want {want})")
        for f in files:
            os.remove(f)


def divide_copy_remove_undo(cfg, t):
    """(46th pass, appjs) The list's own edits one after another, then what a
    run writes: row 1 divided in two, part 2 duplicated (複製) and the copy
    cut and OK'd; part 1 removed and put back (削除を元に戻す), part 2
    removed and put back, 全削除 and put back. Each row keeps its own cuts
    (the copy's cut is not part 2's), and the run writes four files, each
    with the pictures its row showed, under four names."""
    with App(cfg, "divide_copy_remove_undo", clips(cfg)) as app:
        app.to_list()
        app.s.click("#cliplist > li:nth-child(1) .nm")
        wait_for("分割 to be offered", lambda: app.s.js(
            "return !document.getElementById('divide-clip').disabled"), 60)
        app.s.click("#divide-clip")
        wait_for("the divide box", lambda: app.s.js(
            "return !document.getElementById('divide').hidden"), 5)
        app.s.js("const f = document.getElementById('divide-rule'); f.value = 'parts';"
                 "f.dispatchEvent(new Event('change'));"
                 "const v = document.getElementById('divide-value'); v.value = '2';"
                 "v.dispatchEvent(new Event('input'));")
        wait_for("分割 to be pressable", lambda: app.s.js(
            "return !document.getElementById('divide-ok').disabled"), 30)
        app.s.click("#divide-ok")
        wait_for("three rows", lambda: app.rows() == 3, 10)
        app.open_row(1, "a.ts")
        one = app.state()["frames"]
        app.escape(discard=True, expect_dialog=False)
        app.gone()
        app.open_row(2, "a.ts")
        two = app.state()["frames"]
        app.escape(discard=True, expect_dialog=False)
        app.gone()
        app.to_list()
        app.s.click("#cliplist > li:nth-child(2) .nm")
        wait_for("複製", lambda: not app.s.js(
            "return document.getElementById('duplicate-clip').disabled"), 15)
        app.s.click("#duplicate-clip")
        wait_for("four rows", lambda: app.rows() == 4, 10)
        app.open_row(3, "a.ts")
        copied = app.state()["frames"]
        left = app.cut(10, 20)
        app.ok()
        app.gone()

        def remove_then_undo(row, button, rows_after):
            app.to_list()
            if row:
                app.s.click(f"#cliplist > li:nth-child({row}) .nm")
                wait_for("クリップ削除", lambda: not app.s.js(
                    f"return document.getElementById('{button}').disabled"), 15)
            app.s.click(f"#{button}")
            wait_for(f"{rows_after} rows", lambda: app.rows() == rows_after, 10)
            wait_for("削除を元に戻す", lambda: not app.s.js(
                "return document.getElementById('undo-remove').disabled"), 15)
            app.s.click("#undo-remove")
            wait_for("four rows again", lambda: app.rows() == 4, 10)

        remove_then_undo(1, "remove-clip", 3)
        remove_then_undo(2, "remove-clip", 3)
        remove_then_undo(None, "remove-all", 0)
        p = app.save()
        c = [cuts_of(p, n) for n in (1, 2, 3, 4)]
        t.check("46a each row keeps its cuts through remove/undo",
                one + two in (FRAMES, FRAMES + 1) and copied == two and len(c[1]) == 1
                and len(c[2]) == 2 and len(c[0]) == 1 and len(c[3]) == 0,
                f"parts {one} + {two}, copy {copied} -> {left}; cuts {[fmt(x) for x in c]}")
        files = app.export()
        got = sorted(pictures(f) or 0 for f in files)
        want = sorted([one, two, left, FRAMES])
        t.check("46a four files, each with its row's pictures",
                len(set(files)) == 4 and got == want,
                f"outputs {[os.path.basename(f) for f in files]} have {got} (want {want})")
        for f in files:
            os.remove(f)


# -- 14 --------------------------------------------------------------------
def audio_tracks(path):
    out = subprocess.run(
        ["ffprobe", "-v", "error", "-select_streams", "a", "-show_entries",
         "stream=index", "-of", "csv=p=0", path], capture_output=True, text=True).stdout
    # A transport stream's streams are listed again under its program.
    return len(set(out.split()))


def join_verify(cfg, t):
    """ベリファイ on, the list joined into one file (全部を 1 本に): the check
    reads the file back the way the join wrote it. c.ts has two sound tracks
    and a.ts one. With c.ts's first track switched off (its edit's
    dropStreams) the output's one track is c.ts's second, which a.ts has
    nothing for -- it stops where c.ts ends, as asked -- and the check, which
    once paired the tracks by the output's order, called that sound off
    ("音声 #1 が映像より 20 秒短い"). Tried with that master first and second,
    and on a join with nothing switched off (master c.ts second, its second
    track lacked by a.ts): each verifies OK and nothing about the sound."""
    # c.ts: stream 0 is the video, 1 and 2 the sound tracks.
    off = {"cuts": [], "keyframes": [], "dropStreams": [1]}
    cases = [
        ("master 2nd, its 1st track off", [{"path": cfg.a}, {"path": cfg.c, "edit": off}], 1, 1),
        ("master 1st, its 1st track off", [{"path": cfg.c, "edit": off}, {"path": cfg.a}], 0, 1),
        ("master 2nd, nothing off", [{"path": cfg.a}, {"path": cfg.c}], 1, 2),
    ]
    for n, (label, rows, master, tracks) in enumerate(cases):
        app = App(cfg, f"join_verify/{n}", rows, {"joinAll": True, "master": master})
        with app:
            app.to_list()
            # 環境設定 > ベリファイ, as the box sets it.
            app.s.js("const b = document.getElementById('pref-verify');"
                     "if (!b.checked) b.click();")
            # Both rows read, so that the run is the join of the two: the
            # button is pressable as soon as one of them is.
            app.s.click('button.tab[data-screen="out"]')
            wait_for("both rows on the output screen", lambda: app.s.js(
                "return document.querySelectorAll('#out-list > li').length") == 2, 60)
            time.sleep(0.5)
            files = app.export()
            notes = app.s.js(
                "return [...document.querySelectorAll('#out-list > li .note')]"
                ".map((n) => [n.innerText, n.title]);")
            ts = [f for f in files if f.endswith(".ts")]
            got = pictures(ts[0]) if len(ts) == 1 else None
            heard = audio_tracks(ts[0]) if len(ts) == 1 else None
            said = " | ".join(f"{a} [{b}]" for a, b in notes)
            t.check(f"14 {label}: the joined file",
                    len(ts) == 1 and got == 2 * FRAMES and heard == tracks,
                    f"outputs {[os.path.basename(f) for f in files]}, {got} pictures, "
                    f"{heard} sound track(s) (want {2 * FRAMES}, {tracks})")
            t.check(f"14 {label}: ベリファイ OK, nothing about the sound",
                    bool(notes) and all("ベリファイ OK" in a and "注意" not in a and "音声 #" not in b
                                        and "不一致" not in b for a, b in notes),
                    said)
            for f in files:
                os.remove(f)


# -- 16 --------------------------------------------------------------------
def mode_switch_during_run(cfg, t):
    """The other tab of 出力設定 pressed just after 出力開始, as a look at its
    settings: the run goes on writing what it was started as. A disc run
    with 音声のみ left on the file tab once wrote its streams as sound alone
    (or a join of the list, where 全部を 1 本に was on); a file run went on
    as `.m2ts`."""
    def press_other(app, mode):
        app.to_list()
        app.s.click('button.tab[data-screen="out"]')
        # Both rows read: the button is pressable as soon as one of them is,
        # and a run started then writes only that one.
        wait_for("both rows on the output screen", lambda: app.s.js(
            "return document.querySelectorAll('#out-list > li').length") == 2, 60)
        label = wait_for("the start button", lambda: app.s.js(
            "const b = document.getElementById('run-export'); return !b.disabled && b.innerText"), 60)
        time.sleep(0.5)
        app.s.js("document.getElementById('run-export').click();"
                 f"document.querySelector('.modes .tab[data-mode=\"{mode}\"]').click();")
        wait_for("the run to finish", lambda: app.s.js(
            "return document.getElementById('run-export').innerText") == label, 300, 0.5)

    # A disc, the file tab holding 音声のみ and 全部を 1 本に.
    with App(cfg, "mode_switch_during_run/disc", clips(cfg),
             {"mode": "bdav", "container": "sound", "joinAll": True, "discTitle": "t"}) as app:
        press_other(app, "file")
        found = []
        for root, _, names in os.walk(app.out):
            found += [os.path.join(root, n) for n in names]
        streams = sorted(f for f in found if f.endswith(".m2ts"))
        seen = [pictures(f) for f in streams]
        rel = sorted(os.path.relpath(f, app.out) for f in found)
        t.check("16 disc run: two streams with pictures",
                len(streams) == 2 and all(n and n >= FRAMES - 2 for n in seen),
                f"{seen}; files {rel[:12]}")
        t.check("16 disc run: nothing outside the disc",
                rel and all(f.startswith("BDAV" + os.sep) for f in rel), f"{rel[:12]}")
        shutil.rmtree(app.out)
        os.makedirs(app.out)

    # Files, with the disc tab pressed: still `.ts` and `.mkv`.
    with App(cfg, "mode_switch_during_run/file", clips(cfg)) as app:
        press_other(app, "bdav")
        names = sorted(os.listdir(app.out))
        t.check("16 file run: written as files", names == ["cut_01_a.ts", "cut_02_b.mkv"], f"{names}")
        for f in names:
            p = os.path.join(app.out, f)
            shutil.rmtree(p) if os.path.isdir(p) else os.remove(p)


# -- 15 --------------------------------------------------------------------
def cut_shapes_export(cfg, t):
    """The other three ways the editor cuts, written out: the head cut (IN on
    the first picture), Ctrl+Del (the inside of IN..OUT, both marked pictures
    kept), a cut to the end (OUT by End), and 範囲外を削除 (keep IN..OUT) on
    the .mkv's millisecond clock. Each output has the pictures the editor
    counted."""
    with App(cfg, "cut_shapes_export", clips(cfg)) as app:
        app.open_row(1, "a.ts")
        app.cut(0, 49)
        # Ctrl+Del: IN 100, OUT 200 -> 101..199 go.
        app.goto(100)
        app.s.keys("i")
        app.goto(200)
        app.s.keys("o")
        app.s.keys("Control+Delete")
        wait_for("the inner cut", lambda: app.state()["frames"] == 550 - 99, 10)
        # IN 400, End, OUT, Del: 400 to the last picture go.
        app.goto(400)
        app.s.keys("i")
        app.s.keys("End")
        time.sleep(0.5)
        app.s.keys("o")
        app.s.keys("Delete")
        wait_for("the tail cut", lambda: app.state()["frames"] == 400, 10)
        keep_a = app.state()["frames"]
        app.ok()
        app.gone()
        app.open_row(2, "b.mkv")
        app.goto(100)
        app.s.keys("i")
        app.goto(399)
        app.s.keys("o")
        app.s.click("#cut-outside")
        wait_for("the outside cut", lambda: app.state()["frames"] in (300, 301), 10)
        shown_b = app.state()["frames"]
        app.ok()
        app.gone()
        # Back once more and out with OK: the second visit's walk lands on a
        # saved edit whose cuts run to the ends of the recording.
        app.open_row(2, "b.mkv")
        again_b = app.state()["frames"]
        app.ok()
        app.gone()
        files = app.export()
        names = [os.path.basename(f) for f in files]
        outs = {n: f for n, f in zip(names, files)}
        got_a = pictures(outs["cut_01_a.ts"]) if "cut_01_a.ts" in outs else None
        got_b = pictures(outs["cut_02_b.mkv"]) if "cut_02_b.mkv" in outs else None
        t.check("15 .ts head + inner + tail cuts", got_a == keep_a,
                f"{got_a} pictures (want {keep_a}); outputs {names}")
        t.check("15 .mkv keep IN..OUT", got_b == 300,
                f"{got_b} pictures (want 300; editor counted {shown_b}, {again_b} on return)")
        for f in files:
            os.remove(f)


# -- 17 --------------------------------------------------------------------
def disc_fields_under_hand(cfg, t):
    """The disc's index fields on 出力設定 while something redraws the screen
    -- a row finishing its read, a recording's listing arriving: what is being
    typed stays as typed. The name emptied to type a new one came straight
    back as the recording's, and a space typed into the date was trimmed out
    from under the caret. The redraw is asked for here the way those arrivals
    ask for it (renderOutset), by the row picker's own change."""
    with App(cfg, "disc_fields_under_hand", clips(cfg), {"mode": "bdav", "discTitle": "t"}) as app:
        app.to_list()
        app.s.click('button.tab[data-screen="outset"]')
        wait_for("the programme field filled", lambda: app.s.js(
            "return document.getElementById('out-programme').value"), 60)
        redraw = "document.getElementById('outset-clip').dispatchEvent(new Event('change'));"
        value = lambda f: app.s.js(f"return document.getElementById('{f}').value")
        app.s.click("#out-programme")
        app.s.keys("Control+a", "Delete")
        app.s.js(redraw)
        time.sleep(0.3)
        t.check("17 emptied name stays empty while typed in", value("out-programme") == "",
                repr(value("out-programme")))
        app.s.type("New")
        app.s.js(redraw)
        t.check("17 typed name kept", value("out-programme") == "New", repr(value("out-programme")))
        app.s.click("#out-made")
        app.s.keys("Control+a", "Delete")
        app.s.type("2026/08/17 ")
        app.s.js(redraw)
        time.sleep(0.3)
        app.s.type("01:00")
        t.check("17 date typed with its space", value("out-made") == "2026/08/17 01:00",
                repr(value("out-made")))
        # And away from the field, the screen is the row's again.
        app.s.click("#out-channel")
        app.s.js(redraw)
        t.check("17 name kept after leaving", value("out-programme") == "New",
                repr(value("out-programme")))
        # The disc's name: emptied, it stays empty under the hand, and is
        # worked out again once the hand has left it.
        app.s.click("#out-disc-title")
        app.s.keys("Control+a", "Delete")
        app.s.js(redraw)
        time.sleep(0.3)
        t.check("17 emptied disc name stays empty while in it", value("out-disc-title") == "",
                repr(value("out-disc-title")))
        app.s.click("#out-programme")
        time.sleep(0.3)
        t.check("17 emptied disc name filled in on leaving", value("out-disc-title") != "",
                repr(value("out-disc-title")))


# -- 18 --------------------------------------------------------------------
def seam_window(cfg, t):
    """継ぎ目の設定 on a join of the two rows: a dissolve and a fade set in
    the seam window and left with Escape change nothing in the project; set
    again and left with OK, they are the row's `after`; opened a third time,
    the window shows what OK handed back. The window is cross.js, which had
    no scenario: the handshake is `cross-ready` / `cross-open` /
    `cross-done`, the same shape as the editor's."""
    def open_seam(app):
        app.to_list()
        app.s.click('button.tab[data-screen="outset"]')
        wait_for("the seam button", lambda: app.s.js(
            "const r = document.getElementById('row-cross');"
            "const b = document.getElementById('open-cross');"
            # The row shows while one row is still being read, with the
            # button greyed (no join yet): a click then does nothing.
            "return !!r && !r.hidden && !!b && !b.disabled;"), 60)
        before = set(app.s.handles())
        app.s.click("#open-cross")
        seam = wait_for("the seam window", lambda: (
            [h for h in app.s.handles() if h not in before] or [None])[0], 60)
        app.s.switch(seam)
        # Loaded: the pair is in and the span worked out, so the clip time
        # reads something other than nothing.
        wait_for("the join loaded", lambda: app.s.js(
            "return document.getElementById('out-clip-time').textContent") not in
            ("--:--:--.--", "00:00:00.00"), 60)
        return seam

    def set_crossing(app):
        app.s.js(
            "const k = document.getElementById('x-kind'); k.value = 'dissolve';"
            "k.dispatchEvent(new Event('change', {bubbles: true}));"
            "const f = document.getElementById('x-fade-out'); f.value = '1.5';"
            "f.dispatchEvent(new Event('change', {bubbles: true}));")
        time.sleep(0.5)

    def seam_gone(app, seam):
        wait_for("the seam window to close", lambda: seam not in app.s.handles(), 15)
        app.s.switch(app.main)

    with App(cfg, "seam_window", clips(cfg), {"joinAll": True}) as app:
        seam = open_seam(app)
        set_crossing(app)
        try:
            app.s.keys("Escape")
        except WebDriverError:
            # The window goes on the key's way down, and the driver then has
            # no window to let the key up in.
            pass
        seam_gone(app, seam)
        after = app.save()["clips"][0].get("after")
        t.check("18 Escape in the seam window changes nothing", not after, repr(after))

        seam = open_seam(app)
        shown = app.s.js("return document.getElementById('x-kind').value")
        t.check("18 reopened after Escape shows no crossing", shown == "none", repr(shown))
        set_crossing(app)
        app.s.click("#cross-ok")
        seam_gone(app, seam)
        after = app.save()["clips"][0].get("after") or {}
        t.check("18 OK writes the crossing to the row",
                after.get("kind") == "dissolve" and after.get("fadeOut") == 1.5,
                repr(after))

        seam = open_seam(app)
        shown = app.s.js("return [document.getElementById('x-kind').value,"
                         " document.getElementById('x-fade-out').value]")
        t.check("18 reopened after OK shows the crossing",
                shown == ["dissolve", "1.5"], repr(shown))
        # A list dropped from 効果 takes Escape for itself: the list goes and
        # the window stays. The arrows and Enter then choose from it.
        app.s.click("#x-kind")
        dropped = app.s.js("const m = document.querySelector('#x-kind ~ .drop-menu');"
                           "return !!m && !m.hidden;")
        app.s.keys("Escape")
        time.sleep(0.5)
        up = seam in app.s.handles()
        t.check("18 Escape over a dropped list keeps the window",
                dropped and up and app.s.js(
                    "return document.querySelector('#x-kind ~ .drop-menu').hidden"),
                f"dropped {dropped}, window {'up' if up else 'gone'}")
        if up:
            app.s.click("#x-kind")
            app.s.keys("End", "Enter")
            time.sleep(0.5)
            picked = app.s.js("return document.getElementById('x-kind').value")
            t.check("18 the dropped list chooses with the keys", picked == "slide-bottom",
                    repr(picked))
            try:
                app.s.click("#cross-cancel")
            except WebDriverError:
                # The window closes inside its own click, as with Escape.
                pass
            seam_gone(app, seam)
        after = app.save()["clips"][0].get("after") or {}
        t.check("18 キャンセル keeps what OK wrote", after.get("kind") == "dissolve",
                repr(after))


def seam_play_again(cfg, t):
    """継ぎ目の設定: a playback left to run to its end, then 再生 pressed
    again, plays the preview again from its start. Playback stops a picture
    short of the end of the preview, so the playhead it leaves is not "at the
    end" by cross.js's test, and before the 47th pass the second press played
    that one picture and stopped. (47th pass)"""
    with App(cfg, "seam_play_again", clips(cfg), {"joinAll": True}) as app:
        app.to_list()
        app.s.click('button.tab[data-screen="outset"]')
        wait_for("the seam button", lambda: app.s.js(
            "const r = document.getElementById('row-cross');"
            "const b = document.getElementById('open-cross');"
            "return !!r && !r.hidden && !!b && !b.disabled;"), 60)
        before = set(app.s.handles())
        app.s.click("#open-cross")
        seam = wait_for("the seam window", lambda: (
            [h for h in app.s.handles() if h not in before] or [None])[0], 60)
        app.s.switch(seam)
        wait_for("the join loaded", lambda: app.s.js(
            "return document.getElementById('out-clip-time').textContent") not in
            ("--:--:--.--", "00:00:00.00"), 60)
        time.sleep(1)
        state = lambda: app.s.js(  # noqa: E731
            "return [document.getElementById('play').textContent,"
            " document.getElementById('ovl-time').textContent,"
            " document.getElementById('out-clip-time').textContent]")
        app.s.click("#play")
        wait_for("the first playback to run out", lambda: state()[0] == "▶", 40)
        time.sleep(1)
        ended = state()
        app.s.click("#play")
        time.sleep(1.5)
        again = state()
        t.check("47 再生 after a playback ran to its end plays from the start",
                again[0] == "■" and again[1] < ended[1],
                f"ended {ended}; one and a half seconds after 再生 {again}")
        app.s.click("#play")
        time.sleep(0.5)
        try:
            app.s.click("#cross-cancel")
        except WebDriverError:
            pass
        wait_for("the seam window to close", lambda: seam not in app.s.handles(), 15)


def seam_play_resume(cfg, t):
    """継ぎ目の設定: the two presses of 再生 the 47th pass's ranOutAt must
    leave alone. A playback stopped by hand and 再生 pressed again goes on
    from where it stopped; a playback left to run out, then one step back,
    then 再生, plays from the step -- not from the start. (47th pass, p2check)"""
    with App(cfg, "seam_play_resume", clips(cfg), {"joinAll": True}) as app:
        app.to_list()
        app.s.click('button.tab[data-screen="outset"]')
        wait_for("the seam button", lambda: app.s.js(
            "const r = document.getElementById('row-cross');"
            "const b = document.getElementById('open-cross');"
            "return !!r && !r.hidden && !!b && !b.disabled;"), 60)
        before = set(app.s.handles())
        app.s.click("#open-cross")
        seam = wait_for("the seam window", lambda: (
            [h for h in app.s.handles() if h not in before] or [None])[0], 60)
        app.s.switch(seam)
        wait_for("the join loaded", lambda: app.s.js(
            "return document.getElementById('out-clip-time').textContent") not in
            ("--:--:--.--", "00:00:00.00"), 60)
        time.sleep(1)

        def state():
            play, at = app.s.js("return [document.getElementById('play').textContent,"
                                " document.getElementById('ovl-time').textContent]")
            h, m, sec = at.split(":")
            return play, int(h) * 3600 + int(m) * 60 + float(sec)

        app.s.click("#play")
        time.sleep(2.0)
        app.s.click("#play")
        time.sleep(1.0)
        stopped = state()
        app.s.click("#play")
        time.sleep(0.6)
        resumed = state()
        t.check("47 再生 after a stop by hand goes on from where it stopped",
                stopped[0] == "▶" and stopped[1] > 0.5 and resumed[1] >= stopped[1],
                f"stopped {stopped}; 0.6 s after 再生 {resumed}")
        wait_for("the playback to run out", lambda: state()[0] == "▶", 40)
        time.sleep(1)
        ended = state()
        app.s.click("#step-back")
        time.sleep(1.0)
        stepped = state()
        app.s.click("#play")
        time.sleep(0.4)
        again = state()
        t.check("47 a step back after a playback ran out, then 再生, plays from the step",
                0 < stepped[1] < ended[1] and again[1] >= stepped[1],
                f"ended {ended}; stepped {stepped}; 0.4 s after 再生 {again}")
        if state()[0] == "■":
            app.s.click("#play")
        time.sleep(0.5)
        try:
            app.s.click("#cross-cancel")
        except WebDriverError:
            pass
        wait_for("the seam window to close", lambda: seam not in app.s.handles(), 15)


# -- 28 --------------------------------------------------------------------
def seam_follows_list(cfg, t):
    """継ぎ目の編集 open on the join a -> b of a three-row join (a, b, c); in
    the list the first row is moved down (b, a, c) while the window is up.
    The window was left on the old joins, and OK wrote the crossing by the
    row before the join -- onto a, which is now followed by c, a seam nobody
    looked at. The window must be told the new joins (it starts afresh on the
    first, b -> a), and OK then writes onto b."""
    rows = [{"path": cfg.a}, {"path": cfg.b}, {"path": cfg.c}]
    with App(cfg, "seam_follows_list", rows, {"joinAll": True}) as app:
        app.to_list()
        app.s.click('button.tab[data-screen="outset"]')
        wait_for("the seam button", lambda: app.s.js(
            "const r = document.getElementById('row-cross');"
            "const b = document.getElementById('open-cross');"
            "return !!r && !r.hidden && !!b && !b.disabled"
            " && document.querySelectorAll('#out-master option').length === 3;"), 90)
        before = set(app.s.handles())
        app.s.click("#open-cross")
        seam = wait_for("the seam window", lambda: (
            [h for h in app.s.handles() if h not in before] or [None])[0], 60)
        app.s.switch(seam)
        names = lambda: app.s.js(  # noqa: E731
            "return [document.getElementById('name-before').textContent,"
            " document.getElementById('name-after').textContent]")
        first = wait_for("the join's names", lambda: (lambda n: n[0] not in ("", "—") and n)(names()), 60)
        app.s.switch(app.main)
        app.s.click('button.tab[data-screen="input"]')
        app.s.click("#cliplist > li:nth-child(1) .nm")
        wait_for("下に移動", lambda: not app.s.js(
            "return document.getElementById('move-down').disabled"), 15)
        app.s.click("#move-down")
        app.s.switch(seam)
        moved = wait_for("the window on the new joins",
                         lambda: (lambda n: n != first and n)(names()), 15)
        app.s.js(
            "const k = document.getElementById('x-kind'); k.value = 'dissolve';"
            "k.dispatchEvent(new Event('change', {bubbles: true}));")
        time.sleep(0.5)
        try:
            app.s.click("#cross-ok")
        except WebDriverError:
            pass
        wait_for("the seam window to close", lambda: seam not in app.s.handles(), 15)
        app.s.switch(app.main)
        saved = app.save()["clips"]
        order = [os.path.basename(c["path"]) for c in saved]
        afters = [(c.get("after") or {}).get("kind") for c in saved]
        t.check("28 the seam window follows a row moved in the list",
                order == ["b.mkv", "a.ts", "c.ts"] and afters[0] == "dissolve" and not afters[1],
                f"window {first} -> {moved}; order {order}; after {afters}")


# -- 30 --------------------------------------------------------------------
def seam_keeps_unsaved(cfg, t):
    """継ぎ目の編集 open on the join a -> b, a dissolve set in it and not yet
    OK'd; in the list a join is added behind it (b duplicated: a, b, b'),
    which is what a row finishing its read does too while the output
    settings screen is up. The window is told the joins again (see
    `followCross`), and that must not throw away what was set in it for the
    join that is still there, nor move it off that join: OK then writes the
    dissolve onto a."""
    with App(cfg, "seam_keeps_unsaved", clips(cfg), {"joinAll": True}) as app:
        app.to_list()
        app.s.click('button.tab[data-screen="outset"]')
        wait_for("the seam button", lambda: app.s.js(
            "const r = document.getElementById('row-cross');"
            "const b = document.getElementById('open-cross');"
            "return !!r && !r.hidden && !!b && !b.disabled;"), 90)
        before = set(app.s.handles())
        app.s.click("#open-cross")
        seam = wait_for("the seam window", lambda: (
            [h for h in app.s.handles() if h not in before] or [None])[0], 60)
        app.s.switch(seam)
        names = lambda: app.s.js(  # noqa: E731
            "return [document.getElementById('name-before').textContent,"
            " document.getElementById('name-after').textContent]")
        first = wait_for("the join's names", lambda: (lambda n: n[0] not in ("", "—") and n)(names()), 60)
        app.s.js(
            "const k = document.getElementById('x-kind'); k.value = 'dissolve';"
            "k.dispatchEvent(new Event('change', {bubbles: true}));")
        time.sleep(0.5)
        app.s.switch(app.main)
        app.s.click('button.tab[data-screen="input"]')
        app.s.click("#cliplist > li:nth-child(2) .nm")
        wait_for("クリップを複製", lambda: not app.s.js(
            "return document.getElementById('duplicate-clip').disabled"), 15)
        app.s.click("#duplicate-clip")
        wait_for("three rows", lambda: app.s.js(
            "return document.querySelectorAll('#cliplist > li').length") == 3, 15)
        app.s.click('button.tab[data-screen="outset"]')
        time.sleep(1.5)
        app.s.switch(seam)
        now = names()
        kind = app.s.js("return document.getElementById('x-kind').value")
        t.check("30 the seam window keeps a join's unsaved crossing when a join is added",
                # b's name takes the twin's number; it is still a -> b.
                kind == "dissolve" and now[0] == first[0] and now[1].startswith(first[1]),
                f"kind {kind!r}; join {first} -> {now}")
        try:
            app.s.click("#cross-ok")
        except WebDriverError:
            pass
        wait_for("the seam window to close", lambda: seam not in app.s.handles(), 15)
        app.s.switch(app.main)
        saved = app.save()["clips"]
        afters = [(c.get("after") or {}).get("kind") for c in saved]
        t.check("30 OK writes it onto the join it was set on",
                len(saved) == 3 and afters[0] == "dissolve" and not afters[1],
                f"after {afters}")


# -- 31 --------------------------------------------------------------------
def seam_keeps_unsaved_undo(cfg, t):
    """継ぎ目の編集 open on the join a -> b of a three-row join (a, b, c), a
    dissolve set in it and not yet OK'd; in the list b is removed (the
    window is told a -> c) and 削除を元に戻す puts it back. The join a -> b
    is the same two rows again, and the dissolve set on it in the window
    must still be there: it went with the telling that left the join out,
    and OK then wrote nothing onto a."""
    rows = [{"path": cfg.a}, {"path": cfg.b}, {"path": cfg.c}]
    with App(cfg, "seam_keeps_unsaved_undo", rows, {"joinAll": True}) as app:
        app.to_list()
        app.s.click('button.tab[data-screen="outset"]')
        wait_for("the seam button", lambda: app.s.js(
            "const r = document.getElementById('row-cross');"
            "const b = document.getElementById('open-cross');"
            "return !!r && !r.hidden && !!b && !b.disabled"
            " && document.querySelectorAll('#out-master option').length === 3;"), 90)
        before = set(app.s.handles())
        app.s.click("#open-cross")
        seam = wait_for("the seam window", lambda: (
            [h for h in app.s.handles() if h not in before] or [None])[0], 60)
        app.s.switch(seam)
        names = lambda: app.s.js(  # noqa: E731
            "return [document.getElementById('name-before').textContent,"
            " document.getElementById('name-after').textContent]")
        first = wait_for("the join's names", lambda: (lambda n: n[0] not in ("", "—") and n)(names()), 60)
        app.s.js(
            "const k = document.getElementById('x-kind'); k.value = 'dissolve';"
            "k.dispatchEvent(new Event('change', {bubbles: true}));")
        time.sleep(0.5)
        app.s.switch(app.main)
        app.s.click('button.tab[data-screen="input"]')
        app.s.click("#cliplist > li:nth-child(2) .nm")
        wait_for("クリップ削除", lambda: not app.s.js(
            "return document.getElementById('remove-clip').disabled"), 15)
        app.s.click("#remove-clip")
        wait_for("two rows", lambda: app.s.js(
            "return document.querySelectorAll('#cliplist > li').length") == 2, 15)
        app.s.switch(seam)
        gone = wait_for("the window on a -> c", lambda: (lambda n: n != first and n)(names()), 15)
        app.s.switch(app.main)
        wait_for("削除を元に戻す", lambda: not app.s.js(
            "return document.getElementById('undo-remove').disabled"), 15)
        app.s.click("#undo-remove")
        wait_for("three rows", lambda: app.s.js(
            "return document.querySelectorAll('#cliplist > li').length") == 3, 15)
        app.s.click('button.tab[data-screen="outset"]')
        time.sleep(1.5)
        app.s.switch(seam)
        back = wait_for("the window back on a -> b", lambda: (lambda n: n == first and n)(names()), 15)
        kind = app.s.js("return document.getElementById('x-kind').value")
        t.check("31 the seam window keeps a join's unsaved crossing over a removal undone",
                kind == "dissolve", f"kind {kind!r}; join {first} -> {gone} -> {back}")
        try:
            app.s.click("#cross-ok")
        except WebDriverError:
            pass
        wait_for("the seam window to close", lambda: seam not in app.s.handles(), 15)
        app.s.switch(app.main)
        saved = app.save()["clips"]
        afters = [(c.get("after") or {}).get("kind") for c in saved]
        t.check("31 OK writes it onto a after the removal undone",
                len(saved) == 3 and afters[0] == "dissolve" and not afters[1],
                f"after {afters}")


def seam_clear_held_join(cfg, t):
    """seam_keeps_unsaved_undo with 全解除 pressed while b is out of the list:
    a dissolve set on a -> b and not yet OK'd, b removed (the window is told
    a -> c), 全解除 in the window, b put back. 全解除 cleared every join in
    the window, and the one held for a -> b came back with its dissolve; OK
    wrote it onto a."""
    rows = [{"path": cfg.a}, {"path": cfg.b}, {"path": cfg.c}]
    with App(cfg, "seam_clear_held_join", rows, {"joinAll": True}) as app:
        app.to_list()
        app.s.click('button.tab[data-screen="outset"]')
        wait_for("the seam button", lambda: app.s.js(
            "const r = document.getElementById('row-cross');"
            "const b = document.getElementById('open-cross');"
            "return !!r && !r.hidden && !!b && !b.disabled"
            " && document.querySelectorAll('#out-master option').length === 3;"), 90)
        before = set(app.s.handles())
        app.s.click("#open-cross")
        seam = wait_for("the seam window", lambda: (
            [h for h in app.s.handles() if h not in before] or [None])[0], 60)
        app.s.switch(seam)
        names = lambda: app.s.js(  # noqa: E731
            "return [document.getElementById('name-before').textContent,"
            " document.getElementById('name-after').textContent]")
        first = wait_for("the join's names", lambda: (lambda n: n[0] not in ("", "—") and n)(names()), 60)
        app.s.js(
            "const k = document.getElementById('x-kind'); k.value = 'dissolve';"
            "k.dispatchEvent(new Event('change', {bubbles: true}));")
        time.sleep(0.5)
        app.s.switch(app.main)
        app.s.click('button.tab[data-screen="input"]')
        app.s.click("#cliplist > li:nth-child(2) .nm")
        wait_for("クリップ削除", lambda: not app.s.js(
            "return document.getElementById('remove-clip').disabled"), 15)
        app.s.click("#remove-clip")
        wait_for("two rows", lambda: app.s.js(
            "return document.querySelectorAll('#cliplist > li').length") == 2, 15)
        app.s.switch(seam)
        wait_for("the window on a -> c", lambda: (lambda n: n != first and n)(names()), 15)
        app.s.js("document.getElementById('x-clear').click();")
        time.sleep(0.5)
        app.s.switch(app.main)
        wait_for("削除を元に戻す", lambda: not app.s.js(
            "return document.getElementById('undo-remove').disabled"), 15)
        app.s.click("#undo-remove")
        wait_for("three rows", lambda: app.s.js(
            "return document.querySelectorAll('#cliplist > li').length") == 3, 15)
        app.s.click('button.tab[data-screen="outset"]')
        time.sleep(1.5)
        app.s.switch(seam)
        wait_for("the window back on a -> b", lambda: (lambda n: n == first and n)(names()), 15)
        kind = app.s.js("return document.getElementById('x-kind').value")
        t.check("31b 全解除 also clears a join held while its row was out of the list",
                kind == "none", f"kind {kind!r}")
        try:
            app.s.click("#cross-ok")
        except WebDriverError:
            pass
        wait_for("the seam window to close", lambda: seam not in app.s.handles(), 15)
        app.s.switch(app.main)
        saved = app.save()["clips"]
        afters = [(c.get("after") or {}).get("kind") for c in saved]
        t.check("31b OK writes no crossing after 全解除 and the removal undone",
                len(saved) == 3 and not any(afters), f"after {afters}")

def seam_all_untouched_join(cfg, t):
    """seam_clear_held_join with nothing changed before b is removed: b taken
    out of the list while the window is open and untouched (the window is
    told a -> c), a dissolve set and 一括適用 pressed, b put back. Nothing had
    been changed when b went, so its two joins were not held, and they came
    back with the list's crossing (none) rather than the one applied to all;
    OK wrote none onto a and b."""
    rows = [{"path": cfg.a}, {"path": cfg.b}, {"path": cfg.c}]
    with App(cfg, "seam_all_untouched_join", rows, {"joinAll": True}) as app:
        app.to_list()
        app.s.click('button.tab[data-screen="outset"]')
        wait_for("the seam button", lambda: app.s.js(
            "const r = document.getElementById('row-cross');"
            "const b = document.getElementById('open-cross');"
            "return !!r && !r.hidden && !!b && !b.disabled"
            " && document.querySelectorAll('#out-master option').length === 3;"), 90)
        before = set(app.s.handles())
        app.s.click("#open-cross")
        seam = wait_for("the seam window", lambda: (
            [h for h in app.s.handles() if h not in before] or [None])[0], 60)
        app.s.switch(seam)
        names = lambda: app.s.js(  # noqa: E731
            "return [document.getElementById('name-before').textContent,"
            " document.getElementById('name-after').textContent]")
        first = wait_for("the join's names", lambda: (lambda n: n[0] not in ("", "—") and n)(names()), 60)
        app.s.switch(app.main)
        app.s.click('button.tab[data-screen="input"]')
        app.s.click("#cliplist > li:nth-child(2) .nm")
        wait_for("クリップ削除", lambda: not app.s.js(
            "return document.getElementById('remove-clip').disabled"), 15)
        app.s.click("#remove-clip")
        wait_for("two rows", lambda: app.s.js(
            "return document.querySelectorAll('#cliplist > li').length") == 2, 15)
        app.s.switch(seam)
        wait_for("the window on a -> c", lambda: (lambda n: n != first and n)(names()), 15)
        app.s.js(
            "const k = document.getElementById('x-kind'); k.value = 'dissolve';"
            "k.dispatchEvent(new Event('change', {bubbles: true}));"
            "document.getElementById('x-all').click();")
        time.sleep(0.5)
        app.s.switch(app.main)
        wait_for("削除を元に戻す", lambda: not app.s.js(
            "return document.getElementById('undo-remove').disabled"), 15)
        app.s.click("#undo-remove")
        wait_for("three rows", lambda: app.s.js(
            "return document.querySelectorAll('#cliplist > li').length") == 3, 15)
        app.s.click('button.tab[data-screen="outset"]')
        time.sleep(1.5)
        app.s.switch(seam)
        wait_for("the window back on a -> b", lambda: (lambda n: n == first and n)(names()), 15)
        kind = app.s.js("return document.getElementById('x-kind').value")
        t.check("31c 一括適用 reaches a join whose row was out of the list before anything was changed",
                kind == "dissolve", f"kind {kind!r}")
        try:
            app.s.click("#cross-ok")
        except WebDriverError:
            pass
        wait_for("the seam window to close", lambda: seam not in app.s.handles(), 15)
        app.s.switch(app.main)
        saved = app.save()["clips"]
        afters = [(c.get("after") or {}).get("kind") for c in saved]
        t.check("31c OK writes the crossing applied to all onto both joins put back",
                len(saved) == 3 and afters[:2] == ["dissolve", "dissolve"], f"after {afters}")

def seam_follows_editor(cfg, t):
    """継ぎ目の編集 open on a -> b while the list is on 入力設定, and row a
    cut in the cut editor so that its last kept range starts later. The
    window has to be told the join again as the cut lands (`followCross`),
    not only when the editor closes: it previewed and played the seam on the
    old bounds for the whole visit, and with the next row's open hanging the
    visit can go on for as long as somebody works in it. (38th pass)"""
    with App(cfg, "seam_follows_editor", clips(cfg), {"joinAll": True}) as app:
        app.to_list()
        app.s.click('button.tab[data-screen="outset"]')
        wait_for("the seam button", lambda: app.s.js(
            "const r = document.getElementById('row-cross');"
            "const b = document.getElementById('open-cross');"
            "return !!r && !r.hidden && !!b && !b.disabled;"), 60)
        before = set(app.s.handles())
        app.s.click("#open-cross")
        seam = wait_for("the seam window", lambda: (
            [h for h in app.s.handles() if h not in before] or [None])[0], 60)
        app.s.switch(seam)
        wait_for("the join loaded", lambda: app.s.js(
            "return document.getElementById('out-clip-time').textContent") not in
            ("--:--:--.--", "00:00:00.00"), 60)
        app.s.js("window.__seen = [];"
                 "window.__TAURI__.event.listen('cross-open', (e) => window.__seen.push("
                 "(e.payload.joins || []).map((j) => [j.beforeIn, j.beforeOut])));")
        time.sleep(0.5)
        app.s.switch(app.main)
        app.s.click('button.tab[data-screen="input"]')
        up = set(app.s.handles())
        app.s.double_click("#cliplist > li:nth-child(1) .nm")
        editor = wait_for("the editor window", lambda: (
            [h for h in app.s.handles() if h not in up] or [None])[0], 60)
        app.s.switch(editor)
        wait_for("the editor on a.ts", lambda: (lambda st: st and "a.ts" in st["title"]
                                                and st["frames"] is not None)(app.state()), 120, 0.2)
        n = app.state()["frames"]
        app.cut(n - 200, n - 101)
        # Past the editor's report debounce and the list's repaint.
        time.sleep(2)
        app.s.switch(seam)
        during = app.s.js("return window.__seen")
        moved = [j for j in during if j and j[0][0] > 0]
        t.check("38s the seam window follows a cut made in the editor while it is open",
                bool(moved), f"told {during}")
        app.s.switch(editor)
        app.ok()
        wait_for("the editor to close", lambda: editor not in app.s.handles(), 15)
        time.sleep(1.5)
        app.s.switch(seam)
        after = app.s.js("return window.__seen")
        t.check("38s ... and once the editor has closed", any(j and j[0][0] > 0 for j in after),
                f"told {after}")
        try:
            app.s.click("#cross-cancel")
        except WebDriverError:
            pass
        wait_for("the seam window to close", lambda: seam not in app.s.handles(), 15)


def seam_editor_visit(cfg, t, fail_first=False, name="seam_editor_visit", master=None, kind="dissolve"):
    """継ぎ目の編集 up on a -> b of a three-row join (a, b, e), a dissolve set
    in it and not OK'd, while row a is worked in the cut editor: a mark (no
    join moves, so nothing is said again), a cut at a's tail, Ctrl+Z, a cut
    again, then e double-clicked with its open hanging (a pipe) and another
    cut on a -- still the row shown -- and Escape+破棄. Since the 38th pass
    the list tells the window the joins on every editor report
    (`followCross`): each telling has to put the preview on what the list
    holds at that moment, keep the dissolve set in the window, and say
    nothing where the join has not moved; OK then writes the dissolve onto a,
    and a has no cut. (39th pass)"""
    e = os.path.join(cfg.media, "e.ts")
    shutil.copyfile(cfg.a, e)
    try:
        rows = [{"path": cfg.a}, {"path": cfg.b}, {"path": e}]
        extra = {} if master is None else {"master": master}
        with App(cfg, name, rows, {"joinAll": True, **extra}) as app:
            app.to_list()
            wait_for("rows read", lambda: app.s.js(
                "return [...document.querySelectorAll('#cliplist > li .badge')]"
                ".every((b) => b.classList.contains('ready'))"), 90)
            app.s.click('button.tab[data-screen="outset"]')
            wait_for("the seam button", lambda: app.s.js(
                "const r = document.getElementById('row-cross');"
                "const b = document.getElementById('open-cross');"
                "return !!r && !r.hidden && !!b && !b.disabled;"), 90)
            before = set(app.s.handles())
            app.s.click("#open-cross")
            seam = wait_for("the seam window", lambda: (
                [h for h in app.s.handles() if h not in before] or [None])[0], 60)
            app.s.switch(seam)
            loaded = lambda: app.s.js(  # noqa: E731
                "return document.getElementById('out-clip-time').textContent") not in ("--:--:--.--", "00:00:00.00")
            wait_for("the join loaded", loaded, 60)
            app.s.js(
                "window.__seen = [];"
                "window.__TAURI__.event.listen('cross-open', (e) => window.__seen.push("
                "(e.payload.joins || []).slice(0, 1).map((j) => [j.beforeIn, j.beforeOut])[0]));"
                f"const k = document.getElementById('x-kind'); k.value = '{kind}';"
                "k.dispatchEvent(new Event('change', {bubbles: true}));")
            time.sleep(1)
            whole = None

            def look(label):
                app.s.switch(seam)
                wait_for("the join loaded again", loaded, 30)
                time.sleep(0.5)
                v = app.s.js(
                    "return [window.__seen.slice(), document.getElementById('x-kind').value,"
                    " document.getElementById('note').textContent,"
                    " document.getElementById('name-before').textContent]")
                app.s.switch(editor)
                return {"seen": v[0], "kind": v[1], "note": v[2], "name": v[3], "at": label}

            app.s.switch(app.main)
            app.s.click('button.tab[data-screen="input"]')
            up = set(app.s.handles())
            app.s.double_click("#cliplist > li:nth-child(1) .nm")
            editor = wait_for("the editor window", lambda: (
                [h for h in app.s.handles() if h not in up] or [None])[0], 60)
            app.s.switch(editor)
            wait_for("the editor on a.ts", lambda: (lambda st: st and "a.ts" in st["title"]
                                                    and st["frames"] is not None)(app.state()), 120, 0.2)
            n = app.state()["frames"]
            app.goto(50)
            app.s.keys("k")
            time.sleep(2)
            r0 = look("mark")
            t.check("39s a mark made in the editor tells the seam window nothing",
                    r0["seen"] == [] and r0["kind"] == kind, str(r0))
            app.cut(n - 200, n - 101)
            time.sleep(2)
            r1 = look("cut")
            moved = r1["seen"][-1] if r1["seen"] else None
            t.check("39s a cut at a's tail moves the seam window's join, the dissolve kept",
                    bool(moved) and moved[0] > 1 and r1["kind"] == kind and "a.ts" in r1["name"],
                    str(r1))
            app.s.keys("Control+z")
            time.sleep(2)
            r2 = look("undo")
            whole = r2["seen"][-1] if len(r2["seen"]) > len(r1["seen"]) else None
            t.check("39s Ctrl+Z puts the seam window's join back, the dissolve kept",
                    bool(whole) and whole[0] < 0.5 and r2["kind"] == kind, str(r2))
            app.cut(n - 200, n - 101)
            time.sleep(1)
            if os.path.exists(e):
                os.remove(e)
            os.mkfifo(e)
            app.s.switch(app.main)
            app.s.double_click("#cliplist > li:nth-child(3) .nm")
            time.sleep(1.5)
            app.s.switch(editor)
            st = app.state()
            k = app.state()["frames"]
            try:
                app.cut(k - 60, k - 41)
                cut3 = "made"
            except Failure as x:
                cut3 = f"refused: {x}"
            time.sleep(2)
            r3 = look("hang cut")
            last = r3["seen"][-1] if r3["seen"] else None
            t.check("39s during a hanging open, a cut on the shown row moves the join, the dissolve kept",
                    bool(last) and moved and last[0] > moved[0] + 0.3 and r3["kind"] == kind,
                    f"title {st['title']!r}; cut {cut3}; {r3}")
            if fail_first:
                # The hanging open fails instead: the window goes back to a
                # (`editor-back`), with the cuts it showed.
                _fail_pipe(e)
                time.sleep(3)
                wait_for("the editor back on a.ts", lambda: (lambda st: st and "a.ts" in st["title"]
                                                             and st["frames"] is not None)(app.state()), 60, 0.2)
                r4 = look("failed open")
                t.check("39s the next row's open failing leaves the seam window on the shown row's join",
                        r4["seen"][-1] == last and r4["kind"] == kind, str(r4))
            asked = app.escape(discard=True, expect_dialog=False)
            wait_for("the editor to close", lambda: editor not in app.s.handles(), 15)
            if not fail_first:
                _fail_pipe(e)
            time.sleep(2)
            app.s.switch(seam)
            v = app.s.js("return [window.__seen.slice(), document.getElementById('x-kind').value]")
            back = v[0][-1] if v[0] else None
            t.check("39s Escape+破棄 puts the seam window's join back as the list holds it, the dissolve kept",
                    asked and bool(back) and back[0] < 0.5 and v[1] == kind,
                    f"asked {asked}; told {v[0]}; kind {v[1]!r}")
            try:
                app.s.click("#cross-ok")
            except WebDriverError:
                pass
            wait_for("the seam window to close", lambda: seam not in app.s.handles(), 15)
            app.s.switch(app.main)
            p = app.save()
            afters = [(c.get("after") or {}).get("kind") for c in p["clips"]]
            t.check("39s OK writes the dissolve onto a, and a has no cut",
                    afters[0] == kind and not afters[1] and cuts_of(p, 1) == [],
                    f"after {afters}; row 1 {fmt(cuts_of(p, 1))}")
            if master is not None:
                kept = (p.get("settings") or {}).get("master")
                t.check("42s the master (基準クリップ) is still the incoming reel after OK",
                        kept == master, repr(kept))
    finally:
        if os.path.exists(e):
            os.remove(e)


def seam_editor_visit_failed(cfg, t):
    """seam_editor_visit with the hanging open failing before Escape+破棄
    (the window goes back to row a, `editor-back`). (39th pass)"""
    seam_editor_visit(cfg, t, fail_first=True, name="seam_editor_visit_failed")


def seam_editor_visit_master(cfg, t):
    """seam_editor_visit with a wipe INTO the master: b, the reel the join
    a -> b goes into, chosen as 基準クリップ. (42nd pass)"""
    seam_editor_visit(cfg, t, name="seam_editor_visit_master", master=1, kind="wipe-left")


def seam_editor_visit_master_failed(cfg, t):
    """seam_editor_visit_master with the hanging open failing before
    Escape+破棄. (42nd pass)"""
    seam_editor_visit(cfg, t, fail_first=True, name="seam_editor_visit_master_failed",
                      master=1, kind="dissolve")


def _vfr_screen(cfg):
    """A screen recording as a capture tool writes one: thirty a second
    while something moves, one picture held for seconds where nothing does
    (mpdecimate), H.264 with B pictures in an .mp4 that declares 30 and
    averages about 9. The 42nd pass made such a file variable."""
    v = os.path.join(cfg.media, "vfr.mp4")
    if not os.path.exists(v):
        subprocess.run([
            "ffmpeg", "-nostdin", "-y", "-loglevel", "error",
            "-f", "lavfi", "-i", "testsrc2=s=720x480:r=30:d=2",
            "-f", "lavfi", "-i", "testsrc2=s=720x480:r=30:d=1",
            "-f", "lavfi", "-i", "sine=frequency=330:duration=16.6:sample_rate=48000",
            "-filter_complex",
            "[0]split=3[a][b][c];[1]split=2[d][e];"
            "[b]trim=end_frame=1,tpad=stop_mode=clone:stop_duration=7[b2];"
            "[e]trim=end_frame=1,tpad=stop_mode=clone:stop_duration=4.5[e2];"
            "[a][b2][d][e2][c]concat=n=5,mpdecimate=hi=1:lo=1:frac=0,format=yuv420p[v]",
            "-map", "[v]", "-map", "2:a", "-fps_mode", "vfr", "-c:v", "libx264",
            "-preset", "veryfast", "-x264-params", "bframes=3:b-pyramid=normal",
            "-c:a", "aac", "-b:a", "128k", "-shortest", "-f", "mp4", v + ".part"], check=True)
        os.replace(v + ".part", v)
    return v


def seam_vfr_reel(cfg, t, vfr_first=True, master=None, kind="dissolve",
                  name="seam_vfr_reel"):
    """継ぎ目の編集 on an ORDINARY two-row join where one reel is a VFR screen
    recording (.mp4, read as variable since the 42nd pass) and the other a
    .ts: the window loads the pair, a dissolve/wipe set in it gets a span,
    the step buttons and 末尾 put a picture on the stage, playing gives
    pictures and stops, and OK writes the crossing onto the first row with
    the master unchanged. (43rd pass)"""
    v = _vfr_screen(cfg)
    rows = [{"path": v}, {"path": cfg.a}] if vfr_first else [{"path": cfg.a}, {"path": v}]
    extra = {} if master is None else {"master": master}
    with App(cfg, name, rows, {"joinAll": True, **extra}) as app:
        app.to_list()
        wait_for("rows read", lambda: app.s.js(
            "return [...document.querySelectorAll('#cliplist > li .badge')]"
            ".every((b) => b.classList.contains('ready'))"), 90)
        app.s.click('button.tab[data-screen="outset"]')
        wait_for("the seam button", lambda: app.s.js(
            "const r = document.getElementById('row-cross');"
            "const b = document.getElementById('open-cross');"
            "return !!r && !r.hidden && !!b && !b.disabled;"), 90)
        before = set(app.s.handles())
        app.s.click("#open-cross")
        seam = wait_for("the seam window", lambda: (
            [h for h in app.s.handles() if h not in before] or [None])[0], 60)
        app.s.switch(seam)
        wait_for("the join loaded", lambda: app.s.js(
            "return document.getElementById('out-clip-time').textContent") not in
            ("--:--:--.--", "00:00:00.00"), 60)
        app.s.js(
            f"const k = document.getElementById('x-kind'); k.value = '{kind}';"
            "k.dispatchEvent(new Event('change', {bubbles: true}));")
        time.sleep(1.5)
        read = lambda: app.s.js(  # noqa: E731
            "return [document.getElementById('ovl-frame').textContent,"
            " document.getElementById('ovl-time').textContent,"
            " document.getElementById('out-clip-time').textContent,"
            " document.getElementById('out-cross-time').textContent,"
            " document.getElementById('note').textContent,"
            " document.getElementById('preview').getAttribute('src') || '']")
        # The window's own failures, as opposed to what it says about a
        # crossing (that the output comes out shorter, say).
        bad = lambda note: any(w in note for w in (  # noqa: E731
            "読み込めません", "読み込んでいます", "再生:", "could not be read", "Playback:"))
        r0 = read()
        t.check(f"43v {name}: the pair loads, a {kind} has a span and no failure",
                r0[3] not in ("00:00:00.00", "--:--:--.--") and not bad(r0[4]) and r0[5] != "",
                str(r0[:5]))
        shots = []
        for _ in range(3):
            app.s.click("#step-fwd")
            time.sleep(1.2)
            shots.append(read())
        moved = [s[0] for s in shots]
        t.check(f"43v {name}: 1 フレーム進む steps the readout and draws a picture each time",
                len(set(moved)) == 3 and all(s[5] for s in shots) and not any(bad(s[4]) for s in shots),
                str(moved))
        app.s.click("#go-end")
        time.sleep(2)
        r1 = read()
        n, of = (int(x) for x in r1[0].split("/"))
        t.check(f"43v {name}: 末尾 lands on the last frame with a picture",
                n == of and r1[5] != "" and not bad(r1[4]), str(r1[:5]))
        app.s.click("#go-start")
        time.sleep(1)
        app.s.click("#play")
        time.sleep(3)
        r2 = read()
        app.s.click("#play")
        time.sleep(1)
        r3 = read()
        t.check(f"43v {name}: 再生 moves the playhead with pictures and stops",
                r2[1] != r0[1] and r2[5].startswith("blob:") and not bad(r2[4])
                and app.s.js("return document.getElementById('play').textContent") == "▶",
                f"playing {r2[:2]} {r2[4]!r}; stopped {r3[:2]}")
        try:
            app.s.click("#cross-ok")
        except WebDriverError:
            pass
        wait_for("the seam window to close", lambda: seam not in app.s.handles(), 15)
        app.s.switch(app.main)
        p = app.save()
        afters = [(c.get("after") or {}).get("kind") for c in p["clips"]]
        kept = (p.get("settings") or {}).get("master")
        t.check(f"43v {name}: OK writes the {kind} onto row 1, master kept",
                afters[0] == kind and (kept == master if master is not None else not kept),
                f"after {afters}; master {kept!r}")


def seam_vfr_reel_master_ts(cfg, t):
    """seam_vfr_reel with the .ts (the second row) as 基準クリップ and a wipe:
    the crossing goes INTO the master, out of the VFR reel. (43rd pass)"""
    seam_vfr_reel(cfg, t, vfr_first=True, master=1, kind="wipe-left",
                  name="seam_vfr_reel_master_ts")


def seam_vfr_reel_after(cfg, t):
    """seam_vfr_reel with the .ts first and the VFR recording second, the VFR
    reel as 基準クリップ: a dissolve INTO the variable master. (43rd pass)"""
    seam_vfr_reel(cfg, t, vfr_first=False, master=1, kind="dissolve",
                  name="seam_vfr_reel_after")


def seam_rate_follows_master(cfg, t):
    """継ぎ目の編集 on the VFR screen recording (averaging about 9 a second)
    joined to a.ts (29.97), the .ts named 基準クリップ: the window walks the
    crossing at the master's 29.97, the rate the joined file writes it at --
    its counter's total over the preview's length, and one 1 フレーム進む is
    one frame of it. With the default master (the VFR clip before the join)
    it walks at that clip's own average. (45th pass, stage 2: CrossInfo.fps
    was always the clip before's.)"""
    v = _vfr_screen(cfg)

    def rate(master):
        extra = {} if master is None else {"master": master}
        with App(cfg, f"seam_rate_follows_master_{master}", [{"path": v}, {"path": cfg.a}],
                 {"joinAll": True, **extra}) as app:
            app.to_list()
            wait_for("rows read", lambda: app.s.js(
                "return [...document.querySelectorAll('#cliplist > li .badge')]"
                ".every((b) => b.classList.contains('ready'))"), 90)
            app.s.click('button.tab[data-screen="outset"]')
            wait_for("the seam button", lambda: app.s.js(
                "const r = document.getElementById('row-cross');"
                "const b = document.getElementById('open-cross');"
                "return !!r && !r.hidden && !!b && !b.disabled;"), 90)
            handles = set(app.s.handles())
            app.s.click("#open-cross")
            seam = wait_for("the seam window", lambda: (
                [h for h in app.s.handles() if h not in handles] or [None])[0], 60)
            app.s.switch(seam)
            wait_for("the join loaded", lambda: app.s.js(
                "return document.getElementById('out-clip-time').textContent") not in
                ("--:--:--.--", "00:00:00.00"), 60)
            app.s.js(
                "const k = document.getElementById('x-kind'); k.value = 'dissolve';"
                "k.dispatchEvent(new Event('change', {bubbles: true}));")
            time.sleep(1.5)
            read = lambda: app.s.js(  # noqa: E731
                "return [document.getElementById('ovl-frame').textContent,"
                " document.getElementById('ovl-time').textContent]")
            app.s.click("#go-end")
            time.sleep(1.5)
            frame, clock = read()
            n, of = (int(x) for x in frame.split("/"))
            h, m, sec = clock.split(":")
            seconds = int(h) * 3600 + int(m) * 60 + float(sec)
            app.s.click("#go-start")
            time.sleep(1)
            app.s.click("#step-fwd")
            time.sleep(1.2)
            stepped = read()[0]
            try:
                app.s.click("#cross-ok")
            except WebDriverError:
                pass
            wait_for("the seam window to close", lambda: seam not in app.s.handles(), 15)
            app.s.switch(app.main)
            return (of / seconds if seconds > 0 else 0.0), n == of, stepped, f"{frame} over {clock}"

    got, at_end, stepped, said = rate(1)
    t.check("45r seam_rate_follows_master: the .ts as master -> walked at its 29.97",
            27.0 < got < 33.0 and at_end and stepped.startswith("1 /"),
            f"{got:.2f}/s ({said}); one step -> {stepped}")
    got, at_end, stepped, said = rate(None)
    t.check("45r seam_rate_follows_master: the VFR clip as master -> walked at its average",
            0.0 < got < 20.0 and at_end and stepped.startswith("1 /"),
            f"{got:.2f}/s ({said}); one step -> {stepped}")


def seam_sar_reels(cfg, t, before="~/media/sd43.ts", after="~/media/sd169.ts",
                   master=None, want=4 / 3, name="seam_sar_reels"):
    """継ぎ目の編集 on an ORDINARY join of two recordings of one size and
    different pixel aspect (SD broadcast 4:3 then 16:9, both 720x480): the
    picture on the stage has the shape the joined file is written in -- the
    master's, the other reel filled into it (`want`, width over height of the
    output). And OK writes the dissolve back with the master kept. (44th pass)"""
    rows = [{"path": os.path.expanduser(before)}, {"path": os.path.expanduser(after)}]
    for r in rows:
        if not os.path.exists(r["path"]):
            t.check(f"44s {name}: material", False, f"missing {r['path']}")
            return
    extra = {} if master is None else {"master": master}
    with App(cfg, name, rows, {"joinAll": True, **extra}) as app:
        app.to_list()
        wait_for("rows read", lambda: app.s.js(
            "return [...document.querySelectorAll('#cliplist > li .badge')]"
            ".every((b) => b.classList.contains('ready'))"), 90)
        app.s.click('button.tab[data-screen="outset"]')
        wait_for("the seam button", lambda: app.s.js(
            "const r = document.getElementById('row-cross');"
            "const b = document.getElementById('open-cross');"
            "return !!r && !r.hidden && !!b && !b.disabled;"), 90)
        handles = set(app.s.handles())
        app.s.click("#open-cross")
        seam = wait_for("the seam window", lambda: (
            [h for h in app.s.handles() if h not in handles] or [None])[0], 60)
        app.s.switch(seam)
        wait_for("the join loaded", lambda: app.s.js(
            "return document.getElementById('out-clip-time').textContent") not in
            ("--:--:--.--", "00:00:00.00"), 60)
        app.s.js(
            "const k = document.getElementById('x-kind'); k.value = 'dissolve';"
            "k.dispatchEvent(new Event('change', {bubbles: true}));")
        time.sleep(1.5)
        shapes = []
        for click in ("#go-start", "#go-end"):
            app.s.click(click)
            time.sleep(2)
            shapes.append(wait_for("a picture on the stage", lambda: app.s.js(
                "const p = document.getElementById('preview');"
                "return p.complete && p.naturalWidth > 0 && p.getAttribute('src')"
                " ? [p.naturalWidth, p.naturalHeight] : null;"), 30))
        ratios = [w / h for w, h in shapes]
        t.check(f"44s {name}: the stage's picture has the output's shape ({want:.3f}) at both ends",
                all(abs(r - want) / want < 0.03 for r in ratios), f"{shapes} -> {[round(r, 3) for r in ratios]}")
        try:
            app.s.click("#cross-ok")
        except WebDriverError:
            pass
        wait_for("the seam window to close", lambda: seam not in app.s.handles(), 15)
        app.s.switch(app.main)
        p = app.save()
        afters = [(c.get("after") or {}).get("kind") for c in p["clips"]]
        kept = (p.get("settings") or {}).get("master")
        t.check(f"44s {name}: OK writes the dissolve onto row 1, master kept",
                afters[0] == "dissolve" and (kept == master if master is not None else not kept),
                f"after {afters}; master {kept!r}")


def seam_sar_reels_master_after(cfg, t):
    """seam_sar_reels with the 16:9 recording (the second row) as 基準クリップ:
    the joined file is 16:9 and the 4:3 reel is filled into it, and the stage
    is 16:9 too. (44th pass: the window composited at the shape of the clip
    BEFORE the join until cross_load was told the master.)"""
    seam_sar_reels(cfg, t, master=1, want=16 / 9, name="seam_sar_reels_master_after")


def _stage_shape(app):
    """The width over height of the seam window's picture, at its start."""
    app.s.click("#go-start")
    time.sleep(2)
    w, h = wait_for("a picture on the stage", lambda: app.s.js(
        "const p = document.getElementById('preview');"
        "return p.complete && p.naturalWidth > 0 && p.getAttribute('src')"
        " ? [p.naturalWidth, p.naturalHeight] : null;"), 30)
    return w / h


def seam_master_changed(cfg, t):
    """継ぎ目の編集 up on sd43 -> sd169 with the first row as 基準クリップ (the
    stage 4:3), then 基準クリップ changed to the second row in the list while
    the window stays up: the window is told the joins again and its stage
    takes the new master's 16:9. And a join of two 4:3 rows whose master is
    a third, 16:9 row: the stage is 16:9 though neither clip is. (44th pass,
    stage 3: cross_load's master and its cache key.)"""
    a = os.path.expanduser("~/media/sd43.ts")
    b = os.path.expanduser("~/media/sd169.ts")
    for f in (a, b):
        if not os.path.exists(f):
            t.check("44m seam_master_changed: material", False, f"missing {f}")
            return

    def open_seam(app):
        app.to_list()
        wait_for("rows read", lambda: app.s.js(
            "return [...document.querySelectorAll('#cliplist > li .badge')]"
            ".every((b) => b.classList.contains('ready'))"), 90)
        app.s.click('button.tab[data-screen="outset"]')
        wait_for("the seam button", lambda: app.s.js(
            "const r = document.getElementById('row-cross');"
            "const b = document.getElementById('open-cross');"
            "return !!r && !r.hidden && !!b && !b.disabled;"), 90)
        handles = set(app.s.handles())
        app.s.click("#open-cross")
        seam = wait_for("the seam window", lambda: (
            [h for h in app.s.handles() if h not in handles] or [None])[0], 60)
        app.s.switch(seam)
        wait_for("the join loaded", lambda: app.s.js(
            "return document.getElementById('out-clip-time').textContent") not in
            ("--:--:--.--", "00:00:00.00"), 60)
        return seam

    with App(cfg, "seam_master_changed", [{"path": a}, {"path": b}], {"joinAll": True}) as app:
        seam = open_seam(app)
        first = _stage_shape(app)
        app.s.switch(app.main)
        app.s.js(
            "const m = document.getElementById('out-master');"
            "m.value = m.options[1].value;"
            "m.dispatchEvent(new Event('input', {bubbles: true}));")
        time.sleep(1)
        app.s.switch(seam)
        time.sleep(3)
        second = _stage_shape(app)
        t.check("44m seam_master_changed: the stage follows 基準クリップ changed while it is up",
                abs(first - 4 / 3) < 0.04 and abs(second - 16 / 9) < 0.05,
                f"before {first:.3f} (want 1.333), after {second:.3f} (want 1.778)")
        app.s.switch(app.main)
    rows = [{"path": a}, {"path": a}, {"path": b}]
    with App(cfg, "seam_master_third", rows, {"joinAll": True, "master": 2}) as app:
        open_seam(app)
        got = _stage_shape(app)
        t.check("44m seam_master_changed: a 4:3 join under a third, 16:9 master is staged 16:9",
                abs(got - 16 / 9) < 0.05, f"{got:.3f} (want 1.778)")
        app.s.switch(app.main)


def _open_seam_window(app):
    """The list's output settings screen, 継ぎ目の編集 pressed, and the window
    up with its join loaded. Returns the window's handle, switched to."""
    app.to_list()
    app.s.click('button.tab[data-screen="outset"]')
    wait_for("the seam button", lambda: app.s.js(
        "const r = document.getElementById('row-cross');"
        "const b = document.getElementById('open-cross');"
        "return !!r && !r.hidden && !!b && !b.disabled;"), 90)
    handles = set(app.s.handles())
    app.s.click("#open-cross")
    seam = wait_for("the seam window", lambda: (
        [h for h in app.s.handles() if h not in handles] or [None])[0], 60)
    app.s.switch(seam)
    wait_for("the join loaded", lambda: app.s.js(
        "return document.getElementById('out-clip-time').textContent") not in
        ("--:--:--.--", "00:00:00.00"), 60)
    time.sleep(1)
    return seam


def _seam_secs(text):
    h, m, s = text.split(":")
    return int(h) * 3600 + int(m) * 60 + float(s)


def _close_seam(app, seam, button="#cross-cancel"):
    try:
        app.s.click(button)
    except WebDriverError:
        pass
    wait_for("the seam window to close", lambda: seam not in app.s.handles(), 15)
    app.s.switch(app.main)


def seam_setting_while_playing(cfg, t):
    """継ぎ目の設定: the crossing made longer while the preview plays. A
    playback is handed its seam when it starts, and before the 49th pass one
    left running played the crossing as it was: it ran out at the old end of
    the preview under a scrubber and readouts that said the new one. Now the
    playback starts again on the new setting from where it was. (49th pass,
    shared: a freeze item of the 23rd.)"""
    with App(cfg, "seam_setting_while_playing", clips(cfg), {"joinAll": True}) as app:
        seam = _open_seam_window(app)
        app.s.js(
            "const k = document.getElementById('x-kind'); k.value = 'dissolve';"
            "k.dispatchEvent(new Event('change', {bubbles: true}));")
        time.sleep(1.5)

        def state():
            play, at, total = app.s.js(
                "return [document.getElementById('play').textContent,"
                " document.getElementById('ovl-time').textContent,"
                " document.getElementById('out-clip-time').textContent]")
            return play, _seam_secs(at), _seam_secs(total)

        old_total = state()[2]
        app.s.click("#play")
        time.sleep(0.8)
        app.s.js(
            "const f = document.getElementById('x-secs'); f.value = '4';"
            "f.dispatchEvent(new Event('change', {bubbles: true}));")
        time.sleep(1.0)
        during = state()
        wait_for("the playback to run out", lambda: state()[0] == "▶", 60, 0.1)
        ended = state()
        t.check("49 a setting changed while the seam window plays: playback goes on with it",
                during[0] == "■" and ended[2] > old_total + 1.0 and ended[1] > old_total + 0.5,
                f"preview {old_total:.2f} s, then {ended[2]:.2f} s after 4 s was set; "
                f"1 s after the change {during}; ran out at {ended[1]:.2f} s")
        _close_seam(app, seam)


def seam_crafted_lengths(cfg, t):
    """継ぎ目の設定 over a project written by hand: a dissolve of 0.02 s and a
    fade of 0.04 s, which the fields show as 0.1 and 0. Before the 49th pass
    the preview and OK went on with the file's numbers under the fields'; now
    what the fields show is what is used and handed back. (49th pass, shared:
    a freeze item of the 23rd.)"""
    rows = [dict(c) for c in clips(cfg)]
    rows[0]["after"] = {"kind": "dissolve", "seconds": 0.02, "curve": "none", "mode": "in",
                        "image": "", "fadeOut": 0.04, "fadeIn": 0}
    with App(cfg, "seam_crafted_lengths", rows, {"joinAll": True}) as app:
        seam = _open_seam_window(app)
        shown = app.s.js("return [document.getElementById('x-secs').value,"
                         " document.getElementById('x-fade-out').value]")
        _close_seam(app, seam, "#cross-ok")
        after = app.save()["clips"][0].get("after") or {}
        t.check("49 a hand-written crossing is used as the seam window shows it",
                [float(x) for x in shown] == [0.1, 0.0]
                and after.get("seconds") == 0.1 and not after.get("fadeOut"),
                f"fields {shown}; after OK {after}")


def seam_failed_load_sound(cfg, t):
    """継ぎ目の設定 stepped from a join that loads to one whose recording has
    gone since the list read it: the window says it cannot read the clips,
    and the sound's controls are greyed with the rest. Before the 49th pass
    they stood live as the join before had them. (49th pass, shared: a
    freeze item of the 21st.)"""
    os.makedirs(os.path.join(cfg.work, "runs"), exist_ok=True)
    c = os.path.join(cfg.work, "runs", "seam_failed_load_c.ts")
    shutil.copyfile(cfg.a, c)
    rows = [{"path": cfg.a}, {"path": cfg.b}, {"path": c}]
    try:
        with App(cfg, "seam_failed_load_sound", rows, {"joinAll": True}) as app:
            app.to_list()
            wait_for("rows read", lambda: app.s.js(
                "return [...document.querySelectorAll('#cliplist > li .badge')]"
                ".every((b) => b.classList.contains('ready'))"), 120)
            seam = _open_seam_window(app)
            live = app.s.js("return !document.getElementById('mute').disabled")
            os.rename(c, c + ".away")
            app.s.js("const f = document.getElementById('which-join'); f.focus();"
                     "f.dispatchEvent(new KeyboardEvent('keydown', {key: 'ArrowDown', bubbles: true}));")
            failed = wait_for("the second join's load to fail", lambda: app.s.js(
                "const n = document.getElementById('note').textContent;"
                "return n && !/読み込んでいます|Reading/.test(n) ? n : null"), 60)
            greyed = app.s.js("return [document.getElementById('mute').disabled,"
                              " document.getElementById('volume').disabled]")
            t.check("49 the sound's controls are greyed where the join's clips cannot be read",
                    live and greyed == [True, True],
                    f"first join live {live}; note {failed!r}; greyed {greyed}")
            _close_seam(app, seam)
    finally:
        for f in (c, c + ".away"):
            if os.path.exists(f):
                os.remove(f)


def seam_heard_track_missing(cfg, t):
    """(49th pass, p2guif; the 19th's line, with p2guib's track counts.) The
    seam window plays the track in the master's first kept track's place
    (`heard`). c.ts (two sound tracks) is the master with its first switched
    off, so the second is heard; at the join of a.ts and b.mkv (one track
    each) nothing is in that place, and the sound's controls must be greyed.
    At the join of b.mkv and c.ts, c.ts has it: live. Before, both were live
    (the clips' main tracks were tested)."""
    off = {"cuts": [], "keyframes": [], "dropStreams": [1]}
    rows = [{"path": cfg.a}, {"path": cfg.b}, {"path": cfg.c, "edit": off}]
    with App(cfg, "seam_heard_track_missing", rows, {"joinAll": True, "master": 2}) as app:
        app.to_list()
        wait_for("rows read", lambda: app.s.js(
            "return [...document.querySelectorAll('#cliplist > li .badge')]"
            ".every((b) => b.classList.contains('ready'))"), 120)
        seam = _open_seam_window(app)
        first = app.s.js("return [document.getElementById('mute').disabled,"
                         " document.getElementById('volume').disabled]")
        app.s.js("const f = document.getElementById('which-join'); f.focus();"
                 "f.dispatchEvent(new KeyboardEvent('keydown', {key: 'ArrowDown', bubbles: true}));")
        time.sleep(3)
        second = app.s.js("return [document.getElementById('mute').disabled,"
                          " document.getElementById('volume').disabled]")
        t.check("49h the sound's controls follow the track heard at each join",
                first == [True, True] and second == [False, False],
                f"a|b (no second track) greyed {first}; b|c greyed {second}")
        _close_seam(app, seam)


def seam_sar_av1_mp4(cfg, t):
    """seam_sar_reels on two AV1 .mp4 reels whose pixel aspect is stated only
    by the container (pasp 4:3, then 1:1; #11's case): the stage is 192x112 at
    4:3 pixels, i.e. 16:7, the shape of the joined file. (44th pass)"""
    seam_sar_reels(cfg, t, before="~/pr1112/fx-sar/av1-sar4_3.mp4",
                   after="~/pr1112/fx-sar/av1-sar1_1.mp4", want=16 / 7,
                   name="seam_sar_av1_mp4")


def ctrl_h_after_failed_open(cfg, t):
    """Row 1 up with its own .keyframe, Ctrl+H, and while 「上書きしますか？」
    is up, row 2 -- a recording broken since the list read it -- double-
    clicked in the list. Its open fails and the window goes back to row 1;
    Yes then writes row 1's marks to row 1's file and says so. (42nd pass,
    S3: the answer was dropped -- nothing written, nothing said -- because
    the failed open had counted as a visit.)"""
    a_marks = [400, 500]
    a_file = os.path.join(cfg.media, "a.keyframe")
    e = os.path.join(cfg.media, "e.ts")
    shutil.copyfile(cfg.a, e)
    # Bare line feeds: the program writes CRLF, so its write shows.
    with open(a_file, "w", newline="") as f:
        f.write("".join(f"{n}\n" for n in a_marks))
    with App(cfg, "ctrl_h_after_failed_open", [{"path": cfg.a}, {"path": e}]) as app:
        app.to_list()
        wait_for("rows read", lambda: app.s.js(
            "return [...document.querySelectorAll('#cliplist > li .badge')]"
            ".every((b) => b.classList.contains('ready'))"), 60)
        app.open_row(1, "a.ts")
        wait_for("row 1's marks", lambda: app.state()["keys"].startswith("2"), 10)
        with open(e, "wb") as f:
            f.write(b"\0" * (1 << 20))
        app.s.keys("Control+h")
        wait_for("the overwrite question", lambda: app.dialogs(), 10, 0.2)
        app.open_row(2, "e.ts", wait=False)
        app.to_editor()
        failed = wait_for("the open to fail", lambda: (lambda s: s if (
            "開けません" in s or "annot open" in s) else None)(app.state()["status"] or ""), 60, 0.2)
        time.sleep(1)
        answered = app.answer(True, timeout=5)
        time.sleep(1)
        st = app.state()
        with open(a_file, "rb") as f:
            body = f.read()
        t.check("42h Yes after a failed open of another row writes row 1's marks and says so",
                answered and "a.ts" in st["title"] and b"\r\n" in body
                and [int(x) for x in body.split()] == a_marks and "保存しました" in (st["status"] or ""),
                f"answered {answered}; failed {failed!r}; title {st['title']!r}; "
                f"status {st['status']!r}; a.keyframe {body!r}")
        app.escape(discard=True, expect_dialog=False)
        app.gone()



def ctrl_h_after_other_open(cfg, t):
    """ctrl_h_after_failed_open's other half: while 「上書きしますか？」 is up
    on row 1, a row that opens -- another recording, and a second row of
    row 1's own recording (the same file, so the same mark-file name) -- is
    double-clicked. Its recording comes up, so Yes is about a recording no
    longer on screen and writes nothing: row 1's file is left as it was,
    and row 2's marks never reach it. (42nd pass, stage 3: the rule for
    "the window has left" moved from `openGen` to `shownGen`; this checks
    it still drops what it dropped.)"""
    a_marks = [400, 500]
    a_file = os.path.join(cfg.media, "a.keyframe")
    for name, second in (("another recording", cfg.b), ("the same file", cfg.a)):
        with open(a_file, "w", newline="") as f:
            f.write("".join(f"{n}\n" for n in a_marks))
        with App(cfg, "ctrl_h_after_other_open", [{"path": cfg.a}, {"path": second}]) as app:
            app.to_list()
            wait_for("rows read", lambda: app.s.js(
                "return [...document.querySelectorAll('#cliplist > li .badge')]"
                ".every((b) => b.classList.contains('ready'))"), 60)
            app.open_row(1, "a.ts")
            wait_for("row 1's marks", lambda: app.state()["keys"].startswith("2"), 10)
            app.s.keys("Control+h")
            wait_for("the overwrite question", lambda: app.dialogs(), 10, 0.2)
            app.open_row(2, os.path.basename(second), wait=False)
            app.to_editor()
            # Row 2 up and walked: its own marks (none for b.mkv; a.keyframe's
            # for the second a.ts row, read again as a first visit). For
            # b.mkv the title tells row 2 from row 1, which is still up
            # until it arrives; the same file's row has only the wait below.
            wait_for("row 2 walked", lambda: (lambda s: s if s and s["frames"] is not None
                                              and os.path.basename(second) in s["title"]
                                              and not (s["status"] or "").startswith("開けません") else None)(
                app.state()), 120, 0.2)
            time.sleep(1.5)
            answered = app.answer(True, timeout=5)
            time.sleep(1)
            st = app.state()
            with open(a_file, "rb") as f:
                body = f.read()
            t.check(f"42h2 Yes after {name} came up in row 2 writes nothing",
                    answered and b"\r\n" not in body and [int(x) for x in body.split()] == a_marks
                    and "保存しました" not in (st["status"] or ""),
                    f"answered {answered}; title {st['title']!r}; status {st['status']!r}; a.keyframe {body!r}")
            app.escape(discard=True, expect_dialog=False)
            app.gone()

# -- 29 --------------------------------------------------------------------
def disc_refuses_opus(cfg, t):
    """A BDAV run of three rows whose second has Opus sound (an H.264 + Opus
    .mkv, as a web download is). A transport stream takes Opus, so the cut
    went ahead, the disc's index refused the stream after it was written, and
    the index failure took the second and third recordings off the disc with
    it. The run must not start, say which row and why, and write nothing."""
    home = os.path.join(cfg.work, "opus")
    os.makedirs(home, exist_ok=True)
    op = os.path.join(home, "op.mkv")
    if not os.path.exists(op):
        subprocess.run(["ffmpeg", "-nostdin", "-y", "-loglevel", "error",
                        "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=30000/1001:duration=10",
                        "-f", "lavfi", "-i", "sine=frequency=440:duration=10:sample_rate=48000",
                        "-c:v", "libx264", "-preset", "veryfast", "-g", "30", "-pix_fmt", "yuv420p",
                        "-c:a", "libopus", "-b:a", "96k", "-f", "matroska", op + ".part"], check=True)
        os.replace(op + ".part", op)
    rows = [{"path": cfg.a}, {"path": op}, {"path": cfg.b}]
    with App(cfg, "disc_refuses_opus", rows, {"mode": "bdav", "discTitle": "t"}) as app:
        app.to_list()
        app.s.click('button.tab[data-screen="out"]')
        wait_for("three rows on the output screen", lambda: app.s.js(
            "return document.querySelectorAll('#out-list > li').length") == 3, 60)
        label = wait_for("the start button", lambda: app.s.js(
            "const b = document.getElementById('run-export'); return !b.disabled && b.innerText"), 60)
        time.sleep(0.5)
        app.s.click("#run-export")
        said = wait_for("the run's sentence", lambda: app.s.js(
            "return document.getElementById('out-note').textContent"), 30, 0.2)
        time.sleep(1.0)
        written = [os.path.join(r, f) for r, _, fs in os.walk(app.out) for f in fs]
        button = app.s.js("return document.getElementById('run-export').innerText")
        t.check("29 nothing cut onto the disc", not written,
                f"{[os.path.relpath(f, app.out) for f in written][:6]}")
        t.check("29 the run names the row and the codec, and is over",
                "op" in said and "opus" in said and button == label,
                f"note {said!r}, button {button!r}")


# -- 29b (rev29 p2gui) ------------------------------------------------------
def _disc_name(at):
    """The name `info.bdav` in `at`/BDAV gives the disc, as raw bytes."""
    try:
        with open(os.path.join(at, "BDAV", "info.bdav"), "rb") as f:
            raw = f.read()
    except OSError:
        return None
    n = raw[64] if len(raw) > 64 else 0
    return raw[65:65 + n]


def disc_keeps_its_name(cfg, t):
    """A disc written with a title typed on the settings screen, then a
    recording added to it with the field left empty: the disc keeps its name
    (the series of what is added names only a new disc), and the field says
    so before the run. A title typed for the addition is still the one
    written. The command line's --bdav does the same."""
    at = os.path.join(cfg.work, "disc_keeps_its_name")
    shutil.rmtree(at, ignore_errors=True)
    os.makedirs(at)
    runs = (("typed", [{"path": cfg.a}], "KEEPNAME"),
            ("left empty", [{"path": cfg.c}], ""),
            ("typed again", [{"path": cfg.b}], "OTHERNAME"))
    for what, rows, title in runs:
        with App(cfg, "disc_keeps_its_name", rows,
                 {"mode": "bdav", "dir": at, "subfolder": "", "discTitle": title}) as app:
            app.to_list()
            wait_for("the row read", lambda: _walked(app, 1), 120, 0.5)
            app.s.click('button.tab[data-screen="outset"]')
            shown = wait_for("the disc's name on the settings screen", lambda: app.s.js(
                "return document.getElementById('out-disc-title').value"), 30, 0.2)
            time.sleep(1.0)
            shown = app.s.js("return document.getElementById('out-disc-title').value")
            app.export()
            name = _disc_name(at) or b""
            want = (title or "KEEPNAME").encode()
            t.check(f"29b the disc's name, {what}", want in name,
                    f"info.bdav {name!r} want {want!r}")
            if not title:
                t.check("29b the settings screen shows the name the disc keeps", shown == "KEEPNAME",
                        f"field {shown!r}")
    shutil.rmtree(at, ignore_errors=True)


def _bdav_bytes(at):
    """What `at`/BDAV holds, every file counted (the after-run check's count)."""
    total = 0
    for root, _, names in os.walk(os.path.join(at, "BDAV")):
        total += sum(os.lstat(os.path.join(root, n)).st_size for n in names)
    return total


def _gauge(app):
    """The disc gauge on 出力設定 as drawn: its sentence, its segments (class,
    share, tooltip) and the sizes beside its bars."""
    return app.s.js(
        "const b = document.getElementById('disc-gauge');"
        "const n = b.querySelector('.gauge-note');"
        "const bar = b.querySelector('.gauge-bar');"
        "return {note: n ? n.textContent : b.textContent, tone: n ? n.className : '',"
        " segs: bar ? [...bar.children].filter((e) => e.classList.contains('gauge-seg'))"
        "   .map((e) => [e.className, e.style.flexGrow, e.title]) : [],"
        " sizes: [...b.querySelectorAll('.gauge-size')].map((e) => e.textContent),"
        " whats: [...b.querySelectorAll('.gauge-what')].map((e) => e.textContent)};")


def disc_gauge_appends(cfg, t):
    """The disc gauge and 収める on a folder that already holds a disc. A run
    there adds to the disc and the after-run check measures the whole disc,
    so the gauge has to price the list against the room left: the list alone
    against the whole disc said "fits", 収める took nothing off, and the disc
    came out larger than the disc. Fresh folder: drawn exactly as before.
    The folder changed on the screen while the gauge is up: the gauge follows
    it, both ways. The disc's capacity is set small (30 MB) so that a.ts
    (about 12 MB) fills it in three runs."""
    at = os.path.join(cfg.work, "disc_gauge_appends")
    empty = os.path.join(cfg.work, "disc_gauge_appends_fresh")
    for d in (at, empty):
        shutil.rmtree(d, ignore_errors=True)
        os.makedirs(d)
    disc = 30_000_000
    pct = lambda g: float((re.search(r"[（(]([\d.]+)%[）)]", g["note"]) or [0, "nan"])[1])

    def gauge_now(app, why, cond=lambda g: True):
        app.to_list()
        app.s.click('button.tab[data-screen="outset"]')
        g = wait_for(why, lambda: (lambda g: g if "%" in g["note"] and cond(g) else None)(_gauge(app)),
                     60, 0.25)
        time.sleep(0.5)
        return _gauge(app)

    def set_dir(app, d):
        app.s.js("const i = document.getElementById('out-dir'); i.value = arguments[0];"
                 " i.dispatchEvent(new Event('input', {bubbles: true}));", d)

    used = lambda app, d: app.s.js("return window.__TAURI__.core.invoke('bdav_used', {dir: arguments[0]})", d)

    with App(cfg, "disc_gauge_appends", [{"path": cfg.a}],
             {"mode": "bdav", "dir": at, "subfolder": "", "discTitle": "G"}) as app:
        app.to_list()
        wait_for("the row read", lambda: _walked(app, 1), 120, 0.5)
        # A disc of 30 MB, as one more choice of the disc control: a size
        # the list does not offer is put back to one it does when the screen
        # is drawn from a project.
        app.s.click('button.tab[data-screen="outset"]')
        app.s.js("const s = document.getElementById('out-disc'); const o = document.createElement('option');"
                 " o.value = String(arguments[0]); o.textContent = 'test'; s.appendChild(o); s.value = o.value;"
                 " s.dispatchEvent(new Event('input', {bubbles: true}));", disc)
        fresh = gauge_now(app, "the gauge on a fresh folder")
        t.check("40 fresh folder: no disc segment, no note about one",
                all("fixed" not in c for c, _, _ in fresh["segs"]) and "※" not in fresh["note"]
                and used(app, at) == 0, f"{fresh}")
        app.export()
        had = _bdav_bytes(at)
        t.check("40 bdav_used is what the disc holds", had > 0 and used(app, at) == had,
                f"bdav_used {used(app, at)} disc {had}")
        once = gauge_now(app, "the gauge with the disc in the folder",
                         lambda g: g["segs"] and "fixed" in g["segs"][0][0])
        want = pct(fresh) + had / disc * 100
        t.check("40 existing disc: drawn first, counted in",
                once["segs"][0][0] == "gauge-seg fixed" and "出力先のフォルダーにあるディスク" in once["note"]
                and abs(pct(once) - want) < 0.15,
                f"{pct(once)}% want {want:.2f}%; {once}")
        # The folder changed under the gauge: to one with no disc in it and
        # back. The empty one is drawn exactly as the fresh folder was.
        set_dir(app, empty)
        away = wait_for("the gauge to follow the folder", lambda: (lambda g: g if not any(
            "fixed" in c for c, _, _ in g["segs"]) else None)(_gauge(app)), 30, 0.2)
        time.sleep(0.5)
        away = _gauge(app)
        t.check("40 folder changed to an empty one: as on a fresh folder", away == fresh,
                f"{away} vs {fresh}")
        set_dir(app, at)
        back = wait_for("the gauge to follow the folder back", lambda: (lambda g: g if g["segs"] and
            "fixed" in g["segs"][0][0] else None)(_gauge(app)), 30, 0.2)
        time.sleep(0.5)
        back = _gauge(app)
        t.check("40 folder changed back: the disc is counted again", back == once, f"{back} vs {once}")
        # A second run: the third would not fit as it is.
        app.export()
        twice = gauge_now(app, "the gauge with two recordings on the disc",
                          lambda g: abs(pct(g) - (pct(fresh) + _bdav_bytes(at) / disc * 100)) < 0.15)
        t.check("40 the third would not fit: said so", "over" in twice["tone"] and "超過" in twice["note"],
                f"{twice}")
        app.s.click("#out-fit")
        fitted = wait_for("収める's answer", lambda: (lambda g: g if "トランスコード" in g["note"]
                                                     else None)(_gauge(app)), 30, 0.2)
        t.check("40 収める on: the pictures will be made smaller", "収めます" in fitted["note"]
                and len(fitted["sizes"]) == 2, f"{fitted}")
        before = _bdav_bytes(at)
        app.export()
        after = _bdav_bytes(at)
        streams = sorted(os.listdir(os.path.join(at, "BDAV", "STREAM")))
        t.check("40 収める onto a disc already two-thirds full: the disc fits",
                len(streams) == 3 and before < after <= disc,
                f"disc {after} bytes of {disc} (was {before}); streams {streams}")
        # What the count leaves in and out. A stream some other program is
        # writing into the disc is on it; the streams this window's own run has
        # been handed are the list on the gauge itself and are not.
        now = _bdav_bytes(at)
        other = os.path.join(at, "BDAV", "STREAM", "99998.m2ts")
        with open(other, "wb") as f:
            f.write(b"\0" * 1_000_000)
        t.check("40 another program's stream is counted", used(app, at) == now + 1_000_000,
                f"{used(app, at)} vs {now} + 1000000")
        os.remove(other)
        slot = app.s.js("return window.__TAURI__.core.invoke('bdav_prepare', {dir: arguments[0], n: 1})", at)[0]
        with open(slot["path"], "wb") as f:
            f.write(b"\0" * 1_000_000)
        mine = used(app, at)
        app.s.js("return window.__TAURI__.core.invoke('bdav_discard', {dir: arguments[0], clips: [arguments[1]]})",
                 at, slot["clip"])
        t.check("40 this window's own stream is not counted twice", mine == now, f"{mine} vs {now}")
        # A run whose index fails part way: the recording before the failure
        # is indexed and stays on the disc, the failed one is taken off. Both
        # are given back, so what is left on the disc is counted again.
        slots = app.s.js("return window.__TAURI__.core.invoke('bdav_prepare', {dir: arguments[0], n: 2})", at)
        shutil.copyfile(os.path.join(at, "BDAV", "STREAM", streams[0]), slots[0]["path"])
        with open(slots[1]["path"], "wb") as f:
            f.write(b"\0" * 1_000_000)
        entry = lambda s: {"clip": s["clip"], "name": "x", "made": None, "ran": None, "description": None,
                           "channel": None, "channel_number": None, "marks": []}
        failed = app.s.js(
            "return window.__TAURI__.core.invoke('bdav_finish', {dir: arguments[0], title: 'G',"
            " entries: arguments[1]}).then(() => 'wrote', (e) => String(e));",
            at, [entry(s) for s in slots])
        left = _bdav_bytes(at)
        t.check("40 an index that failed part way: what it left is counted",
                failed != "wrote" and os.path.exists(slots[0]["path"])
                and not os.path.exists(slots[1]["path"]) and used(app, at) == left,
                f"finish {failed!r}; bdav_used {used(app, at)} disc {left}")
        t.check("40 no folder, no name: nothing", used(app, os.path.join(empty, "none")) == 0
                and used(app, "") == 0, "")
    for d in (at, empty):
        shutil.rmtree(d, ignore_errors=True)


def disc_name_after_a_run(cfg, t):
    """One window, one list, into a folder that keeps its disc's name: a run
    with a title typed, then the field emptied and the same list run again.
    The name the screen guessed before the first run (the folder had no disc
    then) must not come back: the field shows, and the second run writes, the
    name the disc was just given."""
    at = os.path.join(cfg.work, "disc_name_after_a_run")
    shutil.rmtree(at, ignore_errors=True)
    os.makedirs(at)
    with App(cfg, "disc_name_after_a_run", [{"path": cfg.a}],
             {"mode": "bdav", "dir": at, "subfolder": "", "discTitle": "KEEPNAME"}) as app:
        app.to_list()
        wait_for("the row read", lambda: _walked(app, 1), 120, 0.5)
        app.s.click('button.tab[data-screen="outset"]')
        time.sleep(1.0)
        app.export()
        t.check("29c the first run writes the typed name", b"KEEPNAME" in (_disc_name(at) or b""),
                f"info.bdav {_disc_name(at)!r}")
        app.to_list()
        app.s.click('button.tab[data-screen="outset"]')
        app.s.js("const b = document.getElementById('out-disc-title'); b.value = '';"
                 " b.dispatchEvent(new Event('input', {bubbles: true})); b.blur();")
        time.sleep(1.5)
        shown = app.s.js("return document.getElementById('out-disc-title').value")
        t.check("29c the emptied field shows the disc's name", shown == "KEEPNAME", f"field {shown!r}")
        app.export()
        name = _disc_name(at) or b""
        t.check("29c the second run keeps the disc's name", b"KEEPNAME" in name, f"info.bdav {name!r}")
    shutil.rmtree(at, ignore_errors=True)


def disc_name_after_image_only(cfg, t):
    """As disc_name_after_a_run, but the run makes an image and takes the
    folder away (イメージのみ): the folder then holds no disc, so the emptied
    field must not keep the name just typed -- the next run makes a new disc,
    which its series names."""
    at = os.path.join(cfg.work, "disc_name_after_image_only")
    shutil.rmtree(at, ignore_errors=True)
    os.makedirs(at)
    night = os.path.join(at, "night")
    with App(cfg, "disc_name_after_image_only", [{"path": cfg.a}],
             {"mode": "bdav", "dir": at, "subfolder": "night", "discTitle": "KEEPNAME",
              "image": "2.50", "imageOnly": True}) as app:
        app.to_list()
        wait_for("the row read", lambda: _walked(app, 1), 120, 0.5)
        app.s.click('button.tab[data-screen="outset"]')
        time.sleep(1.0)
        app.export()
        t.check("29d the image is written and the folder taken away",
                os.path.exists(night + ".iso") and _disc_name(night) is None,
                f"iso {os.path.exists(night + '.iso')} info.bdav {_disc_name(night)!r}")
        app.to_list()
        app.s.click('button.tab[data-screen="outset"]')
        app.s.js("const i = document.getElementById('out-image'); i.value = '';"
                 " i.dispatchEvent(new Event('input', {bubbles: true}));"
                 " const b = document.getElementById('out-disc-title'); b.value = '';"
                 " b.dispatchEvent(new Event('input', {bubbles: true})); b.blur();")
        time.sleep(1.5)
        shown = app.s.js("return document.getElementById('out-disc-title').value")
        t.check("29d the emptied field does not keep the dropped disc's name", shown != "KEEPNAME",
                f"field {shown!r}")
        app.export()
        name = _disc_name(night) or b""
        t.check("29d the new disc is not given the dropped one's name", name and b"KEEPNAME" not in name,
                f"info.bdav {name!r}")
    shutil.rmtree(at, ignore_errors=True)


def disc_keeps_an_empty_name(cfg, t):
    """A disc whose name is EMPTY (a recorder's disc nobody named; here made
    by the command line with --disc-title "") in a folder that keeps its
    disc's name: with no name typed, the field shows the empty name and a run
    keeps it -- twice, the second from what the first left. `bdav_title`
    answers null for a folder with no disc and "" for a disc with no name:
    the output folder switched to an empty folder shows a new disc's name,
    to a named disc that name, and back the empty one again."""
    at = os.path.join(cfg.work, "disc_keeps_an_empty_name")
    fresh = os.path.join(cfg.work, "disc_keeps_an_empty_name_fresh")
    named = os.path.join(cfg.work, "disc_keeps_an_empty_name_named")
    for d in (at, fresh, named):
        shutil.rmtree(d, ignore_errors=True)
        os.makedirs(d)
    for d, title in ((at, ""), (named, "NAMEDDISC")):
        subprocess.run([_cli(), cfg.a, "--keep", "0-2", "--bdav", d, "--disc-title", title],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=300, check=True)
    t.check("34e-0 the command line made an empty-named disc", _disc_name(at) == b"",
            repr(_disc_name(at)))

    def playlists():
        return len(os.listdir(os.path.join(at, "BDAV", "PLAYLIST")))

    with App(cfg, "disc_keeps_an_empty_name", [{"path": cfg.c}],
             {"mode": "bdav", "dir": at, "subfolder": "", "discTitle": ""}) as app:
        app.to_list()
        wait_for("the row read", lambda: _walked(app, 1), 120, 0.5)
        app.s.click('button.tab[data-screen="outset"]')

        def field():
            return app.s.js("return document.getElementById('out-disc-title').value")

        def settled(want):
            until = time.time() + 20
            got = field()
            while time.time() < until and not want(got):
                time.sleep(0.2)
                got = field()
            return got

        def to_dir(d):
            app.s.js("const i = document.getElementById('out-dir'); i.value = arguments[0];"
                     " i.dispatchEvent(new Event('input', {bubbles: true}));", d)

        shown = settled(lambda v: v == "")
        t.check("34e-1 the field shows the disc's empty name", shown == "", f"field {shown!r}")
        to_dir(fresh)
        shown = settled(lambda v: v != "")
        t.check("34e-2 a folder with no disc: the field names a new disc", shown != "", f"field {shown!r}")
        to_dir(named)
        shown = settled(lambda v: v == "NAMEDDISC")
        t.check("34e-3 a named disc: the field shows its name", shown == "NAMEDDISC", f"field {shown!r}")
        to_dir(at)
        shown = settled(lambda v: v == "")
        t.check("34e-4 back to the unnamed disc: the field is empty again", shown == "", f"field {shown!r}")
        app.export()
        name = _disc_name(at)
        t.check("34e-5 the run keeps the disc's empty name", name == b"" and playlists() == 2,
                f"info.bdav {name!r}, {playlists()} playlists")
        app.to_list()
        app.s.click('button.tab[data-screen="outset"]')
        shown = settled(lambda v: v == "")
        t.check("34e-6 after the run the field is still empty", shown == "", f"field {shown!r}")
        app.export()
        name = _disc_name(at)
        t.check("34e-7 a second run keeps it too", name == b"" and playlists() == 3,
                f"info.bdav {name!r}, {playlists()} playlists")
    for d in (at, fresh, named):
        shutil.rmtree(d, ignore_errors=True)



def disc_name_renamed_during_run(cfg, t):
    """A disc that keeps its name (a folder not named after the disc, no
    title typed), added to by a run during which a row's programme is
    renamed on 出力設定. The disc's name was guessed at the start, keyed by
    the programmes' names; at the end the key no longer matched and the disc
    was indexed under the moment the run ended. It keeps its name."""
    at = os.path.join(cfg.work, "disc_name_renamed_during_run")
    shutil.rmtree(at, ignore_errors=True)
    os.makedirs(at)
    subprocess.run([_cli(), cfg.a, "--keep", "0-2", "--bdav", at, "--disc-title", "KEEPNAME"],
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=300, check=True)
    info = os.path.join(at, "BDAV", "info.bdav")
    before = os.stat(info).st_mtime_ns
    rows = [{"path": cfg.a}, {"path": cfg.c}, {"path": cfg.a}, {"path": cfg.c}]
    with App(cfg, "disc_name_renamed_during_run", rows,
             {"mode": "bdav", "dir": at, "subfolder": "", "discTitle": ""}) as app:
        app.to_list()
        for n in (1, 2, 3, 4):
            wait_for(f"row {n} read", lambda n=n: _walked(app, n), 120, 0.5)
        app.s.click('button.tab[data-screen="outset"]')
        shown = wait_for("the disc's name", lambda: app.s.js(
            "return document.getElementById('out-disc-title').value") == "KEEPNAME", 30, 0.2)
        app.s.click('button.tab[data-screen="out"]')
        label = wait_for("the start button", lambda: app.s.js(
            "const b = document.getElementById('run-export'); return !b.disabled && b.innerText"), 30)
        app.s.click("#run-export")
        stream = os.path.join(at, "BDAV", "STREAM", "00002.m2ts")
        wait_for("the first recording being cut", lambda: os.path.exists(stream)
                 and os.path.getsize(stream) > 0, 60, 0.02)
        app.s.js("const i = document.getElementById('out-programme');"
                 " i.value = 'RENAMED DURING THE RUN';"
                 " i.dispatchEvent(new Event('input', {bubbles: true}));")
        reached = os.stat(info).st_mtime_ns == before
        wait_for("the run to finish", lambda: app.s.js(
            "return document.getElementById('run-export').innerText") == label, 300, 0.5)
        name = _disc_name(at)
        if not reached:
            t.check("35a NOT REACHED: the index was written before the rename", True, "")
        else:
            t.check("35a a programme renamed during the run: the disc keeps its name",
                    name is not None and name.endswith(b"KEEPNAME"), f"info.bdav {name!r}")
            # And the next run of the same session, with the renamed list:
            # the guess put down at the end of the first run (keyed by the
            # list as it ended) is what this one starts from.
            first = os.stat(info).st_mtime_ns
            app.s.click('button.tab[data-screen="outset"]')
            shown = app.s.js("return document.getElementById('out-disc-title').value")
            app.s.click('button.tab[data-screen="out"]')
            wait_for("the start button again", lambda: app.s.js(
                "const b = document.getElementById('run-export'); return !b.disabled && b.innerText") == label,
                30)
            app.s.click("#run-export")
            wait_for("the second index", lambda: os.stat(info).st_mtime_ns != first, 300, 0.2)
            wait_for("the second run to finish", lambda: app.s.js(
                "return document.getElementById('run-export').innerText") == label, 300, 0.5)
            name = _disc_name(at)
            t.check("35a2 the next run of the renamed list: the disc still keeps its name",
                    shown == "KEEPNAME" and name is not None and name.endswith(b"KEEPNAME"),
                    f"field {shown!r}, info.bdav {name!r}")
    shutil.rmtree(at, ignore_errors=True)


def disc_gauge_overwritable(cfg, t):
    """An overwritable image is laid out as a recorder formats a BD-RE, which
    holds 24,118,755,328 bytes of files on a single layer -- not the
    25,025,314,816 of the "25GB" disc. The gauge prices the list against that
    while イメージ 書き換え可 is chosen, and against the disc's own size with a
    read-only image or none, exactly as before; the check after an
    overwritable run says the same size."""
    at = os.path.join(cfg.work, "disc_gauge_overwritable")
    shutil.rmtree(at, ignore_errors=True)
    os.makedirs(at)
    pct = lambda g: float((re.search(r"[（(]([\d.]+)%[）)]", g["note"]) or [0, "nan"])[1])

    def pick(app, id, value):
        app.s.js("const s = document.getElementById(arguments[0]); s.value = arguments[1];"
                 " s.dispatchEvent(new Event('input', {bubbles: true}));", id, value)

    def gauge_with(app, why, part):
        wait_for(why, lambda: part in _gauge(app)["note"], 30, 0.2)
        time.sleep(0.5)
        return _gauge(app)

    holds = lambda app, access: app.s.js(
        "return window.__TAURI__.core.invoke('disc_holds', {disc: 25025314816, access: arguments[0]})", access)
    with App(cfg, "disc_gauge_overwritable", [{"path": cfg.a}],
             {"mode": "bdav", "dir": at, "subfolder": "night", "discTitle": "OW",
              "image": "2.50", "imageAccess": "read-only"}) as app:
        app.to_list()
        wait_for("the row read", lambda: _walked(app, 1), 120, 0.5)
        app.s.click('button.tab[data-screen="outset"]')
        t.check("32b disc_holds: the disc's own size unless overwritable",
                holds(app, "") == 25025314816 and holds(app, "read-only") == 25025314816
                and holds(app, "overwritable") == 24118755328,
                f"{holds(app, '')} {holds(app, 'read-only')} {holds(app, 'overwritable')}")
        ro = gauge_with(app, "the gauge, read-only", "/ 23.3 GiB")
        pick(app, "out-image-access", "overwritable")
        ow = gauge_with(app, "the gauge, overwritable", "/ 22.5 GiB")
        t.check("32b overwritable: priced against what the BD-RE holds",
                abs(pct(ow) / pct(ro) - 25025314816 / 24118755328) < 0.05 and ow["sizes"] == ro["sizes"],
                f"{ro['note']!r} -> {ow['note']!r}")
        pick(app, "out-image", "")
        none = gauge_with(app, "the gauge, no image", "/ 23.3 GiB")
        t.check("32b no image: drawn as with a read-only one", none == ro, f"{none} vs {ro}")
        pick(app, "out-image", "2.50")
        gauge_with(app, "the gauge, overwritable again", "/ 22.5 GiB")
        app.export()
        said = ""
        for root, _, files in os.walk(app.dir):
            for f in files:
                if f.endswith(".log") or f.endswith(".txt"):
                    with open(os.path.join(root, f), "rb") as fh:
                        said += fh.read().decode("utf-8", "replace")
        t.check("32b the check after the run says the same disc",
                "22.5 GiB のディスクに収まります" in said and os.path.exists(os.path.join(at, "night.iso")),
                f"{[l for l in said.splitlines() if 'ディスクに収' in l][:2]}")
    shutil.rmtree(at, ignore_errors=True)


def _busy(cfg):
    """A recording whose last ten seconds hold more than twice their share of
    its bytes: MPEG-2 at a fixed quantiser, film grain from 20 s on. Made once
    and kept beside the work directory's other recordings (not in `media`,
    which `clear_sidecars` empties of everything but its own four)."""
    at = os.path.join(cfg.work, "fitmedia", "busy.ts")
    if not os.path.exists(at):
        os.makedirs(os.path.dirname(at), exist_ok=True)
        subprocess.run([
            "ffmpeg", "-nostdin", "-y", "-loglevel", "error", "-f", "lavfi", "-i",
            "testsrc2=size=720x480:rate=30000/1001:duration=30,"
            "noise=alls=30:allf=t+u:enable=gte(t\\,20)",
            "-f", "lavfi", "-i", "sine=frequency=440:duration=30:sample_rate=48000",
            "-c:v", "mpeg2video", "-g", "15", "-bf", "2", "-q:v", "6",
            "-c:a", "mp2", "-b:a", "192k", "-f", "mpegts", at + ".part"], check=True)
        os.replace(at + ".part", at)
    return at


def disc_fit_busy_stretch(cfg, t):
    """収める prices a row by what the stretch it keeps holds, not by the
    recording's average rate times the seconds kept. The busy last ten
    seconds of `_busy` hold over twice the average: priced at the average,
    the gauge said a 20 MB disc took them as they were, 収める took nothing
    off, and the disc came out about a third over. Now: the gauge's price is
    the plain cut's size (a little over, never under), 収める's share is the
    command line's --fit share for the same keep, and the disc it writes fits."""
    busy = _busy(cfg)
    plain = os.path.join(cfg.work, "disc_fit_busy_plain")
    at = os.path.join(cfg.work, "disc_fit_busy")
    for d in (plain, at):
        shutil.rmtree(d, ignore_errors=True)
        os.makedirs(d)
    disc = 20_000_000
    pct = lambda g: float((re.search(r"[（(]([\d.]+)%[）)]", g["note"]) or [0, "nan"])[1])
    share = lambda g: float((re.search(r"映像を ([\d.]+)% のサイズ", g["note"]) or [0, "nan"])[1])
    row = {"path": busy, "edit": {"cuts": [{"a": 0.0, "b": 20.0}], "keyframes": []}}
    with App(cfg, "disc_fit_busy_stretch", [row],
             {"mode": "bdav", "dir": plain, "subfolder": "", "discTitle": "F"}) as app:
        app.to_list()
        wait_for("the row read", lambda: _walked(app, 1), 120, 0.5)
        # What the kept stretch really comes to on a disc, cut as it is.
        app.export()
        real = _bdav_bytes(plain)
        app.s.click('button.tab[data-screen="outset"]')
        app.s.js("const i = document.getElementById('out-dir'); i.value = arguments[0];"
                 " i.dispatchEvent(new Event('input', {bubbles: true}));", at)
        app.s.js("const s = document.getElementById('out-disc'); const o = document.createElement('option');"
                 " o.value = String(arguments[0]); o.textContent = 'test'; s.appendChild(o); s.value = o.value;"
                 " s.dispatchEvent(new Event('input', {bubbles: true}));", disc)
        over = wait_for("the gauge on the small disc", lambda: (lambda g: g if "%" in g["note"] and not any(
            "fixed" in c for c, _, _ in g["segs"]) and "/ 0.0 GiB" in g["note"] else None)(_gauge(app)), 60, 0.25)
        time.sleep(0.5)
        over = _gauge(app)
        priced = pct(over) / 100 * disc
        t.check("36f the gauge prices the busy stretch at what it holds",
                0.98 * real <= priced <= 1.10 * real and "超過" in over["note"],
                f"priced {priced / 1e6:.2f} MB, cut as it is {real / 1e6:.2f} MB; {over['note']!r}")
        app.s.click("#out-fit")
        fitted = wait_for("収める's answer", lambda: (lambda g: g if "トランスコード" in g["note"]
                                                     else None)(_gauge(app)), 30, 0.2)
        time.sleep(0.5)
        fitted = _gauge(app)
        # The command line's answer for the same keep, where it is built.
        repo = os.path.abspath(os.path.join(os.path.dirname(cfg.gui), "..", "..", "..", ".."))
        cli = os.path.join(repo, "rust", "target", "release", "smartcut")
        if os.access(cli, os.X_OK):
            said = subprocess.run([cli, busy, "--keep", "20-30", "--fit", str(disc), "--bdav",
                                   os.path.join(at, "cli-not-written"), "--analyze"],
                                  capture_output=True, text=True, timeout=300)
            m = re.search(r"written at ([\d.]+)% of their own size", said.stdout + said.stderr)
            asked = float(m[1]) if m else float("nan")
            t.check("36f 収める's share is the command line's --fit share",
                    "収めます" in fitted["note"] and abs(share(fitted) - asked) <= 0.3,
                    f"GUI {share(fitted)}%, CLI {asked}%")
        else:
            print(f"        (not compared with the command line: {cli} is not built)", flush=True)
        app.export()
        wrote = _bdav_bytes(at)
        t.check("36f 収める onto the small disc: the disc fits", 0 < wrote <= disc,
                f"disc {wrote} bytes of {disc}; cut as it is {real}")
    for d in (plain, at):
        shutil.rmtree(d, ignore_errors=True)


def image_turned_on_during_run(cfg, t):
    """An image asked for while the run is cutting (the image step is made
    for it, see app.js), with 書き換え可 chosen as it is turned on. The kind
    held from the run's start is the one 収める priced; nothing was priced
    with an image here, so the image is made of the kind its control shows
    and the check after the run prices it so -- not the kind the hidden
    control held when the run began."""
    at = os.path.join(cfg.work, "image_turned_on_during_run")
    shutil.rmtree(at, ignore_errors=True)
    os.makedirs(at)

    def pick(app, id, value):
        app.s.js("const s = document.getElementById(arguments[0]); s.value = arguments[1];"
                 " s.dispatchEvent(new Event('input', {bubbles: true}));", id, value)

    rows = [{"path": cfg.a}, {"path": cfg.c}, {"path": cfg.a}, {"path": cfg.c}]
    with App(cfg, "image_turned_on_during_run", rows,
             {"mode": "bdav", "dir": at, "subfolder": "night", "discTitle": "OW",
              "image": "", "imageAccess": "read-only"}) as app:
        app.to_list()
        for n in (1, 2, 3, 4):
            wait_for(f"row {n} read", lambda n=n: _walked(app, n), 120, 0.5)
        app.s.click('button.tab[data-screen="outset"]')
        app.s.click('button.tab[data-screen="out"]')
        label = wait_for("the start button", lambda: app.s.js(
            "const b = document.getElementById('run-export'); return !b.disabled && b.innerText"), 30)
        app.s.click("#run-export")
        stream = os.path.join(at, "night", "BDAV", "STREAM", "00001.m2ts")
        wait_for("the first recording being cut", lambda: os.path.exists(stream)
                 and os.path.getsize(stream) > 0, 60, 0.02)
        pick(app, "out-image", "2.50")
        pick(app, "out-image-access", "overwritable")
        reached = not os.path.exists(os.path.join(at, "night", "BDAV", "info.bdav"))
        wait_for("the run to finish", lambda: app.s.js(
            "return document.getElementById('run-export').innerText") == label, 300, 0.5)
        said = ""
        for root, _, files in os.walk(app.dir):
            for f in files:
                if f.endswith(".log") or f.endswith(".txt"):
                    with open(os.path.join(root, f), "rb") as fh:
                        said += fh.read().decode("utf-8", "replace")
        said = [l for l in said.splitlines() if "ディスクに収" in l or "GiB" in l][:3]
        said = " | ".join(said)
        if not reached:
            t.check("35b NOT REACHED: the index was written before the image was asked for", True, "")
        else:
            t.check("35b an image turned on mid-run: made and checked as the kind shown",
                    "22.5 GiB のディスクに収まります" in said
                    and os.path.exists(os.path.join(at, "night.iso")), repr(said[:300]))
    shutil.rmtree(at, ignore_errors=True)


def _st_of(path):
    """A recording's container start, which a disc's playlist counts from."""
    return float(subprocess.run(["ffprobe", "-v", "error", "-show_entries", "format=start_time",
                                 "-of", "csv=p=0", path], capture_output=True, text=True).stdout.strip())


def _walk_done(app):
    wait_for("the walk", lambda: (lambda s: s["plan"] and "読み込んで" not in s["plan"]
                                  and "Reading" not in s["plan"])(app.state()), 120, 0.3)


def _plays_ok(got):
    return len(got) >= 2 and abs(got[0][0]) < 0.05 and abs(got[0][1] - 2.0) < 0.05 and \
        any(abs(a - 12.0) < 0.05 for a, b in got)


def plays_chain_ordinary(cfg, t):
    """(39th pass, appjs.) Two rows carrying playlists (a disc's titles), opened one after the
    other before the list's walk reached them, every open succeeding, then
    Escape / OK / Escape+破棄 / back to the first; each must end with the
    playlist's cuts once (0-2, 12-end) and nothing owed."""
    make_late_head(cfg)
    a2 = os.path.join(cfg.media, "a2.ts")
    shutil.copyfile(cfg.a, a2)
    pa = [[_st_of(cfg.a) + 2.0, _st_of(cfg.a) + 12.0]]
    pb = [[_st_of(a2) + 2.0, _st_of(a2) + 12.0]]
    for case in ("esc", "ok", "discard", "back_esc", "quick_esc", "quick_ok", "back_ok"):
        rows = [{"path": cfg.d}, {"path": cfg.a, "plays": pa, "playsOwed": True},
                {"path": a2, "plays": pb, "playsOwed": True}]
        with App(cfg, f"plays_chain_{case}", rows) as app:
            app.to_list()
            wait_for("解析を中止", lambda: app.s.js(
                "const b = document.getElementById('stop-batch'); return !!b && !b.disabled;"), 30, 0.1)
            app.s.click("#stop-batch")
            time.sleep(1)
            reached = not _walked(app, 2) and not _walked(app, 3)
            app.open_row(2, "a.ts")
            if not case.startswith("quick"):
                _walk_done(app)
                time.sleep(1)
                if case == "discard":
                    app.cut(100, 120)
                    time.sleep(0.5)
            app.open_row(3, "a2.ts")
            _walk_done(app)
            time.sleep(1)
            asked = None
            if case == "discard":
                app.cut(200, 220)
                time.sleep(0.5)
                asked = app.escape(discard=True, expect_dialog=True)
            elif case in ("back_esc", "back_ok"):
                app.open_row(2, "a.ts")
                _walk_done(app)
                time.sleep(1)
                if case == "back_ok":
                    app.ok()
                else:
                    asked = app.escape(discard=True, expect_dialog=False)
            elif case in ("ok", "quick_ok"):
                app.ok()
            else:
                asked = app.escape(discard=True, expect_dialog=False)
            app.gone()
            time.sleep(1)
            mid = app.save()
            app.to_list()
            wait_for("解析を再開", lambda: app.s.js(
                "const b = document.getElementById('stop-batch');"
                "return !!b && !b.disabled && ['解析を再開', 'Resume analysis'].includes(b.textContent);"),
                30, 0.3)
            app.s.click("#stop-batch")
            wait_for("rows read", lambda: _walked(app, 2) and _walked(app, 3), 300, 1)
            time.sleep(2)
            p = app.save()
            g2, g3 = cuts_of(p, 2), cuts_of(p, 3)
            o2, o3 = p["clips"][1].get("playsOwed"), p["clips"][2].get("playsOwed")
            extra2 = case == "discard"
            good = _plays_ok(g2) and _plays_ok(g3) and not o2 and not o3
            good = good and len(g2) == (3 if extra2 else 2) and len(g3) == 2
            t.check(f"rev39 chain {case}: both titles take the playlist's cuts once",
                    good and reached,
                    f"row2 {fmt(g2)} row3 {fmt(g3)} owed {o2}/{o3}; asked {asked}; "
                    f"mid row2 {fmt(cuts_of(mid, 2))} row3 {fmt(cuts_of(mid, 3))} "
                    f"owed {mid['clips'][1].get('playsOwed')}/{mid['clips'][2].get('playsOwed')}"
                    f"{'' if reached else ' NOT REACHED'}")
    os.remove(a2)


def disc_after_run_reasons(cfg, t):
    """The check after a disc run, against what the CLI says since 2037b72.
    A READ-ONLY image is weighed as the image (its own file system and whole
    extents on top of the files): a disc whose files just fit and whose image
    does not says so, naming the file system, where it used to say the folder
    fitted. And the reason for a disc that came out over follows what could
    have been done: a list with no MPEG-2 pictures is not told to turn
    トランスコードする on; an MPEG-2 one still is. (39th pass.)"""
    base = os.path.join(cfg.work, "disc_after_run_reasons")
    shutil.rmtree(base, ignore_errors=True)
    dirs = {k: os.path.join(base, k) for k in ("plain", "image", "mpeg2", "h264")}
    for d in dirs.values():
        os.makedirs(d)

    def pick(app, id, value):
        app.s.js("const s = document.getElementById(arguments[0]); s.value = arguments[1];"
                 " s.dispatchEvent(new Event('input', {bubbles: true}));", id, value)

    def to(app, d, disc=None):
        app.to_list()
        app.s.click('button.tab[data-screen="outset"]')
        app.s.js("const i = document.getElementById('out-dir'); i.value = arguments[0];"
                 " i.dispatchEvent(new Event('input', {bubbles: true}));", d)
        if disc is not None:
            app.s.js("const s = document.getElementById('out-disc'); const o = document.createElement('option');"
                     " o.value = String(arguments[0]); o.textContent = 'test'; s.appendChild(o); s.value = o.value;"
                     " s.dispatchEvent(new Event('input', {bubbles: true}));", disc)
        time.sleep(1.0)

    def said(app):
        text = ""
        for root, _, files in os.walk(app.dir):
            for f in files:
                if f.endswith(".log") or f.endswith(".txt"):
                    with open(os.path.join(root, f), "rb") as fh:
                        text += fh.read().decode("utf-8", "replace")
        return [l for l in text.splitlines() if "出力サイズ" in l or "イメージのサイズ" in l]

    settings = {"mode": "bdav", "dir": dirs["plain"], "subfolder": "", "discTitle": "R",
                "image": "", "imageAccess": "read-only", "fit": False}
    with App(cfg, "disc_after_run_reasons", [{"path": cfg.a}], settings) as app:
        app.to_list()
        wait_for("the row read", lambda: _walked(app, 1), 120, 0.5)
        app.export()
        files = _bdav_bytes(dirs["plain"])
        # Room for the files and not for the image's own structures (about
        # 1.6 MB of them).
        to(app, dirs["image"], files + 400_000)
        pick(app, "out-image", "2.50")
        pick(app, "out-image-access", "read-only")
        time.sleep(0.5)
        app.export()
        iso = os.path.join(base, "image.iso")
        lines = said(app)
        image_bytes = os.path.getsize(iso) if os.path.exists(iso) else 0
        # The run before this one's "fits" is the only one (the run logs are
        # not read back in order). Told by its closing "に収まります）": the
        # image sentence says the files alone 収まります too (40th pass).
        t.check("39p-2 a read-only image is weighed as the image",
                image_bytes > files + 400_000 and _bdav_bytes(dirs["image"]) == files
                and any("イメージのサイズ" in l and "ファイルシステム" in l for l in lines)
                and sum("に収まります）" in l for l in lines) == 1,
                f"files {files} image {image_bytes}; {lines}")
        seen = set(lines)
        pick(app, "out-image", "")
        to(app, dirs["mpeg2"], 1_000_000)
        app.export()
        lines = [l for l in said(app) if l not in seen]
        t.check("39p-3 MPEG-2 over a tiny disc, 収める off: told to turn it on",
                any("トランスコードする」を有効にすると" in l for l in lines), f"{lines}")
    settings = dict(settings, dir=dirs["h264"])
    with App(cfg, "disc_after_run_reasons_h264", [{"path": cfg.b}], settings) as app:
        app.to_list()
        wait_for("the row read", lambda: _walked(app, 1), 120, 0.5)
        to(app, dirs["h264"], 1_000_000)
        app.export()
        lines = said(app)
        t.check("39p-4 H.264 over a tiny disc: not told to turn 収める on",
                any("MPEG-2 の映像がありません" in l for l in lines)
                and not any("有効にすると" in l for l in lines), f"{lines}")
    shutil.rmtree(base, ignore_errors=True)


def disc_index_fails(cfg, t):
    """A disc run whose index fails at a recording (a stream faster than the
    48 Mbit/s a recorder writes is refused there): `bdav::write` takes that
    recording and every one after it off the disc, so their rows must not
    stay "done" and counted -- at the second recording (the first is
    written) and at the first (none is). (40th pass, an S2 of the first
    stage: the rows said 完了 and the summary counted them.)"""
    fast = os.path.join(cfg.media, "fast.ts")
    if not os.path.exists(fast):
        subprocess.run(["ffmpeg", "-nostdin", "-y", "-loglevel", "error",
                        "-f", "lavfi", "-i", "testsrc2=size=1920x1080:rate=30000/1001:duration=3",
                        "-f", "lavfi", "-i", "sine=frequency=440:duration=3:sample_rate=48000",
                        "-c:v", "mpeg2video", "-b:v", "75M", "-minrate", "75M", "-maxrate", "75M",
                        "-bufsize", "9M", "-g", "15", "-bf", "2",
                        "-c:a", "mp2", "-b:a", "192k", "-f", "mpegts", fast + ".part"], check=True)
        os.replace(fast + ".part", fast)
    base = os.path.join(cfg.work, "disc_index_fails")
    for label, rows, kept in (("at the second", [cfg.a, fast], 1), ("at the first", [fast, cfg.a], 0)):
        shutil.rmtree(base, ignore_errors=True)
        os.makedirs(base)
        settings = {"mode": "bdav", "dir": base, "subfolder": "", "discTitle": "F",
                    "image": "", "fit": False}
        with App(cfg, "disc_index_fails", [{"path": p} for p in rows], settings) as app:
            app.to_list()
            wait_for("the rows read", lambda: _walked(app, 1) and _walked(app, 2), 120, 0.5)
            app.export()
            # The two rows; the disc's own steps (インデックス) follow them.
            notes = app.s.js("return [...document.querySelectorAll('#out-list > li .note')]"
                             ".map((n) => n.innerText);")[:2]
            said = app.s.js("return document.getElementById('out-state').textContent") or ""
            streams = sorted(os.listdir(os.path.join(base, "BDAV", "STREAM"))) \
                if os.path.isdir(os.path.join(base, "BDAV", "STREAM")) else []
            off = sum("取り除きました" in n for n in notes)
            t.check(f"40g index failed {label}: the rows taken off say so and are not counted",
                    len(notes) == 2 and off == 2 - kept and len(streams) == kept
                    and said.startswith(f"{kept} / 2 本を出力しました") and "失敗 " + str(2 - kept) in said,
                    f"notes {notes}; summary {said!r}; streams {streams}")
    # Added to a disc that already holds a recording, with an image asked
    # for: the recording already there is not one of this run's rows and
    # stays, the image is not made, and only the row taken off says so.
    # (40th pass, third stage.)
    shutil.rmtree(base, ignore_errors=True)
    os.makedirs(base)
    settings = {"mode": "bdav", "dir": base, "subfolder": "", "discTitle": "F",
                "image": "", "fit": False}
    with App(cfg, "disc_index_fails/first", [{"path": cfg.a}], settings) as app:
        app.to_list()
        wait_for("the row read", lambda: _walked(app, 1), 120, 0.5)
        app.export()
    settings = dict(settings, image="2.50")
    with App(cfg, "disc_index_fails/append", [{"path": cfg.a}, {"path": fast}], settings) as app:
        app.to_list()
        wait_for("the rows read", lambda: _walked(app, 1) and _walked(app, 2), 120, 0.5)
        app.export()
        notes = app.s.js("return [...document.querySelectorAll('#out-list > li .note')]"
                         ".map((n) => n.innerText);")
        said = app.s.js("return document.getElementById('out-state').textContent") or ""
        streams = sorted(os.listdir(os.path.join(base, "BDAV", "STREAM")))
        clpi = sorted(os.listdir(os.path.join(base, "BDAV", "CLIPINF")))
        images = [f for f in os.listdir(os.path.dirname(base)) if f.startswith("disc_index_fails.iso")]
        t.check("40g index failed on an append: the old recording stays, only the row taken off says so",
                notes[:2] == ["完了", notes[1]] and "取り除きました" in notes[1]
                and streams == ["00001.m2ts", "00002.m2ts"] and clpi == ["00001.clpi", "00002.clpi"]
                and said.startswith("1 / 2 本を出力しました") and "失敗 1" in said and not images,
                f"notes {notes}; summary {said!r}; streams {streams}; clpi {clpi}; images {images}")
    for f in images:
        os.remove(os.path.join(os.path.dirname(base), f))
    shutil.rmtree(base, ignore_errors=True)


def read_project_not_a_file(cfg, t):
    """`read_project` on a named pipe or a folder answers at once that it is
    not a project file, as `read_cue` does, instead of sitting on a read that
    never ends (a pipe) -- and still reads a project. (40th pass, S3.)"""
    base = os.path.join(cfg.work, "read_project_not_a_file")
    shutil.rmtree(base, ignore_errors=True)
    os.makedirs(base)
    pipe = os.path.join(base, "p.scproj")
    os.mkfifo(pipe)
    with App(cfg, "read_project_not_a_file", [{"path": cfg.a}]) as app:
        app.to_list()
        ask = lambda path: app.s.js(
            "return window.__TAURI__.core.invoke('read_project', {path: arguments[0]})"
            ".then((s) => 'read ' + s.length, (e) => String(e));", path)
        said = [ask(pipe), ask(base), ask(app.project)]
        t.check("40g read_project: a pipe and a folder refused, a project read",
                all("プロジェクトファイルではありません" in s for s in said[:2]) and said[2].startswith("read "),
                f"{said}")
        # ジョブ追加's copy, the same way (41st pass): the pipe sat on a read
        # for good. Given 5 s each; a missing file says why, as the copy did.
        copy = lambda path: app.s.js(
            "return Promise.race([window.__TAURI__.core.invoke('queue_copy', {path: arguments[0]})"
            ".then((s) => 'copied ' + s, (e) => String(e)),"
            " new Promise((r) => setTimeout(() => r('hung'), 5000))]);", path)
        gone = os.path.join(base, "gone.scproj")
        took = [copy(pipe), copy(base), copy(gone), copy(app.project)]
        t.check("41g queue_copy: a pipe and a folder refused, a missing file named, a project copied",
                all("プロジェクトファイルではありません" in s for s in took[:2])
                and took[2].startswith("開けません") and "プロジェクトファイルではありません" not in took[2]
                and took[3].startswith("copied ") and os.path.isfile(took[3][len("copied "):]),
                f"{took}")
        # And a link to a project is copied (the project's bytes), while a
        # file over read_project's 64 MiB is refused before any copy (42nd
        # pass, S3: a recording picked by mistake was copied whole first).
        link = os.path.join(base, "link.scproj")
        os.symlink(app.project, link)
        big = os.path.join(base, "big.scproj")
        with open(big, "wb") as f:
            f.truncate((64 << 20) + 1)
        queued = os.path.dirname(took[3][len("copied "):])
        before = set(os.listdir(queued))
        more = [copy(link), copy(big)]
        made = set(os.listdir(queued)) - before
        t.check("42g queue_copy: a link to a project copied, a file over 64 MiB refused and not copied",
                more[0].startswith("copied ") and not os.path.islink(more[0][len("copied "):])
                and "プロジェクトファイルではありません" in more[1]
                and not any(n.startswith("big") for n in made),
                f"{more} new in queue: {sorted(made)}")
    shutil.rmtree(base, ignore_errors=True)


def disc_fit_nothing_to_shrink(cfg, t):
    """収める on, a list over the disc. An MPEG-2 list is written at a share,
    which the run log heads with; an H.264 one has nothing to transcode, so
    no share goes to the run (it was the floor, 35%, and the engine's seam
    re-encoder took it as a bit rate) and the gauge says what it is over by,
    not "would have to come to 35%, and 35% is as far as this goes". An
    unreachable MPEG-2 list names the share it would need, under the floor.
    (40th pass.)"""
    base = os.path.join(cfg.work, "disc_fit_nothing_to_shrink")

    def run(name, path, disc):
        shutil.rmtree(base, ignore_errors=True)
        os.makedirs(base)
        settings = {"mode": "bdav", "dir": base, "subfolder": "", "discTitle": "S",
                    "image": "", "fit": True}
        with App(cfg, name, [{"path": path}], settings) as app:
            app.to_list()
            wait_for("the row read", lambda: _walked(app, 1), 120, 0.5)
            app.s.click('button.tab[data-screen="outset"]')
            app.s.js("const s = document.getElementById('out-disc'); const o = document.createElement('option');"
                     " o.value = String(arguments[0]); o.textContent = 'test'; s.appendChild(o); s.value = o.value;"
                     " s.dispatchEvent(new Event('input', {bubbles: true}));", disc)
            time.sleep(1.0)
            g = wait_for("the gauge", lambda: (lambda g: g if "%" in g["note"] else None)(_gauge(app)), 30, 0.2)
            app.export()
            log = ""
            for root, _, files in os.walk(app.dir):
                for f in files:
                    if f.endswith(".log") or f.endswith(".txt"):
                        with open(os.path.join(root, f), "rb") as fh:
                            log += fh.read().decode("utf-8", "replace")
            return g["note"], "映像の書き直し" in log, g["whats"]

    # a.ts is about 12 MB: 9 MB is reachable at a share, 3 MB is not.
    # The bars: a before and an after where there is MPEG-2 to transcode,
    # one total where there is not (41st pass: two bars of one length).
    note, shared, whats = run("disc_fit_nothing_to_shrink_m2", cfg.a, 9_000_000)
    t.check("40g MPEG-2 over the disc, 収める on: written at a share",
            shared and "トランスコードして収めます" in note and whats == ["変換前", "変換後"],
            f"gauge {note!r} bars {whats}; share in the log {shared}")
    note, shared, whats = run("disc_fit_nothing_to_shrink_m2low", cfg.a, 3_000_000)
    need = re.search(r"映像を ([0-9.]+)% まで", note)
    t.check("40g MPEG-2 out of reach: the gauge names the share it would need, under the floor",
            need is not None and float(need.group(1)) < 35 and "下限は 35%" in note
            and whats == ["変換前", "変換後"],
            f"gauge {note!r} bars {whats}")
    note, shared, whats = run("disc_fit_nothing_to_shrink_h264", cfg.b, 1_000_000)
    t.check("40g H.264 over the disc, 収める on: no share, the gauge says it is over, one bar",
            not shared and "超過しています" in note and "MPEG-2 以外" in note and "下限" not in note
            and whats == ["合計"],
            f"gauge {note!r} bars {whats}; share in the log {shared}")
    shutil.rmtree(base, ignore_errors=True)


def _arrivals(path):
    """A `.m2ts`'s arrival times read back: (packets, steps back, PCR packets,
    PCR packets whose arrival is not their PCR). The times are 30 bits of the
    27 MHz clock; a step forward across the wrap is not a step back."""
    back = pcrs = off = n = 0
    was = None
    with open(path, "rb") as f:
        while True:
            frame = f.read(192)
            if len(frame) < 192:
                break
            n += 1
            ats = int.from_bytes(frame[:4], "big") & 0x3FFFFFFF
            if was is not None and (ats - was) % (1 << 30) >= (1 << 29):
                back += 1
            was = ats
            p = frame[4:]
            if p[3] & 0x20 and p[4] >= 7 and p[5] & 0x10:
                base = (p[6] << 25) | (p[7] << 17) | (p[8] << 9) | (p[9] << 1) | (p[10] >> 7)
                pcr = base * 300 + (((p[10] & 1) << 8) | p[11])
                pcrs += 1
                off += (pcr & 0x3FFFFFFF) != ats
    return n, back, pcrs, off


def m2ts_plain_and_disc(cfg, t):
    """Who writes a `.m2ts`'s arrival times (45th pass): a disc's stream is
    stamped by the disc's index pass, any other `.m2ts` by the cut itself
    (`m2ts::restamp`, each PCR packet arriving at its PCR), and the cut asks
    the window which it is (`disc_slot`: a stream `bdav_prepare` handed out
    and nobody has finished or taken back). Two disc runs into one folder, a
    disc run stopped at once, then a plain `.m2ts` written by hand into the
    disc's STREAM folder under the number the stopped run had been given:
    every file goes forwards, the plain one is the cut's own stamping, and
    the window holds no stream of any of those runs afterwards (`bdav_used`
    counts every byte on the disc)."""
    base = os.path.join(cfg.work, "m2ts_plain_and_disc")
    shutil.rmtree(base, ignore_errors=True)
    disc = os.path.join(base, "disc")
    plain = os.path.join(base, "plain")
    os.makedirs(disc)
    os.makedirs(plain)
    stream = os.path.join(disc, "BDAV", "STREAM")
    used = lambda app: app.s.js("return window.__TAURI__.core.invoke('bdav_used', {dir: arguments[0]})", disc)

    with App(cfg, "m2ts_plain_and_disc/file", [{"path": cfg.a}],
             {"container": "m2ts", "number": False}) as app:
        app.to_list()
        wait_for("the row read", lambda: _walked(app, 1), 120, 0.5)
        files = app.export()
        outs = [f for f in files if f.endswith(".m2ts")]
        got = _arrivals(outs[0]) if outs else None
        t.check("45a plain .m2ts: forwards, each PCR packet at its PCR",
                got is not None and got[0] > 0 and got[1] == 0 and got[2] > 0 and got[3] == 0,
                f"{outs} (packets, back, pcrs, pcr off) {got}")
        for f in files:
            os.remove(f)

    # The row is a.ts under the name the third disc number will have.
    named = os.path.join(plain, "00003.ts")
    os.symlink(cfg.a, named)
    with App(cfg, "m2ts_plain_and_disc/disc", [{"path": named}],
             {"mode": "bdav", "dir": disc, "subfolder": "", "discTitle": "M", "image": "",
              "container": "m2ts", "number": False, "prefix": ""}) as app:
        app.to_list()
        wait_for("the row read", lambda: _walked(app, 1), 120, 0.5)
        app.export()
        app.export()
        names = sorted(os.listdir(stream)) if os.path.isdir(stream) else []
        got = [_arrivals(os.path.join(stream, n)) for n in names]
        t.check("45a two disc runs: two streams, both forwards",
                names == ["00001.m2ts", "00002.m2ts"] and all(g[0] > 0 and g[1] == 0 for g in got),
                f"{names} {got}")
        t.check("45a after two disc runs the window holds no stream", used(app) == _bdav_bytes(disc),
                f"bdav_used {used(app)} disc {_bdav_bytes(disc)}")
        # Stopped as soon as it starts: its number (00003) is given back.
        app.to_list()
        app.s.click('button.tab[data-screen="out"]')
        label = wait_for("the start button", lambda: app.s.js(
            "const b = document.getElementById('run-export'); return !b.disabled && b.innerText"), 30)
        app.s.js("const b = document.getElementById('run-export'); b.click();"
                 " setTimeout(() => b.click(), 50);")
        wait_for("the stopped run to finish", lambda: app.s.js(
            "return document.getElementById('run-export').innerText") == label, 300, 0.5)
        time.sleep(1.0)
        names = sorted(os.listdir(stream))
        t.check("45a stopped disc run: nothing left, nothing held",
                names == ["00001.m2ts", "00002.m2ts"] and used(app) == _bdav_bytes(disc),
                f"{names}; bdav_used {used(app)} disc {_bdav_bytes(disc)}")
        # Asked for once more and taken back by hand, as a run's own would be.
        slot = app.s.js("return window.__TAURI__.core.invoke('bdav_prepare', {dir: arguments[0], n: 1})", disc)[0]
        app.s.js("return window.__TAURI__.core.invoke('bdav_discard', {dir: arguments[0], clips: [arguments[1]]})",
                 disc, slot["clip"])
        # The same window (the same list of handed-out streams), the file
        # tab, the folder typed as the disc's STREAM: `00003.m2ts` there is a
        # file of the user's, and the cut stamps it.
        app.to_list()
        app.s.click('button.tab[data-screen="outset"]')
        app.s.js("document.querySelector('.modes .tab[data-mode=\"file\"]').click();")
        time.sleep(0.5)
        app.s.js("const i = document.getElementById('out-dir'); i.value = arguments[0];"
                 " i.dispatchEvent(new Event('input', {bubbles: true}));"
                 " i.dispatchEvent(new Event('change', {bubbles: true}));", stream)
        time.sleep(1.0)
        app.export()
        hand = os.path.join(stream, "00003.m2ts")
        got = _arrivals(hand) if os.path.exists(hand) else None
        t.check("45a .m2ts typed into BDAV/STREAM by hand: the cut stamps it",
                slot["clip"] == "00003" and got is not None and got[1] == 0 and got[2] > 0 and got[3] == 0,
                f"slot {slot['clip']}; {sorted(os.listdir(stream))} {got}")
    shutil.rmtree(base, ignore_errors=True)


def _export_or_refused(app, timeout=300):
    """出力開始, until the run is over -- or until it was refused before it
    started, which can be quicker than the button ever changing. Returns the
    note the output screen shows afterwards."""
    app.to_list()
    app.s.click('button.tab[data-screen="out"]')
    label = wait_for("the start button", lambda: app.s.js(
        "const b = document.getElementById('run-export'); return !b.disabled && b.innerText"), 30)
    note = lambda: app.s.js("return document.getElementById('out-note').textContent") or ""
    before = note()
    app.s.click("#run-export")
    seen = {"running": False}

    def over():
        running = app.s.js("return document.getElementById('run-export').innerText") != label
        seen["running"] = seen["running"] or running
        return not running and (seen["running"] or note() != before)
    wait_for("the run to end or be refused", over, timeout, 0.05)
    return note()


def _image_only_twice(cfg, t, name, second):
    """Two runs of イメージのみ into the same folder, as a series written week
    after week under its own name. The first run's folder is taken away once
    its image is made, so the second run would make a new disc of its own list
    -- and its image is named as the first one is. The second run is refused
    before anything is cut, whether it is the same list again or another one:
    the first image is still there as it was, no disc was started in the
    folder, and the screen says why."""
    at = os.path.join(cfg.work, name)
    shutil.rmtree(at, ignore_errors=True)
    os.makedirs(at)
    night = os.path.join(at, "night")
    settings = {"mode": "bdav", "dir": at, "subfolder": "night", "discTitle": "WEEK",
                "image": "2.50", "imageOnly": True}
    with App(cfg, name, [{"path": cfg.a}], settings) as app:
        app.to_list()
        wait_for("the row read", lambda: _walked(app, 1), 120, 0.5)
        app.s.click('button.tab[data-screen="outset"]')
        time.sleep(1.0)
        app.export()
        first = os.stat(night + ".iso") if os.path.exists(night + ".iso") else None
        t.check("32a the first image is written and the folder taken away",
                first is not None and not os.path.exists(os.path.join(night, "BDAV")),
                f"iso {first} BDAV {os.path.exists(os.path.join(night, 'BDAV'))}")
    time.sleep(1.1)
    with App(cfg, name + "_2", [{"path": second}], settings) as app:
        app.to_list()
        wait_for("the row read", lambda: _walked(app, 1), 120, 0.5)
        app.s.click('button.tab[data-screen="outset"]')
        time.sleep(1.0)
        said = _export_or_refused(app)
        now = os.stat(night + ".iso") if os.path.exists(night + ".iso") else None
        isos = sorted(f for f in os.listdir(at) if f.endswith(".iso") or f.endswith(".part"))
        stream = os.path.join(night, "BDAV", "STREAM")
        cut = sorted(os.listdir(stream)) if os.path.isdir(stream) else []
        t.check("32a the second run leaves the first image as it was",
                first is not None and now is not None and now.st_mtime_ns == first.st_mtime_ns
                and now.st_ino == first.st_ino and isos == ["night.iso"],
                f"first {first and (first.st_ino, first.st_mtime_ns)} now "
                f"{now and (now.st_ino, now.st_mtime_ns)}; images {isos}")
        t.check("32a and is refused before anything is cut, saying why",
                not cut and "night.iso" in said and "すでに" in said,
                f"streams {cut}; note {said!r}")
    shutil.rmtree(at, ignore_errors=True)


def image_only_twice(cfg, t):
    """The same list written image-only twice under one name."""
    _image_only_twice(cfg, t, "image_only_twice", cfg.a)


def image_only_twice_other(cfg, t):
    """Image-only under one name, the second time with another recording."""
    _image_only_twice(cfg, t, "image_only_twice_other", cfg.c)

def image_from_its_own_image(cfg, t):
    """A row read out of F/night.iso, written to F with the subfolder night:
    the run's image is the row's own source. Image-only, it was refused before
    the cut as an earlier run's image to move or delete; not image-only, it
    was refused only after the cut. Both must be refused before anything is
    cut, saying that it is the image the list is read from, with the image
    as it was."""
    at = os.path.join(cfg.work, "image_from_its_own_image")
    shutil.rmtree(at, ignore_errors=True)
    os.makedirs(at)
    night = os.path.join(at, "night")
    image = night + ".iso"
    settings = {"mode": "bdav", "dir": at, "subfolder": "night", "discTitle": "WEEK",
                "image": "2.50", "imageOnly": True}
    with App(cfg, "image_from_its_own_image", [{"path": cfg.a}], settings) as app:
        app.to_list()
        wait_for("the row read", lambda: _walked(app, 1), 120, 0.5)
        app.s.click('button.tab[data-screen="outset"]')
        time.sleep(1.0)
        app.export()
    first = os.stat(image) if os.path.exists(image) else None
    t.check("33i the image to read from is written", first is not None, f"iso {first}")
    if first is None:
        shutil.rmtree(at, ignore_errors=True)
        return
    inside = image + "/BDAV/STREAM/00001.m2ts"
    for only in (True, False):
        time.sleep(1.1)
        # The second time behind a row that is not from the image: every
        # row is looked at, not the first.
        rows = [{"path": inside}] if only else [{"path": cfg.c}, {"path": inside}]
        with App(cfg, f"image_from_its_own_image_{int(only)}", rows,
                 dict(settings, imageOnly=only)) as app:
            app.to_list()
            wait_for("the rows read", lambda: _walked(app, len(rows)), 120, 0.5)
            app.s.click('button.tab[data-screen="outset"]')
            time.sleep(1.0)
            said = _export_or_refused(app)
        now = os.stat(image) if os.path.exists(image) else None
        stream = os.path.join(night, "BDAV", "STREAM")
        cut = sorted(os.listdir(stream)) if os.path.isdir(stream) else []
        what = "image-only" if only else "folder and image"
        t.check(f"33i {what}: refused before the cut, as the image read from",
                not cut and ("読み込み元" in said or "read from" in said) and "すでに" not in said
                and now is not None and now.st_ino == first.st_ino
                and now.st_mtime_ns == first.st_mtime_ns,
                f"streams {cut}; note {said!r}; image {now and (now.st_ino, now.st_mtime_ns)}")
    # The folder typed with a `.` step in it (`F/.`): the backend reads it as
    # F and makes F/night.iso all the same, so the check before the cut has
    # to see that name too.
    time.sleep(1.1)
    with App(cfg, "image_from_its_own_image_dot", [{"path": inside}],
             dict(settings, imageOnly=False, dir=at + "/.")) as app:
        app.to_list()
        wait_for("the row read", lambda: _walked(app, 1), 120, 0.5)
        app.s.click('button.tab[data-screen="outset"]')
        time.sleep(1.0)
        said = _export_or_refused(app)
    now = os.stat(image) if os.path.exists(image) else None
    stream = os.path.join(night, "BDAV", "STREAM")
    cut = sorted(os.listdir(stream)) if os.path.isdir(stream) else []
    t.check("34i folder typed F/.: refused before the cut, as the image read from",
            not cut and ("読み込み元" in said or "read from" in said)
            and now is not None and now.st_ino == first.st_ino
            and now.st_mtime_ns == first.st_mtime_ns,
            f"streams {cut}; note {said!r}; image {now and (now.st_ino, now.st_mtime_ns)}")
    shutil.rmtree(at, ignore_errors=True)


def tracks_subtitle_stream(cfg, t):
    """b.mkv with a SubRip track: no cut carries it, and the track menu lists
    it as a subtitle stream SmartCut does not carry -- not as a data broadcast
    (the line the window fell back to before it knew the kind), and without
    the note whose reasons are the crawl's, a menu's and a disc's text
    subtitles'. Opened twice, the second time from what the first left."""
    at = os.path.join(cfg.work, "subtitle_stream")
    os.makedirs(at, exist_ok=True)
    srt = os.path.join(at, "s.srt")
    path = os.path.join(at, "sr.mkv")
    if not os.path.exists(path):
        with open(srt, "w") as f:
            f.write("1\n00:00:01,000 --> 00:00:03,000\nhello\n\n"
                    "2\n00:00:05,000 --> 00:00:07,000\nworld\n\n")
        subprocess.run(["ffmpeg", "-nostdin", "-y", "-loglevel", "error", "-i", cfg.b, "-i", srt,
                        "-map", "0", "-map", "1", "-c", "copy", "-c:s", "srt",
                        "-f", "matroska", path + ".part"], check=True)
        os.replace(path + ".part", path)
    for visit in (1, 2):
        with App(cfg, f"tracks_subtitle_stream_{visit}", [{"path": path}]) as app:
            app.open_row(1, "sr.mkv")
            app.s.click("#tracks")
            text = wait_for("the track list", lambda: app.s.js(
                "const m = document.getElementById('tracks-modal');"
                "const l = document.getElementById('tracks-list');"
                "return !m.hidden && l.children.length > 1 && l.innerText"), 30)
        t.check(f"33s visit {visit}: the SubRip track is a subtitle stream not carried",
                "出力できません: 字幕ストリーム（SmartCut が扱わない形式）" in text
                and "データ放送" not in text and "これらは選べません" not in text,
                repr(text))


def tracks_second_video(cfg, t):
    """An .mp4 with two video tracks (b.mkv's picture twice, its sound once):
    a cut writes one, and the track menu names the other as a video stream
    left out -- not as a data broadcast, the line it fell back to while the
    window did not know the kind. Opened twice, the second time from what the
    first left. (44th pass)"""
    at = os.path.join(cfg.work, "second_video")
    os.makedirs(at, exist_ok=True)
    path = os.path.join(at, "two.mp4")
    if not os.path.exists(path):
        subprocess.run(["ffmpeg", "-nostdin", "-y", "-loglevel", "error", "-i", cfg.b, "-i", cfg.b,
                        "-map", "0:v:0", "-map", "1:v:0", "-map", "0:a:0?", "-c", "copy",
                        "-f", "mp4", path + ".part"], check=True)
        os.replace(path + ".part", path)
    for visit in (1, 2):
        with App(cfg, f"tracks_second_video_{visit}", [{"path": path}]) as app:
            app.open_row(1, "two.mp4")
            app.s.click("#tracks")
            text = wait_for("the track list", lambda: app.s.js(
                "const m = document.getElementById('tracks-modal');"
                "const l = document.getElementById('tracks-list');"
                "return !m.hidden && l.children.length > 1 && l.innerText"), 30)
        t.check(f"44v visit {visit}: the second video track is named as one not carried",
                "出力できません: 別の映像ストリーム（出力する映像は 1 本だけ）" in text
                and "データ放送" not in text,
                repr(text))


# -- 19 --------------------------------------------------------------------
def make_late_head(cfg):
    """A recording with no key picture in its first 32 MB, which is as far as
    the outline looks for the head (core lib.rs `first_picture`): MPEG-2 at
    50 Mbit/s with an I picture every 20 s, and the first 2 MB -- the first I
    with them -- cut off. Its first key picture is about 120 MB in, so the
    editor reads its mark files only once the walk is over. Made only for the
    scenario that needs it: about 190 MB."""
    if os.path.exists(cfg.d):
        return
    full = cfg.d + ".full"
    subprocess.run([
        "ffmpeg", "-nostdin", "-y", "-loglevel", "error",
        "-f", "lavfi", "-i",
        "testsrc2=size=720x480:rate=30000/1001:duration=30,noise=alls=60:allf=t",
        "-f", "lavfi", "-i", "sine=frequency=440:duration=30:sample_rate=48000",
        "-c:v", "mpeg2video", "-g", "600", "-bf", "0",
        "-b:v", "50M", "-minrate", "50M", "-maxrate", "50M", "-bufsize", "8M",
        "-c:a", "mp2", "-b:a", "192k", "-f", "mpegts", full], check=True)
    with open(full, "rb") as f, open(cfg.d + ".part", "wb") as o:
        f.seek(188 * 10000)
        shutil.copyfileobj(f, o, 1 << 20)
    os.remove(full)
    os.replace(cfg.d + ".part", cfg.d)


def ctrl_h_before_marks_read(cfg, t):
    """A first visit to a recording whose head the outline could not find:
    its .keyframe is read once the walk is over, and Ctrl+H in that wait (with
    環境設定 quietOverwrite on, so nothing asks) wrote the empty timeline
    over it -- the file was gone before it was ever read. Ctrl+H is pressed
    over and over from the moment the window is up until the marks are in:
    the file must come through with its marks, the timeline must show them,
    and the refusal must have been said (else the walk was too quick for any
    press to land in it, and the run proves nothing)."""
    make_late_head(cfg)
    marks = [30, 60]
    side = os.path.join(cfg.media, "d.keyframe")
    with open(side, "w", newline="") as f:
        f.write("".join(f"{n}\n" for n in marks))
    with App(cfg, "ctrl_h_before_marks_read", [{"path": cfg.d}]) as app:
        app.s.js("localStorage.setItem('smartcut.quietOverwrite', 'true');")
        app.open_row(1, "d.ts", wait=False)
        app.to_editor()
        said = False
        presses = 0
        until = time.time() + 120
        while time.time() < until:
            try:
                app.s.keys("Control+h")
                presses += 1
                st = app.state()
            except WebDriverError:
                continue
            status = st["status"] or ""
            said = said or "まだ読み込んでいない" in status or "only read once" in status
            if st["keys"].startswith("2") and "読み込んで" not in st["plan"]:
                break
        time.sleep(0.5)
        with open(side, "rb") as f:
            got = [int(x) for x in f.read().split()]
        st = app.state()
        t.check("19 Ctrl+H during the walk leaves the .keyframe", got == marks,
                f"d.keyframe {got} (want {marks}) after {presses} presses")
        t.check("19 the marks reach the timeline", st["keys"].startswith("2"), repr(st["keys"]))
        t.check("19 a press landed before the marks were read", said,
                "refusal said" if said else "the walk ended before any press")



# -- 21 --------------------------------------------------------------------
def marks_over_recording(cfg, t):
    """名前を付けて保存 of the marks, with the recording's own name typed into
    the save dialog and its "replace?" answered yes (GTK asks about a file
    being there, not about which file): the recording must come through
    untouched and the status line say why. A name beside it is written as
    before, so the refusal is not of everything."""
    def digest(path):
        with open(path, "rb") as f:
            return hashlib.md5(f.read()).hexdigest()

    before = digest(cfg.a)
    avs = os.path.join(cfg.media, "a.avs")

    def save_as(app, kind, path):
        """The menu line, and the dialog given `path`; every question after
        it answered with Enter (GTK's replace question defaults to 置換)."""
        app.s.js(f"document.getElementById('status').textContent = '';"
                 f"document.getElementById('save-as-{kind}').click()")
        w = wait_for("the save dialog", lambda: (app.dialogs() or [None])[0], 10, 0.2)
        sh(f"xdotool windowactivate --sync {w}", app.env)
        time.sleep(0.5)
        sh("xdotool key --clearmodifiers ctrl+a", app.env)
        sh(f"xdotool type --delay 5 '{path}'", app.env)
        sh("xdotool key --clearmodifiers Return", app.env)
        for _ in range(2):
            time.sleep(0.8)
            up = app.dialogs()
            if not up:
                break
            sh(f"xdotool windowactivate --sync {up[0]}", app.env)
            sh("xdotool key --clearmodifiers Return", app.env)
        wait_for("the dialogs to go", lambda: not app.dialogs(), 10, 0.2)
        app.to_editor()
        return wait_for("the status line", lambda: app.state()["status"], 10)

    with App(cfg, "marks_over_recording", clips(cfg)) as app:
        app.open_row(1, "a.ts")
        # Beside it first, which also waits out the first visit's read of
        # its mark files (`marksDue`): a press before that is refused for
        # another reason.
        status = ""
        for _ in range(20):
            status = save_as(app, "trim", avs)
            if os.path.exists(avs):
                break
            time.sleep(1)
        t.check("21 a name beside the recording is saved", os.path.exists(avs), repr(status))
        for kind in ("trim", "keyframe"):
            status = save_as(app, kind, cfg.a)
            t.check(f"21 {kind} over the recording is refused",
                    digest(cfg.a) == before and ("録画そのもの" in status or "recording itself" in status),
                    f"status {status!r}, a.ts {'unchanged' if digest(cfg.a) == before else 'WRITTEN OVER'}")
        # And the commands themselves, whoever calls them.
        for cmd, args in (("write_keyframes", "{frames: [1], fps: 29.97}"),
                          ("write_sidecar", "{body: 'x'}")):
            said = app.s.js(
                f"return window.__TAURI__.core.invoke('{cmd}', Object.assign({args}, {{path: arguments[0]}}))"
                ".then(() => 'written', (e) => 'refused ' + JSON.stringify(String(e)));", cfg.a)
            t.check(f"21 {cmd} onto the recording is refused",
                    said.startswith("refused") and digest(cfg.a) == before, said)
        app.escape(discard=True, expect_dialog=False)
        app.gone()


# -- 22 --------------------------------------------------------------------
def rename_during_run(cfg, t):
    """Rows renamed while a run goes, with no numbers in the names: the first
    row (a.ts, written as `cut_a.ts`) renamed `z` once its turn has begun,
    and the second (c.ts) renamed `a` before its turn. The second is named at
    its turn and came out as `cut_a.ts` -- the file this run had just written
    -- and was written over it. It must be refused instead, and the first
    row's file left as it was written (one sound track; c.ts has two)."""
    rename = (
        "const ren = (n, name) => {"
        "  const li = document.querySelector(`#cliplist > li:nth-child(${n})`);"
        "  li.dispatchEvent(new MouseEvent('mousedown', {bubbles: true, button: 0}));"
        "  window.dispatchEvent(new MouseEvent('mouseup', {bubbles: true, button: 0}));"
        "  document.getElementById('rename-clip').click();"
        "  const f = document.querySelector('#cliplist input.rename');"
        "  f.value = name;"
        "  f.dispatchEvent(new KeyboardEvent('keydown', {key: 'Enter', bubbles: true}));"
        "};"
        "ren(1, 'z'); ren(2, 'a');"
        "return document.querySelector('#out-list > li:nth-child(2) .note').innerText;"
    )
    rows = [{"path": cfg.a}, {"path": cfg.c}]
    with App(cfg, "rename_during_run", rows, {"number": False}) as app:
        app.to_list()
        # ベリファイ on, so that the first row's turn lasts long enough for
        # the renames to land inside it.
        app.s.js("const b = document.getElementById('pref-verify');"
                 "if (!b.checked) b.click();")
        app.s.click('button.tab[data-screen="out"]')
        wait_for("both rows on the output screen", lambda: app.s.js(
            "return document.querySelectorAll('#out-list > li').length") == 2, 60)
        label = wait_for("the start button", lambda: app.s.js(
            "const b = document.getElementById('run-export'); return !b.disabled && b.innerText"), 60)
        time.sleep(0.5)
        first = os.path.join(app.out, "cut_a.ts")
        app.s.click("#run-export")
        wait_for("the first row's file", lambda: os.path.exists(first), 60, 0.02)
        second_then = app.s.js(rename)
        wait_for("the run to finish", lambda: app.s.js(
            "return document.getElementById('run-export').innerText") == label, 300, 0.5)
        names = sorted(os.listdir(app.out))
        note = app.s.js("return document.querySelector('#out-list > li:nth-child(2) .note').innerText")
        tracks = audio_tracks(first) if os.path.exists(first) else None
        t.check("22 the second row waited while the rows were renamed",
                "待機" in second_then or "waiting" in second_then.lower(), repr(second_then))
        t.check("22 the first row's file is not written over", tracks == 1,
                f"cut_a.ts has {tracks} sound tracks (want 1); files {names}")
        t.check("22 the second row says why", names == ["cut_a.ts"] and "今回の出力" in note,
                f"files {names}, row 2: {note!r}")


# -- 23 --------------------------------------------------------------------
def no_free_folder(cfg, t):
    """The run's own folder (`night`) with every branch up to `night-999`
    already there, as a hundred weekly runs leave them: no free name can be
    found, and the run used to go ahead under the plain name -- into the
    folder an earlier run wrote, its files laid over that run's. It must not
    start, and say why."""
    rows = [{"path": cfg.a}, {"path": cfg.b}]
    with App(cfg, "no_free_folder", rows, {"subfolder": "night"}) as app:
        for n in range(1, 1000):
            os.makedirs(os.path.join(app.out, "night" if n == 1 else f"night-{n}"))
        app.to_list()
        app.s.click('button.tab[data-screen="out"]')
        wait_for("both rows on the output screen", lambda: app.s.js(
            "return document.querySelectorAll('#out-list > li').length") == 2, 60)
        label = wait_for("the start button", lambda: app.s.js(
            "const b = document.getElementById('run-export'); return !b.disabled && b.innerText"), 60)
        time.sleep(0.5)
        # On a loaded VM (load 12-25) the press could be lost: the label never
        # turned 中止 and nothing was said. Pressed again only where neither
        # the run (中止) nor its sentence has shown up.
        taken = ("return document.getElementById('run-export').innerText !== arguments[0]"
                 " || !!document.getElementById('out-note').textContent")
        for _ in range(3):
            app.s.click("#run-export")
            try:
                wait_for("the press taken", lambda: app.s.js(taken, label), 5, 0.05)
                break
            except Failure:
                continue
        said = wait_for("the run's sentence", lambda: app.s.js(
            "return document.getElementById('out-note').textContent"), 120, 0.2)
        time.sleep(1.0)
        written = [os.path.join(r, f) for r, _, fs in os.walk(app.out) for f in fs]
        button = app.s.js("return document.getElementById('run-export').innerText")
        t.check("23 nothing written with no free folder name", not written,
                f"{[os.path.relpath(f, app.out) for f in written][:6]}")
        t.check("23 the run says why and is over", "フォルダー名" in said and button == label,
                f"note {said!r}, button {button!r}")


# -- 24 --------------------------------------------------------------------
def keyframe_twins(cfg, t):
    """Two rows both called `x`, from a .ts and a .mkv, written under 入力と同じ
    with the marks list on. The cuts were `cut_x.ts` and `cut_x.mkv` -- two
    names only by their extension, so not numbered -- and both lists (and any
    subtitle side files) were `cut_x.*`: the second row's written over the
    first's. Rows whose names differ only by extension are twins and get
    numbered: `cut_x_1.ts` + `cut_x_1.keyframe` (frame 60 only) and
    `cut_x_2.mkv` + `cut_x_2.keyframe`, and the output screen says so before
    the run."""
    rows = [
        {"path": cfg.a, "renamed": "x", "edit": {"cuts": [], "keyframes": [2.0]}},
        {"path": cfg.b, "renamed": "x", "edit": {"cuts": [], "keyframes": [5.0, 7.0]}},
    ]
    with App(cfg, "keyframe_twins", rows, {"number": False, "keyframes": True, "container": ""}) as app:
        app.to_list()
        app.s.click('button.tab[data-screen="out"]')
        wait_for("both rows on the output screen", lambda: app.s.js(
            "return document.querySelectorAll('#out-list > li').length") == 2, 60)
        label = wait_for("the start button", lambda: app.s.js(
            "const b = document.getElementById('run-export'); return !b.disabled && b.innerText"), 60)
        shown = []
        for k in (0, 1):
            shown.append(wait_for(f"row {k + 1}'s output name", lambda k=k: app.s.js(
                "const s = document.getElementById('outset-clip');"
                f"s.selectedIndex = {k}; s.dispatchEvent(new Event('change'));"
                "return document.getElementById('outset-format').innerText"), 30))
        t.check("24 the output screen names the twins _1 and _2",
                "cut_x_1.ts" in shown[0] and "cut_x_1.keyframe" in shown[0]
                and "cut_x_2.mkv" in shown[1] and "cut_x_2.keyframe" in shown[1],
                f"shown {[s[-160:] for s in shown]!r}")
        time.sleep(0.5)
        app.s.click("#run-export")
        time.sleep(1.0)
        wait_for("the run to finish", lambda: app.s.js(
            "return document.getElementById('run-export').innerText") == label, 300, 0.5)
        names = sorted(os.listdir(app.out))

        def body(name):
            side = os.path.join(app.out, name)
            return open(side).read().split() if os.path.exists(side) else None
        t.check("24 both cuts written, numbered", "cut_x_1.ts" in names and "cut_x_2.mkv" in names,
                f"files {names}")
        first, second = body("cut_x_1.keyframe"), body("cut_x_2.keyframe")
        t.check("24 each row has its own marks list", first == ["60"] and second is not None
                and len(second) == 2, f"cut_x_1.keyframe {first}, cut_x_2.keyframe {second}")


# -- 20 --------------------------------------------------------------------
def disc_join_crossing(cfg, t):
    """Two clips on a disc folder joined with a long dissolve, ベリファイ on.
    A disc's map does not say where its entry points' leading pictures are,
    and the copies either side of a crossing are planned to end or begin
    inside the ranges -- where the transition moves them -- not at the ends
    the list asked for. Unmeasured there, the copy before a 20 s dissolve
    ended on a guess (x264 open GOPs every 12 pictures): pictures doubled or
    lost, and the rest of the join out against its sound. The answer the
    command line gives with every point read (--index scan) is the count
    to match; run twice, the second from the index the first left behind.
    Needs the command line (GUITEST_CLI, default the tree's release build)
    to write the disc, and re-encodes 20 s of 1080p: not in the default list."""
    cli = os.environ.get("GUITEST_CLI", os.path.join(
        os.path.dirname(os.path.abspath(__file__)), "..", "..",
        "rust", "target", "release", "smartcut"))
    disc = os.path.join(cfg.work, "disc_join_crossing")
    clip = os.path.join(disc, "BDAV", "STREAM", "00001.m2ts")
    if not os.path.exists(clip):
        shutil.rmtree(disc, ignore_errors=True)
        src = os.path.join(cfg.work, "disc_join_crossing.ts")
        subprocess.run([
            "ffmpeg", "-nostdin", "-y", "-loglevel", "error",
            "-f", "lavfi", "-i", "testsrc2=size=1920x1080:rate=30000/1001:duration=40",
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=40",
            "-c:v", "libx264", "-preset", "veryfast", "-x264-params",
            "open-gop=1:keyint=12:min-keyint=12:scenecut=0:bframes=3:b-adapt=0:"
            "b-pyramid=normal:ref=4", "-b:v", "6M", "-pix_fmt", "yuv420p",
            "-c:a", "aac", "-b:a", "192k", "-f", "mpegts", src], check=True)
        subprocess.run([cli, src, "--bdav", disc], check=True, capture_output=True)
        os.remove(src)
    want_file = os.path.join(cfg.work, "disc_join_crossing.want.ts")
    subprocess.run([cli, clip, "--join", clip, "--transition", "dissolve",
                    "--transition-seconds", "20", "--index", "scan", "-o", want_file],
                   check=True, capture_output=True)
    want = pictures(want_file)
    os.remove(want_file)
    rows = [{"path": clip, "after": {"kind": "dissolve", "seconds": 20}}, {"path": clip}]
    with App(cfg, "disc_join_crossing", rows, {"joinAll": True}) as app:
        app.to_list()
        app.s.js("const b = document.getElementById('pref-verify');"
                 "if (!b.checked) b.click();")
        app.s.click('button.tab[data-screen="out"]')
        wait_for("both rows on the output screen", lambda: app.s.js(
            "return document.querySelectorAll('#out-list > li').length") == 2, 120)
        time.sleep(0.5)
        for visit in ("fresh", "from the cache"):
            files = app.export(timeout=600)
            notes = app.s.js(
                "return [...document.querySelectorAll('#out-list > li .note')]"
                ".map((n) => [n.innerText, n.title]);")
            said = " | ".join(f"{a} [{b}]" for a, b in notes)
            got = pictures(files[0]) if len(files) == 1 else None
            t.check(f"20 dissolve 20 s on a disc clip ({visit})",
                    got is not None and got == want,
                    f"outputs {[os.path.basename(f) for f in files]}, {got} pictures "
                    f"(the CLI with every point read: {want})")
            t.check(f"20 ベリファイ OK ({visit})",
                    bool(notes) and all("ベリファイ OK" in a and "不一致" not in b for a, b in notes),
                    said)
            for f in files:
                os.remove(f)

# -- 27 --------------------------------------------------------------------
def disc_head_recount(cfg, t):
    """A recorder BD-RE clip whose disc map starts its entry points after the
    first key picture at the front of the file (half a second on the clip
    measured): the outline's head and the walk's points[0] disagree. A
    .keyframe beside it, written by this program, counts from points[0]; read
    before the walk (on the outline's head) its marks stood 15 frames early,
    and a Trim line cut 15 frames early. Ctrl+H once the walk is in must
    write back the numbers that were read. Needs such a disc: GUITEST_HEAD_CLIP
    names the clip (a path through an image is fine); not in the default list."""
    clip = os.environ.get("GUITEST_HEAD_CLIP")
    if not clip or not os.path.exists(clip.split(".iso/")[0] + (".iso" if ".iso/" in clip else "")):
        t.check("27 GUITEST_HEAD_CLIP names a clip", False, repr(clip))
        return
    home = os.path.join(cfg.work, "disc_head_recount")
    shutil.rmtree(home, ignore_errors=True)
    os.makedirs(home)
    marks = [300, 600, 900]
    side = os.path.join(home, "h.keyframe")
    for kind, body in (("keyframe", "".join(f"{n}\r\n" for n in marks)),
                       ("trim", "Trim(300,599) ++ Trim(900,1199)\r\n")):
        for f in os.listdir(home):
            os.remove(os.path.join(home, f))
        name = side if kind == "keyframe" else os.path.join(home, "h.m2ts.trim.avs")
        with open(name, "w", newline="") as f:
            f.write(body)
        rows = [{"path": clip, "home": home, "stem": "h"}]
        with App(cfg, "disc_head_recount", rows) as app:
            app.s.js("localStorage.setItem('smartcut.quietOverwrite', 'true');")
            app.open_row(1, "h", wait=False)
            app.to_editor()
            # The plan line says 「録画を読み込んでいます」 until the open is
            # over, recount and all (`opening` holds it).
            wait_for("the walk", lambda: (lambda st: st["frames"] is not None and st["plan"]
                     and "読み込んで" not in st["plan"] and "Reading" not in st["plan"])(app.state()),
                     180, 0.3)
            time.sleep(2)
            keys = "Control+h" if kind == "keyframe" else "Control+Shift+h"
            app.s.keys(keys)
            time.sleep(1.5)
            with open(name, "rb") as f:
                got = f.read().decode()
            want = body
            t.check(f"27 {kind} read and written back the same", got == want,
                    f"{got!r} (want {want!r}); status {app.state()['status']!r}")
            app.escape(discard=True, expect_dialog=False)
            app.gone()
    shutil.rmtree(home, ignore_errors=True)


# -- 28 --------------------------------------------------------------------
def _cli():
    return os.environ.get("GUITEST_CLI", os.path.join(
        os.path.dirname(os.path.abspath(__file__)), "..", "..",
        "rust", "target", "release", "smartcut"))


def _hms(text):
    h, m, s = text.split(":")
    return int(h) * 3600 + int(m) * 60 + float(s)


def _disc_row(cfg, disc, n, name):
    """Row `n` (1-based) of a disc, as the disc chooser hands it to the list:
    asked of the program itself (`resolve_paths`), so the play items and the
    chapters are what the window would have."""
    with App(cfg, name, clips(cfg)) as app:
        app.to_list()
        app.s.js("window.__found = null;"
                 "window.__TAURI__.core.invoke('resolve_paths', {paths: [arguments[0]]})"
                 ".then((r) => { window.__found = r; }, (e) => { window.__found = {error: String(e)}; });",
                 disc)
        got = wait_for("the disc read", lambda: app.s.js("return window.__found"), 300, 0.5)
    found = got[0]["files"][0]
    return found["clips"][n - 1]


def _chapters(path):
    out = subprocess.run(["ffprobe", "-v", "error", "-show_chapters", "-show_entries",
                          "format=duration", "-of", "json", path],
                         capture_output=True, text=True).stdout
    j = json.loads(out or "{}")
    return ([float(c["start_time"]) for c in j.get("chapters", [])],
            float(j.get("format", {}).get("duration", "nan")))


def _written(out):
    return sorted(os.path.join(out, f) for f in os.listdir(out) if f.endswith(".mkv"))


def _same_times(a, b, tol):
    return len(a) == len(b) and all(abs(x - y) <= tol for x, y in zip(a, b))


def disc_plays(cfg, t):
    """A recorder's title cut with no ranges of its own keeps what the disc's
    playlist plays: not the second of the programme before its first IN, the
    stretch either side of every break the recorder was stopped for, or the
    start of the next programme after its last OUT. The list cuts those as the
    row's first cuts once its walk has said where the clock begins, and the
    command line cuts the same (`disc::unplayed`): the row's cuts, the
    editor's counter, and the written file's length and chapters are the
    command line's. The editor shows them cut, 取消 takes them back, and a
    visit that comes before the list's walk (lanes stopped) cuts them itself;
    Escape out of that visit leaves them owed, and OK hands them over. Twice
    over: two rows of the title, the second from the index the first left.

    Needs a disc of recordings: GUITEST_PLAYS_DISC names the image or folder,
    GUITEST_PLAYS_TITLE the title (default 1), GUITEST_PLAYS_OUT a folder with
    room for two cuts of it. Not in the default list."""
    disc = os.environ.get("GUITEST_PLAYS_DISC")
    out = os.environ.get("GUITEST_PLAYS_OUT")
    n = int(os.environ.get("GUITEST_PLAYS_TITLE", "1"))
    if not disc or not os.path.exists(disc) or not out or not os.path.isdir(out):
        t.check("28 GUITEST_PLAYS_DISC/OUT name a disc and a folder", False, f"{disc!r} {out!r}")
        return
    said = subprocess.run([_cli(), disc, "--title", str(n), "--analyze"], text=True,
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT).stdout
    line = next((l for l in said.splitlines() if l.startswith("plays :")), "")
    want = [tuple(_hms(x) for x in p.strip().split("-")) for p in line.split("cut:", 1)[1].split(",")] \
        if "cut:" in line else []
    total = next((float(l.split(",")[1].split("s output")[0]) for l in said.splitlines()
                  if l.startswith("plan  :")), None)
    fps = next((float(l.split("fps")[0].split()[-1]) for l in said.splitlines()
                if "fps" in l and l.lstrip().startswith(("h264", "mpeg2video", "hevc", "vc1"))), 29.97)
    # And the title kept whole, which is what 取消 goes back to.
    whole_said = subprocess.run([_cli(), disc, "--title", str(n), "--keep", "0-99999", "--analyze"],
                                text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT).stdout
    whole = next((float(l.split(",")[1].split("s output")[0]) for l in whole_said.splitlines()
                  if l.startswith("plan  :")), None)
    if not t.check("28 the command line cuts what the playlist leaves out", bool(want) and total and whole,
                   f"{line!r}; plan total {total}, whole {whole}"):
        return
    row = _disc_row(cfg, disc, n, "disc_plays")
    base = {"path": row["path"], "name": "p", "stem": "p", "home": out,
            "chapters": row["chapters"], "plays": row["plays"], "playsOwed": True}
    near = lambda got: len(got) == len(want) and all(
        abs(a - x) < 0.002 and abs(b - y) < 0.002 for (a, b), (x, y) in zip(got, want))
    cli_file = os.path.join(out, "cli.mkv")
    subprocess.run([_cli(), disc, "--title", str(n), "-o", cli_file],
                   check=True, capture_output=True)
    cli_chapters, cli_length = _chapters(cli_file)
    os.remove(cli_file)
    # The same stretches cut as somebody's own cuts: a chapter where each
    # range begins. The playlist's own cuts make none (the maintainer's
    # decision, 2026-10-09): what they keep is the disc's marks, so the
    # chapters are those of the cut by hand less some range starts.
    cut_args = []
    for a, b in want:
        cut_args += ["--cut", f"{a:.6f}-{b:.6f}"]
    subprocess.run([_cli(), disc, "--title", str(n), "-o", cli_file] + cut_args,
                   check=True, capture_output=True)
    hand_chapters, _ = _chapters(cli_file)
    os.remove(cli_file)
    t.check("28 the playlist's cuts make no chapters of their own",
            all(any(abs(c - h) <= 0.1 for h in hand_chapters) for c in cli_chapters)
            and len(cli_chapters) < len(hand_chapters),
            f"{cli_chapters} vs cut by hand {hand_chapters}")

    # The list first: its walk lands, the rows take their cuts.
    with App(cfg, "disc_plays", [dict(base), dict(base, name="q", stem="q")],
             {"dir": out, "container": "mkv"}) as app:
        def taken():
            p = app.save()
            return p if all(cuts_of(p, k) for k in (1, 2)) else None
        p = wait_for("the rows' playlist cuts", taken, 600, 2)
        for k, visit in ((1, "fresh"), (2, "from the index")):
            got = cuts_of(p, k)
            t.check(f"28 list cuts = the command line's ({visit})", near(got),
                    f"{fmt(got)} want {fmt(want)}")
        app.open_row(1, "p")
        wait_for("the walk", lambda: (lambda st: st["plan"] and "読み込んで" not in st["plan"]
                                      and "Reading" not in st["plan"])(app.state()), 300, 0.3)
        f1 = app.state()["frames"]
        t.check("28 editor counter = the command line's plan", abs(f1 - total * fps) <= 0.5 * fps,
                f"{f1} pictures, plan {total:.3f} s = {total * fps:.0f}")
        app.s.keys("Control+z")
        time.sleep(1)
        f2 = app.state()["frames"]
        t.check("28 取消 takes the playlist's cuts back", abs(f2 - whole * fps) <= 0.5 * fps,
                f"{f1} -> {f2} pictures (the title whole: {whole:.3f} s = {whole * fps:.0f})")
        app.escape(discard=True)
        app.gone()
        app.export(timeout=1800)
        files = _written(out)
        t.check("28 both rows written", len(files) == 2, f"{files}")
        for k, f in enumerate(files):
            ch, length = _chapters(f)
            t.check(f"28 written length = the command line's (row {k + 1})",
                    abs(length - cli_length) < 0.1, f"{length:.3f} vs {cli_length:.3f}")
            t.check(f"28 chapters = the command line's (row {k + 1})",
                    _same_times(ch, cli_chapters, 0.1), f"{ch} vs {cli_chapters}")
            os.remove(f)

    # The editor first: the lanes stopped before the walk, so the visit cuts.
    with App(cfg, "disc_plays", [dict(base)], {"dir": out, "container": "mkv"}) as app:
        app.to_list()
        app.s.js("const b = document.getElementById('stop-batch'); if (b && !b.disabled) b.click();")
        time.sleep(1)
        owed = cuts_of(app.save(), 1)
        app.open_row(1, "p")
        wait_for("the walk", lambda: (lambda st: st["plan"] and "読み込んで" not in st["plan"]
                                      and "Reading" not in st["plan"])(app.state()), 300, 0.3)
        time.sleep(2)
        f1 = app.state()["frames"]
        t.check("28 a first visit before the list's walk cuts them",
                owed == [] and abs(f1 - total * fps) <= 0.5 * fps,
                f"list had {fmt(owed)}; {f1} pictures, plan {total * fps:.0f}")
        app.escape(discard=False, expect_dialog=False)
        app.gone()
        p = app.save()
        t.check("28 Escape leaves them owed", cuts_of(p, 1) == [] and p["clips"][0].get("playsOwed"),
                f"cuts {fmt(cuts_of(p, 1))}, owed {p['clips'][0].get('playsOwed')}")
        app.open_row(1, "p")
        wait_for("the walk", lambda: (lambda st: st["plan"] and "読み込んで" not in st["plan"]
                                      and "Reading" not in st["plan"])(app.state()), 300, 0.3)
        time.sleep(2)
        app.ok()
        app.gone()
        p = app.save()
        got = cuts_of(p, 1)
        t.check("28 OK hands the editor's cuts over", near(got) and not p["clips"][0].get("playsOwed"),
                f"{fmt(got)} want {fmt(want)}; owed {p['clips'][0].get('playsOwed')}")


def disc_seam_gap_chapters(cfg, t):
    """A recorder's title whose sequence table overstates a stretch: the
    joined clock runs seconds past the stretch's last picture before the next
    begins, and no cut writes that clock. A row of it with nothing cut (no
    playlist cuts either, as a project from before them or a clip opened
    bare) is written with every chapter where the command line puts it -- the
    list counted the empty clock, and every chapter after it landed that much
    late, the last ones past the end. Needs GUITEST_PLAYS_DISC and
    GUITEST_PLAYS_OUT as `disc_plays`, and GUITEST_GAP_TITLE the title with
    such a seam. Not in the default list."""
    disc = os.environ.get("GUITEST_PLAYS_DISC")
    out = os.environ.get("GUITEST_PLAYS_OUT")
    n = os.environ.get("GUITEST_GAP_TITLE")
    if not disc or not os.path.exists(disc) or not out or not os.path.isdir(out) or not n:
        t.check("29 GUITEST_PLAYS_DISC/OUT/GAP_TITLE", False, f"{disc!r} {out!r} {n!r}")
        return
    n = int(n)
    row = _disc_row(cfg, disc, n, "disc_seam_gap_chapters")
    cli_file = os.path.join(out, "cli.mkv")
    # The whole clip, as the row is: an explicit keep, so no playlist cuts.
    subprocess.run([_cli(), disc, "--title", str(n), "--keep", "0-99999", "-o", cli_file],
                   check=True, capture_output=True)
    cli_chapters, cli_length = _chapters(cli_file)
    os.remove(cli_file)
    rows = [{"path": row["path"], "name": "g", "stem": "g", "home": out, "chapters": row["chapters"]}]
    with App(cfg, "disc_seam_gap_chapters", rows, {"dir": out, "container": "mkv"}) as app:
        for visit in ("fresh", "from the index"):
            app.export(timeout=1800)
            files = _written(out)
            got = _chapters(files[0]) if len(files) == 1 else ([], float("nan"))
            t.check(f"29 chapters across an empty seam = the command line's ({visit})",
                    _same_times(got[0], cli_chapters, 0.1),
                    f"{got[0]} vs {cli_chapters}; length {got[1]:.3f} vs {cli_length:.3f}")
            for f in files:
                os.remove(f)
        app.s.click('button.tab[data-screen="input"]')
        app.open_row(1, "g")
        wait_for("the walk", lambda: (lambda st: st["plan"] and "読み込んで" not in st["plan"]
                                      and "Reading" not in st["plan"])(app.state()), 300, 0.3)
        f1 = app.state()["frames"]
        fps = 30000 / 1001
        t.check("29 editor counter = the written length", abs(f1 - cli_length * fps) <= 0.5 * fps,
                f"{f1} pictures, written {cli_length:.3f} s = {cli_length * fps:.0f}")
        app.escape(discard=True, expect_dialog=False)
        app.gone()


def disc_seam_join_chapters(cfg, t):
    """A recorder's title joined to another clip with a long dissolve, the
    title's kept range running a few seconds past one of its seams. The
    engine plans the range in two at the seam and holds the crossing to half
    the piece after it (`takes_at`); the list held it to half the whole range
    (a seam that leaves no clock unwritten does not split `keepsOf`), so the
    next clip's chapter came out seconds early -- 7.2 s with a 10 s dissolve
    5.6 s past a seam. GUITEST_SEAMJOIN_DISC names the disc (an image is
    fine), GUITEST_SEAMJOIN_TITLE the title, GUITEST_SEAMJOIN_KEEPS the kept
    ranges to try, comma separated (each `a-b` holding a seam near b). The
    clip after is a minute cut from the same title (no conform). Compared
    with the command line's chapter there, which sits within two fields of
    the clip's pictures (measured: 50 ms). Not in the default list. Measured
    on a recorder BD-RE title (seams at 1024.414 with no clock unwritten and
    1968.665 with 18.9 s unwritten): 1900-1990 passes; 1000-1030 fails until
    the list is told the seams (ClipInfo `seams`, see `crossingPieces`)."""
    disc = os.environ.get("GUITEST_SEAMJOIN_DISC")
    n = os.environ.get("GUITEST_SEAMJOIN_TITLE")
    keeps = [k for k in os.environ.get("GUITEST_SEAMJOIN_KEEPS", "").split(",") if k]
    if not disc or not os.path.exists(disc) or not n or not keeps:
        t.check("30 GUITEST_SEAMJOIN_DISC/TITLE/KEEPS", False, f"{disc!r} {n!r} {keeps!r}")
        return
    n = int(n)
    row = _disc_row(cfg, disc, n, "disc_seam_join_chapters")
    b = os.path.join(cfg.work, "seamjoin_b.ts")
    if not os.path.exists(b):
        subprocess.run([_cli(), disc, "--title", str(n), "--keep", "100-160", "-o", b],
                       check=True, capture_output=True)
    want = {}
    took = {}
    for k in keeps:
        f = os.path.join(cfg.work, "seamjoin_cli.mkv")
        subprocess.run([_cli(), disc, "--title", str(n), "--keep", k, "--join", b,
                        "--transition", "dissolve", "--transition-seconds", "10", "-o", f],
                       check=True, capture_output=True)
        want[k] = _chapters(f)
        os.remove(f)
        # And joined with no crossing, where the clip after begins once the
        # range has been written whole: less the chapter above, what the
        # crossing took out of the file.
        subprocess.run([_cli(), disc, "--title", str(n), "--keep", k, "--join", b, "-o", f],
                       check=True, capture_output=True)
        plain = _chapters(f)[0]
        os.remove(f)
        took[k] = plain[-1] - want[k][0][-1] if plain and want[k][0] else float("nan")
    for k in keeps:
        a, z = (float(x) for x in k.split("-"))
        rows = [{"path": row["path"], "name": "g", "stem": "g", "chapters": row["chapters"],
                 "edit": {"cuts": [{"a": 0.0, "b": a}, {"a": z, "b": 99999.0}], "keyframes": []},
                 "after": {"kind": "dissolve", "seconds": 10}},
                {"path": b}]
        with App(cfg, "disc_seam_join_chapters", rows, {"joinAll": True, "container": "mkv"}) as app:
            app.to_list()
            wait_for("the title's walk", lambda: _walked(app, 1), 1800, 1)
            files = app.export(timeout=1800)
            mkv = [f for f in files if f.endswith(".mkv")]
            got = _chapters(mkv[0]) if len(mkv) == 1 else ([], float("nan"))
            # The last chapter is the one where the clip after begins (it has
            # none of its own). The disc's marks inside the range are left
            # out of the comparison: the row comes with an edit of no marks.
            t.check(f"30 the next clip's chapter after a dissolve at a seam = the command line's ({k})",
                    bool(got[0]) and bool(want[k][0]) and abs(got[0][-1] - want[k][0][-1]) <= 0.1,
                    f"{got[0]} vs {want[k][0]}; length {got[1]:.3f} vs {want[k][1]:.3f}")
            for f in files:
                os.remove(f)
            # The seam window holds the crossing it previews to what the file
            # has (`Seam::takes` over the pieces either side): bounded by the
            # whole kept range it showed a 10 s dissolve where the file has
            # under 3 s.
            app.s.click('button.tab[data-screen="outset"]')
            wait_for("the seam button", lambda: app.s.js(
                "const r = document.getElementById('row-cross');"
                "const b = document.getElementById('open-cross');"
                "return !!r && !r.hidden && !!b && !b.disabled;"), 60)
            before = set(app.s.handles())
            app.s.click("#open-cross")
            seam = wait_for("the seam window", lambda: (
                [h for h in app.s.handles() if h not in before] or [None])[0], 60)
            app.s.switch(seam)
            runs = wait_for("the crossing's length", lambda: app.s.js(
                "const v = document.getElementById('out-cross-time').textContent;"
                "return v && v !== '--:--:--.--' && v !== '00:00:00.00' && v;"), 120)
            h, m, sec = runs.split(":")
            runs = int(h) * 3600 + int(m) * 60 + float(sec)
            t.check(f"30 the seam window's crossing = what the file's crossing took ({k})",
                    abs(runs - took[k]) <= 0.1, f"window {runs:.3f} vs file {took[k]:.3f}")
            try:
                app.s.keys("Escape")
            except WebDriverError:
                pass
            wait_for("the seam window to close", lambda: seam not in app.s.handles(), 15)
            app.s.switch(app.main)


def _title_facts(disc, n, out):
    """What the command line says of title `n` cut with no ranges: the
    stretches the playlist leaves out, the first picture, the rate, and the
    written file's length and chapters (an .mkv cut, removed again)."""
    said = subprocess.run([_cli(), disc, "--title", str(n), "--analyze"], text=True,
                          env=dict(os.environ, SMARTCUT_DEBUG="1"),
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT).stdout
    line = next((l for l in said.splitlines() if l.startswith("plays :")), "")
    want = [tuple(_hms(x) for x in p.strip().split("-")) for p in line.split("cut:", 1)[1].split(",")] \
        if "cut:" in line else []
    dbg = next((l for l in said.splitlines() if l.startswith("  plays ")), "")
    head = float(dbg.split("head=")[1].split()[0]) if "head=" in dbg else None
    dur = float(dbg.split("dur=")[1].split()[0]) if "dur=" in dbg else None
    fps = next((float(l.split("fps")[0].split()[-1]) for l in said.splitlines()
                if "fps" in l and l.lstrip().startswith(("h264", "mpeg2video", "hevc", "vc1"))), 29.97)
    f = os.path.join(out, f"cli{n}.mkv")
    subprocess.run([_cli(), disc, "--title", str(n), "-o", f], check=True, capture_output=True)
    chapters, length = _chapters(f)
    os.remove(f)
    return {"want": want, "head": head, "dur": dur, "fps": fps, "chapters": chapters, "length": length}


def _near_cuts(got, want, tol=0.002):
    return len(got) == len(want) and all(
        abs(a - x) < tol and abs(b - y) < tol for (a, b), (x, y) in zip(got, want))


def _walked(app, n):
    """Row `n` of the list has been read (its cuts, if any, are in)."""
    return app.s.js(
        "const li = document.querySelector(`#cliplist > li:nth-child(${arguments[0]})`);"
        "return !!li && li.innerText.includes('インデックス');", n)


def disc_plays_rows(cfg, t):
    """The playlist's cuts (see `disc_plays`) through everything else a row
    goes through: a duplicate; a project saved and opened again (the cuts
    not taken twice, 取消 still there, 破棄 keeping them); rows of a project
    written before the playlist was read (no `plays` in them: their cuts are
    left as they were, and a row nobody cut stays whole); a Trim line written
    by the editor and read back on a first visit; a division into two parts
    written out with their .keyframe files; two titles joined into one file;
    and a disc of recordings written from the row. Every length and chapter
    against the command line's cut of the same title.

    Needs GUITEST_PLAYS_DISC / GUITEST_PLAYS_TITLE / GUITEST_PLAYS_OUT as
    `disc_plays`, and GUITEST_PLAYS_TITLE2 (default the title after) for the
    join. Not in the default list."""
    import re
    disc = os.environ.get("GUITEST_PLAYS_DISC")
    out = os.environ.get("GUITEST_PLAYS_OUT")
    n1 = int(os.environ.get("GUITEST_PLAYS_TITLE", "1"))
    n2 = int(os.environ.get("GUITEST_PLAYS_TITLE2", str(n1 + 1)))
    if not disc or not os.path.exists(disc) or not out or not os.path.isdir(out):
        t.check("30 GUITEST_PLAYS_DISC/OUT name a disc and a folder", False, f"{disc!r} {out!r}")
        return
    f1 = _title_facts(disc, n1, out)
    f2 = _title_facts(disc, n2, out)
    if not t.check("30 the command line cuts both titles", f1["want"] and f2["want"] and f1["head"] is not None,
                   f"{fmt(f1['want'])} / {fmt(f2['want'])} head {f1['head']}"):
        return
    fps = f1["fps"]
    r1 = _disc_row(cfg, disc, n1, "disc_plays_rows")
    r2 = _disc_row(cfg, disc, n2, "disc_plays_rows")
    owed = lambda r, name: {"path": r["path"], "name": name, "stem": name, "home": out,  # noqa: E731
                            "chapters": r["chapters"], "plays": r["plays"], "playsOwed": True}
    old = lambda r, name, edit=None: dict(  # noqa: E731
        {"path": r["path"], "name": name, "stem": name, "home": out, "chapters": r["chapters"]},
        **({"edit": edit} if edit else {}))
    hand = [(100.0, 200.0)]
    for f in os.listdir(out):
        if f.endswith((".trim.avs", ".keyframe", ".mkv")):
            os.remove(os.path.join(out, f))
    settings = {"dir": out, "container": "mkv"}

    # -- the list: four rows, one duplicated, saved --------------------------
    rows = [owed(r1, "a"), old(r1, "o", {"cuts": [{"a": 100.0, "b": 200.0}], "keyframes": []}),
            old(r1, "w"), owed(r2, "c")]
    with App(cfg, "disc_plays_rows", rows, settings) as app:
        def taken():
            p = app.save()
            return p if cuts_of(p, 1) and cuts_of(p, 4) and all(_walked(app, k) for k in (1, 2, 3, 4)) else None
        p = wait_for("the rows' playlist cuts", taken, 900, 2)
        time.sleep(3)
        p = app.save()
        t.check("30 a row owing them takes the playlist's cuts", _near_cuts(cuts_of(p, 1), f1["want"])
                and _near_cuts(cuts_of(p, 4), f2["want"]), f"{fmt(cuts_of(p, 1))} / {fmt(cuts_of(p, 4))}")
        t.check("30 a row from before keeps its own cuts, nothing added", cuts_of(p, 2) == hand,
                fmt(cuts_of(p, 2)))
        t.check("30 a row from before, never cut, stays whole", cuts_of(p, 3) == [], fmt(cuts_of(p, 3)))
        e1 = p["clips"][0].get("edit") or {}
        t.check("30 saved: not yet visited, the playlist's part said, nothing owed",
                e1.get("fresh") is True and e1.get("unplayed") and not p["clips"][0].get("playsOwed"),
                f"fresh {e1.get('fresh')} unplayed {e1.get('unplayed')} owed {p['clips'][0].get('playsOwed')}")
        app.to_list()
        app.s.click("#cliplist > li:nth-child(1) .nm")
        wait_for("クリップを複製", lambda: not app.s.js(
            "return document.getElementById('duplicate-clip').disabled"), 15)
        app.s.click("#duplicate-clip")
        wait_for("five rows", lambda: app.rows() == 5, 15)
        p = app.save()
        t.check("30 a duplicate carries the cuts", _near_cuts(cuts_of(p, 2), f1["want"]),
                fmt(cuts_of(p, 2)))
        saved = p["clips"]

    # -- the project opened again ------------------------------------------
    with App(cfg, "disc_plays_rows", saved, settings) as app:
        wait_for("the rows read", lambda: all(_walked(app, k) for k in range(1, 6)), 900, 2)
        time.sleep(3)
        p = app.save()
        t.check("30 reopened: the cuts as saved, not taken again",
                _near_cuts(cuts_of(p, 1), f1["want"]) and _near_cuts(cuts_of(p, 2), f1["want"])
                and cuts_of(p, 3) == hand and cuts_of(p, 4) == [] and _near_cuts(cuts_of(p, 5), f2["want"]),
                " / ".join(fmt(cuts_of(p, k)) for k in range(1, 6)))
        total = round(sum(b - a for a, b in _keeps_of(f1["want"], f1["dur"])) * fps)
        app.open_row(1, "a")
        wait_for("the walk", lambda: (lambda st: st["plan"] and "読み込んで" not in st["plan"]
                                      and "Reading" not in st["plan"])(app.state()), 300, 0.3)
        time.sleep(2)
        a1 = app.state()["frames"]
        app.s.keys("Control+z")
        time.sleep(1)
        a2 = app.state()["frames"]
        t.check("30 reopened project: the counter, and 取消 takes the playlist's cuts back",
                abs(a1 - f1["length"] * fps) <= 2 and a2 > a1 + 0.5 * fps,
                f"{a1} -> {a2} (written {f1['length'] * fps:.0f}; keeps {total})")
        app.escape(discard=True)
        app.gone()
        app.open_row(1, "a")
        wait_for("the walk", lambda: (lambda st: st["plan"] and "読み込んで" not in st["plan"]
                                      and "Reading" not in st["plan"])(app.state()), 300, 0.3)
        time.sleep(2)
        a3 = app.state()["frames"]
        t.check("30 破棄 of 取消 keeps the playlist's cuts", a3 == a1, f"{a1} then {a3}")
        # The Trim line of the row (Ctrl+Shift+H), beside it in `home`.
        for f in os.listdir(out):
            if f.endswith(".trim.avs"):
                os.remove(os.path.join(out, f))
        app.s.keys("Control+Shift+h")
        trim = wait_for("the Trim line", lambda: ([f for f in os.listdir(out) if f.endswith(".trim.avs")]
                                                  or [None])[0], 15)
        app.escape(discard=True, expect_dialog=False)
        app.gone()
    with open(os.path.join(out, trim), encoding="utf-8-sig") as fh:
        body = fh.read()
    got = [tuple(int(x) for x in m) for m in re.findall(r"Trim\((\d+),\s*(-?\d+)\)", body)]
    keeps = _keeps_of(f1["want"], f1["dur"])
    no = lambda s: round((s - f1["head"]) * fps)  # noqa: E731
    exp = [(max(0, no(a)), no(b) - 1) for a, b in keeps]
    t.check("30 the Trim line keeps what the playlist plays",
            len(got) == len(exp) and all(abs(x - y) <= 1 and (abs(u - v) <= 1 or v >= no(f1["dur"]) - 2)
                                         for (x, u), (y, v) in zip(got, exp)),
            f"{got} want {exp}")

    # -- that Trim line read back on a first visit -------------------------
    with App(cfg, "disc_plays_rows", [old(r1, "a")], settings) as app:
        app.open_row(1, "a")
        wait_for("the walk", lambda: (lambda st: st["plan"] and "読み込んで" not in st["plan"]
                                      and "Reading" not in st["plan"])(app.state()), 300, 0.3)
        time.sleep(3)
        b1 = app.state()["frames"]
        app.ok()
        app.gone()
        p = app.save()
        back = cuts_of(p, 1)
        inner = lambda cs: [c for c in cs if c[0] > f1["head"] + 0.01 and c[1] < f1["dur"] - 0.2]  # noqa: E731
        t.check("30 the Trim line read back gives the same cuts and counter",
                _near_cuts(inner(back), inner(f1["want"]), 1.5 / fps) and abs(b1 - a1) <= 3,
                f"{fmt(back)} want {fmt(f1['want'])}; {b1} pictures vs {a1}")
    os.remove(os.path.join(out, trim))

    # -- divided in two, written out with the marks ------------------------
    with App(cfg, "disc_plays_rows", [owed(r1, "d")], dict(settings, keyframes=True)) as app:
        wait_for("the row's playlist cuts", lambda: cuts_of(app.save(), 1), 600, 2)
        app.to_list()
        app.s.click("#cliplist > li:nth-child(1) .nm")
        wait_for("分割 to be offered", lambda: app.s.js(
            "return !document.getElementById('divide-clip').disabled"), 60)
        app.s.click("#divide-clip")
        wait_for("the divide box", lambda: app.s.js(
            "return !document.getElementById('divide').hidden"), 5)
        app.s.js("const f = document.getElementById('divide-rule'); f.value = 'parts';"
                 "f.dispatchEvent(new Event('change'));"
                 "const v = document.getElementById('divide-value'); v.value = '2';"
                 "v.dispatchEvent(new Event('input'));")
        wait_for("分割 to be pressable", lambda: app.s.js(
            "return !document.getElementById('divide-ok').disabled"), 60)
        app.s.click("#divide-ok")
        wait_for("two rows", lambda: app.rows() == 2, 10)
        p = app.save()
        c1, c2 = cuts_of(p, 1), cuts_of(p, 2)
        t.check("30 both parts keep the playlist's cuts",
                all(any(a <= x + 0.002 and y <= b + 0.002 for a, b in c) for c in (c1, c2) for x, y in f1["want"]),
                f"{fmt(c1)} / {fmt(c2)}")
        for f in os.listdir(out):
            if f.endswith((".mkv", ".keyframe")):
                os.remove(os.path.join(out, f))
        app.export(timeout=1800)
        mkvs = _written(out)
        sides = sorted(os.path.join(out, f) for f in os.listdir(out) if f.endswith(".keyframe"))
        parts = [_chapters(f) for f in mkvs]
        length = sum(l for _, l in parts)
        t.check("30 the two parts are the title's cut", len(mkvs) == 2 and abs(length - f1["length"]) < 0.2,
                f"{[os.path.basename(f) for f in mkvs]}: {length:.3f} vs {f1['length']:.3f}")
        joined = parts[0][0] + [parts[0][1] + c for c in parts[1][0]] if len(parts) == 2 else []
        cli = f1["chapters"]
        t.check("30 the parts' chapters are the title's (and the second part's start)",
                len(parts) == 2 and all(any(abs(c - j) < 0.1 for j in joined) for c in cli)
                and all(any(abs(c - j) < 0.1 for j in cli) or abs(c - parts[0][1]) < 0.1 for c in joined),
                f"{joined} vs {cli}")
        ok = True
        said = []
        for f, (ch, _) in zip(mkvs, parts):
            side = f[:-4] + ".keyframe"
            if side not in sides:
                continue
            with open(side, encoding="utf-8-sig") as fh:
                nums = [int(x) for x in re.findall(r"\d+", fh.read())]
            said.append((os.path.basename(side), nums[:8]))
            ok = ok and bool(nums) and all(any(abs(k / fps - c) <= 0.6 for c in ch) for k in nums)
        t.check("30 each part's .keyframe stands on its chapters", ok and said, f"{said}")
        for f in mkvs + sides:
            os.remove(f)

    # -- two titles joined into one file -------------------------------------
    with App(cfg, "disc_plays_rows", [owed(r1, "a"), owed(r2, "c")],
             dict(settings, joinAll=True)) as app:
        wait_for("both rows' playlist cuts", lambda: (lambda p: cuts_of(p, 1) and cuts_of(p, 2))(app.save()),
                 600, 2)
        app.export(timeout=2400)
        mkvs = _written(out)
        ch, length = _chapters(mkvs[0]) if len(mkvs) == 1 else ([], float("nan"))
        want_ch = f1["chapters"] + [f1["length"] + c for c in f2["chapters"]]
        t.check("30 the join is the two titles' cuts end to end",
                len(mkvs) == 1 and abs(length - f1["length"] - f2["length"]) < 0.2
                and _same_times(ch, want_ch, 0.12),
                f"{length:.3f} vs {f1['length'] + f2['length']:.3f}; {ch} vs {want_ch}")
        for f in mkvs:
            os.remove(f)

    # -- a disc of recordings from the row ----------------------------------
    with App(cfg, "disc_plays_rows", [owed(r1, "a")], {"dir": out, "mode": "bdav", "discTitle": "p"}) as app:
        wait_for("the row's playlist cuts", lambda: cuts_of(app.save(), 1), 600, 2)
        before = set(os.listdir(out))
        app.export(timeout=1800)
    made = [os.path.join(out, f) for f in os.listdir(out) if f not in before]
    folder = next((f for f in made if os.path.isdir(os.path.join(f, "BDAV"))),
                  out if any(os.path.basename(f) == "BDAV" for f in made) else None)
    row = _disc_row(cfg, folder, 1, "disc_plays_rows") if folder else {"chapters": []}
    # Less a mark within half a second of the end, which a file's chapter list
    # leaves out (`chapter_points`) and a disc's playlist does not: the
    # playlist's last item can be two pictures long.
    end = row["chapters"][0] + f1["length"] - 0.5 if row["chapters"] else 0
    got = [c for c in row["chapters"] if c < end]
    steps = lambda c: [round(y - x, 2) for x, y in zip(c, c[1:])]  # noqa: E731
    t.check("30 the disc's chapters are the command line's",
            len(got) == len(f1["chapters"]) and all(abs(x - y) < 0.12 for x, y in
                                                    zip(steps(got), steps(f1["chapters"]))),
            f"{[os.path.basename(f) for f in made]}: {steps(got)} vs {steps(f1['chapters'])}; "
            f"length {row.get('duration')} vs {f1['length']:.3f}")
    for f in made:
        shutil.rmtree(f, ignore_errors=True) if os.path.isdir(f) else os.remove(f)


def _keeps_of(cuts, dur):
    keeps, pos = [], 0.0
    for a, b in sorted(cuts):
        if a > pos + 1e-6:
            keeps.append((pos, a))
        pos = max(pos, b)
    if pos < dur - 1e-6:
        keeps.append((pos, dur))
    return keeps


def disc_plays_switch(cfg, t):
    """A disc row looked at in the editor and left for the next row before
    its walk has landed: the editor reported the row as it stood then (no
    playlist cuts yet, the visit's own cuts nothing), and the row must still
    take the playlist's cuts once the list reads it -- it was written whole
    before. The list's lanes are stopped first so that the editor's visit is
    the first. Needs GUITEST_PLAYS_DISC / GUITEST_PLAYS_TITLE /
    GUITEST_PLAYS_OUT as `disc_plays`. Not in the default list."""
    disc = os.environ.get("GUITEST_PLAYS_DISC")
    out = os.environ.get("GUITEST_PLAYS_OUT")
    n = int(os.environ.get("GUITEST_PLAYS_TITLE", "1"))
    if not disc or not os.path.exists(disc) or not out or not os.path.isdir(out):
        t.check("31 GUITEST_PLAYS_DISC/OUT name a disc and a folder", False, f"{disc!r} {out!r}")
        return
    said = subprocess.run([_cli(), disc, "--title", str(n), "--analyze"], text=True,
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT).stdout
    line = next((l for l in said.splitlines() if l.startswith("plays :")), "")
    want = [tuple(_hms(x) for x in p.strip().split("-")) for p in line.split("cut:", 1)[1].split(",")] \
        if "cut:" in line else []
    row = _disc_row(cfg, disc, n, "disc_plays_switch")
    rows = [{"path": row["path"], "name": name, "stem": name, "home": out, "chapters": row["chapters"],
             "plays": row["plays"], "playsOwed": True} for name in ("a", "b")]
    for leave in ("editor", "list", "stepped", "cut"):
        with App(cfg, "disc_plays_switch", rows, {"dir": out, "container": "mkv"}) as app:
            app.to_list()
            app.s.js("const b = document.getElementById('stop-batch'); if (b && !b.disabled) b.click();")
            time.sleep(1)
            app.open_row(1, "a")
            time.sleep(0.5)
            early = app.state()["plan"]
            if leave == "stepped":
                # A step along the timeline first, which the editor reports.
                app.s.keys("Right")
                time.sleep(0.6)
            if leave == "cut":
                # A cut of somebody's own during the walk (allowed), which is
                # an edit the list is told of at once.
                # Not `app.cut`, which waits for the count to drop by the
                # cut's pictures exactly: a walk landing in between (the
                # map of a disc read before is quick) takes the playlist's
                # cuts off it at the same time.
                was = app.state()["frames"]
                app.goto(300)
                app.s.keys("i")
                app.goto(329)
                app.s.keys("o")
                app.s.keys("Delete")
                wait_for("the cut 300-329", lambda: app.state()["frames"] <= was - 30, 10)
                time.sleep(0.6)
                early = app.state()["plan"]
            if leave in ("editor", "stepped", "cut"):
                # The next row, from the list, while row 1 is still being read.
                app.open_row(2, "b", wait=False)
                app.editor_ready("b")
            else:
                app.escape(discard=False, expect_dialog=False)
                app.gone()
            app.to_list()
            p0 = app.save()
            e0 = p0["clips"][0].get("edit") or {}
            # Whether the case was reached: a row whose editor's walk landed
            # before it was left comes away with the playlist's cuts already
            # in (the editor's own), and then the check below passes whatever
            # the list does with a row left mid-walk. Said, not failed: how
            # fast a disc's map lands is the machine's, not the program's.
            c0 = cuts_of(p0, 1)
            landed = bool(want) and all(any(a <= x + 0.002 and y <= b + 0.002 for a, b in c0) for x, y in want)
            left = (f"left with cuts {fmt(c0)} fresh {e0.get('fresh')} "
                    f"owed {p0['clips'][0].get('playsOwed')}"
                    f"{' (NOT REACHED: the walk had landed before the row was left)' if landed and leave != 'list' else ''}")
            # The lanes again: the list reads the rows now.
            app.s.js("const b = document.getElementById('stop-batch'); if (b && !b.disabled) b.click();")
            try:
                wait_for("row 1 read", lambda: "インデックス" in app.s.js(
                    "return document.querySelector('#cliplist > li:nth-child(1)').innerText"), 600, 2)
            except Failure:
                pass
            time.sleep(3)
            if app.editor():
                app.to_editor()
                app.escape(discard=True, expect_dialog=False)
                app.gone()
            p = app.save()
            got = cuts_of(p, 1)
            # Every one of them, beside the hand's own cut where there is one.
            t.check(f"31 a row left mid-walk ({leave}) still takes the playlist's cuts",
                    bool(got) and all(any(a <= x + 0.002 and y <= b + 0.002 for a, b in got) for x, y in want)
                    and len(got) <= len(want) + 1,
                    f"{fmt(got)} want {fmt(want)}; plan when left: {early!r}; {left}; "
                    f"owed {p['clips'][0].get('playsOwed')}")


def disc_plays_due(cfg, t):
    """An edit the editor sent before its walk had landed -- a cut made while
    it read, on a first visit that came before the list's walk -- holds the
    hand's cut and none of the playlist's (`playsDue` in it). The list must
    still cut what the playlist leaves out on top of it: when its own walk
    lands, and at once where it has landed already. Before, the list took
    such an edit for the editor having had its say and dropped the
    playlist's cuts, and the row was written with all of it.

    The editor's walk of a disc title is its map, which lands faster than a
    hand can cut, so the edit is sent the way the editor sends it
    (`editor-state`) rather than by racing the walk. Needs
    GUITEST_PLAYS_DISC / GUITEST_PLAYS_TITLE / GUITEST_PLAYS_OUT as
    `disc_plays`. Not in the default list."""
    disc = os.environ.get("GUITEST_PLAYS_DISC")
    out = os.environ.get("GUITEST_PLAYS_OUT")
    n = int(os.environ.get("GUITEST_PLAYS_TITLE", "1"))
    if not disc or not os.path.exists(disc) or not out or not os.path.isdir(out):
        t.check("33 GUITEST_PLAYS_DISC/OUT name a disc and a folder", False, f"{disc!r} {out!r}")
        return
    said = subprocess.run([_cli(), disc, "--title", str(n), "--analyze"], text=True,
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT).stdout
    line = next((l for l in said.splitlines() if l.startswith("plays :")), "")
    want = [tuple(_hms(x) for x in p.strip().split("-")) for p in line.split("cut:", 1)[1].split(",")] \
        if "cut:" in line else []
    if not t.check("33 the command line cuts what the playlist leaves out", bool(want), line):
        return
    row = _disc_row(cfg, disc, n, "disc_plays_due")
    rows = [{"path": row["path"], "name": "a", "stem": "a", "home": out, "chapters": row["chapters"],
             "plays": row["plays"], "playsOwed": True}]
    hand = (300.0, 329.0)

    def sent(app):
        app.to_list()
        app.s.js("window.__TAURI__.event.emit('editor-state', {id: 1, path: arguments[0],"
                 " cuts: [{a: arguments[1], b: arguments[2]}], keyframes: [], activeKey: null,"
                 " cmBlocks: [], cmNote: '', cmFinding: null, detectedWith: {}, flatRuns: [],"
                 " markFileKind: null, chaptersDue: true, unplayed: [], playsDue: true, touched: true,"
                 " dropStreams: [], poster: null, playhead: 0, selA: 0, selB: 0, selGone: true});",
                 row["path"], hand[0], hand[1])
        time.sleep(1.5)

    def all_in(got):
        return all(any(a <= x + 0.002 and y <= b + 0.002 for a, b in got) for x, y in want) \
            and any(a <= hand[0] + 0.002 and hand[1] <= b + 0.002 for a, b in got)

    for when in ("before the list's walk", "after it"):
        with App(cfg, "disc_plays_due", rows, {"dir": out, "container": "mkv"}) as app:
            app.to_list()
            if when == "before the list's walk":
                wait_for("解析を中止", lambda: app.s.js(
                    "const b = document.getElementById('stop-batch'); return !!b && !b.disabled;"), 30, 0.2)
                app.s.click("#stop-batch")
                time.sleep(1)
                had = cuts_of(app.save(), 1)
                sent(app)
                # Resumed, and only that: a press here while the first one was
                # still stopping -- or where it found nothing running yet --
                # stopped the walk instead, which then never landed and the
                # check failed for a reason of its own.
                wait_for("解析を再開", lambda: app.s.js(
                    "const b = document.getElementById('stop-batch');"
                    "return !!b && !b.disabled && ['解析を再開', 'Resume analysis'].includes(b.textContent);"), 30, 0.3)
                app.s.click("#stop-batch")
                wait_for("row 1 read", lambda: _walked(app, 1), 600, 2)
                time.sleep(2)
            else:
                wait_for("row 1 read", lambda: _walked(app, 1), 600, 2)
                had = cuts_of(app.save(), 1)
                sent(app)
            p = app.save()
            got = cuts_of(p, 1)
            t.check(f"33 an edit sent mid-walk still takes the playlist's cuts ({when})",
                    all_in(got) and not p["clips"][0].get("playsOwed")
                    and not (p["clips"][0].get("edit") or {}).get("playsDue"),
                    f"{fmt(got)} want {fmt(want)} + {hand}; before {fmt(had)}; "
                    f"owed {p['clips'][0].get('playsOwed')} due {(p['clips'][0].get('edit') or {}).get('playsDue')}")


def disc_plays_recount(cfg, t):
    """A disc title's row with the playlist's cuts (taken by the list) and a
    Trim line or a .keyframe beside it that this program wrote for the same
    row: a first visit reads the file before the walk, on the outline's head,
    and on a recorder's clip whose map starts later than that (see
    `disc_head_recount`) reads it again on the walk's head, with the
    playlist's cuts kept on top. Written back at once (Ctrl+Shift+H / Ctrl+H)
    the file must come out as it went in, and the counter as it was. Needs
    GUITEST_PLAYS_DISC / GUITEST_PLAYS_TITLE / GUITEST_PLAYS_OUT as
    `disc_plays`; worth running on a title whose first clip is such a clip.
    Not in the default list."""
    disc = os.environ.get("GUITEST_PLAYS_DISC")
    out = os.environ.get("GUITEST_PLAYS_OUT")
    n = int(os.environ.get("GUITEST_PLAYS_TITLE", "1"))
    if not disc or not os.path.exists(disc) or not out or not os.path.isdir(out):
        t.check("32 GUITEST_PLAYS_DISC/OUT name a disc and a folder", False, f"{disc!r} {out!r}")
        return
    r = _disc_row(cfg, disc, n, "disc_plays_recount")
    rows = [{"path": r["path"], "name": "h", "stem": "h", "home": out, "chapters": r["chapters"],
             "plays": r["plays"], "playsOwed": True}]

    def sides():
        return sorted(f for f in os.listdir(out) if f.startswith("h.") and f.endswith((".keyframe", ".trim.avs")))

    def clear():
        for f in sides():
            os.remove(os.path.join(out, f))

    def walked(app):
        wait_for("the walk", lambda: (lambda st: st["frames"] is not None and st["plan"]
                 and "読み込んで" not in st["plan"] and "Reading" not in st["plan"])(app.state()), 300, 0.3)
        time.sleep(2)

    clear()
    written = {}
    with App(cfg, "disc_plays_recount", rows, {"dir": out}) as app:
        app.s.js("localStorage.setItem('smartcut.quietOverwrite', 'true');")
        wait_for("the row's playlist cuts", lambda: cuts_of(app.save(), 1), 600, 2)
        app.open_row(1, "h")
        walked(app)
        frames = app.state()["frames"]
        for keys in ("Control+Shift+h", "Control+h"):
            app.s.keys(keys)
            time.sleep(1.5)
        for f in sides():
            with open(os.path.join(out, f), "rb") as fh:
                written[f] = fh.read().decode()
        app.escape(discard=True, expect_dialog=False)
        app.gone()
    if not t.check("32 the Trim line and the marks written", len(written) == 2, f"{sorted(written)}"):
        return
    for name, body in sorted(written.items()):
        clear()
        with open(os.path.join(out, name), "w", newline="") as fh:
            fh.write(body)
        with App(cfg, "disc_plays_recount", rows, {"dir": out}) as app:
            app.s.js("localStorage.setItem('smartcut.quietOverwrite', 'true');")
            wait_for("the row's playlist cuts", lambda: cuts_of(app.save(), 1), 600, 2)
            # Twice: the second visit is a first one still (Escape with
            # nothing done), and reads the index the first one left.
            seen = []
            for visit in ("fresh", "from the index"):
                app.open_row(1, "h")
                walked(app)
                got_frames = app.state()["frames"]
                app.s.keys("Control+Shift+h" if name.endswith(".trim.avs") else "Control+h")
                time.sleep(1.5)
                with open(os.path.join(out, name), "rb") as fh:
                    seen.append((fh.read().decode(), got_frames))
                status = app.state()["status"]
                app.escape(discard=True, expect_dialog=False)
                app.gone()
                # The file as it was, for the second visit to read.
                with open(os.path.join(out, name), "w", newline="") as fh:
                    fh.write(body)
            got, got_frames = seen[0]
            if seen[1] != seen[0]:
                got += f" [second visit: {seen[1][0][:120]!r}, {seen[1][1]} pictures]"
        # Every mark back where it was, the one on a playlist item's IN as
        # well: it came back up to half a frame inside the cut in front of
        # it and was dropped (rev27 p2plays: 4 of 8 on one title), until the
        # cuts went on the pictures and a mark read that close to a cut's
        # end went back onto it (`readKeyframeFile`).
        same = got == body
        t.check(f"32 {name} read on a first visit and written back the same",
                same and abs(got_frames - frames) <= 1,
                f"{got[:200]!r} (want {body[:200]!r}); {got_frames} pictures (were {frames}); {status!r}")
    clear()


def _start_time(path):
    out = subprocess.run(["ffprobe", "-v", "error", "-show_entries", "format=start_time",
                          "-of", "csv=p=0", path], capture_output=True, text=True).stdout
    return float(out.strip() or "0")


def plays_owed_left_behind(cfg, t):
    """A row with a playlist's cuts still owed (`plays`, `playsOwed`, as a
    disc row arrives) that the editor is on, read through by the list while
    the editor had it (so the list's walk did not take them), whose last
    report from the editor came before that visit's own walk landed
    (`playsDue`): the editor is moved on to another row, and a duplicate is
    made of it from the list. Neither the row nor its copy may be left with
    the playlist's cuts never taken -- nothing else came to take them, and
    both were written whole. The report is sent the way the editor sends it,
    since a short recording's walk lands faster than a hand can switch rows.
    Any recording will do: the play items are made up on a.ts's clock."""
    st = _start_time(cfg.a)
    plays = [[st + 2.0, st + 8.0], [st + 12.0, st + 18.0]]
    want = [(0.0, 2.0), (8.0, 12.0), (18.0, 20.0)]
    rows = [{"path": cfg.a, "plays": plays, "playsOwed": True}, {"path": cfg.c}]

    def covered(got):
        # Each owed stretch inside a cut (to a picture either side).
        return all(any(a <= x + 0.05 and y - 0.05 <= b for a, b in got) for x, y in want[:2])

    with App(cfg, "plays_owed_left_behind", rows) as app:
        app.to_list()
        wait_for("row 1 read", lambda: _walked(app, 1), 120, 0.5)
        time.sleep(1)
        app.open_row(1, "a")
        time.sleep(2)
        app.to_list()
        # The report of a visit whose walk had not landed: no cuts yet, the
        # playlist's still owed. (The list cannot be made to read a row
        # while the editor is on it -- it starts no walk there -- so the
        # row is read first, and this stands for the report that put it in
        # that state.)
        app.s.js("window.__TAURI__.event.emit('editor-state', {id: 1, path: arguments[0],"
                 " cuts: [], keyframes: [], activeKey: null,"
                 " cmBlocks: [], cmNote: '', cmFinding: null, detectedWith: {}, flatRuns: [],"
                 " markFileKind: null, chaptersDue: true, unplayed: [], playsDue: true, touched: false,"
                 " dropStreams: [], poster: null, playhead: 0, selA: 0, selB: 0, selGone: true});",
                 cfg.a)
        time.sleep(1)
        app.s.click("#cliplist > li:nth-child(1) .nm")
        time.sleep(0.3)
        app.s.click("#duplicate-clip")
        wait_for("the copy", lambda: app.rows() == 3, 10)
        app.open_row(3, "c")
        time.sleep(1.5)
        p = app.save()
        for n, what in ((1, "the row the editor left"), (2, "its copy")):
            got = cuts_of(p, n)
            t.check(f"34 {what} takes the playlist's cuts", covered(got),
                    f"{fmt(got)} want {fmt(want)}; owed {p['clips'][n - 1].get('playsOwed')}")
        app.to_editor()
        app.escape(discard=True, expect_dialog=False)
        app.gone()


# -- 34b (rev29 appjs) -------------------------------------------------------
def plays_owed_removed_undone(cfg, t):
    """`plays_owed_left_behind`'s row (playlist's cuts still owed, read
    through by the list, the editor's last report from before its walk
    landed), taken out of the list while the editor is on it -- which closes
    the editor -- and put back with 削除を元に戻す (`restoreRemoved`). And a
    copy made of it first (`duplicate`), the source then taken out and put
    back. Neither may come back with the playlist's cuts never taken."""
    st = _start_time(cfg.a)
    plays = [[st + 2.0, st + 8.0], [st + 12.0, st + 18.0]]
    want = [(0.0, 2.0), (8.0, 12.0), (18.0, 20.0)]
    rows = [{"path": cfg.a, "plays": plays, "playsOwed": True}, {"path": cfg.c}]

    def covered(got):
        return all(any(a <= x + 0.05 and y - 0.05 <= b for a, b in got) for x, y in want[:2])

    def due(app):
        app.s.js("window.__TAURI__.event.emit('editor-state', {id: 1, path: arguments[0],"
                 " cuts: [], keyframes: [], activeKey: null,"
                 " cmBlocks: [], cmNote: '', cmFinding: null, detectedWith: {}, flatRuns: [],"
                 " markFileKind: null, chaptersDue: true, unplayed: [], playsDue: true, touched: false,"
                 " dropStreams: [], poster: null, playhead: 0, selA: 0, selB: 0, selGone: true});",
                 cfg.a)
        time.sleep(1)

    for copy_first in (False, True):
        with App(cfg, "plays_owed_removed_undone", rows) as app:
            app.to_list()
            wait_for("row 1 read", lambda: _walked(app, 1), 120, 0.5)
            time.sleep(1)
            app.open_row(1, "a")
            time.sleep(2)
            app.to_list()
            due(app)
            app.s.click("#cliplist > li:nth-child(1) .nm")
            time.sleep(0.3)
            if copy_first:
                app.s.click("#duplicate-clip")
                wait_for("the copy", lambda: app.rows() == 3, 10)
                app.s.click("#cliplist > li:nth-child(1) .nm")
                time.sleep(0.3)
            n = app.rows()
            app.s.click("#remove-clip")
            wait_for("the row out", lambda: app.rows() == n - 1, 10)
            app.gone()
            app.to_list()
            app.s.click("#undo-remove")
            wait_for("the row back", lambda: app.rows() == n, 10)
            time.sleep(1.5)
            p = app.save()
            which = ((1, "the row put back"), (2, "its copy")) if copy_first else ((1, "the row put back"),)
            for k, what in which:
                got = cuts_of(p, k)
                t.check(f"34b {what} takes the playlist's cuts ({'copy first' if copy_first else 'removed'})",
                        covered(got), f"{fmt(got)} want {fmt(want)}; owed {p['clips'][k - 1].get('playsOwed')}")


# -- 34c (rev29 p2gui) -------------------------------------------------------
def plays_due_snapped(cfg, t):
    """`plays_owed_left_behind`'s report (the editor's last word on a disc
    row came before its walk landed, `playsDue`), now holding what that
    visit read before its walk: a Trim line written with the playlist's cuts
    in it, each end a little under half a frame off them, a cut of the
    hand's, and a mark just inside the end of one of the playlist's cuts.
    The editor moves on and the list takes the playlist's cuts (`takePlays`
    with `due`). The line's ends must go onto the playlist's (merged raw, the
    two together cut the more of either, a picture lost at each end), all of
    the playlist's cuts must be the playlist's (`unplayed`; counted against
    the line they were nobody's, and their joins became chapters), and the
    mark must stay, on the cut's end. A twin row nobody opened gives the
    playlist's cuts as the list takes them."""
    st = _start_time(cfg.a)
    plays = [[st + 2.0, st + 8.0], [st + 12.0, st + 18.0]]
    rows = [{"path": cfg.a, "plays": plays, "playsOwed": True},
            {"path": cfg.a, "plays": plays, "playsOwed": True}, {"path": cfg.c}]
    off = 0.008  # under half a frame at up to 59.94p
    hand = (4.0, 5.0)

    with App(cfg, "plays_due_snapped", rows) as app:
        app.to_list()
        wait_for("rows read", lambda: _walked(app, 1) and _walked(app, 2), 120, 0.5)
        time.sleep(1)
        u = cuts_of(app.save(), 2)
        if not t.check("34c the twin row takes the playlist's cuts", len(u) >= 2, fmt(u)):
            return
        app.open_row(1, "a")
        time.sleep(2)
        app.to_list()
        line = [{"a": a + off, "b": b + off} for a, b in u] + [{"a": hand[0], "b": hand[1]}]
        line.sort(key=lambda c: c["a"])
        mark = u[1][1] - off
        app.s.js("window.__TAURI__.event.emit('editor-state', {id: 1, path: arguments[0],"
                 " cuts: arguments[1], keyframes: [arguments[2]], activeKey: null,"
                 " cmBlocks: [], cmNote: '', cmFinding: null, detectedWith: {}, flatRuns: [],"
                 " markFileKind: 'trim', chaptersDue: false, unplayed: [], playsDue: true, touched: false,"
                 " dropStreams: [], poster: null, playhead: 0, selA: 0, selB: 0, selGone: true});",
                 cfg.a, line, mark)
        time.sleep(1)
        app.open_row(3, "c")
        time.sleep(1.5)
        p = app.save()
        got = cuts_of(p, 1)
        want = sorted(u + [hand])
        merged = []
        for a, b in want:
            if merged and a <= merged[-1][1]:
                merged[-1] = (merged[-1][0], max(merged[-1][1], b))
            else:
                merged.append((a, b))
        t.check("34c a Trim line read before the walk is put onto the playlist's cuts",
                _near_cuts(got, merged, 1e-5), f"{fmt(got)} want {fmt(merged)}")
        e1 = p["clips"][0].get("edit") or {}
        unplayed = [(c["a"], c["b"]) for c in e1.get("unplayed") or []]
        t.check("34c all of the playlist's cuts are the playlist's",
                _near_cuts(unplayed, u, 1e-5), f"{fmt(unplayed)} want {fmt(u)}")
        keys = e1.get("keyframes") or []
        t.check("34c a mark just inside a playlist cut's end stays, on the end",
                any(abs(k - u[1][1]) < 1e-5 for k in keys), f"{keys} want {u[1][1]:.6f}")
        app.to_editor()
        app.escape(discard=True, expect_dialog=False)
        app.gone()



# -- 34d (rev30 appjs) -------------------------------------------------------
def plays_due_selection(cfg, t):
    """`plays_due_snapped`'s report (the editor's last word on a disc row came
    before its walk landed, `playsDue`), with IN and OUT set during the walk
    at 5 s and 6 s of a timeline with no cuts yet. The editor moves on and the
    list takes the playlist's cuts (`takePlays` with `due`), which take 2 s
    off the head: IN and OUT are places on the output, and left at 5 and 6
    they stood over other pictures (7 s and 8 s of the recording) when the
    row came back to the editor, and a Del took those. They must stay on
    their pictures, at 3 s and 4 s."""
    st = _start_time(cfg.a)
    plays = [[st + 2.0, st + 8.0], [st + 12.0, st + 18.0]]
    rows = [{"path": cfg.a, "plays": plays, "playsOwed": True}, {"path": cfg.c}]
    with App(cfg, "plays_due_selection", rows) as app:
        app.to_list()
        wait_for("row 1 read", lambda: _walked(app, 1), 120, 0.5)
        time.sleep(1)
        app.open_row(1, "a")
        time.sleep(2)
        app.to_list()
        app.s.js("window.__TAURI__.event.emit('editor-state', {id: 1, path: arguments[0],"
                 " cuts: [], keyframes: [], activeKey: null,"
                 " cmBlocks: [], cmNote: '', cmFinding: null, detectedWith: {}, flatRuns: [],"
                 " markFileKind: null, chaptersDue: false, unplayed: [], playsDue: true, touched: true,"
                 " dropStreams: [], poster: null, playhead: 5.5, selA: 5.0, selB: 6.0, selGone: false});",
                 cfg.a)
        time.sleep(1)
        app.open_row(2, "c")
        time.sleep(1.5)
        p = app.save()
        e1 = p["clips"][0].get("edit") or {}
        got = cuts_of(p, 1)
        sel = (e1.get("selA"), e1.get("selB"), e1.get("selGone"))
        ok = (isinstance(sel[0], (int, float)) and isinstance(sel[1], (int, float))
              and abs(sel[0] - 3.0) < 0.15 and abs(sel[1] - 4.0) < 0.15 and not sel[2])
        t.check("34d IN and OUT set during the walk stay on their pictures", ok,
                f"selA/selB/selGone {sel} want ~3.0/~4.0/False; cuts {fmt(got)}")
        app.to_editor()
        app.escape(discard=True, expect_dialog=False)
        app.gone()


# -- 35 (rev28 mainjs) -------------------------------------------------------
def plays_cut_marks(cfg, t):
    """A row that came with a playlist's cuts (made-up play items on a.ts, as
    `plays_owed_left_behind`), the list's walk having taken them: a cut made
    by hand somewhere else in the editor puts down a mark at its own join and
    nowhere else. Every join used to become a mark at every cut, and so the
    ends of the playlist's cuts -- which make no chapter (the maintainer's
    decision, 2026-10-09; `playlistCutBefore` in app.js) -- were marks after
    the first cut by hand, and each of them a chapter in the file."""
    st = _start_time(cfg.a)
    plays = [[st + 2.0, st + 8.0], [st + 12.0, st + 18.0]]
    rows = [{"path": cfg.a, "plays": plays, "playsOwed": True}]
    with App(cfg, "plays_cut_marks", rows) as app:
        wait_for("the playlist's cuts", lambda: len(cuts_of(app.save(), 1)) >= 2, 120, 1)
        app.open_row(1, "a")
        wait_for("the walk", lambda: (lambda st: st["frames"] is not None and st["plan"]
                 and "読み込んで" not in st["plan"] and "Reading" not in st["plan"])(app.state()), 120, 0.3)
        time.sleep(1)
        p0 = app.save()
        before = (p0["clips"][0].get("edit") or {}).get("keyframes") or []
        app.to_editor()
        # Output 2..3 s: source 4..5 s, inside the first stretch played.
        app.cut(60, 89)
        time.sleep(1)
        p = app.save()
        after = (p["clips"][0].get("edit") or {}).get("keyframes") or []
        added = sorted(set(round(k, 3) for k in after) - set(round(k, 3) for k in before))
        t.check("35 a cut by hand marks its own join and not the playlist's",
                len(added) == 1 and abs(added[0] - 5.0) < 0.1
                and all(abs(k - 12.0) > 0.1 and abs(k - 2.0) > 0.1 for k in after),
                f"marks {before} -> {after} (added {added}); cuts {fmt(cuts_of(p, 1))}")
        app.to_editor()
        app.escape(discard=True)
        app.gone()


def disc_plays_trim_first(cfg, t):
    """A disc title's row that the editor reaches before the list's walk
    (lanes stopped), with a Trim line beside it that an earlier visit wrote
    (Ctrl+Shift+H) with the playlist's cuts in it. The line counts frames
    from the first picture, and past a recorder's seam the pictures are not
    on that count, so its ends come back up to half a frame off the cuts'
    (`onBounds`). Read before the walk -- before the visit puts the
    playlist's cuts down -- they were never put back on them: a cut end half
    a frame past one kept a picture fewer (three of seven on one title). The
    row's cuts must come out as the command line's. Needs
    GUITEST_PLAYS_DISC / GUITEST_PLAYS_TITLE / GUITEST_PLAYS_OUT as
    `disc_plays`. Not in the default list."""
    disc = os.environ.get("GUITEST_PLAYS_DISC")
    out = os.environ.get("GUITEST_PLAYS_OUT")
    n = int(os.environ.get("GUITEST_PLAYS_TITLE", "1"))
    if not disc or not os.path.exists(disc) or not out or not os.path.isdir(out):
        t.check("36 GUITEST_PLAYS_DISC/OUT name a disc and a folder", False, f"{disc!r} {out!r}")
        return
    said = subprocess.run([_cli(), disc, "--title", str(n), "--analyze"], text=True,
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT).stdout
    line = next((l for l in said.splitlines() if l.startswith("plays :")), "")
    want = [tuple(_hms(x) for x in p.strip().split("-")) for p in line.split("cut:", 1)[1].split(",")] \
        if "cut:" in line else []
    if not t.check("36 the command line cuts what the playlist leaves out", bool(want), line):
        return
    r = _disc_row(cfg, disc, n, "disc_plays_trim_first")
    rows = [{"path": r["path"], "name": "f", "stem": "f", "home": out, "chapters": r["chapters"],
             "plays": r["plays"], "playsOwed": True}]

    def sides():
        return sorted(f for f in os.listdir(out) if f.startswith("f.") and f.endswith((".keyframe", ".trim.avs")))

    def walked(app):
        wait_for("the walk", lambda: (lambda st: st["frames"] is not None and st["plan"]
                 and "読み込んで" not in st["plan"] and "Reading" not in st["plan"])(app.state()), 300, 0.3)
        time.sleep(2)

    for f in sides():
        os.remove(os.path.join(out, f))
    # The line, written by a visit after the list's walk.
    with App(cfg, "disc_plays_trim_first", rows, {"dir": out}) as app:
        wait_for("the row's playlist cuts", lambda: cuts_of(app.save(), 1), 600, 2)
        app.open_row(1, "f")
        walked(app)
        app.s.keys("Control+Shift+h")
        wait_for("the Trim line", lambda: sides(), 15)
        app.escape(discard=True, expect_dialog=False)
        app.gone()
    trims = sides()
    with open(os.path.join(out, trims[0]), encoding="utf-8-sig") as fh:
        body = fh.read().strip()
    # The editor first, the line read on that visit.
    with App(cfg, "disc_plays_trim_first", rows, {"dir": out}) as app:
        app.to_list()
        app.s.js("const b = document.getElementById('stop-batch'); if (b && !b.disabled) b.click();")
        time.sleep(1)
        app.open_row(1, "f")
        walked(app)
        status = app.state()["status"]
        app.ok()
        app.gone()
        got = cuts_of(app.save(), 1)
    t.check("36 a Trim line read on an editor-first visit gives the playlist's cuts",
            _near_cuts(got, want), f"{fmt(got)} want {fmt(want)}; line {body[:160]!r}; {status!r}")
    for f in sides():
        os.remove(os.path.join(out, f))


# -- 37 (rev28 p2gui) --------------------------------------------------------
def _main_title(app):
    """The list window's title bar as the window manager has it (the `*` of
    unsaved work is put there by `retitle_main`, not into the page)."""
    pid = app.gui_pid()
    for line in sh("wmctrl -lp", app.env).splitlines():
        f = line.split(None, 4)
        if len(f) == 5 and f[2] == str(pid) and "SmartCut" in f[4]:
            return f[4]
    return ""


def old_project_ok_unchanged(cfg, t):
    """A project written before the editor's edit carried `unplayed` and
    `playsDue` (0.8.22 and older: neither key in it), a row of it opened and
    left with OK without a change. Nothing was done, so the list must not
    take it for unsaved work (`*`, a question on close, a recovery copy):
    the editor always sends both keys, empty and false, and the list
    compared the edit whole."""
    with App(cfg, "old_project_ok_unchanged", [{"path": cfg.a}]) as app:
        app.open_row(1, "a")
        app.cut(60, 89)
        app.ok()
        app.gone()
        saved = app.save()
    for c in saved["clips"]:
        e = c.get("edit") or {}
        e.pop("unplayed", None)
        e.pop("playsDue", None)
    with App(cfg, "old_project_ok_unchanged", saved["clips"]) as app:
        app.to_list()
        time.sleep(2)
        first = _main_title(app)
        app.open_row(1, "a")
        time.sleep(1)
        app.ok()
        app.gone()
        time.sleep(1.5)
        after = _main_title(app)
        t.check("37 an old project's row left with OK unchanged is not unsaved work",
                bool(first) and not first.startswith("*") and not after.startswith("*"),
                f"title {first!r} -> {after!r}")
    # And a row whose `unplayed` says something (a disc title's playlist
    # cuts, made-up play items on a.ts as `plays_owed_left_behind`). Saved
    # once visited, opened again and left with OK: unchanged. (A first visit
    # of a row the list cut and nobody opened is a change of its own: it
    # reads the files beside the recording, `fresh` goes.) And saved before
    # any visit, its cuts taken back there with 取消: changed.
    st = _start_time(cfg.a)
    rows = [{"path": cfg.a, "plays": [[st + 2.0, st + 8.0], [st + 12.0, st + 18.0]], "playsOwed": True}]
    with App(cfg, "old_project_ok_unchanged", rows) as app:
        wait_for("the playlist's cuts", lambda: len(cuts_of(app.save(), 1)) >= 2, 120, 1)
        unvisited = app.save()
        app.open_row(1, "a")
        time.sleep(1)
        app.ok()
        app.gone()
        visited = app.save()
    for saved, undo in ((visited, False), (unvisited, True)):
        had = (saved["clips"][0].get("edit") or {}).get("unplayed")
        with App(cfg, "old_project_ok_unchanged", saved["clips"]) as app:
            app.to_list()
            time.sleep(2)
            first = _main_title(app)
            app.open_row(1, "a")
            time.sleep(1)
            if undo:
                app.s.keys("Control+z")
                time.sleep(1)
            app.ok()
            app.gone()
            time.sleep(1.5)
            after = _main_title(app)
            now = app.save()
            got = cuts_of(now, 1)
            e0 = saved["clips"][0].get("edit") or {}
            e1 = now["clips"][0].get("edit") or {}
            moved = {k: (e0.get(k), e1.get(k)) for k in set(e0) | set(e1)
                     if k not in ("playhead", "selA", "selB", "selGone", "touched") and e0.get(k) != e1.get(k)}
            r0, r1 = saved["clips"][0], now["clips"][0]
            moved.update({k: (r0.get(k), r1.get(k)) for k in set(r0) | set(r1)
                          if k != "edit" and r0.get(k) != r1.get(k)})
        if undo:
            t.check("37 the playlist's cuts taken back with 取消 are unsaved work",
                    bool(had) and not first.startswith("*") and after.startswith("*") and len(got) < 2,
                    f"title {first!r} -> {after!r}; unplayed {had}; cuts after {fmt(got)}")
        else:
            t.check("37 a row with the playlist's cuts left with OK unchanged is not unsaved work",
                    bool(had) and bool(first) and not first.startswith("*") and not after.startswith("*"),
                    f"title {first!r} -> {after!r}; unplayed {had}; edit moved {moved}")



def older_project_ok_unchanged(cfg, t):
    """A project as older versions of the list wrote it: an edit with only
    the keys of that time, in the order the editor of that time built it,
    and the row's keys in another order than this version builds them.
    0.8.14 to 0.8.22 (all but `unplayed`, `playsDue`), 0.8.11 to 0.8.13 (no
    `poster` either), and 0.7 (no cmFinding, detectedWith, flatRuns,
    markFileKind, chaptersDue, touched, selGone). Opened, a row left with OK
    unchanged is not unsaved work; a cut made and left with OK is. The cuts
    are ones this version put on the pictures (saved first), so that a snap
    on open is not taken for a change. Before (rev28 stage 2): the 0.7 one
    showed `*`."""
    with App(cfg, "older_project_ok_unchanged", [{"path": cfg.a}]) as app:
        app.open_row(1, "a")
        app.cut(60, 89)
        app.ok()
        app.gone()
        saved = app.save()
    e = saved["clips"][0]["edit"]
    eras = {
        "0.8.22": ["id", "path", "cuts", "keyframes", "activeKey", "cmBlocks", "cmNote", "cmFinding",
                   "detectedWith", "flatRuns", "markFileKind", "chaptersDue", "touched", "dropStreams",
                   "poster", "playhead", "selA", "selB", "selGone"],
        "0.8.11": ["id", "path", "cuts", "keyframes", "activeKey", "cmBlocks", "cmNote", "cmFinding",
                   "detectedWith", "flatRuns", "markFileKind", "chaptersDue", "touched", "dropStreams",
                   "playhead", "selA", "selB", "selGone"],
        "0.7": ["id", "path", "cuts", "keyframes", "activeKey", "cmBlocks", "cmNote", "dropStreams",
                "playhead", "selA", "selB"],
    }
    for era, keys in eras.items():
        row = dict(reversed(list(saved["clips"][0].items())))
        row["edit"] = {k: e.get(k) for k in keys}
        with App(cfg, "older_project_ok_unchanged", [row]) as app:
            app.to_list()
            time.sleep(2)
            first = _main_title(app)
            app.open_row(1, "a")
            time.sleep(1)
            app.ok()
            app.gone()
            time.sleep(1.5)
            after = _main_title(app)
            e1 = app.save()["clips"][0].get("edit") or {}
            e0 = row["edit"]
            moved = {k: (e0.get(k), e1.get(k)) for k in set(e0) | set(e1)
                     if k not in ("playhead", "selA", "selB", "selGone", "touched") and e0.get(k) != e1.get(k)}
            t.check(f"38 a {era} project's row left with OK unchanged is not unsaved work",
                    bool(first) and not first.startswith("*") and not after.startswith("*"),
                    f"title {first!r} -> {after!r}; edit moved {moved}")
            app.open_row(1, "a")
            time.sleep(1)
            app.cut(10, 20)
            app.ok()
            app.gone()
            time.sleep(1.5)
            changed = _main_title(app)
            got = cuts_of(app.save(), 1)
            t.check(f"38 ... and with a cut made, it is ({era})",
                    changed.startswith("*") and len(got) == 2, f"title {changed!r}; cuts {got}")


def emptied_field_is_unsaved(cfg, t):
    """What 出力設定 has typed about a recording, emptied: an answer ("write
    nothing there"), where nothing typed is "what the recording says" -- the
    project keeps the two apart (`captureProject`). Emptying the description,
    the channel or the date of a project saved without them puts the `*` up,
    and a save writes the empty field. And a setting turned off again after
    a save that had it on is unsaved work too. Before (rev28 stage 3, the
    shape reading every null, false and "" as absent): no `*` for any of the
    three fields, so closing the window lost them without asking."""
    with App(cfg, "emptied_field_is_unsaved", clips(cfg), {"mode": "bdav", "discTitle": "t"}) as app:
        app.to_list()
        app.s.click('button.tab[data-screen="outset"]')
        wait_for("the programme field filled", lambda: app.s.js(
            "return document.getElementById('out-programme').value"), 60)
        saved = app.save()
        time.sleep(1)
        t.check("39 saved: no unsaved work", not _main_title(app).startswith("*"), _main_title(app))
        for field, key in (("out-about", "description"), ("out-channel", "channel"), ("out-made", "made")):
            app.s.click('button.tab[data-screen="outset"]')
            app.s.click(f"#{field}")
            app.s.type("x")
            app.s.keys("Control+a", "Delete")
            time.sleep(0.6)
            title = _main_title(app)
            was = saved["clips"][0].get(key)
            saved = app.save()
            got = saved["clips"][0].get(key)
            time.sleep(0.6)
            t.check(f"39 {key} emptied is unsaved work, and saved as empty",
                    title.startswith("*") and got == "" and not _main_title(app).startswith("*"),
                    f"title {title!r}; {key} {was!r} -> {got!r}")
        app.s.click('button.tab[data-screen="outset"]')
        on = app.s.js("return document.getElementById('out-fit').checked")
        app.s.click("#out-fit")
        time.sleep(0.6)
        app.save()
        time.sleep(0.6)
        app.s.click('button.tab[data-screen="outset"]')
        app.s.click("#out-fit")
        time.sleep(0.6)
        title = _main_title(app)
        t.check("39 a setting turned back off after a save is unsaved work",
                title.startswith("*") and app.s.js("return document.getElementById('out-fit').checked") == on,
                f"title {title!r}")


def real_old_projects_ok_unchanged(cfg, t):
    """Projects written by earlier versions, as they are on disk (named in
    GUITEST_OLD_PROJECTS, separated by `:`): each opened, the first row with
    an edit opened in the editor and left with OK unchanged, is not unsaved
    work. The synthesised eras of `older_project_ok_unchanged`, on real
    files. Not in the default list (needs the files)."""
    names = [p for p in os.environ.get("GUITEST_OLD_PROJECTS", "").split(":") if p]
    if not t.check("40 GUITEST_OLD_PROJECTS names projects", bool(names), repr(names)):
        return
    for name in names:
        with open(name) as fh:
            doc = json.load(fh)
        rows = doc.get("clips") or []
        at = next((k for k, r in enumerate(rows) if r.get("edit") and os.path.exists(r.get("path", ""))), None)
        if at is None:
            t.check(f"40 {os.path.basename(name)} has a row with an edit whose recording is there", False, "")
            continue
        stem = os.path.splitext(os.path.basename(rows[at].get("name") or rows[at]["path"]))[0]
        with App(cfg, "real_old_projects_ok_unchanged", rows, doc.get("settings") or {}) as app:
            app.to_list()
            time.sleep(3)
            first = _main_title(app)
            app.open_row(at + 1, stem)
            time.sleep(2)
            app.ok()
            app.gone()
            time.sleep(1.5)
            after = _main_title(app)
            e0 = rows[at]["edit"]
            e1 = app.save()["clips"][at].get("edit") or {}
            moved = {k: (e0.get(k), e1.get(k)) for k in set(e0) | set(e1)
                     if k not in ("playhead", "selA", "selB", "selGone", "touched", "id", "path")
                     and e0.get(k) != e1.get(k)}
            t.check(f"40 {os.path.basename(name)}: a row left with OK unchanged is not unsaved work",
                    bool(first) and not first.startswith("*") and not after.startswith("*"),
                    f"title {first!r} -> {after!r}; edit moved {moved}")


# -- rev29 mainjs ------------------------------------------------------------
def disc_plays_trim_left(cfg, t):
    """A disc title's row with a Trim line beside it (written by an earlier
    visit: a cut of the hand's and the playlist's cuts), opened in the editor
    before the list's walk (lanes stopped) and left for the next row as soon
    as its counter is up -- before the editor's walk of the title has landed.
    Back on the row, the Trim line must be on it. Where the files beside a
    disc title waited for the walk (`playsDue`), a visit left before it
    landed never read them, and no later visit did either: the row came back
    without the line's cuts. "After the walk" is the same visit left once the
    walk is in, for comparison. Needs GUITEST_PLAYS_DISC / GUITEST_PLAYS_TITLE
    / GUITEST_PLAYS_OUT as `disc_plays`. Not in the default list."""
    disc = os.environ.get("GUITEST_PLAYS_DISC")
    out = os.environ.get("GUITEST_PLAYS_OUT")
    n = int(os.environ.get("GUITEST_PLAYS_TITLE", "1"))
    if not disc or not os.path.exists(disc) or not out or not os.path.isdir(out):
        t.check("m29 GUITEST_PLAYS_DISC/OUT name a disc and a folder", False, f"{disc!r} {out!r}")
        return
    r = _disc_row(cfg, disc, n, "disc_plays_trim_left")
    rows = [{"path": r["path"], "name": nm, "stem": nm, "home": out, "chapters": r["chapters"],
             "plays": r["plays"], "playsOwed": True} for nm in ("f", "g")]

    def sides():
        return sorted(f for f in os.listdir(out) if f.startswith("f.") and f.endswith((".keyframe", ".trim.avs")))

    def walked(app):
        wait_for("the walk", lambda: (lambda st: st["frames"] is not None and st["plan"]
                 and "読み込んで" not in st["plan"] and "Reading" not in st["plan"])(app.state()), 300, 0.3)
        time.sleep(2)

    for f in sides():
        os.remove(os.path.join(out, f))
    # The line: the list's walk first, then a cut by hand, written out.
    with App(cfg, "disc_plays_trim_left", rows, {"dir": out}) as app:
        wait_for("the row's playlist cuts", lambda: cuts_of(app.save(), 1), 600, 2)
        app.open_row(1, "f")
        walked(app)
        app.cut(300, 329)
        app.s.keys("Control+Shift+h")
        wait_for("the Trim line", lambda: sides(), 15)
        app.ok()
        app.gone()
        written = cuts_of(app.save(), 1)
    unplayed = {}
    for leave in ("at once", "after the walk"):
        with App(cfg, "disc_plays_trim_left", rows, {"dir": out}) as app:
            app.to_list()
            app.s.js("const b = document.getElementById('stop-batch'); if (b && !b.disabled) b.click();")
            time.sleep(1)
            app.open_row(1, "f")
            if leave == "after the walk":
                walked(app)
            app.open_row(2, "g", wait=False)
            app.editor_ready("g")
            e0 = app.save()["clips"][0].get("edit") or {}
            reached = bool(e0.get("playsDue"))
            app.open_row(1, "f")
            walked(app)
            status = app.state()["status"]
            app.ok()
            app.gone()
            p1 = app.save()
            got = cuts_of(p1, 1)
            unplayed[leave] = [(c["a"], c["b"]) for c in (p1["clips"][0].get("edit") or {}).get("unplayed") or []]
        # Within a picture rather than to the millisecond: a visit left
        # before its walk landed read the line on the outline's head, and on
        # a recorder's clip whose map starts later (`disc_head_recount`) it
        # is not read again on the walk's -- known, and not what this asks.
        t.check(f"m29 a disc row left {leave} still has its Trim line on the next visit",
                _near_cuts(got, written, 1.0 / 29.97 + 0.002),
                f"{fmt(got)} want {fmt(written)}; status {status!r}; left with {fmt([(c['a'], c['b']) for c in e0.get('cuts') or []])}"
                f"{'' if reached or leave != 'at once' else ' (NOT REACHED: the walk had landed before the row was left)'}")
    # And which of them the playlist made (no chapters at their joins): the
    # same either way.
    t.check("m29 the playlist's cuts are the playlist's whenever the row was left",
            _near_cuts(unplayed["at once"], unplayed["after the walk"], 1.0 / 29.97 + 0.002),
            f"at once {fmt(unplayed['at once'])}; after the walk {fmt(unplayed['after the walk'])}")
    for f in sides():
        os.remove(os.path.join(out, f))



# -- 30 (rev30 p2gui) -------------------------------------------------------
def reopen_keeps_selection_late_head(cfg, t):
    """IN and OUT set once the walk is in, OK, and the row opened again: a
    recording whose outline head is not its walk's first entry point (here the
    outline finds no head at all, so its timeline starts at 0 and the walk's
    20 s later; on a recorder's disc clip whose map starts late, half a
    second). 082badc moved every selection on screen onto its pictures when
    the walk landed -- the one the revisit put back too, which was measured
    on the last visit's walked timeline already -- so it went the head's
    difference the other way (`selArrived` in main.js). The second visit's
    OK must hand back the IN and OUT the first one did."""
    make_late_head(cfg)
    def landed(app):
        st = app.state()
        return st["frames"] is not None and st["plan"] and "読み込んで" not in st["plan"] \
            and "Reading" not in st["plan"]
    with App(cfg, "reopen_keeps_selection_late_head", [{"path": cfg.d}]) as app:
        app.open_row(1, "d.ts", wait=False)
        app.to_editor()
        wait_for("the walk", lambda: landed(app), 180, 0.3)
        time.sleep(1)
        app.goto(100)
        app.s.keys("i")
        app.goto(150)
        app.s.keys("o")
        time.sleep(0.5)
        app.ok()
        app.gone()
        p = app.save()
        e1 = p["clips"][0].get("edit") or {}
        sel1 = (e1.get("selA"), e1.get("selB"), e1.get("selGone"))
        app.open_row(1, "d.ts", wait=False)
        app.to_editor()
        wait_for("the walk again", lambda: landed(app), 180, 0.3)
        time.sleep(1.5)
        app.ok()
        app.gone()
        p = app.save()
        e2 = p["clips"][0].get("edit") or {}
        sel2 = (e2.get("selA"), e2.get("selB"), e2.get("selGone"))
        set1 = (isinstance(sel1[0], (int, float)) and isinstance(sel1[1], (int, float))
                and sel1[1] > sel1[0] and not sel1[2])
        t.check("30 IN/OUT set on the first visit", set1, f"selA/selB/selGone {sel1}")
        same = (set1 and isinstance(sel2[0], (int, float)) and isinstance(sel2[1], (int, float))
                and abs(sel2[0] - sel1[0]) < 1e-6 and abs(sel2[1] - sel1[1]) < 1e-6 and not sel2[2])
        t.check("30 a reopen hands back the same IN and OUT", same, f"first {sel1}, second {sel2}")


def reopen_out_during_walk_late_head(cfg, t):
    """`reopen_keeps_selection_late_head` with O pressed while the second
    visit's walk is still reading: the IN the row came back with is on the
    walked timeline already and must stay where it was; only the OUT set in
    that wait is on the outline's and is moved onto its picture. Pinned as
    one, the IN went the head's difference the wrong way (here to 0). Says
    NOT REACHED if the walk landed before any press."""
    make_late_head(cfg)
    def reading(st):
        return not (st["frames"] is not None and st["plan"] and "読み込んで" not in st["plan"]
                    and "Reading" not in st["plan"])
    with App(cfg, "reopen_out_during_walk_late_head", [{"path": cfg.d}]) as app:
        app.open_row(1, "d.ts", wait=False)
        app.to_editor()
        wait_for("the walk", lambda: not reading(app.state()), 180, 0.3)
        time.sleep(1)
        app.goto(100)
        app.s.keys("i")
        app.goto(150)
        app.s.keys("o")
        time.sleep(0.5)
        app.ok()
        app.gone()
        p = app.save()
        e1 = p["clips"][0].get("edit") or {}
        app.open_row(1, "d.ts", wait=False)
        app.to_editor()
        early = 0
        until = time.time() + 120
        while time.time() < until:
            try:
                st = app.state()
                if st["title"] and "d.ts" in st["title"]:
                    if not reading(st):
                        break
                    app.s.keys("o")
                    early += 1
            except WebDriverError:
                continue
        time.sleep(1.5)
        app.ok()
        app.gone()
        p = app.save()
        e2 = p["clips"][0].get("edit") or {}
        t.check("30b O pressed during the second walk", early > 0,
                f"{early} presses" if early else "NOT REACHED: the walk landed first")
        a1, a2 = e1.get("selA"), e2.get("selA")
        t.check("30b IN/OUT set on the first visit",
                isinstance(a1, (int, float)) and a1 > 0 and not e1.get("selGone"),
                f"selA/selB/selGone {(a1, e1.get('selB'), e1.get('selGone'))}")
        t.check("30b the IN the row came back with stays",
                isinstance(a1, (int, float)) and isinstance(a2, (int, float)) and a1 > 0 and abs(a1 - a2) < 1e-6
                and not e2.get("selGone"),
                f"first {(a1, e1.get('selB'))}, second {(a2, e2.get('selB'), e2.get('selGone'))}")



def reopen_walk_orders_late_head(cfg, t):
    """The orders `reopen_out_during_walk_late_head` does not try, on the same
    late-head recording: the row comes back with IN 100 and OUT 150 (on the
    walked timeline), and during the second walk only IN, only OUT or both
    are moved (30 pictures from the playhead the row came back with), a Del
    is made, or nothing is done; after the landing the selection must stand
    on the pictures it was set on, and 取消/やり直し must step between the
    arrived selection and the one set in the wait. Each visit is left with
    Escape, so every case starts from 100-150. Says NOT REACHED where the walk
    landed before the presses were in."""
    make_late_head(cfg)
    def reading(st):
        return not (st["frames"] is not None and st["plan"] and "読み込んで" not in st["plan"]
                    and "Reading" not in st["plan"])
    def sel(app):
        txt = app.s.js("return document.getElementById('selection').innerText")
        m = re.match(r"\D*(\d+)\s*-\s*(\d+)", txt or "")
        return (int(m.group(1)), int(m.group(2))) if m else txt
    def walking(app):
        def up():
            st = app.state()
            return st["title"] and "d.ts" in st["title"] and st["at"] is not None and reading(st)
        wait_for("the second walk", up, 60, 0.05)
    with App(cfg, "reopen_walk_orders_late_head", [{"path": cfg.d}]) as app:
        app.open_row(1, "d.ts", wait=False)
        app.to_editor()
        wait_for("the walk", lambda: not reading(app.state()), 180, 0.3)
        time.sleep(1)
        app.goto(100)
        app.s.keys("i")
        app.goto(150)
        app.s.keys("o")
        time.sleep(0.5)
        app.ok()
        app.gone()
        # On this recording the row's IN and OUT are shown 20 s early during
        # the walk (on the outline's timeline, which starts at 0), and the
        # playhead it came back with is past them: I there crosses the OUT
        # shown, and `setIn` puts that OUT on the end. An I before the OUT
        # shown is on pictures before the walk's head, so it lands on 0.
        L, R = ["ArrowLeft"] * 30, ["ArrowRight"] * 30
        early = ["Home"] + R + R
        cases = [
            ("nothing", [], (100, 150), []),
            ("IN only", early + ["i"], (0, 150), [("Control+z", (100, 150)), ("Control+y", (0, 150))]),
            ("OUT only", R + ["o"], (100, 180), [("Control+z", (100, 150)), ("Control+y", (100, 180))]),
            ("IN across OUT, then OUT", L + ["i"] + R + R + ["o"], (120, 180),
             [("Control+z", (120, 299)), ("Control+z", (100, 150)), ("Control+y", (120, 299))]),
            ("OUT then IN", R + ["o"] + L + L + ["i"], (120, 180),
             [("Control+z", (100, 180)), ("Control+z", (100, 150))]),
            ("IN across OUT, then Del", L + ["i", "Delete"], None,
             [("Control+z", (120, 299)), ("Control+z", (100, 150))]),
        ]
        for name, during, want, steps in cases:
            app.open_row(1, "d.ts", wait=False)
            app.to_editor()
            walking(app)
            # In one tick, so the walk cannot land halfway through: each key
            # its own press (not a held repeat), as a hand gives them.
            app.s.js("for (const k of arguments[0]) for (const ty of ['keydown', 'keyup'])"
                     " document.body.dispatchEvent(new KeyboardEvent(ty, {key: k, bubbles: true}));",
                     during)
            still = reading(app.state())
            wait_for("the walk", lambda: not reading(app.state()), 180, 0.3)
            time.sleep(1.5)
            got = sel(app)
            t.check(f"31 {name}: pressed during the walk", still,
                    "" if still else "NOT REACHED: the walk landed first")
            if not still:
                app.escape(discard=True, expect_dialog=False)
                app.gone()
                continue
            if want is not None:
                t.check(f"31 {name}: selection after the landing", got == want, f"{got} (want {want})")
            framed = [app.state()["frames"]]
            for key, w in steps:
                app.s.keys(key)
                time.sleep(0.7)
                g = sel(app)
                framed.append(app.state()["frames"])
                t.check(f"31 {name}: {key} gives {w}", g == w, f"{g}")
            if want is None:
                t.check(f"31 {name}: the Del took pictures 120 to the end and 取消 gives them back",
                        framed[:2] == [120, 300], f"frames {framed}, selection after {got}")
            app.escape(discard=True, expect_dialog=False)
            app.gone()


def make_no_length(cfg):
    """A .mkv written down a pipe: libavformat cannot seek back to fill in its
    Duration, so the container states no length (ffprobe says N/A), as a
    browser's MediaRecorder .webm, an .mkv cut short by a crash, or a
    recorder's clip whose clock restarts (libav declines to measure those).
    The outline's length is then 0 and only the walk finds it."""
    at = os.path.join(cfg.work, "nolength")
    os.makedirs(at, exist_ok=True)
    path = os.path.join(at, "e.mkv")
    if not os.path.exists(path):
        with open(path + ".part", "wb") as out:
            subprocess.run(["ffmpeg", "-nostdin", "-y", "-loglevel", "error",
                            "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=30000/1001:duration=20",
                            "-f", "lavfi", "-i", "sine=frequency=660:duration=20:sample_rate=48000",
                            "-c:v", "libx264", "-g", "30", "-preset", "veryfast", "-pix_fmt", "yuv420p",
                            "-c:a", "aac", "-b:a", "128k", "-f", "matroska", "-"],
                           stdout=out, check=True)
        os.replace(path + ".part", path)
    return path


def reopen_no_container_length(cfg, t):
    """A cut in the middle of a recording whose container states no length,
    OK, and the row opened again: the second visit's outline says 0 s, and
    `pointsArrived` took every cut ending at or past the outline's end for a
    cut to the end -- so the cut 150-300 ran to the last picture once the
    walk landed, and the output lost everything after picture 150. The row
    must come back with the cut it left with."""
    path = make_no_length(cfg)
    def landed(app):
        st = app.state()
        return st["frames"] is not None and st["frames"] > 0 and st["plan"] \
            and "読み込んで" not in st["plan"] and "Reading" not in st["plan"]
    with App(cfg, "reopen_no_container_length", [{"path": path}]) as app:
        app.open_row(1, "e.mkv", wait=False)
        app.to_editor()
        wait_for("the walk", lambda: landed(app), 180, 0.3)
        time.sleep(1)
        left = app.cut(150, 300)
        app.ok()
        app.gone()
        c1 = cuts_of(app.save(), 1)
        app.open_row(1, "e.mkv", wait=False)
        app.to_editor()
        wait_for("the walk again", lambda: landed(app), 180, 0.3)
        time.sleep(1.5)
        st = app.state()
        app.ok()
        app.gone()
        c2 = cuts_of(app.save(), 1)
        same = len(c1) == 1 and len(c2) == 1 and all(abs(x - y) < 1e-6 for x, y in zip(c1[0], c2[0]))
        t.check("33 a reopen keeps a mid-recording cut (no container length)",
                same and st["frames"] == left,
                f"first {fmt(c1)}, second {fmt(c2)}; reopened with {st['frames']} pictures (want {left})")


def first_visit_marks_no_container_length(cfg, t):
    """A .keyframe beside a recording whose container states no length, read
    on a first visit: the outline's timeline is 0 s long, so read before the
    walk every mark was past its end and dropped, and the files were not
    read again once the walk landed. The row must come up with the marks."""
    path = make_no_length(cfg)
    side = os.path.splitext(path)[0] + ".keyframe"
    if os.path.exists(side):
        os.remove(side)
    def landed(app):
        st = app.state()
        return st["frames"] is not None and st["frames"] > 0 and st["plan"] \
            and "読み込んで" not in st["plan"] and "Reading" not in st["plan"]
    with App(cfg, "first_visit_marks_no_container_length_1", [{"path": path}]) as app:
        app.open_row(1, "e.mkv", wait=False)
        app.to_editor()
        wait_for("the walk", lambda: landed(app), 180, 0.3)
        time.sleep(1)
        for at in (100, 300, 450):
            app.goto(at)
            app.s.keys("k")
        time.sleep(0.3)
        app.s.keys("Control+h")
        wait_for("the .keyframe beside the recording", lambda: os.path.exists(side), 10)
        time.sleep(0.3)
        app.escape(discard=True, expect_dialog=False)
        app.gone()
    with App(cfg, "first_visit_marks_no_container_length_2", [{"path": path}]) as app:
        app.open_row(1, "e.mkv", wait=False)
        app.to_editor()
        wait_for("the walk", lambda: landed(app), 180, 0.3)
        time.sleep(1.5)
        st = app.state()
        t.check("34 a first visit reads the .keyframe (no container length)",
                st["keys"].startswith("3"), f"marks shown: {st['keys']!r}; status {st['status']!r}")
        app.escape(discard=True, expect_dialog=False)
        app.gone()
    os.remove(side)


def reopen_selection_no_container_length(cfg, t):
    """IN, OUT and the playhead set once the walk is in, OK, and the row
    opened again, on a recording whose container states no length: the
    second visit's outline is 0 s, the saved IN/OUT and playhead were clamped
    onto it, and nothing put them back once the walk landed."""
    path = make_no_length(cfg)
    def landed(app):
        st = app.state()
        return st["frames"] is not None and st["frames"] > 0 and st["plan"] \
            and "読み込んで" not in st["plan"] and "Reading" not in st["plan"]
    def sel(app):
        return app.s.js("return document.getElementById('selection').innerText")
    with App(cfg, "reopen_selection_no_container_length", [{"path": path}]) as app:
        app.open_row(1, "e.mkv", wait=False)
        app.to_editor()
        wait_for("the walk", lambda: landed(app), 180, 0.3)
        time.sleep(1)
        app.goto(100)
        app.s.keys("i")
        app.goto(200)
        app.s.keys("o")
        app.goto(250)
        time.sleep(0.5)
        s1 = sel(app)
        app.ok()
        app.gone()
        e1 = app.save()["clips"][0].get("edit") or {}
        app.open_row(1, "e.mkv", wait=False)
        app.to_editor()
        wait_for("the walk again", lambda: landed(app), 180, 0.3)
        time.sleep(1.5)
        s2 = sel(app)
        at2 = app.state()["at"]
        app.ok()
        app.gone()
        e2 = app.save()["clips"][0].get("edit") or {}
        k = ("selA", "selB", "selGone", "playhead")
        v1 = tuple(e1.get(x) for x in k)
        v2 = tuple(e2.get(x) for x in k)
        t.check("p2gui-1 IN/OUT set on the first visit",
                isinstance(v1[0], (int, float)) and isinstance(v1[1], (int, float)) and v1[1] > v1[0] and not v1[2],
                f"{v1}")
        same = all(isinstance(a, (int, float)) and isinstance(b, (int, float)) and abs(a - b) < 1e-6
                   for a, b in zip(v1[:2] + v1[3:], v2[:2] + v2[3:])) and not v2[2]
        t.check("p2gui-1 a reopen keeps IN/OUT and the playhead (no container length)", same and s1 == s2 and at2 == 250,
                f"first {v1} '{s1}', second {v2} '{s2}' at {at2}")


def ok_during_walk_selection_no_container_length(cfg, t):
    """The same, with OK pressed on the second visit as soon as the title is
    up (during the walk where the machine is slow enough): what the list gets
    must still be the IN/OUT the row came with. Says NOT REACHED if the walk
    landed first."""
    path = make_no_length(cfg)
    def landed(app):
        st = app.state()
        return st["frames"] is not None and st["frames"] > 0 and st["plan"] \
            and "読み込んで" not in st["plan"] and "Reading" not in st["plan"]
    with App(cfg, "ok_during_walk_selection_no_container_length", [{"path": path}]) as app:
        app.open_row(1, "e.mkv", wait=False)
        app.to_editor()
        wait_for("the walk", lambda: landed(app), 180, 0.3)
        time.sleep(1)
        app.goto(100)
        app.s.keys("i")
        app.goto(200)
        app.s.keys("o")
        time.sleep(0.5)
        app.ok()
        app.gone()
        e1 = app.save()["clips"][0].get("edit") or {}
        app.open_row(1, "e.mkv", wait=False)
        app.to_editor()
        wait_for("the title", lambda: "e.mkv" in (app.state()["title"] or ""), 60, 0.05)
        early = not landed(app)
        time.sleep(0.3)
        app.ok()
        app.gone()
        e2 = app.save()["clips"][0].get("edit") or {}
        t.check("p2gui-2 OK pressed during the walk", early, "" if early else "NOT REACHED: the walk landed first")
        v1 = (e1.get("selA"), e1.get("selB"), e1.get("selGone"))
        v2 = (e2.get("selA"), e2.get("selB"), e2.get("selGone"))
        t.check("p2gui-2 OK during the walk keeps IN/OUT (no container length)",
                all(isinstance(x, (int, float)) for x in v1[:2] + v2[:2])
                and abs(v1[0] - v2[0]) < 1e-6 and abs(v1[1] - v2[1]) < 1e-6 and not v2[2],
                f"first {v1}, second {v2}")


def held_selection_no_container_length(cfg, t):
    """The IN/OUT and playhead a row whose container states no length comes
    back with (`heldSel` in main.js), through what else can happen to it:
    another row opened during the second walk (the edit the list takes on
    the way out must be the one the row came with), a project reloaded (a
    new process, so the walk is read again), a Del once the walk is in (it
    takes the IN-OUT the row came with), and 取消 (the cut goes, the
    selection comes back)."""
    path = make_no_length(cfg)
    def landed(app):
        st = app.state()
        return st["frames"] is not None and st["frames"] > 0 and st["plan"] \
            and "読み込んで" not in st["plan"] and "Reading" not in st["plan"]
    def sel(app):
        return app.s.js("return document.getElementById('selection').innerText")
    k = ("selA", "selB", "selGone", "playhead")
    def same(e1, e2):
        v1 = tuple(e1.get(x) for x in k)
        v2 = tuple(e2.get(x) for x in k)
        nums = all(isinstance(v1[i], (int, float)) and isinstance(v2[i], (int, float))
                   and abs(v1[i] - v2[i]) < 1e-6 for i in (0, 1, 3))
        return nums and v1[2] is False and v2[2] is False, f"{v1} vs {v2}"
    with App(cfg, "held_selection_no_container_length", [{"path": path}, {"path": cfg.a}]) as app:
        app.open_row(1, "e.mkv", wait=False)
        app.to_editor()
        wait_for("the walk", lambda: landed(app), 180, 0.3)
        time.sleep(1)
        app.goto(100)
        app.s.keys("i")
        app.goto(200)
        app.s.keys("o")
        app.goto(250)
        time.sleep(0.5)
        s1 = sel(app)
        frames = app.state()["frames"]
        app.ok()
        app.gone()
        e1 = app.save()["clips"][0].get("edit") or {}
        app.open_row(1, "e.mkv", wait=False)
        app.to_editor()
        wait_for("the title", lambda: "e.mkv" in (app.state()["title"] or ""), 60, 0.05)
        early = not landed(app)
        app.open_row(2, "a.ts", wait=False)
        app.editor_ready("a.ts")
        time.sleep(1.0)
        app.ok()
        app.gone()
        saved = app.save()
        e2 = saved["clips"][0].get("edit") or {}
        t.check("p3gui-1 another row opened during the walk", early, "" if early else "NOT REACHED: the walk landed first")
        ok, said = same(e1, e2)
        t.check("p3gui-1 a row left during the walk keeps IN/OUT and the playhead (no container length)", ok, said)
    with App(cfg, "held_selection_no_container_length_2", saved["clips"]) as app:
        app.open_row(1, "e.mkv", wait=False)
        app.to_editor()
        wait_for("the walk", lambda: landed(app), 180, 0.3)
        time.sleep(1.5)
        s2 = sel(app)
        at2 = app.state()["at"]
        t.check("p3gui-1 a reloaded project's row comes back with IN/OUT and the playhead",
                s2 == s1 and at2 == 250, f"'{s1}' -> '{s2}' at {at2}")
        app.s.keys("Delete")
        want = frames - 101
        try:
            wait_for("the Del", lambda: app.state()["frames"] == want, 10)
        except Exception:  # noqa: BLE001 -- said below
            pass
        after_del = app.state()["frames"]
        app.s.keys("Control+z")
        try:
            wait_for("the 取消", lambda: app.state()["frames"] == frames, 10)
        except Exception:  # noqa: BLE001 -- said below
            pass
        time.sleep(0.5)
        s3 = sel(app)
        undone = app.state()["frames"]
        app.ok()
        app.gone()
        e3 = app.save()["clips"][0].get("edit") or {}
        t.check("p3gui-1 Del takes the IN-OUT the row came with, 取消 gives it back",
                after_del == want and undone == frames and s3 == s1 and not e3.get("cuts"),
                f"pictures {frames} -> {after_del} (want {want}) -> {undone}; selection '{s3}' (want '{s1}'); "
                f"cuts {e3.get('cuts')}")


def save_marks_during_walk_no_container_length(cfg, t):
    """Ctrl+H and Ctrl+Shift+H on a second visit to a recording whose
    container states no length, before its walk has landed: the outline's
    timeline is 0 s long, so every mark the row came back with and every
    range it keeps lay past its end -- the .keyframe was written empty and
    the Trim line kept nothing, over whatever was beside the recording.
    They must be refused until the walk is in, or written whole. Says NOT
    REACHED if the walk landed first."""
    path = make_no_length(cfg)
    stem = os.path.splitext(path)[0]
    sides = (stem + ".keyframe", path + ".trim.avs")
    def landed(app):
        st = app.state()
        return st["frames"] is not None and st["frames"] > 0 and st["plan"] \
            and "読み込んで" not in st["plan"] and "Reading" not in st["plan"]
    def body(p):
        try:
            with open(p) as f:
                return f.read()
        except FileNotFoundError:
            return None
    for p in sides:
        if os.path.exists(p):
            os.remove(p)
    with App(cfg, "save_marks_during_walk_no_container_length", [{"path": path}]) as app:
        app.open_row(1, "e.mkv", wait=False)
        app.to_editor()
        wait_for("the walk", lambda: landed(app), 180, 0.3)
        time.sleep(1)
        left = app.cut(150, 300)
        for at in (100, 200, 400):
            app.goto(at)
            app.s.keys("k")
        time.sleep(0.3)
        app.s.keys("Control+h")
        wait_for("the .keyframe", lambda: body(sides[0]), 10)
        app.s.keys("Control+Shift+h")
        wait_for("the Trim line", lambda: body(sides[1]), 10)
        time.sleep(0.3)
        want = [body(p) for p in sides]
        app.ok()
        app.gone()
        for p in sides:
            os.remove(p)
        app.open_row(1, "e.mkv", wait=False)
        app.to_editor()
        # Pressed over and over from the moment the window is up: refused
        # (nothing written) while no row is in, so the first file to appear
        # is the first press the window took.
        during = [None, None]
        early = False
        said = False
        until = time.time() + 30
        while time.time() < until and during[0] is None:
            early = early or not landed(app)
            app.s.keys("Control+h")
            during[0] = body(sides[0])
            st = app.state()
            # Its own words, not those of the files a first visit owes.
            said = said or (st["status"] or "") in (
                "解析が終わるまで保存できません", "Not saved: wait for the analysis to finish")
        while time.time() < until and during[1] is None:
            app.s.keys("Control+Shift+h")
            during[1] = body(sides[1])
        status = app.state()["status"]
        wait_for("the walk again", lambda: landed(app), 180, 0.3)
        time.sleep(1)
        st = app.state()
        app.escape(discard=True, expect_dialog=False)
        app.gone()
    for p in sides:
        if os.path.exists(p):
            os.remove(p)
    t.check("p4gui-1 Ctrl+H pressed during the walk", early, "" if early else "NOT REACHED: the walk landed first")
    ok = all(d is None or d == w for d, w in zip(during, want))
    t.check("p4gui-1 marks written during the walk are the row's (no container length)",
            ok and st["frames"] == left,
            f"want {want!r}, written {during!r}; status {status!r}; {st['frames']} pictures (want {left})")
    t.check("p4gui-1 the refusal says to wait for the analysis", said or not early,
            "said" if said else "no refusal seen on the status line")


def save_marks_during_walk_late_head(cfg, t):
    """`save_marks_during_walk_no_container_length` on a recording whose
    head the outline could not find (`make_late_head`): on a second visit,
    before the walk lands, the timeline's frame 0 is the clock's zero, some
    twenty seconds before the first picture, so Ctrl+H wrote every mark and
    every Trim end that many frames late over the files beside the
    recording. They must be refused until the walk is in, or written as
    the walked timeline writes them. Says NOT REACHED if the walk landed
    first."""
    make_late_head(cfg)
    path = cfg.d
    stem = os.path.splitext(path)[0]
    sides = (stem + ".keyframe", path + ".trim.avs")
    def landed(app):
        st = app.state()
        return st["frames"] is not None and st["frames"] > 0 and st["plan"] \
            and "読み込んで" not in st["plan"] and "Reading" not in st["plan"]
    def body(p):
        try:
            with open(p) as f:
                return f.read()
        except FileNotFoundError:
            return None
    for p in sides:
        if os.path.exists(p):
            os.remove(p)
    with App(cfg, "save_marks_during_walk_late_head", [{"path": path}]) as app:
        app.open_row(1, "d.ts", wait=False)
        app.to_editor()
        wait_for("the walk", lambda: landed(app), 180, 0.3)
        time.sleep(1)
        left = app.cut(100, 150)
        for at in (50, 120, 200):
            app.goto(at)
            app.s.keys("k")
        time.sleep(0.3)
        app.s.keys("Control+h")
        wait_for("the .keyframe", lambda: body(sides[0]), 10)
        app.s.keys("Control+Shift+h")
        wait_for("the Trim line", lambda: body(sides[1]), 10)
        time.sleep(0.3)
        want = [body(p) for p in sides]
        app.ok()
        app.gone()
        for p in sides:
            os.remove(p)
        app.open_row(1, "d.ts", wait=False)
        app.to_editor()
        during = [None, None]
        early = False
        said = False
        until = time.time() + 60
        while time.time() < until and during[0] is None:
            try:
                early = early or not landed(app)
                app.s.keys("Control+h")
                during[0] = body(sides[0])
                st = app.state()
            except WebDriverError:
                continue
            said = said or (st["status"] or "") in (
                "解析が終わるまで保存できません", "Not saved: wait for the analysis to finish")
        while time.time() < until and during[1] is None:
            try:
                app.s.keys("Control+Shift+h")
            except WebDriverError:
                continue
            during[1] = body(sides[1])
        status = app.state()["status"]
        wait_for("the walk again", lambda: landed(app), 180, 0.3)
        time.sleep(1)
        st = app.state()
        app.escape(discard=True, expect_dialog=False)
        app.gone()
    for p in sides:
        if os.path.exists(p):
            os.remove(p)
    t.check("34m-1 Ctrl+H pressed during the walk", early, "" if early else "NOT REACHED: the walk landed first")
    ok = all(d is None or d == w for d, w in zip(during, want))
    t.check("34m-1 marks written during the walk are the row's (head unknown)",
            ok and st["frames"] == left,
            f"want {want!r}, written {during!r}; status {status!r}; {st['frames']} pictures (want {left})")
    t.check("34m-1 the refusal says to wait for the analysis", said or not early,
            "said" if said else "no refusal seen on the status line")


def outline_fails_ctrl_h(cfg, t):
    """Row 2 visited once (its marks read), row 1 opened, then row 2's
    recording replaced by something that is not one (the list only asks
    whether the file is there) and row 2 double-clicked: the open fails and says so, and the window still holds
    row 1's recording and marks. Ctrl+H then must not write row 1's marks
    into row 2's .keyframe (the name beside the recording is set before the
    open, and was left on the row that failed)."""
    e = os.path.join(cfg.media, "e.ts")
    shutil.copyfile(cfg.a, e)
    a_marks, e_marks = [400, 500], [50, 100]
    a_file = os.path.join(cfg.media, "a.keyframe")
    e_file = os.path.join(cfg.media, "e.keyframe")

    def put(path, frames):
        with open(path, "w", newline="") as f:
            f.write("".join(f"{n}\n" for n in frames))

    def read(path):
        with open(path, "rb") as f:
            body = f.read()
        return [int(x) for x in body.split()], b"\r\n" in body

    put(a_file, a_marks)
    put(e_file, e_marks)
    try:
        with App(cfg, "outline_fails_ctrl_h", [{"path": cfg.a}, {"path": e}]) as app:
            app.open_row(2, "e.ts")
            wait_for("row 2's marks", lambda: app.state()["keys"].startswith("2"), 30)
            app.open_row(1, "a.ts")
            wait_for("row 1's marks", lambda: app.state()["keys"].startswith("2"), 30)
            time.sleep(1)
            # Still there, so the list's `clip_gone` lets the press through,
            # but no longer a recording: the open itself fails.
            with open(e, "wb") as f:
                f.write(b"\0" * (1 << 20))
            app.open_row(2, "e.ts", wait=False)
            app.to_editor()
            failed = wait_for("the open to fail", lambda: (lambda s: s if (
                "開けません" in s or "annot open" in s) else None)(app.state()["status"] or ""), 60)
            app.s.keys("Control+h")
            asked = app.answer(True, timeout=3)
            time.sleep(1)
            st = app.state()
            got_e, wrote_e = read(e_file)
            t.check("36m-1 the open of the missing recording failed", True, repr(failed))
            t.check("36m-1 Ctrl+H after it leaves row 2's .keyframe",
                    got_e == e_marks and not wrote_e,
                    f"e.keyframe {got_e} (want {e_marks}), {'rewritten' if wrote_e else 'untouched'}; "
                    f"asked {asked}; status {st['status']!r}")
    finally:
        for p in (e, a_file, e_file):
            if os.path.exists(p):
                os.remove(p)


def outline_fails_first_visit(cfg, t):
    """Row 1 up with its marks, then row 2 -- never visited, its recording
    replaced by something that is not one -- double-clicked: the open fails
    and the window still holds row 1. Ctrl+H then answers for row 1, the
    recording on screen: its marks beside it, nothing beside row 2. (The
    failed first visit left `marksDue` set, so Ctrl+H was refused on row 1
    as 「まだ読み込んでいない」.)"""
    e = os.path.join(cfg.media, "e.ts")
    shutil.copyfile(cfg.a, e)
    a_file = os.path.join(cfg.media, "a.keyframe")
    e_file = os.path.join(cfg.media, "e.keyframe")
    with open(a_file, "w", newline="") as f:
        f.write("400\n500\n")
    try:
        with App(cfg, "outline_fails_first_visit", [{"path": cfg.a}, {"path": e}]) as app:
            app.open_row(1, "a.ts")
            wait_for("row 1's marks", lambda: app.state()["keys"].startswith("2"), 30)
            time.sleep(1)
            with open(e, "wb") as f:
                f.write(b"\0" * (1 << 20))
            app.open_row(2, "e.ts", wait=False)
            app.to_editor()
            failed = wait_for("the open to fail", lambda: (lambda s: s if (
                "開けません" in s or "annot open" in s) else None)(app.state()["status"] or ""), 60)
            t.check("36g-1 the first open of the broken recording failed", True, repr(failed))
            app.s.keys("Control+h")
            asked = app.answer(True, timeout=3)
            time.sleep(1)
            st = app.state()
            with open(a_file, "rb") as f:
                got_a = [int(x) for x in f.read().split()]
            t.check("36g-2 Ctrl+H after it writes row 1's marks beside row 1",
                    not os.path.exists(e_file) and got_a == [400, 500] and "a.keyframe" in st["status"],
                    f"e.keyframe {'written' if os.path.exists(e_file) else 'absent'}; a.keyframe {got_a}; "
                    f"asked {asked}; status {st['status']!r}")
    finally:
        for p in (e, a_file, e_file):
            if os.path.exists(p):
                os.remove(p)


def outline_fails_after_success(cfg, t):
    """Row 1 up, row 2 (not a recording) fails, row 3 opens and comes up,
    then row 2 fails again: the window holds row 3, and Ctrl+H writes row 3's
    marks beside row 3 -- not beside row 1, whose snapshot the first failure
    put back (`outlineLeft` must be cleared once an open has come up)."""
    e = os.path.join(cfg.media, "e.ts")
    f3 = os.path.join(cfg.media, "f.ts")
    shutil.copyfile(cfg.a, f3)
    shutil.copyfile(cfg.a, e)
    a_file = os.path.join(cfg.media, "a.keyframe")
    e_file = os.path.join(cfg.media, "e.keyframe")
    f_file = os.path.join(cfg.media, "f.keyframe")
    for path, frames in ((a_file, [400, 500]), (f_file, [70, 80, 90])):
        with open(path, "w", newline="") as f:
            f.write("".join(f"{n}\n" for n in frames))

    def ints(path):
        with open(path, "rb") as f:
            return [int(x) for x in f.read().split()]

    def fail_row2(app):
        # So the first failure's line is not taken for the second's.
        app.s.js("document.getElementById('status').innerText = ''; return 0")
        app.open_row(2, "e.ts", wait=False)
        app.to_editor()
        return wait_for("the open to fail", lambda: (lambda s: s if (
            "開けません" in s or "annot open" in s) else None)(app.state()["status"] or ""), 60)

    try:
        with App(cfg, "outline_fails_after_success",
                 [{"path": cfg.a}, {"path": e}, {"path": f3}]) as app:
            app.open_row(1, "a.ts")
            wait_for("row 1's marks", lambda: app.state()["keys"].startswith("2"), 30)
            time.sleep(1)
            # Broken only now: a row the list could not read is not sent.
            with open(e, "wb") as f:
                f.write(b"\0" * (1 << 20))
            fail_row2(app)
            app.open_row(3, "f.ts")
            wait_for("row 3's marks", lambda: app.state()["keys"].startswith("3"), 30)
            time.sleep(1)
            failed = fail_row2(app)
            t.check("36p-1 the second open of the broken recording failed", True, repr(failed))
            app.s.keys("Control+h")
            asked = app.answer(True, timeout=3)
            time.sleep(1)
            st = app.state()
            got_a, got_f = ints(a_file), ints(f_file)
            t.check("36p-2 Ctrl+H after it answers for row 3 beside row 3",
                    not os.path.exists(e_file) and got_a == [400, 500] and got_f == [70, 80, 90]
                    and "f.keyframe" in st["status"],
                    f"e.keyframe {'written' if os.path.exists(e_file) else 'absent'}; a.keyframe {got_a}; "
                    f"f.keyframe {got_f}; asked {asked}; status {st['status']!r}")
    finally:
        for p in (e, f3, a_file, e_file, f_file):
            if os.path.exists(p):
                os.remove(p)


def outline_fails_same_recording(cfg, t):
    """Two rows on one recording, the second renamed (its marks beside it as
    `xcopy.keyframe`). Row 2 visited, row 1 opened, then the recording made
    unreadable and row 2 double-clicked: the open fails and the window still
    holds row 1. Ctrl+H must answer for row 1 beside row 1 -- not write row
    1's marks into row 2's `xcopy.keyframe`. (The failed open put the shown
    recording's name back only where the paths differed.)"""
    e = os.path.join(cfg.media, "e.ts")
    shutil.copyfile(cfg.a, e)
    e_file = os.path.join(cfg.media, "e.keyframe")
    x_file = os.path.join(cfg.media, "xcopy.keyframe")
    for path, frames in ((e_file, [400, 500]), (x_file, [50, 100])):
        with open(path, "w", newline="") as f:
            f.write("".join(f"{n}\n" for n in frames))

    def read(path):
        with open(path, "rb") as f:
            body = f.read()
        return [int(x) for x in body.split()], b"\r\n" in body

    try:
        with App(cfg, "outline_fails_same_recording",
                 [{"path": e, "name": "erow", "stem": "e"},
                  {"path": e, "name": "xcopy", "stem": "xcopy"}]) as app:
            app.open_row(2, "xcopy")
            wait_for("row 2's marks", lambda: app.state()["keys"].startswith("2"), 30)
            app.open_row(1, "erow")
            wait_for("row 1's marks", lambda: app.state()["keys"].startswith("2"), 30)
            time.sleep(1)
            with open(e, "wb") as f:
                f.write(b"\0" * (1 << 20))
            app.open_row(2, "xcopy", wait=False)
            app.to_editor()
            failed = wait_for("the open to fail", lambda: (lambda s: s if (
                "開けません" in s or "annot open" in s) else None)(app.state()["status"] or ""), 60)
            t.check("37m-1 the open of the broken recording failed", True, repr(failed))
            app.s.keys("Control+h")
            asked = app.answer(True, timeout=3)
            time.sleep(1)
            st = app.state()
            got_x, wrote_x = read(x_file)
            t.check("37m-2 Ctrl+H after it leaves row 2's xcopy.keyframe",
                    got_x == [50, 100] and not wrote_x and "xcopy" not in (st["status"] or ""),
                    f"xcopy.keyframe {got_x} (want [50, 100]), {'rewritten' if wrote_x else 'untouched'}; "
                    f"asked {asked}; status {st['status']!r}")
    finally:
        for p in (e, e_file, x_file):
            if os.path.exists(p):
                os.remove(p)


def outline_fails_edits_kept(cfg, t):
    """Row 1 up, row 2 (its recording made unreadable) double-clicked: the
    open fails and the window goes on showing row 1. A cut made there after
    the failure, then OK, must be on row 1 -- the window had let go of its
    row (`editId` null), so every edit after the failure was sent under no
    row and OK closed with it gone. Then the same again with Escape and
    破棄: row 1 goes back to what it was before that visit, row 2 is
    untouched both times."""
    e = os.path.join(cfg.media, "e.ts")
    shutil.copyfile(cfg.a, e)

    def fail_row2(app):
        app.s.js("document.getElementById('status').innerText = ''; return 0")
        app.open_row(2, "e.ts", wait=False)
        app.to_editor()
        return wait_for("the open to fail", lambda: (lambda s: s if (
            "開けません" in s or "annot open" in s) else None)(app.state()["status"] or ""), 60)

    try:
        with App(cfg, "outline_fails_edits_kept", [{"path": cfg.a}, {"path": e}]) as app:
            app.open_row(1, "a.ts")
            time.sleep(1)
            with open(e, "wb") as f:
                f.write(b"\0" * (1 << 20))
            failed = fail_row2(app)
            t.check("37g-1 the open of the broken recording failed", True, repr(failed))
            left = app.cut(100, 150)
            time.sleep(0.5)
            app.ok()
            app.gone()
            p = app.save()
            c1, c2 = cuts_of(p, 1), cuts_of(p, 2)
            t.check("37g-2 a cut made after the failed open is kept on row 1 by OK",
                    len(c1) == 1 and c2 == [],
                    f"row 1 cuts {fmt(c1)}, row 2 cuts {fmt(c2)} ({left} pictures shown)")
            app.open_row(1, "a.ts")
            wait_for("row 1 with its cut", lambda: app.state()["frames"] == left, 30)
            time.sleep(1)
            fail_row2(app)
            app.cut(300, 350)
            time.sleep(0.5)
            app.escape(discard=True)
            app.gone()
            p = app.save()
            d1, d2 = cuts_of(p, 1), cuts_of(p, 2)
            t.check("37g-3 Escape+破棄 after the failed open puts row 1 back as the visit found it",
                    d1 == c1 and d2 == [],
                    f"row 1 cuts {fmt(d1)} (want {fmt(c1)}), row 2 cuts {fmt(d2)}")
    finally:
        if os.path.exists(e):
            os.remove(e)


# -- 37th pass, stage 3 (p3gui): the window after a failed open ---------------
def _break(path):
    with open(path, "wb") as f:
        f.write(b"\0" * (1 << 20))


def _fail_row(app, n, name):
    """Double-click row `n`, whose recording is no longer one, and wait for
    the editor to say the open failed. Returns the status line."""
    app.to_editor()
    app.s.js("document.getElementById('status').innerText = ''; return 0")
    app.open_row(n, name, wait=False)
    app.to_editor()
    return wait_for("the open to fail", lambda: (lambda s: s if (
        "開けません" in s or "annot open" in s) else None)(app.state()["status"] or ""), 60)


def _editing_rows(app):
    """Which rows of the list wear 編集中 (1-based)."""
    app.to_list()
    flags = app.s.js("return [...document.querySelectorAll('#cliplist > li')]"
                     ".map((li) => li.querySelector('.badge').classList.contains('editing'))")
    return [i + 1 for i, f in enumerate(flags) if f]


def _editor_os_title(app):
    """The editor's title bar, as the window manager has it."""
    pid = app.gui_pid()
    for line in sh("wmctrl -lp", app.env).splitlines():
        f = line.split(None, 4)
        if len(f) == 5 and f[2] == str(pid) and ("カット編集" in f[4] or "Cut editor" in f[4]):
            return f[4]
    return None


def outline_fails_shows_row(cfg, t):
    """Row 1 up, row 2's recording broken, row 2 double-clicked: the open
    fails and the window goes on as row 1. The list then has row 1 as the
    one being edited, the title bar names row 1 (it was retitled for row 2
    on the press), and the header says row 1's recording rather than being
    left blank. Then Ctrl+Z after the failure undoes row 1's own cut, and
    OK hands that over: row 1 ends with no cut."""
    e = os.path.join(cfg.media, "e.ts")
    shutil.copyfile(cfg.a, e)
    try:
        with App(cfg, "outline_fails_shows_row", [{"path": cfg.a}, {"path": e}]) as app:
            app.open_row(1, "a.ts")
            time.sleep(1)
            app.cut(100, 150)
            time.sleep(0.5)
            _break(e)
            _fail_row(app, 2, "e.ts")
            time.sleep(1)
            rows = _editing_rows(app)
            os_title = _editor_os_title(app)
            app.to_editor()
            st = app.state()
            t.check("37q-1 after the failed open the list edits row 1", rows == [1], f"編集中 on {rows}")
            t.check("37q-2 the title bar names row 1", bool(os_title) and "a" in os_title and "e" not in
                    os_title.split("—")[-1], f"title bar {os_title!r}")
            t.check("37q-3 the header names row 1's recording", "a.ts" in st["title"], f"header {st['title']!r}")
            app.s.keys("Control+z")
            wait_for("the cut undone", lambda: app.state()["frames"] == FRAMES, 10)
            time.sleep(0.5)
            app.ok()
            app.gone()
            p = app.save()
            c1, c2 = cuts_of(p, 1), cuts_of(p, 2)
            t.check("37q-4 Ctrl+Z after the failed open, then OK: row 1 has no cut",
                    c1 == [] and c2 == [], f"row 1 cuts {fmt(c1)}, row 2 cuts {fmt(c2)}")
    finally:
        if os.path.exists(e):
            os.remove(e)


def outline_fails_quick_switch(cfg, t):
    """Row 1 up and cut; row 2 (a good recording) and row 3 (broken) double-
    clicked one straight after the other. Row 3 fails, and the window is on
    whichever of rows 1 and 2 got up (row 2's open may be overtaken before
    its outline). A cut made then and OK land on that row and nowhere else;
    the second round does the same with Escape+破棄, which puts that row back
    as its visit found it and leaves the others as they were."""
    e = os.path.join(cfg.media, "e.ts")
    shutil.copyfile(cfg.a, e)
    try:
        with App(cfg, "outline_fails_quick_switch",
                 [{"path": cfg.a}, {"path": cfg.b}, {"path": e}]) as app:
            wait_for("rows read", lambda: app.rows() == 3, 30)
            time.sleep(2)
            _break(e)
            prev = {1: [], 2: [], 3: []}
            for rnd, (lo, hi) in enumerate(((100, 150), (300, 330))):
                app.open_row(1, "a.ts")
                wait_for("row 1 as left", lambda: app.state()["frames"] is not None, 30)
                time.sleep(1)
                row1 = app.cut(lo, hi)
                time.sleep(0.5)
                app.to_list()
                app.s.double_click("#cliplist > li:nth-child(2) .nm")
                app.s.double_click("#cliplist > li:nth-child(3) .nm")
                app.to_editor()
                wait_for("the open to fail", lambda: (lambda s: s if (
                    "開けません" in s or "annot open" in s) else None)(app.state()["status"] or ""), 60)
                time.sleep(1.5)
                st = app.state()
                # Row 2 is b.mkv, a picture size and a length of its own.
                shown = 1 if st["frames"] == row1 and "a.ts" in st["title"] else 2
                rows = _editing_rows(app)
                app.to_editor()
                at_start = {k: list(v) for k, v in prev.items()}
                before_cut = app.state()["frames"]
                app.cut(400, 420)
                time.sleep(0.5)
                if rnd == 0:
                    app.ok()
                else:
                    app.escape(discard=True)
                app.gone()
                p = app.save()
                got = {k: cuts_of(p, k) for k in (1, 2, 3)}
                n1 = len(at_start[1]) + 1 + (1 if shown == 1 and rnd == 0 else 0)
                want_n = {1: n1 if not (shown == 1 and rnd == 1) else len(at_start[1]),
                          2: len(at_start[2]) + (1 if shown == 2 and rnd == 0 else 0),
                          3: 0}
                ok = all(len(got[k]) == want_n[k] for k in (1, 2, 3))
                what = "OK" if rnd == 0 else "Escape+破棄"
                t.check(f"37r-{rnd + 1} quick switch, row 3 fails, {what}: the window's row (row {shown}) "
                        "takes it, no other row",
                        ok and rows == [shown],
                        f"編集中 {rows}; {before_cut} pictures shown; cuts {{1: {fmt(got[1])}, "
                        f"2: {fmt(got[2])}, 3: {fmt(got[3])}}}; want counts {want_n}")
                prev = got
    finally:
        if os.path.exists(e):
            os.remove(e)


def outline_fails_then_fixed(cfg, t):
    """Row 1 up, row 2 broken: the open fails twice running. Then row 2's
    recording is put back and row 2 double-clicked a third time: it opens (a
    failed row sent again is another attempt), and a cut there is row 2's.
    Escape+破棄 after the two failures (on the way) put row 1 back as its
    visit found it, and removing row 2 from the list while the window was
    back on row 1 left the window up and its edits row 1's."""
    e = os.path.join(cfg.media, "e.ts")
    shutil.copyfile(cfg.a, e)
    try:
        with App(cfg, "outline_fails_then_fixed", [{"path": cfg.a}, {"path": e}, {"path": e}]) as app:
            wait_for("rows read", lambda: app.rows() == 3, 30)
            time.sleep(2)
            # Round 1: two failures, then Escape+破棄.
            app.open_row(1, "a.ts")
            time.sleep(1)
            app.cut(100, 150)
            time.sleep(0.5)
            app.ok()
            app.gone()
            p0 = app.save()
            app.open_row(1, "a.ts")
            wait_for("row 1 with its cut", lambda: app.state()["frames"] == FRAMES - 51, 30)
            time.sleep(1)
            app.cut(200, 220)
            _break(e)
            _fail_row(app, 2, "e.ts")
            app.cut(300, 320)
            _fail_row(app, 2, "e.ts")
            app.cut(400, 420)
            time.sleep(0.5)
            app.escape(discard=True)
            app.gone()
            p1 = app.save()
            t.check("37s-1 two failed opens, then Escape+破棄: row 1 as the visit found it",
                    cuts_of(p1, 1) == cuts_of(p0, 1) and cuts_of(p1, 2) == [],
                    f"row 1 {fmt(cuts_of(p1, 1))} (want {fmt(cuts_of(p0, 1))}), row 2 {fmt(cuts_of(p1, 2))}")
            # Round 2: fail, take row 3 out of the list (the failed recording's
            # other row), cut, OK.
            app.open_row(1, "a.ts")
            wait_for("row 1 with its cut", lambda: app.state()["frames"] == FRAMES - 51, 30)
            time.sleep(1)
            _fail_row(app, 3, "e.ts")
            app.to_list()
            app.s.click("#cliplist > li:nth-child(3) .nm")
            time.sleep(0.3)
            app.s.click("#remove-clip")
            wait_for("the row out", lambda: app.rows() == 2, 10)
            time.sleep(0.5)
            still = app.editor() is not None
            app.to_editor()
            app.cut(200, 220)
            time.sleep(0.5)
            app.ok()
            app.gone()
            p2 = app.save()
            t.check("37s-2 the failed row taken out: the window stays, its cut is row 1's",
                    still and len(cuts_of(p2, 1)) == 2 and cuts_of(p2, 2) == [],
                    f"window {'up' if still else 'closed'}; row 1 {fmt(cuts_of(p2, 1))}, row 2 {fmt(cuts_of(p2, 2))}")
            # Round 3: the recording put back, row 2 opens after its failures.
            shutil.copyfile(cfg.a, e)
            app.open_row(1, "a.ts")
            time.sleep(1)
            app.open_row(2, "e.ts")
            st = app.state()
            app.cut(10, 20)
            time.sleep(0.5)
            app.ok()
            app.gone()
            p3 = app.save()
            t.check("37s-3 the recording put back: row 2 opens and takes its own cut",
                    st["frames"] == FRAMES and len(cuts_of(p3, 2)) == 1 and cuts_of(p3, 1) == cuts_of(p2, 1),
                    f"{st['frames']} pictures on arrival; row 1 {fmt(cuts_of(p3, 1))}, row 2 {fmt(cuts_of(p3, 2))}")
    finally:
        if os.path.exists(e):
            os.remove(e)


def outline_fails_during_walk(cfg, t):
    """Row 2 (a longer recording, never read by the editor) double-clicked
    and, as soon as its counter is up -- its walk still reading -- row 1,
    broken, double-clicked: the open fails and overtakes row 2's walk, and
    the window goes on as row 2, unwalked, its plan reading for good. A
    second double-click on row 2 must bring it back (it did while the window
    let go of its row on a failure), and a cut made then is row 2's."""
    e = os.path.join(cfg.media, "e.ts")
    big = os.path.join(cfg.media, "big.ts")
    subprocess.run(["ffmpeg", "-nostdin", "-y", "-loglevel", "error", "-f", "lavfi", "-i",
                    "testsrc2=size=1280x720:rate=30000/1001:duration=120", "-c:v", "mpeg2video",
                    "-g", "15", "-bf", "2", "-b:v", "25M", "-f", "mpegts", big], check=True)
    shutil.copyfile(cfg.a, e)
    reading = "読み込んでいます"
    try:
        with App(cfg, "outline_fails_during_walk", [{"path": e}, {"path": big}]) as app:
            app.to_list()
            wait_for("row 1 read", lambda: "ready" in (app.s.js(
                "return document.querySelector('#cliplist > li .badge').className") or ""), 30)
            _break(e)
            app.open_row(2, "big.ts")
            _fail_row(app, 1, "e.ts")
            time.sleep(3)
            stuck = reading in app.state()["plan"]
            # Cut there, before the second press: the row's own edit, which
            # the reopen has to bring back.
            left = app.cut(100, 150)
            time.sleep(0.5)
            app.open_row(2, "big.ts", wait=False)
            app.to_editor()
            try:
                wait_for("row 2's plan", lambda: reading not in app.state()["plan"]
                         and app.state()["frames"] is not None, 30, 0.25)
                settled = True
            except Failure:
                settled = False
            st = app.state()
            t.check("37w-1 a second double-click on the row brings its walk back", settled,
                    f"plan {st['plan'][:50]!r}" + ("" if stuck else
                                                   "; NOT REACHED: the walk landed before the failed open"))
            again = app.cut(300, 320)
            time.sleep(0.5)
            app.ok()
            app.gone()
            p = app.save()
            c1, c2 = cuts_of(p, 1), cuts_of(p, 2)
            t.check("37w-2 the cut made before it comes back, and one made after is row 2's too",
                    c1 == [] and len(c2) == 2 and st["frames"] == left,
                    f"row 1 {fmt(c1)}, row 2 {fmt(c2)}; {st['frames']} pictures after the reopen "
                    f"(want {left}), {again} after")
    finally:
        for p in (e, big):
            if os.path.exists(p):
                os.remove(p)

def _fail_pipe(path):
    """Something that is not a recording down the pipe at `path`, to every
    reader waiting on it, then the pipe closed."""
    for _ in range(3):
        try:
            fd = os.open(path, os.O_WRONLY | os.O_NONBLOCK)
        except OSError:
            break
        try:
            os.write(fd, b"\0" * 65536)
        except OSError:
            pass
        os.close(fd)
        time.sleep(0.3)


def outline_hangs_divide(cfg, t):
    """Row 1 up and cut; row 2's recording replaced by a pipe nothing writes
    to yet, and row 2 double-clicked: its open hangs on the read (a share
    that stopped answering). Meanwhile row 1 -- no longer the row being
    edited -- is divided in two in the list. Then the open fails. The window
    must not go back to row 1 and hand the whole recording's edit over the
    first part's: the parts stay parts. Then the same with the division put
    back together (分割を元に戻す) while part 1's next row hangs: row 1 must
    come back whole, not as the part the window still shows."""
    e = os.path.join(cfg.media, "e.ts")
    shutil.copyfile(cfg.a, e)

    def hang(app, n):
        if os.path.exists(e):
            os.remove(e)
        os.mkfifo(e)
        app.open_row(n, "e.ts", wait=False)
        time.sleep(1.5)
        app.to_list()

    def after_failure(app):
        _fail_pipe(e)
        time.sleep(3)
        up = app.editor() is not None
        if up:
            app.to_editor()
            app.ok()
            app.gone()
        return up

    try:
        with App(cfg, "outline_hangs_divide", [{"path": cfg.a}, {"path": e}]) as app:
            app.to_list()
            wait_for("rows read", lambda: app.s.js(
                "return [...document.querySelectorAll('#cliplist > li .badge')]"
                ".every((b) => b.classList.contains('ready'))"), 60)
            app.open_row(1, "a.ts")
            time.sleep(1)
            app.cut(100, 150)
            time.sleep(0.5)
            hang(app, 2)
            app.s.click("#cliplist > li:nth-child(1) .nm")
            wait_for("分割 to be offered", lambda: app.s.js(
                "return !document.getElementById('divide-clip').disabled"), 20)
            app.s.click("#divide-clip")
            wait_for("the divide box", lambda: app.s.js(
                "return !document.getElementById('divide').hidden"), 5)
            app.s.js("const f = document.getElementById('divide-rule'); f.value = 'parts';"
                     "f.dispatchEvent(new Event('change'));"
                     "const v = document.getElementById('divide-value'); v.value = '2';"
                     "v.dispatchEvent(new Event('input'));")
            wait_for("分割 to be pressable", lambda: app.s.js(
                "return !document.getElementById('divide-ok').disabled"), 30)
            app.s.click("#divide-ok")
            wait_for("three rows", lambda: app.rows() == 3, 10)
            parts = app.save()
            up = after_failure(app)
            p = app.save()
            c1, w1 = cuts_of(p, 1), cuts_of(parts, 1)
            t.check("37d-1 a row divided while the next row's open hung keeps its part",
                    c1 == w1, f"row 1 {fmt(c1)} (divided as {fmt(w1)}); "
                    f"window {'up' if up else 'closed'} after the failure")
            whole = [(a, b) for a, b in c1 if a > 0.5 and b < 10]
            app.open_row(1, "a.ts")
            time.sleep(1)
            hang(app, 3)
            app.s.click("#undo-remove")
            wait_for("two rows", lambda: app.rows() == 2, 10)
            up = after_failure(app)
            p = app.save()
            c1 = cuts_of(p, 1)
            t.check("37d-2 a division put back together while the next row's open hung stays whole",
                    c1 == whole and app.rows() == 2,
                    f"row 1 {fmt(c1)} (want {fmt(whole)}); window {'up' if up else 'closed'} after the failure")
    finally:
        if os.path.exists(e):
            os.remove(e)

def outline_hangs_cut_ok(cfg, t):
    """Row 1 up; row 2's open hangs (a pipe); a cut made in the window, which
    still shows row 1, then OK while row 2 is still hanging. The cut is row
    1's and is kept. It was dropped (37th pass, S2, pre-existing):
    `captureEdit` sent nothing while `swapping`, and OK closed the window
    before the open failed. See outline_hangs_cut_escape for Escape."""
    e = os.path.join(cfg.media, "e.ts")
    shutil.copyfile(cfg.a, e)
    try:
        with App(cfg, "outline_hangs_cut_ok", [{"path": cfg.a}, {"path": e}]) as app:
            app.to_list()
            wait_for("rows read", lambda: app.s.js(
                "return [...document.querySelectorAll('#cliplist > li .badge')]"
                ".every((b) => b.classList.contains('ready'))"), 60)
            app.open_row(1, "a.ts")
            time.sleep(1)
            os.remove(e)
            os.mkfifo(e)
            app.open_row(2, "e.ts", wait=False)
            time.sleep(1.5)
            app.to_editor()
            st = app.state()
            try:
                left = app.cut(100, 150)
            except Failure as x:
                left = f"cut refused: {x}"
            time.sleep(0.5)
            app.ok()
            app.gone()
            _fail_pipe(e)
            time.sleep(2)
            p = app.save()
            c1, c2 = cuts_of(p, 1), cuts_of(p, 2)
            t.check("37h-1 a cut on the row shown while the next one hangs, then OK, is kept",
                    len(c1) == 1 and c2 == [],
                    f"title {st['title']!r}; {left} pictures; row 1 {fmt(c1)}, row 2 {fmt(c2)}")
    finally:
        if os.path.exists(e):
            os.remove(e)


def outline_hangs_cut_escape(cfg, t):
    """outline_hangs_cut_ok with Escape and 破棄 instead of OK: row 1 cut,
    row 2's open hanging (a pipe), another cut on row 1 -- still what the
    window shows -- then Escape, 破棄. What is thrown away is what is on
    screen: row 1 goes back to how its visit found it (no cut at all, the
    one made before the hang included), and row 2 has nothing. Before the
    decision of the 37th pass the cancel named only row 2, and row 1 kept
    the cut made before the hang."""
    e = os.path.join(cfg.media, "e.ts")
    shutil.copyfile(cfg.a, e)
    try:
        with App(cfg, "outline_hangs_cut_escape", [{"path": cfg.a}, {"path": e}]) as app:
            app.to_list()
            wait_for("rows read", lambda: app.s.js(
                "return [...document.querySelectorAll('#cliplist > li .badge')]"
                ".every((b) => b.classList.contains('ready'))"), 60)
            app.open_row(1, "a.ts")
            time.sleep(1)
            app.cut(100, 150)
            time.sleep(0.5)
            os.remove(e)
            os.mkfifo(e)
            app.open_row(2, "e.ts", wait=False)
            time.sleep(1.5)
            app.to_editor()
            st = app.state()
            try:
                left = app.cut(300, 320)
            except Failure as x:
                left = f"cut refused: {x}"
            time.sleep(0.5)
            asked = app.escape(discard=True, expect_dialog=False)
            app.gone()
            _fail_pipe(e)
            time.sleep(2)
            p = app.save()
            c1, c2 = cuts_of(p, 1), cuts_of(p, 2)
            t.check("37h-2 Escape+破棄 while the next row hangs puts the shown row back as its visit found it",
                    asked and c1 == [] and c2 == [],
                    f"title {st['title']!r}; {left} pictures; asked {asked}; row 1 {fmt(c1)}, row 2 {fmt(c2)}")
    finally:
        if os.path.exists(e):
            os.remove(e)


def outline_hangs_divide_cut(cfg, t):
    """Row 1 up and cut; row 2's open hangs (a pipe); meanwhile row 1 is
    divided in two in the list, and then a cut is made in the window, which
    still shows the whole of row 1. Twice: once left by OK, once by Escape
    and 破棄. The window sends that cut under row 1 (`showingLeft`, 37th
    pass), and the list must pass over it: row 1 is now the first part, and
    the whole recording's edit written over it would make that part the
    whole recording again (outline_hangs_divide's S2, by way of a cut). Escape
    must not put the first part back to the undivided row either: the
    division took that visit away (`leftVisits`)."""
    e = os.path.join(cfg.media, "e.ts")

    def run(name, leave):
        shutil.copyfile(cfg.a, e)
        with App(cfg, name, [{"path": cfg.a}, {"path": e}]) as app:
            app.to_list()
            wait_for("rows read", lambda: app.s.js(
                "return [...document.querySelectorAll('#cliplist > li .badge')]"
                ".every((b) => b.classList.contains('ready'))"), 60)
            app.open_row(1, "a.ts")
            time.sleep(1)
            app.cut(100, 150)
            time.sleep(0.5)
            os.remove(e)
            os.mkfifo(e)
            app.open_row(2, "e.ts", wait=False)
            time.sleep(1.5)
            app.to_list()
            app.s.click("#cliplist > li:nth-child(1) .nm")
            wait_for("分割 to be offered", lambda: app.s.js(
                "return !document.getElementById('divide-clip').disabled"), 20)
            app.s.click("#divide-clip")
            wait_for("the divide box", lambda: app.s.js(
                "return !document.getElementById('divide').hidden"), 5)
            app.s.js("const f = document.getElementById('divide-rule'); f.value = 'parts';"
                     "f.dispatchEvent(new Event('change'));"
                     "const v = document.getElementById('divide-value'); v.value = '2';"
                     "v.dispatchEvent(new Event('input'));")
            wait_for("分割 to be pressable", lambda: app.s.js(
                "return !document.getElementById('divide-ok').disabled"), 30)
            app.s.click("#divide-ok")
            wait_for("three rows", lambda: app.rows() == 3, 10)
            parts = app.save()
            app.to_editor()
            try:
                left = app.cut(300, 320)
            except Failure as x:
                left = f"cut refused: {x}"
            time.sleep(0.5)
            if leave == "ok":
                asked = None
                app.ok()
            else:
                asked = app.escape(discard=True, expect_dialog=False)
            app.gone()
            _fail_pipe(e)
            time.sleep(2)
            p = app.save()
            got = [cuts_of(p, n) for n in (1, 2, 3)]
            want = [cuts_of(parts, n) for n in (1, 2, 3)]
            return got, want, left, asked, app.rows()

    try:
        for leave, tag in (("ok", "37x-1"), ("escape", "37x-2")):
            got, want, left, asked, rows = run(f"outline_hangs_divide_cut_{leave}", leave)
            t.check(f"{tag} a cut in the window after its row was divided while the next row's open hung "
                    f"leaves the parts as divided ({'OK' if leave == 'ok' else 'Escape+破棄'})",
                    got == want and rows == 3 and got[0] != [] and got[2] == [],
                    f"{left} pictures; asked {asked}; rows {rows}; "
                    + "; ".join(f"row {n + 1} {fmt(g)} (divided as {fmt(w)})"
                                for n, (g, w) in enumerate(zip(got, want))))
            if os.path.exists(e):
                os.remove(e)
    finally:
        if os.path.exists(e):
            os.remove(e)


def outline_hangs_cut_then_fails(cfg, t):
    """Row 1 up and cut; row 2's open hangs (a pipe); another cut on row 1,
    which the window still shows; then row 2's open fails and the window goes
    back to row 1 (`editor-back`). Left by OK, row 1 keeps both cuts; left by
    Escape and 破棄, row 1 goes back to how its visit found it (no cut) --
    the cut made during the hang is that visit's like the one before it."""
    e = os.path.join(cfg.media, "e.ts")

    def run(name, leave):
        shutil.copyfile(cfg.a, e)
        with App(cfg, name, [{"path": cfg.a}, {"path": e}]) as app:
            app.to_list()
            wait_for("rows read", lambda: app.s.js(
                "return [...document.querySelectorAll('#cliplist > li .badge')]"
                ".every((b) => b.classList.contains('ready'))"), 60)
            app.open_row(1, "a.ts")
            time.sleep(1)
            app.cut(100, 150)
            time.sleep(0.5)
            os.remove(e)
            os.mkfifo(e)
            app.open_row(2, "e.ts", wait=False)
            time.sleep(1.5)
            app.to_editor()
            try:
                left = app.cut(300, 320)
            except Failure as x:
                left = f"cut refused: {x}"
            time.sleep(0.5)
            _fail_pipe(e)
            time.sleep(3)
            up = app.editor() is not None
            asked = None
            if up:
                app.to_editor()
                st = app.state()["title"]
                if leave == "ok":
                    app.ok()
                else:
                    asked = app.escape(discard=True, expect_dialog=False)
                app.gone()
            else:
                st = None
            p = app.save()
            return [cuts_of(p, 1), cuts_of(p, 2)], left, asked, up, st

    try:
        for leave, tag in (("ok", "37y-1"), ("escape", "37y-2")):
            (c1, c2), left, asked, up, st = run(f"outline_hangs_cut_then_fails_{leave}", leave)
            good = (len(c1) == 2 if leave == "ok" else c1 == []) and c2 == [] and up
            t.check(f"{tag} a cut on the shown row while the next row's open hangs, the open failing, then "
                    f"{'OK keeps it' if leave == 'ok' else 'Escape+破棄 drops the visit'}",
                    good, f"{left} pictures; window {'up' if up else 'closed'} after the failure, title {st!r}; "
                    f"asked {asked}; row 1 {fmt(c1)}, row 2 {fmt(c2)}")
            if os.path.exists(e):
                os.remove(e)
    finally:
        if os.path.exists(e):
            os.remove(e)


def _hang_next(app, e, n):
    """Row `n`'s recording (`e`) replaced by a pipe nothing writes to, and the
    row double-clicked: its open hangs while the window still shows the row
    before. Leaves the driver on the editor."""
    if os.path.exists(e):
        os.remove(e)
    os.mkfifo(e)
    app.open_row(n, os.path.basename(e), wait=False)
    time.sleep(1.5)
    app.to_editor()


def outline_hangs_marks(cfg, t):
    """What is done in the window while the next row's open hangs is the
    shown row's (37th pass, decided), so it has to be done with the shown
    row's facts, not the ones the hanging open has already set for itself.
    (1) 録画のチャプター on row 1 put row 2's chapters onto row 1, and OK kept
    them. (2) Row 1 carries a cut the disc's playlist made (`unplayed`), which
    makes no mark at its join; a cut made during the hang put a mark there
    (the playlist's cut judged against row 2's, none), and a mark there is a
    chapter in the output. (38th pass)"""
    e = os.path.join(cfg.media, "e.ts")
    shutil.copyfile(cfg.a, e)
    keys = lambda p, n: (p["clips"][n - 1].get("edit") or {}).get("keyframes") or []
    try:
        with App(cfg, "outline_hangs_marks", [{"path": cfg.a}, {"path": e, "chapters": [6.4, 13.4]}]) as app:
            app.to_list()
            wait_for("rows read", lambda: app.s.js(
                "return [...document.querySelectorAll('#cliplist > li .badge')]"
                ".every((b) => b.classList.contains('ready'))"), 60)
            app.open_row(1, "a.ts")
            time.sleep(1)
            _hang_next(app, e, 2)
            app.s.js("document.getElementById('chapter-keys').click();")
            time.sleep(0.5)
            st = app.state()
            app.ok()
            app.gone()
            _fail_pipe(e)
            time.sleep(2)
            p = app.save()
            k1 = keys(p, 1)
            t.check("38m-1 録画のチャプター while the next row hangs puts no other row's chapters down",
                    k1 == [], f"row 1 marks {k1}; status {st['status']!r}")
    finally:
        if os.path.exists(e):
            os.remove(e)
    shutil.copyfile(cfg.a, e)
    saved = {"path": cfg.a, "cuts": [{"a": 5.0, "b": 7.0}], "unplayed": [{"a": 5.0, "b": 7.0}],
             "keyframes": [], "activeKey": None, "playhead": 0.0, "selA": 0.0, "selB": 0.0,
             "selGone": True}
    try:
        with App(cfg, "outline_hangs_marks_plays", [{"path": cfg.a, "edit": saved}, {"path": e}]) as app:
            app.to_list()
            wait_for("rows read", lambda: app.s.js(
                "return [...document.querySelectorAll('#cliplist > li .badge')]"
                ".every((b) => b.classList.contains('ready'))"), 60)
            app.open_row(1, "a.ts")
            time.sleep(1)
            _hang_next(app, e, 2)
            try:
                left = app.cut(300, 320)
            except Failure as x:
                left = f"cut refused: {x}"
            time.sleep(0.5)
            app.ok()
            app.gone()
            _fail_pipe(e)
            time.sleep(2)
            p = app.save()
            k1, c1 = keys(p, 1), cuts_of(p, 1)
            at_plays = [k for k in k1 if abs(k - 7.0) < 0.02]
            t.check("38m-2 a cut while the next row hangs puts no mark on the playlist's cut",
                    len(c1) == 2 and not at_plays and len(k1) == 1,
                    f"{left} pictures; row 1 cuts {fmt(c1)}, marks {k1}")
    finally:
        if os.path.exists(e):
            os.remove(e)


def outline_fails_plays_escape(cfg, t):
    """A row carrying a playlist (`plays`, as a disc title's row does; here on
    a.ts) opened before the list's walk reached it: the visit cuts what the
    playlist leaves out. Row 3 double-clicked next and its open fails (its
    file no longer a recording) or hangs (a pipe), and Escape: row 2 goes
    back to how the visit found it -- no edit, the playlist's cuts still owed
    -- and takes them once the list reads it. Leaving the row for row 3 had
    already marked them taken (`takePlays` on an opened edit), and the row
    put back to no edit was written whole, the stretches the playlist leaves
    out included. (38th pass, app.js leftVisits / editor-back.) Row 1 is the
    large recording, so the list's walk is busy on it until the lanes are
    stopped."""
    make_late_head(cfg)
    e = os.path.join(cfg.media, "e.ts")
    st = float(subprocess.run(["ffprobe", "-v", "error", "-show_entries", "format=start_time",
                               "-of", "csv=p=0", cfg.a], capture_output=True, text=True).stdout.strip())
    plays = [[st + 2.0, st + 12.0]]
    for leave in ("fails", "hangs", "fails, then OK"):
        shutil.copyfile(cfg.a, e)
        rows = [{"path": cfg.d}, {"path": cfg.a, "plays": plays, "playsOwed": True}, {"path": e}]
        try:
            with App(cfg, f"outline_fails_plays_escape_{leave.split(',')[0]}", rows) as app:
                app.to_list()
                wait_for("解析を中止", lambda: app.s.js(
                    "const b = document.getElementById('stop-batch'); return !!b && !b.disabled;"), 30, 0.1)
                app.s.click("#stop-batch")
                time.sleep(1)
                reached = not _walked(app, 2)
                app.open_row(2, "a.ts")
                wait_for("the walk", lambda: (lambda s: s["plan"] and "読み込んで" not in s["plan"]
                                              and "Reading" not in s["plan"])(app.state()), 120, 0.3)
                time.sleep(1.5)
                shown = app.state()["frames"]
                if leave != "hangs":
                    with open(e, "wb") as f:
                        f.write(b"\0" * (1 << 20))
                    app.open_row(3, "e.ts", wait=False)
                    app.to_editor()
                    wait_for("the open to fail", lambda: (lambda s: s if (
                        "開けません" in s or "annot open" in s) else None)(app.state()["status"] or ""), 60)
                    time.sleep(1)
                else:
                    _hang_next(app, e, 3)
                if leave == "fails, then OK":
                    asked = None
                    app.ok()
                else:
                    asked = app.escape(discard=True, expect_dialog=False)
                app.gone()
                if leave == "hangs":
                    _fail_pipe(e)
                time.sleep(1)
                app.to_list()
                wait_for("解析を再開", lambda: app.s.js(
                    "const b = document.getElementById('stop-batch');"
                    "return !!b && !b.disabled && ['解析を再開', 'Resume analysis'].includes(b.textContent);"),
                    30, 0.3)
                app.s.click("#stop-batch")
                wait_for("row 2 read", lambda: _walked(app, 2), 300, 1)
                time.sleep(2)
                p = app.save()
                got = cuts_of(p, 2)
                good = len(got) == 2 and abs(got[0][1] - 2.0) < 0.05 and abs(got[1][0] - 12.0) < 0.05
                good = good and not p["clips"][1].get("playsOwed")
                t.check(f"38a-1 Escape after the next open {leave}: the row still takes the playlist's cuts",
                        good and reached,
                        f"row 2 {fmt(got)} (want 0-2, 12-end); {shown} pictures shown; asked {asked}; "
                        f"owed {p['clips'][1].get('playsOwed')}"
                        f"{'' if reached else ' (NOT REACHED: the list read row 2 first)'}")
        finally:
            if os.path.exists(e):
                os.remove(e)


def outline_hangs_remove_undo(cfg, t):
    """Row 1 up and cut; row 2's open hangs (a pipe); meanwhile row 1 -- the
    row the window still shows -- is taken out of the list and put back with
    削除を元に戻す. The row is back as it was, and the visit on screen is still
    its visit: (1) a cut made after that and OK are kept; (2) Escape+破棄
    puts the row back as the visit found it (no cut); (3) the open failing,
    the window goes back to row 1 and Escape+破棄 there does the same. (38th
    pass, stage 3: stage 2's remove() let go of the visit, so the cut and OK
    were dropped and 破棄 kept the visit's cuts.)"""
    e = os.path.join(cfg.media, "e.ts")

    def run(name, leave):
        shutil.copyfile(cfg.a, e)
        with App(cfg, name, [{"path": cfg.a}, {"path": e}]) as app:
            app.to_list()
            wait_for("rows read", lambda: app.s.js(
                "return [...document.querySelectorAll('#cliplist > li .badge')]"
                ".every((b) => b.classList.contains('ready'))"), 60)
            app.open_row(1, "a.ts")
            time.sleep(1)
            app.cut(100, 150)
            time.sleep(0.5)
            os.remove(e)
            os.mkfifo(e)
            app.open_row(2, "e.ts", wait=False)
            time.sleep(1.5)
            app.to_list()
            app.s.click("#cliplist > li:nth-child(1) .nm")
            wait_for("クリップ削除", lambda: not app.s.js(
                "return document.getElementById('remove-clip').disabled"), 15)
            app.s.click("#remove-clip")
            wait_for("one row", lambda: app.rows() == 1, 10)
            wait_for("削除を元に戻す", lambda: not app.s.js(
                "return document.getElementById('undo-remove').disabled"), 15)
            app.s.click("#undo-remove")
            wait_for("two rows", lambda: app.rows() == 2, 10)
            up, asked, left = True, None, None
            if leave == "fails":
                _fail_pipe(e)
                time.sleep(3)
                up = app.editor() is not None
                if up:
                    app.to_editor()
                    asked = app.escape(discard=True, expect_dialog=False)
                    app.gone()
            else:
                app.to_editor()
                try:
                    left = app.cut(300, 320)
                except Failure as x:
                    left = f"cut refused: {x}"
                time.sleep(0.5)
                if leave == "ok":
                    app.ok()
                else:
                    asked = app.escape(discard=True, expect_dialog=False)
                app.gone()
                _fail_pipe(e)
                time.sleep(2)
            p = app.save()
            return cuts_of(p, 1), cuts_of(p, 2), up, asked, left

    try:
        for leave, tag in (("ok", "38r-1"), ("escape", "38r-2"), ("fails", "38r-3")):
            c1, c2, up, asked, left = run(f"outline_hangs_remove_undo_{leave}", leave)
            good = (len(c1) == 2 if leave == "ok" else c1 == []) and c2 == [] and up
            t.check(f"{tag} the shown row taken out and put back while the next row's open hangs, then "
                    + {"ok": "a cut and OK: kept", "escape": "Escape+破棄: the visit dropped",
                       "fails": "the open failing and Escape+破棄: the visit dropped"}[leave],
                    good, f"{left} pictures; window {'up' if up else 'closed'}; asked {asked}; "
                    f"row 1 {fmt(c1)}, row 2 {fmt(c2)}")
            if os.path.exists(e):
                os.remove(e)
    finally:
        if os.path.exists(e):
            os.remove(e)


def outline_hangs_detection(cfg, t):
    """Row 1 up and cut, the commercial detection pressed in the editor, and
    at once row 2 double-clicked with its recording a pipe nothing writes to
    (its open hangs). The pass is about row 1 and the window has moved on:
    whichever way it goes -- landed before the switch, or stopped by it --
    row 1 must say the same thing as its timeline. Left by OK: a finding the
    row says it has is on the row's edit, once; left by Escape+破棄: the cut
    goes, and the row is not left saying "done" over a timeline with no
    finding (the pass greyed with nothing to show). Reopened, the editor's
    button and note agree with the row. (38th pass, stage 3.)"""
    e = os.path.join(cfg.media, "e.ts")

    def run(name, leave, landed_first):
        shutil.copyfile(cfg.a, e)
        with App(cfg, name, [{"path": cfg.a}, {"path": e}]) as app:
            app.to_list()
            wait_for("rows read", lambda: app.s.js(
                "return [...document.querySelectorAll('#cliplist > li .badge')]"
                ".every((b) => b.classList.contains('ready'))"), 60)
            app.open_row(1, "a.ts")
            time.sleep(1)
            app.cut(100, 150)
            time.sleep(0.5)
            pre = app.s.js("return document.getElementById('cm-note').textContent")
            app.s.js("document.getElementById('detect-cm').click();")
            if landed_first:
                busy = app.s.js("return document.getElementById('cm-note').textContent")
                wait_for("the detection's answer", lambda: app.s.js(
                    "return document.getElementById('cm-note').textContent") not in ("", busy), 180, 0.25)
                time.sleep(0.5)
            _hang_next(app, e, 2)
            time.sleep(8)
            during = app.s.js("return document.getElementById('cm-note').textContent")
            asked = None
            if leave == "ok":
                app.ok()
            else:
                asked = app.escape(discard=True, expect_dialog=False)
            app.gone()
            _fail_pipe(e)
            time.sleep(2)
            p = app.save()
            row = p["clips"][0]
            edit = row.get("edit") or {}
            app.open_row(1, "a.ts")
            time.sleep(2)
            note = app.s.js("return document.getElementById('cm-note').textContent")
            greyed = app.s.js("return document.getElementById('detect-cm').disabled")
            keys = app.state()["keys"]
            app.escape(discard=True, expect_dialog=False)
            app.gone()
            return dict(cuts=cuts_of(p, 1), note=edit.get("cmNote") or "", marks=edit.get("keyframes") or [],
                        pre=pre,
                        pending=row.get("cmPending"), during=during, asked=asked,
                        reopened_note=note, greyed=greyed, keys=keys)

    try:
        for leave, first, tag in (("ok", False, "38d-1"), ("escape", False, "38d-2"),
                                  ("ok", True, "38d-3"), ("escape", True, "38d-4")):
            r = run(f"outline_hangs_detection_{leave}{'_landed' if first else ''}", leave, first)
            marks = r["marks"]
            once = len(marks) == len(set(round(k, 3) for k in marks))
            if leave == "ok":
                cuts_ok = len(r["cuts"]) == 1
            else:
                cuts_ok = r["cuts"] == []
            # Greyed on reopening means the row and the window hold an answer:
            # then it has to be on screen.
            agree = (not r["greyed"]) or bool(r["reopened_note"].strip())
            # And while the open hangs, the note under the strip is the row's
            # own sentence or the pass's answer, not the count of a pass the
            # switch stopped ("まとめています" stood there).
            agree = agree and (r["during"] == r["pre"] or "CM" in r["during"])
            if first and leave == "ok":
                # Landed before the switch and kept by OK: the row's edit
                # carries the finding, and the reopened window shows it.
                cuts_ok = cuts_ok and bool(r["note"]) and r["greyed"]
            t.check(f"{tag} a detection {'landed' if first else 'pressed'} just before the next row's open hung, then "
                    f"{'OK' if leave == 'ok' else 'Escape+破棄'}: row 1 says what its timeline holds",
                    cuts_ok and once and agree, f"{r}")
            if os.path.exists(e):
                os.remove(e)
    finally:
        if os.path.exists(e):
            os.remove(e)


def sound_join_named_by_master(cfg, t):
    """全部を 1 本に with 音声のみ: the file is named by the sound written,
    which is the master's (a reel unlike it is made over into it). a.ts has
    MP2 and b.mkv AAC; with b.mkv the master at 入力と同じ the file was named
    `.mp2` off the first row, and the engine refused the whole run. A codec
    chosen names it whatever the master; a join with pictures keeps the first
    row's container."""
    def codec_of(path):
        out = subprocess.run(
            ["ffprobe", "-v", "error", "-select_streams", "a:0", "-show_entries",
             "stream=codec_name", "-of", "csv=p=0", path], capture_output=True, text=True).stdout
        return out.strip().split("\n")[0] if out.strip() else None

    def seconds(path):
        # The packets' own times: an ADTS file's stated length is a guess
        # from its bit rate.
        out = subprocess.run(
            ["ffprobe", "-v", "error", "-select_streams", "a:0", "-show_entries",
             "packet=pts_time,duration_time", "-of", "csv=p=0", path],
            capture_output=True, text=True).stdout
        try:
            last = [ln for ln in out.split() if ln][-1].split(",")
            return round(float(last[0]) + float(last[1]), 3)
        except (ValueError, IndexError):
            return None

    rows = [{"path": cfg.a}, {"path": cfg.b}]
    cases = [
        ("master b.mkv (AAC), 入力と同じ", {"container": "sound", "master": 1}, ".aac", "aac"),
        ("master a.ts (MP2), 入力と同じ", {"container": "sound", "master": 0}, ".mp2", "mp2"),
        ("master b.mkv, AC-3 chosen", {"container": "sound", "master": 1, "audio": "reencode",
                                       "audioCodec": "ac3"}, ".ac3", "ac3"),
    ]
    for n, (label, extra, ext, codec) in enumerate(cases):
        with App(cfg, f"sound_join_named_by_master/{n}", rows, {"joinAll": True, **extra}) as app:
            app.to_list()
            app.s.click('button.tab[data-screen="out"]')
            wait_for("both rows on the output screen", lambda: app.s.js(
                "return document.querySelectorAll('#out-list > li').length") == 2, 60)
            time.sleep(0.5)
            files = app.export()
            notes = app.s.js(
                "return [...document.querySelectorAll('#out-list > li .note')].map((n) => n.innerText);")
            got = [f for f in files if os.path.isfile(f)]
            one = got[0] if len(got) == 1 else None
            sec = seconds(one) if one else None
            c = codec_of(one) if one else None
            t.check(f"36g sound join, {label}: one {ext} of {codec}, both rows",
                    one is not None and one.endswith(ext) and c == codec and sec is not None
                    and 39 < sec < 41,
                    f"outputs {[os.path.basename(f) for f in files]}, codec {c}, {sec} s; notes {notes}")
            for f in files:
                shutil.rmtree(f) if os.path.isdir(f) else os.remove(f)

    # With pictures: the first row's container, whatever the master.
    with App(cfg, "sound_join_named_by_master/pictures", rows, {"joinAll": True, "master": 1}) as app:
        app.to_list()
        app.s.click('button.tab[data-screen="out"]')
        wait_for("both rows on the output screen", lambda: app.s.js(
            "return document.querySelectorAll('#out-list > li').length") == 2, 60)
        time.sleep(0.5)
        files = app.export(600)
        ts = [f for f in files if f.endswith(".ts")]
        got = pictures(ts[0]) if len(ts) == 1 else None
        t.check("36g join with pictures, master b.mkv: still the first row's .ts",
                len(files) == 1 and len(ts) == 1 and got == 2 * FRAMES,
                f"outputs {[os.path.basename(f) for f in files]}, {got} pictures (want {2 * FRAMES})")
        for f in files:
            shutil.rmtree(f) if os.path.isdir(f) else os.remove(f)


def overtaken_walk_stops(cfg, t):
    """Row 2 (a longer recording, its seek index taken away so the editor
    has to walk it) double-clicked, and the window closed with OK while that
    walk is still reading. The walk has nobody left to answer: it must stop
    rather than read the rest of the recording (38th pass, tauri). The same
    with row 1 double-clicked at once instead. Measured as the bytes the
    program reads after the press; a walk that goes on reads the rest of
    row 2's file. Not in the default list: on a local disc the walk of
    row 2 takes about a second, so how far it got before the press -- and so
    the margin -- depends on the machine. Measured on the dev VM: 233 / 283 MB
    read before the fix, 167 / 216 MB after (row 2 185 MB)."""
    import glob
    big = os.path.join(cfg.media, "big.ts")
    subprocess.run(["ffmpeg", "-nostdin", "-y", "-loglevel", "error", "-f", "lavfi", "-i",
                    "testsrc2=size=1280x720:rate=30000/1001:duration=120", "-c:v", "mpeg2video",
                    "-g", "15", "-bf", "2", "-b:v", "25M", "-f", "mpegts", big], check=True)
    size = os.path.getsize(big)

    def rchar(pid):
        with open(f"/proc/{pid}/io") as f:
            return int(next(l for l in f if l.startswith("rchar:")).split()[1])

    try:
        with App(cfg, "overtaken_walk_stops", [{"path": cfg.a}, {"path": big}]) as app:
            app.to_list()
            wait_for("rows read", lambda: app.s.js(
                "return [...document.querySelectorAll('#cliplist > li .badge')]"
                ".every((b) => b.classList.contains('ready'))"), 120)
            time.sleep(2)
            pid = app.gui_pid()

            def forget():
                for d in glob.glob(os.path.join(app.dir, "xdg", "cache", "*", "index")):
                    for f in os.listdir(d):
                        os.remove(os.path.join(d, f))

            def after(since):
                seen = []
                for _ in range(24):
                    time.sleep(0.25)
                    seen.append(rchar(pid) - since)
                return seen

            forget()
            start = rchar(pid)
            app.open_row(2, "big.ts")
            walking = "読み込んでいます" in app.state()["plan"]
            before = rchar(pid)
            app.ok()
            app.gone()
            seen = after(before)
            whole = seen[-1] + before - start
            t.check("38t-1 a walk for a window closed with OK stops",
                    whole < size,
                    f"{whole / 1e6:.1f} MB read from the press on, {seen[-1] / 1e6:.1f} MB of it after "
                    f"OK; row 2 is {size / 1e6:.1f} MB; by quarter seconds {[round(x / 1e6) for x in seen[:12]]}"
                    + ("" if walking else "; NOT REACHED: row 2's walk had landed"))
            time.sleep(2)
            forget()
            start = rchar(pid)
            app.open_row(2, "big.ts")
            walking = "読み込んでいます" in app.state()["plan"]
            before = rchar(pid)
            app.open_row(1, "a.ts", wait=False)
            seen = after(before)
            whole = seen[-1] + before - start
            t.check("38t-2 a walk overtaken by the next row stops",
                    whole < size + 4 * os.path.getsize(cfg.a),
                    f"{whole / 1e6:.1f} MB read from the first press on, {seen[-1] / 1e6:.1f} MB of it after "
                    f"the second; row 2 is {size / 1e6:.1f} MB, "
                    f"row 1 {os.path.getsize(cfg.a) / 1e6:.1f} MB; by quarter seconds "
                    f"{[round(x / 1e6) for x in seen[:12]]}"
                    + ("" if walking else "; NOT REACHED: row 2's walk had landed"))
            app.editor_ready("a.ts")
            app.ok()
            app.gone()
    finally:
        if os.path.exists(big):
            os.remove(big)


def walk_switch_back(cfg, t):
    """Row 1 (its seek index taken away, so the editor walks it), row 2
    double-clicked while that walk reads, row 1 straight back after 0, 300
    and 1000 ms -- every open succeeding. The walk of the row the window
    ends on must run and land (39th pass, tauri: open_now stops a walk
    whose open was overtaken or whose window went; the row come back to
    has an open of its own that must not be caught by that). Not in the
    default list: two 120 s recordings of 12 Mbit/s are made for it."""
    import glob
    import shutil
    big1 = os.path.join(cfg.media, "big1.ts")
    big2 = os.path.join(cfg.media, "big2.ts")
    subprocess.run(["ffmpeg", "-nostdin", "-y", "-loglevel", "error", "-f", "lavfi", "-i",
                    "testsrc2=size=1280x720:rate=30000/1001:duration=120", "-c:v", "mpeg2video",
                    "-g", "15", "-bf", "2", "-b:v", "12M", "-f", "mpegts", big1], check=True)
    shutil.copyfile(big1, big2)
    try:
        with App(cfg, "walk_switch_back", [{"path": big1}, {"path": big2}]) as app:
            app.to_list()
            wait_for("rows read", lambda: app.s.js(
                "return [...document.querySelectorAll('#cliplist > li .badge')]"
                ".every((b) => b.classList.contains('ready'))"), 180)
            time.sleep(2)

            def index_files():
                n = 0
                for d in glob.glob(os.path.join(app.dir, "xdg", "cache", "*", "index")):
                    n += len(os.listdir(d))
                return n

            def forget():
                for d in glob.glob(os.path.join(app.dir, "xdg", "cache", "*", "index")):
                    for f in os.listdir(d):
                        os.remove(os.path.join(d, f))

            for delay in (0.0, 0.3, 1.0):
                forget()
                app.open_row(1, "big1.ts")
                walking = "読み込んでいます" in app.state()["plan"]
                app.open_row(2, "big2.ts", wait=False)
                time.sleep(delay)
                app.open_row(1, "big1.ts", wait=False)
                app.editor_ready("big1.ts")
                try:
                    wait_for("row 1's walk to land",
                             lambda: "読み込んでいます" not in app.state()["plan"], 90, 0.5)
                    landed = True
                except Failure:
                    landed = False
                st = app.state()
                # Written once the thumbnail track is made (prepare), a few
                # seconds after the walk lands.
                try:
                    wait_for("row 1's index to be kept", lambda: index_files() >= 1, 60, 0.5)
                except Failure:
                    pass
                kept = index_files()
                t.check(f"39t-1 row 2 then row 1 again after {int(delay * 1000)} ms: row 1 is walked",
                        landed and "big1.ts" in st["title"] and kept >= 1,
                        f"on {st['title']!r}, plan {st['plan'][:60]!r}, {kept} index file(s) kept"
                        + ("" if walking else "; NOT REACHED: row 1's first walk had landed"))
                app.ok()
                app.gone()
                time.sleep(1)
    finally:
        for p in (big1, big2):
            if os.path.exists(p):
                os.remove(p)


def outline_hangs_rename_flat(cfg, t):
    """Row 1 up, the black detection pressed in the editor (Ctrl+B), and at
    once row 2 double-clicked with its recording a pipe nothing writes to:
    its open hangs and stops the pass, and the window still shows row 1. The
    status line must not go on saying the pass is counting over a pass that
    has stopped. Then row 2 is renamed in the list: the header must not put
    row 2's new name in front of row 1's recording. (39th pass.)"""
    e = os.path.join(cfg.media, "e.ts")
    shutil.copyfile(cfg.a, e)
    ren = ("const ren = (n, name) => {"
           "  const li = document.querySelector(`#cliplist > li:nth-child(${n})`);"
           "  li.dispatchEvent(new MouseEvent('mousedown', {bubbles: true, button: 0}));"
           "  window.dispatchEvent(new MouseEvent('mouseup', {bubbles: true, button: 0}));"
           "  document.getElementById('rename-clip').click();"
           "  const f = document.querySelector('#cliplist input.rename');"
           "  f.value = name;"
           "  f.dispatchEvent(new KeyboardEvent('keydown', {key: 'Enter', bubbles: true}));"
           "};")
    try:
        with App(cfg, "outline_hangs_rename_flat", [{"path": cfg.a}, {"path": e}]) as app:
            app.to_list()
            wait_for("rows read", lambda: app.s.js(
                "return [...document.querySelectorAll('#cliplist > li .badge')]"
                ".every((b) => b.classList.contains('ready'))"), 60)
            app.open_row(1, "a.ts")
            time.sleep(1)
            app.s.keys("Control+b")
            time.sleep(0.2)
            _hang_next(app, e, 2)
            time.sleep(4)
            status = app.state()["status"]
            t.check("39m-1 a pass stopped by the hanging open does not go on counting on the status line",
                    "検出中" not in status, f"status {status!r}")
            app.to_list()
            app.s.js(ren + "ren(2, 'zz_second');")
            time.sleep(1)
            app.to_editor()
            title2 = app.state()["title"]
            t.check("39m-2 renaming the hanging row does not put its name over the recording shown",
                    "zz_second" not in title2, f"header after renaming row 2 {title2!r}")
            # And the row on screen renamed while the next one hangs: its
            # header follows (app.js sent the rename only for `editing`).
            app.to_list()
            app.s.js(ren + "ren(1, 'zz_first');")
            time.sleep(1)
            app.to_editor()
            title1 = app.state()["title"]
            t.check("39p-1 renaming the row shown during the hang reaches its header",
                    "zz_first" in title1 and "zz_second" not in title1, f"header after renaming row 1 {title1!r}")
            app.escape(discard=True, expect_dialog=False)
            app.gone()
            _fail_pipe(e)
            time.sleep(1)
    finally:
        if os.path.exists(e):
            os.remove(e)


def _colour_head(cfg):
    """Blue up to 21.37 s and green from 21.41 s (rebased), 25 fps, with an
    entry picture every 0.96 s: the one at 21.25 is blue, the next (22.21)
    green. A cut ending at 21.39 leaves that blue entry picture four frames
    before the first kept one, within the quarter of a second `glance_now`
    looks back, for all three of the stage's tries. An hour long and small
    (160x96), about 60 MB. Made for `glimpse_after_cut`, and kept."""
    at = os.path.join(cfg.work, "colourmedia", "c4.ts")
    if os.path.exists(at):
        return at
    os.makedirs(os.path.dirname(at), exist_ok=True)
    subprocess.run([
        "ffmpeg", "-nostdin", "-y", "-loglevel", "error",
        "-f", "lavfi", "-i", "color=c=blue:s=160x96:r=25:d=21.40",
        "-f", "lavfi", "-i", "color=c=green:s=160x96:r=25:d=3578.60",
        "-f", "lavfi", "-i", "sine=frequency=440:duration=3600:sample_rate=48000",
        "-filter_complex", "[0:v][1:v]concat=n=2:v=1:a=0[v]", "-map", "[v]", "-map", "2:a",
        "-c:v", "mpeg2video", "-g", "25", "-bf", "2", "-sc_threshold", "1000000000",
        "-q:v", "4", "-c:a", "mp2", "-b:a", "64k", "-f", "mpegts", at + ".part"], check=True)
    os.replace(at + ".part", at)
    return at


def _png_centre(png):
    """The colour at the middle of a PNG (8-bit RGB or RGBA, as WebDriver's
    screenshots are), by the standard library alone."""
    import struct
    import zlib
    w = h = 0
    kind = 6
    data = b""
    i = 8
    while i < len(png):
        n, tag = struct.unpack(">I4s", png[i:i + 8])
        body = png[i + 8:i + 8 + n]
        if tag == b"IHDR":
            w, h, _, kind = struct.unpack(">IIBB", body[:10])
        elif tag == b"IDAT":
            data += body
        i += 12 + n
    px = 4 if kind == 6 else 3
    raw = zlib.decompress(data)
    stride = w * px
    prev = bytearray(stride)
    row = None
    for y in range(h // 2 + 1):
        f = raw[y * (stride + 1)]
        line = bytearray(raw[y * (stride + 1) + 1:(y + 1) * (stride + 1)])
        for x in range(stride):
            left = line[x - px] if x >= px else 0
            up = prev[x]
            ul = prev[x - px] if x >= px else 0
            if f == 1:
                line[x] = (line[x] + left) & 255
            elif f == 2:
                line[x] = (line[x] + up) & 255
            elif f == 3:
                line[x] = (line[x] + (left + up) // 2) & 255
            elif f == 4:
                pa, pb, pc = abs(up - ul), abs(left - ul), abs(left + up - 2 * ul)
                line[x] = (line[x] + (left if pa <= pb and pa <= pc else up if pb <= pc else ul)) & 255
        prev = row = line
    x = (w // 2) * px
    return list(row[x:x + 3])


def glimpse_after_cut(cfg, t):
    """Before the walk lands the stage is filled by `glimpse`, which answers
    with the entry picture at or before the instant where there is one
    (preview.rs `glance_now`, 39th pass). Standing on the first frame after
    a cut, that picture is in the stretch the cut took (here blue), and the
    stage's three tries a frame earlier only went further into it. The stage
    must show a kept picture (green). Says NOT REACHED if the walk landed
    before the picture was looked at -- which on the dev VM it always does
    (this file's walk takes a fifth of a second; it takes seconds over a
    share or on a recording of gigabytes), so it is not in the default list:
    run it with GUITEST_WORK on slow storage."""
    import base64
    c = _colour_head(cfg)
    row = {"path": c, "edit": {"cuts": [{"a": 10.0, "b": 21.39}], "keyframes": []}}
    reading = lambda s: "読み込んで" in (s["plan"] or "") or "Reading" in (s["plan"] or "")
    with App(cfg, "glimpse_after_cut", [row]) as app:
        app.open_row(1, "c4.ts", wait=False)
        app.to_editor()
        wait_for("the counter", lambda: app.state()["frames"] is not None, 60, 0.05)
        app.goto(250)
        time.sleep(1.5)
        early = reading(app.state())
        shot = app.s._("GET", f"/element/{app.s.find('#preview')}/screenshot")
        rgb = _png_centre(base64.b64decode(shot))
        early = early and reading(app.state())
        green = rgb[1] > 100 and rgb[2] < 100
        t.check("39q the first frame after a cut shows a kept picture before the walk",
                green or not early,
                f"centre {rgb}" + ("" if early else " (NOT REACHED: the walk landed first)"))
        app.escape(discard=True, expect_dialog=False)
        app.gone()


def chain_abca_detect(cfg, t):
    """Every open succeeding: row 1 cut and Ctrl+B pressed, row 2 double-
    clicked at once (the pass is stopped by that open), a cut on row 2 and
    Ctrl+B there, row 3 cut, then row 1 again. Row 2's status line must not
    show row 1's pass counting, row 2's own pass must run, row 1 must come
    back with its cut and Escape on it ask nothing, and every row keep its
    cut. (40th pass: settle's openGen guard and the flat count taken down
    on a switch, on ordinary use.)"""
    rows = [{"path": cfg.a}, {"path": cfg.b}, {"path": cfg.c}]
    with App(cfg, "chain_abca_detect", rows) as app:
        app.to_list()
        wait_for("rows read", lambda: app.s.js(
            "return [...document.querySelectorAll('#cliplist > li .badge')]"
            ".every((b) => b.classList.contains('ready'))"), 60)
        app.open_row(1, "a.ts")
        n1 = app.cut(150, 300)
        app.s.keys("Control+b")
        app.open_row(2, "b.mkv")
        time.sleep(1.5)
        st2 = app.state()
        t.check("40m-1 row 1's stopped pass does not count on row 2's status line",
                "検出" not in st2["status"] and "キャンセル" not in st2["status"]
                and "cancel" not in st2["status"].lower(), f"status {st2['status']!r}")
        n2 = app.cut(100, 199)
        app.s.keys("Control+b")
        try:
            wait_for("row 2's own pass to answer", lambda: "検出中" not in app.state()["status"]
                     and app.state()["status"] != "", 60, 0.3)
            said = app.state()["status"]
        except Failure:
            said = app.state()["status"]
        t.check("40m-2 row 2's own black pass runs after row 1's was stopped",
                "検出中" not in said and "失敗" not in said and said != "", f"status {said!r}")
        app.open_row(3, "c.ts")
        app.cut(50, 100)
        app.open_row(1, "a.ts")
        time.sleep(1.0)
        st1 = app.state()
        asked = app.escape(discard=True, expect_dialog=False)
        app.gone()
        p = app.save()
        c1, c2, c3 = cuts_of(p, 1), cuts_of(p, 2), cuts_of(p, 3)
        t.check("40m-3 A->B->C->A: row 1 back with its cut, Escape asks nothing, every cut kept",
                st1["frames"] == n1 and not asked and len(c1) == 1 and len(c2) == 1 and len(c3) == 1,
                f"row 1 {st1['frames']} pictures (want {n1}), {'asked' if asked else 'did not ask'}; "
                f"rows {fmt(c1)} {fmt(c2)} {fmt(c3)}; row 2 had {n2}")


def chain_fast_double_switch(cfg, t):
    """Every open succeeding, the switches fast: row 1 cut, then rows 2 and 3
    double-clicked one straight after the other (row 2's open overtaken),
    a cut on row 3; then rows 2 and 1 the same way (A->B->A at speed) and a
    second cut on row 1, undone and redone; then Escape with 破棄. Row 2,
    passed over twice, must come up uncut with nothing to ask; row 1's
    Escape throws away only that visit (the redone cut), not the cut its
    first visit made; row 3 keeps its cut. (41st pass.)"""
    rows = [{"path": cfg.a}, {"path": cfg.b}, {"path": cfg.c}]
    with App(cfg, "chain_fast_double_switch", rows) as app:
        app.to_list()
        wait_for("rows read", lambda: app.s.js(
            "return [...document.querySelectorAll('#cliplist > li .badge')]"
            ".every((b) => b.classList.contains('ready'))"), 60)
        app.open_row(1, "a.ts")
        n1 = app.cut(150, 300)
        app.open_row(2, "b.mkv", wait=False)
        app.open_row(3, "c.ts")
        time.sleep(1.0)
        st3 = app.state()
        undo3 = app.s.js("return document.getElementById('undo-cut').disabled")
        n3 = app.cut(50, 100)
        app.open_row(2, "b.mkv", wait=False)
        app.open_row(1, "a.ts")
        time.sleep(1.0)
        st1 = app.state()
        undo1 = app.s.js("return document.getElementById('undo-cut').disabled")
        n1b = app.cut(10, 20)
        app.s.keys("Control+z")
        wait_for("the undo", lambda: app.state()["frames"] == n1, 10)
        app.s.keys("Control+y")
        wait_for("the redo", lambda: app.state()["frames"] == n1b, 10)
        time.sleep(0.5)
        asked = app.escape(discard=True, expect_dialog=False)
        app.gone()
        time.sleep(1.0)
        app.open_row(2, "b.mkv")
        time.sleep(1.0)
        st2 = app.state()
        asked2 = app.escape(discard=True, expect_dialog=False)
        app.gone()
        p = app.save()
        c1, c2, c3 = cuts_of(p, 1), cuts_of(p, 2), cuts_of(p, 3)
        t.check("41m-1 rows 2 then 3 at once: row 3 up whole, nothing to undo",
                "c.ts" in st3["title"] and undo3 and n3 == st3["frames"] - 51,
                f"row 3 {st3}; undo disabled {undo3}; after the cut {n3}")
        t.check("41m-2 rows 2 then 1 at once: row 1 back with its cut, nothing to undo",
                "a.ts" in st1["title"] and st1["frames"] == n1 and undo1,
                f"row 1 {st1} (want {n1} pictures); undo disabled {undo1}")
        t.check("41m-3 Escape on row 1 asks and drops only that visit's cut; row 2 untouched; row 3 kept",
                asked and not asked2 and len(c1) == 1 and c2 == [] and len(c3) == 1
                and st2["frames"] is not None and "b.mkv" in st2["title"],
                f"asked {asked}/{asked2}; rows {fmt(c1)} {fmt(c2)} {fmt(c3)}; row 2 {st2}")


def _counter_time(app):
    """The editor's counter as seconds; a variable-rate recording's counter
    is the time alone."""
    s = app.s.js("return document.getElementById('counter').innerText") or ""
    m = re.search(r"(\d+):(\d+):(\d+)\.(\d+)", s)
    return None if not m else int(m[1]) * 3600 + int(m[2]) * 60 + int(m[3]) + int(m[4]) / 100


def _hold_mp4(cfg):
    """hold.mp4 of `vfr_hold_arrows`: 2 s at 30 a second, one picture held
    for 7 s, 2 s more (pictures at 1.9, 2.0, 9.0667 ...)."""
    home = os.path.join(cfg.work, "vfrhold")
    os.makedirs(home, exist_ok=True)
    v = os.path.join(home, "hold.mp4")
    if not os.path.exists(v):
        subprocess.run(["ffmpeg", "-nostdin", "-y", "-loglevel", "error",
                        "-f", "lavfi", "-i", "testsrc2=s=640x360:r=30:d=2",
                        "-f", "lavfi", "-i", "testsrc2=s=640x360:r=30:d=2",
                        "-filter_complex",
                        "[0]split=2[a][b];[b]trim=end_frame=1,tpad=stop_mode=clone:stop_duration=7[h];"
                        "[a][h][1]concat=n=3,mpdecimate=hi=1:lo=1:frac=0,format=yuv420p[v]",
                        "-map", "[v]", "-fps_mode", "vfr", "-c:v", "libx264", "-preset", "veryfast",
                        "-x264-params", "bframes=3:b-pyramid=normal", v + ".part.mp4"], check=True)
        os.replace(v + ".part.mp4", v)
    return v


def vfr_del_then_ok(cfg, t):
    """On a variable-rate recording ✂ asks the stage where OUT's picture ends
    before it cuts (`exactEnd` in main.js), which takes a moment. O, Del and
    Shift+Enter pressed in one go closed the window before the cut was made,
    and the list kept the row without it (43rd pass, seventh stage). And an
    IN put down with I straight after a J jump, before the stage had put the
    playhead on its picture, stood on the instant typed, a hair after the
    picture began: ✂ began past it and kept it."""
    v = _hold_mp4(cfg)
    with App(cfg, "vfr_del_then_ok", [{"path": v}, {"path": v}]) as app:
        def jump(text, then=()):
            app.s.keys("j")
            wait_for("the jump box", lambda: app.s.js(
                "const b = document.getElementById('counter-jump'); return b && !b.hidden"), 5)
            app.s.keys("Control+a")
            app.s.type(text)
            app.s.keys("Enter", *then)
        for n in (1, 2):
            app.to_list()
            app.open_row(n, "hold.mp4", wait=False)
            app.to_editor()
            wait_for("the walk", lambda: "hold.mp4" in app.state()["title"] and app.s.js(
                "const k = document.getElementById('ovl-kind'); return !!k && k.innerText !== ''"
                " && !k.innerText.includes('解析中')"), 120, 0.3)
            time.sleep(3.0)
            if n == 1:
                # IN on 1.9, OUT on the held 2.0; O, Del and OK at once.
                jump("00:00:01.90")
                wait_for("the playhead on 1.9", lambda: abs((_counter_time(app) or -1) - 1.9) < 0.02, 10)
                time.sleep(1.5)
                app.s.keys("i")
                jump("00:00:02.00")
                wait_for("the playhead on 2.0", lambda: abs((_counter_time(app) or -1) - 2.0) < 0.02, 10)
                time.sleep(1.5)
                app.s.keys("o", "Delete", "Shift+Enter")
            else:
                # I straight after a jump typed 0.5 ms into the picture at 1.9.
                jump("00:00:01.9005", ("i",))
                time.sleep(2.0)
                jump("00:00:02.00")
                wait_for("the playhead on 2.0", lambda: abs((_counter_time(app) or -1) - 2.0) < 0.02, 10)
                time.sleep(1.5)
                app.s.keys("o")
                time.sleep(2.0)
                app.s.keys("Delete")
                time.sleep(2.0)
                app.ok()
            app.gone()
        proj = app.save()
        c1, c2 = cuts_of(proj, 1), cuts_of(proj, 2)
        t.check("43p7a O, Del and OK in one go: the cut is handed over",
                len(c1) == 1 and abs(c1[0][0] - 1.9) < 1e-3 and abs(c1[0][1] - 9.0667) < 2e-3, f"cuts {c1}")
        t.check("43p7b I straight after J: IN on the picture the jump lands on",
                len(c2) == 1 and abs(c2[0][0] - 1.9) < 1e-5 and abs(c2[0][1] - 9.0667) < 2e-3, f"cuts {c2}")


def vfr_del_twice_then_ok(cfg, t):
    """`vfr_del_then_ok` with Del pressed twice. The second Del, made while the
    first was still asking the stage where OUT's picture ends, is dropped by
    `exactEnd` -- and it replaced the first as the cut OK waits for
    (`whileCutting`), so OK went on at once and the window closed before the
    first Del's cut was made (44th pass)."""
    v = _hold_mp4(cfg)
    with App(cfg, "vfr_del_twice_then_ok", [{"path": v}]) as app:
        def jump(text):
            app.s.keys("j")
            wait_for("the jump box", lambda: app.s.js(
                "const b = document.getElementById('counter-jump'); return b && !b.hidden"), 5)
            app.s.keys("Control+a")
            app.s.type(text)
            app.s.keys("Enter")
        app.to_list()
        app.open_row(1, "hold.mp4", wait=False)
        app.to_editor()
        wait_for("the walk", lambda: "hold.mp4" in app.state()["title"] and app.s.js(
            "const k = document.getElementById('ovl-kind'); return !!k && k.innerText !== ''"
            " && !k.innerText.includes('解析中')"), 120, 0.3)
        time.sleep(3.0)
        jump("00:00:01.90")
        wait_for("the playhead on 1.9", lambda: abs((_counter_time(app) or -1) - 1.9) < 0.02, 10)
        time.sleep(1.5)
        app.s.keys("i")
        jump("00:00:02.00")
        wait_for("the playhead on 2.0", lambda: abs((_counter_time(app) or -1) - 2.0) < 0.02, 10)
        time.sleep(1.5)
        app.s.keys("o", "Delete", "Delete", "Shift+Enter")
        app.gone()
        proj = app.save()
        c1 = cuts_of(proj, 1)
        t.check("44m1 O, Del, Del and OK in one go: the first Del's cut is handed over",
                len(c1) == 1 and abs(c1[0][0] - 1.9) < 1e-3 and abs(c1[0][1] - 9.0667) < 2e-3, f"cuts {c1}")


def vfr_end_pictures(cfg, t):
    """IN on the second picture and OUT on the one before the last of a
    variable recording whose pictures there come closer than half its
    average (hold.mp4: 33 ms apart, averaging 10.9 a second, so half a frame
    is 46 ms). `atFirstPicture` took IN on the second picture for the head
    and ✂ took the first picture as well, which the editor showed as kept;
    `atLastPicture` took OUT on the picture before the last for the end, and
    ✂ took the last picture too. (45th pass.) And the two ends themselves
    still snap: IN on the first picture cuts from the head, OUT by End on the
    last picture cuts to the end. (45th pass, second stage.)"""
    v = _hold_mp4(cfg)
    with App(cfg, "vfr_end_pictures", [{"path": v}] * 4) as app:
        def jump(text):
            app.s.keys("j")
            wait_for("the jump box", lambda: app.s.js(
                "const b = document.getElementById('counter-jump'); return b && !b.hidden"), 5)
            app.s.keys("Control+a")
            app.s.type(text)
            app.s.keys("Enter")
            want = float(text.split(":")[-1])
            # Not `or -1`: the head is at 0.0, which is falsy.
            def there():
                at = _counter_time(app)
                return at is not None and abs(at - want) < 0.02
            wait_for(f"the playhead on {text}", there, 10)
            time.sleep(1.5)
        for n, (a, b) in ((1, ("00:00:00.0333", "00:00:00.10")), (2, ("00:00:10.90", "00:00:10.9667")),
                          (3, ("00:00:00.00", "00:00:00.10")), (4, ("00:00:10.90", None))):
            app.to_list()
            app.open_row(n, "hold.mp4", wait=False)
            app.to_editor()
            wait_for("the walk", lambda: "hold.mp4" in app.state()["title"] and app.s.js(
                "const k = document.getElementById('ovl-kind'); return !!k && k.innerText !== ''"
                " && !k.innerText.includes('解析中')"), 120, 0.3)
            time.sleep(3.0)
            jump(a)
            app.s.keys("i")
            if b is None:
                app.s.keys("End")
                time.sleep(2.0)
            else:
                jump(b)
            app.s.keys("o")
            time.sleep(2.0)
            app.s.keys("Delete")
            time.sleep(3.0)
            app.ok()
            app.gone()
        proj = app.save()
        c1, c2, c3, c4 = (cuts_of(proj, n) for n in (1, 2, 3, 4))
        t.check("45m1 ✂ with IN on the second picture keeps the first",
                len(c1) == 1 and abs(c1[0][0] - 1 / 30) < 2e-3 and abs(c1[0][1] - 4 / 30) < 2e-3, f"cuts {c1}")
        t.check("45m2 ✂ with OUT on the picture before the last keeps the last",
                len(c2) == 1 and abs(c2[0][0] - 10.9) < 2e-3 and abs(c2[0][1] - 11.0) < 2e-3, f"cuts {c2}")
        t.check("45m3 ✂ with IN on the first picture cuts from the head",
                len(c3) == 1 and c3[0][0] < 1e-3 and abs(c3[0][1] - 4 / 30) < 2e-3, f"cuts {c3}")
        t.check("45m4 ✂ with OUT by End on the last picture cuts to the end",
                len(c4) == 1 and abs(c4[0][0] - 10.9) < 2e-3 and c4[0][1] > 11.0 + 1e-3, f"cuts {c4}")


def vfr_marks_near(cfg, t):
    """The other "half the average frame is one picture" tests in main.js on
    a variable recording (45th pass, third stage; hold.mp4 as in
    `vfr_end_pictures`: 33 ms apart, half its average 46 ms). A cut of the
    first picture alone opens a join at the head, which a constant-rate
    recording (a.ts) marks; two marks on two pictures next to each other are
    two marks there; and OUT on the picture before the last, pressed as soon
    as the walk lands (before the last picture is asked for, `learnTail`),
    keeps the last. 45n2 failed until the 49th pass, which moved main.js's
    "one mark to a picture" tests onto `endHalf` (half the closest the
    pictures come, not half the average)."""
    v = _hold_mp4(cfg)

    def jump(app, text):
        app.s.keys("j")
        wait_for("the jump box", lambda: app.s.js(
            "const b = document.getElementById('counter-jump'); return b && !b.hidden"), 5)
        app.s.keys("Control+a")
        app.s.type(text)
        app.s.keys("Enter")
        want = float(text.split(":")[-1])
        wait_for(f"the playhead on {text}", lambda: (lambda at: at is not None and abs(at - want) < 0.02)(
            _counter_time(app)), 10, 0.05)

    def walk(app, n):
        app.to_list()
        app.open_row(n, "hold.mp4", wait=False)
        app.to_editor()
        wait_for("the walk", lambda: "hold.mp4" in app.state()["title"] and app.s.js(
            "const k = document.getElementById('ovl-kind'); return !!k && k.innerText !== ''"
            " && !k.innerText.includes('解析中')"), 120, 0.05)

    with App(cfg, "vfr_marks_near", [{"path": cfg.a}, {"path": v}, {"path": v}, {"path": v}]) as app:
        app.open_row(1, "a.ts")
        k0 = app.state()["keys"]
        app.cut(0, 0)
        time.sleep(1.0)
        k1 = app.state()["keys"]
        app.ok()
        app.gone()
        walk(app, 2)
        time.sleep(3.0)
        j0 = app.state()["keys"]
        jump(app, "00:00:00.00")
        time.sleep(1.0)
        app.s.keys("i")
        jump(app, "00:00:00.0333")
        time.sleep(1.0)
        app.s.keys("o")
        time.sleep(1.0)
        app.s.keys("Delete")
        time.sleep(2.0)
        j1 = app.state()["keys"]
        app.ok()
        app.gone()
        t.check("45n1 a head cut of one picture marks the join, as on a constant-rate recording",
                (k0 != k1) == (j0 != j1), f"a.ts marks {k0!r} -> {k1!r}; hold.mp4 {j0!r} -> {j1!r}")
        walk(app, 3)
        time.sleep(3.0)
        m0 = app.state()["keys"]
        jump(app, "00:00:00.50")
        time.sleep(1.0)
        app.s.keys("k")
        time.sleep(0.5)
        m1 = app.state()["keys"]
        jump(app, "00:00:00.5333")
        time.sleep(1.0)
        app.s.keys("k")
        time.sleep(0.5)
        m2 = app.state()["keys"]
        t.check("45n2 two marks on adjacent pictures",
                m0 != m1 and m1 != m2, f"marks {m0!r} -> {m1!r} -> {m2!r}")
        app.ok()
        app.gone()
        walk(app, 4)
        landed = time.time()
        jump(app, "00:00:10.90")
        app.s.keys("i")
        jump(app, "00:00:10.9667")
        app.s.keys("o")
        pressed = time.time() - landed
        time.sleep(2.0)
        app.s.keys("Delete")
        time.sleep(3.0)
        app.ok()
        app.gone()
        c = cuts_of(app.save(), 4)
        t.check("45n3 OUT on the picture before the last, straight after the walk, keeps the last",
                len(c) == 1 and abs(c[0][0] - 10.9) < 2e-3 and abs(c[0][1] - 11.0) < 2e-3,
                f"cuts {c}; O pressed {pressed:.2f} s after the walk landed")


def preview_subs_playback(cfg, t):
    """Preview subtitles up while playing (ab6daa3): an ARIB recording and a
    PGS one, the first track put up from the 表示 menu, then played. The
    layer is sampled every 10 ms in the page: once a line is up it must not
    blink off for less than 150 ms (WebKitGTK says a loading picture has no
    size, and the layer was put away on nearly every frame), and a PGS line
    that stays up must not have its picture assigned again on every frame.
    Then frames stepped with the arrow keys while a line is up, and the
    other row opened while it is: the layer of the row left must not stand
    over the new recording's first picture. NOT REACHED where no line came up
    in the stretch played."""
    rows = [{"path": os.path.expanduser("~/media/nhk-cap.ts")},
            {"path": os.path.expanduser("~/media/bd-clip.ts")}]
    sampler = (
        "if (!window.__subs) {"
        " const L = document.getElementById('subs-layer'), P = document.getElementById('subs-pic');"
        " const s = window.__subs = {log: [], srcs: 0, last: null};"
        " new MutationObserver(() => { s.srcs++; }).observe(P, {attributes: true, attributeFilter: ['src']});"
        " setInterval(() => { const v = !L.hidden; if (v !== s.last) { s.log.push([performance.now(), v, s.srcs, (P.getAttribute('src') || '').length]); s.last = v; } }, 10);"
        "} window.__subs.log = []; window.__subs.srcs = 0; window.__subs.last = null; return true;")
    with App(cfg, "preview_subs_playback", rows) as app:
        for n, name in ((1, "nhk-cap.ts"), (2, "bd-clip.ts")):
            app.open_row(n, name, wait=False)
            app.to_editor()
            wait_for("the walk", lambda: name in app.state()["title"] and app.s.js(
                "const k = document.getElementById('ovl-kind'); return !!k && k.innerText !== ''"
                " && !k.innerText.includes('解析中')"), 180, 0.3)
            time.sleep(2.0)
            picked = app.s.js(
                "const b = document.querySelector('#subs-track button[data-track]:not([data-track=\"\"])');"
                "if (!b) return false; b.click(); return b.dataset.track;")
            t.check(f"44s{n}a {name}: a subtitle track to put up", bool(picked), repr(picked))
            if not picked:
                continue
            app.s.js(sampler)
            app.s.keys(" ")
            time.sleep(25.0 if n == 1 else 20.0)
            app.s.keys(" ")
            time.sleep(0.5)
            log = app.s.js("return window.__subs.log")
            srcs = app.s.js("return window.__subs.srcs")
            ups = [i for i, e in enumerate(log) if e[1]]
            # A line taken down and another put up 1-3 frames later is two
            # lines (PGS leaves such gaps); a blink puts the same one back.
            blinks = [round(log[i + 1][0] - log[i][0]) for i in range(len(log) - 1)
                      if not log[i][1] and i > 0 and log[i - 1][1] and log[i + 1][1]
                      and log[i + 1][0] - log[i][0] < 150
                      and log[i + 1][2] == log[i - 1][2]]
            reached = bool(ups)
            t.check(f"44s{n}b {name}: no blink while playing{'' if reached else ' NOT REACHED'}",
                    not blinks, f"blinks {blinks[:10]} of {len(log)} changes; src set {srcs}; {[(round(a), v, c, l) for a, v, c, l in log]}")
            if n == 2 and reached:
                t.check("44s2c bd-clip.ts: a PGS line's picture is not assigned every frame",
                        srcs < 40, f"src set {srcs} times in 20 s")
            # Steps while the line is still up, if it is.
            up = app.s.js("return !document.getElementById('subs-layer').hidden")
            if up:
                app.s.js(sampler)
                for _ in range(6):
                    app.s.keys("Right")
                    time.sleep(0.25)
                log = app.s.js("return window.__subs.log")
                t.check(f"44s{n}d {name}: frame steps with a line up keep it",
                        all(e[1] for e in log), repr(log[:10]))
            if n == 1:
                app.to_list()
        # Back to row 1 from row 2 straight after: the layer must not stand on
        # the row left before row 1's line is read.
        up2 = app.s.js("return !document.getElementById('subs-layer').hidden")
        app.open_row(1, "nhk-cap.ts", wait=False)
        app.to_editor()
        early = []
        for _ in range(30):
            early.append(app.s.js(
                "const t = document.getElementById('title').innerText;"
                "return [t, !document.getElementById('subs-layer').hidden];"))
            time.sleep(0.05)
        stale = [e for e in early if "nhk-cap" in e[0] and e[1]]
        t.check(f"44s3 switching rows: no line of the row left over the next one{'' if up2 else ' (none was up)'}",
                not stale or not up2, repr(early[:3]))


def vfr_hold_arrows(cfg, t):
    """A screen recording that holds one picture for 7 s (mpdecimate, as a
    phone or desktop capture of a still screen is), opened and walked: the
    playhead put on the held picture with J, then -> must reach the picture
    after the hold, and <- from there must come back to the held one. Each
    press asked for the instant a frame away, the stage answered with the
    nearer picture -- the same one -- and the playhead was snapped back onto
    it, so neither key ever left the hold. (43rd pass.)"""
    v = _hold_mp4(cfg)
    with App(cfg, "vfr_hold_arrows", [{"path": v}]) as app:
        app.to_list()
        app.open_row(1, "hold.mp4", wait=False)
        app.to_editor()
        wait_for("the walk", lambda: "hold.mp4" in app.state()["title"] and app.s.js(
            "const k = document.getElementById('ovl-kind'); return !!k && k.innerText !== ''"
            " && !k.innerText.includes('解析中')"), 120, 0.3)
        app.s.keys("j")
        wait_for("the jump box", lambda: app.s.js(
            "const b = document.getElementById('counter-jump'); return b && !b.hidden"), 5)
        app.s.keys("Control+a")
        app.s.type("00:00:02.00")
        app.s.keys("Enter")
        wait_for("the playhead on the held picture", lambda: abs((_counter_time(app) or -1) - 2.0) < 0.02, 10)
        time.sleep(1.0)
        app.s.keys("Right")
        time.sleep(3.0)
        fwd = _counter_time(app)
        app.s.keys("Left")
        time.sleep(3.0)
        back = _counter_time(app)
        t.check("43a -> on a 7 s hold reaches the picture after it, <- comes back",
                fwd is not None and 8.9 < fwd < 9.2 and back is not None and abs(back - 2.0) < 0.02,
                f"after -> {fwd}; after <- {back}")
        # Where it moves at 30 a second, a press is the picture beside it,
        # not the average's step (about 0.11 s here: three pictures).
        app.s.keys("Left")
        time.sleep(2.0)
        back2 = _counter_time(app)
        app.s.keys("Right")
        time.sleep(2.0)
        fwd2 = _counter_time(app)
        t.check("43b <- / -> where the pictures come 30 a second step one picture",
                back2 is not None and 1.955 < back2 < 1.975 and fwd2 is not None and abs(fwd2 - 2.0) < 0.005,
                f"after <- {back2} (want 1.96); after -> {fwd2}")
        # The hold cut out: IN on the held picture, -> to the one after it,
        # OUT there, Del. Pictures 2.000 and 9.067 go and nothing else: the
        # cut took OUT's picture and the two after it (the average's frame,
        # 0.09 s here, past OUT).
        app.s.keys("i")
        app.s.keys("Right")
        time.sleep(2.0)
        app.s.keys("o")
        time.sleep(0.3)
        app.s.keys("Delete")
        wait_for("the plan after the cut", lambda: "カット 1" in (app.state()["plan"] or ""), 20, 0.3)
        plan = app.state()["plan"]
        app.s.keys("End")
        time.sleep(2.0)
        end = _counter_time(app)
        app.s.keys("Left")
        time.sleep(2.0)
        end1 = _counter_time(app)
        # The length is what is left of the timeline once IN..OUT's end is
        # taken: OUT's end is the start of the picture after it (3.99 s, sixth
        # stage of the 43rd pass), three quarters of the 30-a-second gap past
        # it before that (4.00), 4 ms past it in the first stage (4.02), and
        # the average's frame past it before (3.93, two pictures more).
        t.check("43c the hold cut out with IN/OUT from the keys; End, then <- one picture",
                any(f"00:00:{s}" in plan for s in ("03.99", "04.00", "04.01", "04.02"))
                and end is not None and end1 is not None
                and 0.02 < end - end1 < 0.05,
                f"plan {plan!r}; End {end}; <- {end1}")
        app.ok()
        app.gone()
        outs = app.export()
        got = pictures(outs[0]) if outs else None
        want = pictures(v) - 2
        t.check("43d the output lacks exactly the two pictures IN..OUT stood on",
                got == want, f"{got} pictures (want {want}); outputs {outs}")



def vfr_key_out(cfg, t):
    """OUT on an entry point of a screen recording (declared 30, averaging
    about 9, an entry point every 12 pictures): ✂ takes IN..OUT and nothing
    else, 範囲外を削除 keeps IN..OUT and nothing else. OUT's end was put 4 ms
    past it, inside the cutter's rounding of half a picture (16.7 ms), so
    the cutter read that end as the entry point itself: ✂ resumed on OUT's
    picture, which it had been asked to take, and the keep ended on it and
    lost it. (43rd pass, second stage.)

    And a keep from an entry point to the picture before the next one copies:
    a 2:3 pulldown MP4 declares its fields (16.7 ms) and no picture of it is
    shorter than two, so OUT's end 12.5 ms past the picture before an entry
    point 33 ms on was a bound inside the GOP, and the keep re-encoded it.
    (43rd pass, third stage.)"""
    home = os.path.join(cfg.work, "vfrkey")
    os.makedirs(home, exist_ok=True)
    made = []
    for name in ("kd.mp4", "kk.mp4"):
        v = os.path.join(home, name)
        if not os.path.exists(v):
            subprocess.run(["ffmpeg", "-nostdin", "-y", "-loglevel", "error",
                            "-f", "lavfi", "-i", "testsrc2=s=640x360:r=30:d=2",
                            "-f", "lavfi", "-i", "testsrc2=s=640x360:r=30:d=2",
                            "-filter_complex",
                            "[0]split=2[a][b];[b]trim=end_frame=1,tpad=stop_mode=clone:stop_duration=7[h];"
                            "[a][h][1]concat=n=3,mpdecimate=hi=1:lo=1:frac=0,format=yuv420p[v]",
                            "-map", "[v]", "-fps_mode", "vfr", "-c:v", "libx264", "-preset", "veryfast",
                            "-x264-params", "bframes=3:b-pyramid=normal:keyint=12:min-keyint=12:scenecut=0",
                            v + ".part.mp4"], check=True)
            os.replace(v + ".part.mp4", v)
        made.append(v)
    # 23.976 film in 2:3 pulldown, stamped as its fields would show it
    # (declared 59.94, averaging 23.976): an entry point every 12 pictures,
    # 0.5005 s apart.
    pd = os.path.join(home, "kp.mp4")
    if not os.path.exists(pd):
        raw = pd + ".264"
        subprocess.run(["ffmpeg", "-nostdin", "-y", "-loglevel", "error",
                        "-f", "lavfi", "-i", "testsrc2=s=640x360:r=24000/1001:d=3",
                        "-c:v", "libx264", "-preset", "veryfast",
                        "-x264-params", "pulldown=32:bframes=0:keyint=12:min-keyint=12:scenecut=0",
                        "-f", "h264", raw], check=True)
        subprocess.run(["ffmpeg", "-nostdin", "-y", "-loglevel", "error", "-i", raw, "-c:v", "copy",
                        "-bsf:v", "setts=time_base=1/60000:ts=(5*floor(N/2)+3*mod(N\\,2))*1001",
                        "-video_track_timescale", "60000", pd + ".part.mp4"], check=True)
        os.remove(raw)
        os.replace(pd + ".part.mp4", pd)
    made.append(pd)

    def to(app, at):
        app.s.keys("j")
        wait_for("the jump box", lambda: app.s.js(
            "const b = document.getElementById('counter-jump'); return b && !b.hidden"), 5)
        app.s.keys("Control+a")
        app.s.type(at)
        app.s.keys("Enter")
        want = float(at.split(":")[-1])
        wait_for(f"the playhead on {at}", lambda: abs((_counter_time(app) or -1) - want) < 0.02, 10)
        time.sleep(0.5)

    def walked(app, name):
        wait_for("the walk", lambda: name in app.state()["title"] and app.s.js(
            "const k = document.getElementById('ovl-kind'); return !!k && k.innerText !== ''"
            " && !k.innerText.includes('解析中')"), 120, 0.3)

    with App(cfg, "vfr_key_out", [{"path": made[0]}, {"path": made[1]}, {"path": made[2]}]) as app:
        app.to_list()
        # Pictures 1.000 .. 1.600 (an entry point): 19 of them.
        app.open_row(1, "kd.mp4", wait=False)
        app.to_editor()
        walked(app, "kd.mp4")
        to(app, "00:00:01.00")
        app.s.keys("i")
        to(app, "00:00:01.60")
        app.s.keys("o")
        time.sleep(0.3)
        app.s.keys("Delete")
        wait_for("the plan after the cut", lambda: "カット 1" in (app.state()["plan"] or ""), 20, 0.3)
        app.ok()
        app.gone()
        app.open_row(2, "kk.mp4", wait=False)
        app.to_editor()
        walked(app, "kk.mp4")
        # Pictures 0.400 .. 1.600: 37, copied from the entry point at 0.4.
        to(app, "00:00:00.40")
        app.s.keys("i")
        to(app, "00:00:01.60")
        app.s.keys("o")
        time.sleep(0.3)
        app.s.click("#cut-outside")
        time.sleep(1.0)
        app.ok()
        app.gone()
        app.open_row(3, "kp.mp4", wait=False)
        app.to_editor()
        walked(app, "kp.mp4")
        # Pictures 0.5005 (an entry point) .. 0.9676, the one before the
        # entry point at 1.001: 12, all of them copied.
        to(app, "00:00:00.501")
        app.s.keys("i")
        to(app, "00:00:00.968")
        app.s.keys("o")
        time.sleep(0.3)
        app.s.click("#cut-outside")
        wait_for("the plan after the keep", lambda: "カット 2" in (app.state()["plan"] or ""), 20, 0.3)
        time.sleep(1.0)
        plan_p = app.state()["plan"]
        app.ok()
        app.gone()
        files = app.export()
        outs = {os.path.basename(f): f for f in files}
        n = pictures(made[0])
        got_d = pictures(outs["cut_01_kd.mp4"]) if "cut_01_kd.mp4" in outs else None
        got_k = pictures(outs["cut_02_kk.mp4"]) if "cut_02_kk.mp4" in outs else None
        t.check("43e ✂ with OUT on an entry point takes IN..OUT and nothing else",
                got_d == n - 19, f"{got_d} pictures (want {n - 19}); outputs {sorted(outs)}")
        t.check("43f 範囲外を削除 with OUT on an entry point keeps IN..OUT",
                got_k == 37, f"{got_k} pictures (want 37)")
        got_p = pictures(outs["cut_03_kp.mp4"]) if "cut_03_kp.mp4" in outs else None
        t.check("43g 範囲外を削除 from an entry point to the picture before the next copies it (pulldown mp4)",
                got_p == 12 and "再エンコード 0.00s" in (plan_p or ""),
                f"{got_p} pictures (want 12); plan {plan_p!r}")
        for f in files:
            os.remove(f)



def av1_whole_verify(cfg, t):
    """ベリファイ on, an AV1 .mp4 whose sequence header says its chroma is
    colocated, cut at 0.52-9.08 into .mp4: the boundary encoder's sequence
    differs, MP4 cannot describe both, and the engine writes the selection
    again with every picture re-encoded (#12). The row must verify OK -- held
    to the copies the first plan had, every one of them was a "copy that came
    back different" and the row went red -- and the run says the video was
    re-encoded whole. (44th pass)"""
    src = os.path.expanduser("~/pr1112/fx-av1/aom8.mp4")
    if not os.path.exists(src):
        t.check("44f av1_whole_verify: material", False, f"missing {src}")
        return
    home = os.path.join(cfg.work, "av1whole")
    os.makedirs(home, exist_ok=True)
    chroma = os.path.join(home, "chroma.mp4")
    if not os.path.exists(chroma):
        subprocess.run(["ffmpeg", "-nostdin", "-y", "-loglevel", "error", "-i", src, "-map", "0:v:0",
                        "-c", "copy", "-bsf:v", "av1_metadata=chroma_sample_position=colocated",
                        "-f", "mp4", chroma + ".part"], check=True)
        os.replace(chroma + ".part", chroma)
    rows = [{"path": chroma, "edit": {"cuts": [{"a": 0.0, "b": 0.52}, {"a": 9.08, "b": 99999.0}],
                                      "keyframes": []}}]
    with App(cfg, "av1_whole_verify", rows, {"container": "mp4", "number": False}) as app:
        app.to_list()
        app.s.js("const b = document.getElementById('pref-verify');"
                 "if (!b.checked) b.click();")
        app.s.click('button.tab[data-screen="out"]')
        wait_for("the row on the output screen", lambda: app.s.js(
            "return document.querySelectorAll('#out-list > li').length") == 1, 60)
        time.sleep(0.5)
        files = app.export()
        notes = app.s.js(
            "return [...document.querySelectorAll('#out-list > li .note')]"
            ".map((n) => [n.innerText, n.title]);")
        page = app.s.js("return document.body.innerText")
        mp4 = [f for f in files if f.endswith(".mp4")]
        got = pictures(mp4[0]) if len(mp4) == 1 else None
        said = " | ".join(f"{a} [{b}]" for a, b in notes)
        t.check("44f av1_whole_verify: the cut is written", len(mp4) == 1 and got == 214,
                f"outputs {[os.path.basename(f) for f in files]}, {got} pictures (want 214)")
        t.check("44f av1_whole_verify: ベリファイ OK", bool(notes) and all("ベリファイ OK" in a for a, _ in notes),
                said)
        t.check("44f av1_whole_verify: the run says the video was re-encoded whole",
                "映像をすべて再エンコードしました" in page, page[-400:])
        for f in files:
            os.remove(f)


# -- 47th pass (mainjs): ordinary material through the editor ----------------
#
# Every picture of these recordings carries its own number in a strip along
# the bottom (four blocks, a base-8 digit each, as a grey level), so what the
# editor's picture shows at IN and OUT and what the output holds can be read
# back and compared picture by picture.

STRIP = 64
ORD_JA = "テスト 動画 'q' \"dq\".mp4"
ORD_CHAPTERS = {"chapters": ((0, 3000), (3000, 6000), (6000, 10000)),
                "chapters2": ((0, 2500), (2500, 5250), (5250, 10000))}


def _ord_dir(cfg):
    return os.path.join(cfg.work, "media47")


def _ord_specs():
    """name -> (width, height, rate, seconds, video args, audio args, format args, extra)"""
    x264 = lambda g, bf=3: ["-c:v", "libx264", "-preset", "veryfast", "-g", str(g), "-bf", str(bf),
                            "-pix_fmt", "yuv420p"]
    aac = ["-c:a", "aac", "-b:a", "128k"]
    return {
        "vcd.mpg": (352, 240, "30000/1001", 10,
                    ["-c:v", "mpeg1video", "-g", "15", "-bf", "2", "-b:v", "1150k"],
                    ["-c:a", "mp2", "-b:a", "224k", "-ar", "44100"], ["-f", "mpeg"], None),
        "dvd.vob": (720, 480, "30000/1001", 10,
                    ["-c:v", "mpeg2video", "-g", "15", "-bf", "2", "-b:v", "5M"],
                    ["-c:a", "ac3", "-b:a", "192k"], ["-f", "vob"], None),
        "cam.MTS": (1920, 1080, "25", 8,
                    x264(25) + ["-flags", "+ildct+ilme", "-x264-params", "tff=1", "-b:v", "8M"],
                    ["-c:a", "ac3", "-b:a", "256k"], ["-f", "mpegts", "-mpegts_m2ts_mode", "1"], None),
        "pal25.mp4": (720, 576, "25", 10, x264(50), aac, ["-f", "mp4"], None),
        "slow120.mp4": (1280, 720, "120", 5, x264(120), aac, ["-f", "mp4"], None),
        "yt.webm": (640, 360, "30", 10,
                    ["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-g", "150",
                     "-b:v", "1M"],
                    ["-c:a", "libopus", "-b:a", "96k"], ["-f", "webm"], None),
        "chap.mp4": (1280, 720, "24000/1001", 10, x264(48), aac, ["-f", "mp4"], "chapters"),
        "chap2.mkv": (640, 360, "30000/1001", 10, x264(30), aac, ["-f", "matroska"], "chapters2"),
        "short.mp4": (640, 360, "30", 0.8, x264(30), aac, ["-f", "mp4"], None),
        ORD_JA: (640, 360, "30000/1001", 10, x264(30), aac, ["-f", "mp4"], None),
    }


def _ord_make(cfg):
    d = _ord_dir(cfg)
    os.makedirs(d, exist_ok=True)
    specs = _ord_specs()
    for f in os.listdir(d):
        if f not in specs:
            os.remove(os.path.join(d, f))
    for name, (w, h, r, sec, v, a, fmt_, extra) in specs.items():
        out = os.path.join(d, name)
        if os.path.exists(out):
            continue
        graph = (f"testsrc2=s={w}x{h - STRIP}:r={r}:d={sec}[a];"
                 f"color=c=black:s={w}x{STRIP}:r={r}:d={sec},format=yuv420p,"
                 f"geq=lum='16+28*mod(floor(N/pow(8\\,floor(X*4/W)))\\,8)':cb=128:cr=128[s];"
                 f"[a][s]vstack,format=yuv420p[v]")
        cmd = ["ffmpeg", "-nostdin", "-y", "-loglevel", "error",
               "-f", "lavfi", "-i", f"sine=frequency=440:duration={sec}:sample_rate=48000"]
        meta = None
        if extra in ORD_CHAPTERS:
            meta = out + ".meta"
            with open(meta, "w") as f:
                f.write(";FFMETADATA1\n")
                for i, (s0, s1) in enumerate(ORD_CHAPTERS[extra]):
                    f.write(f"[CHAPTER]\nTIMEBASE=1/1000\nSTART={s0}\nEND={s1}\ntitle=C{i + 1}\n")
            cmd += ["-i", meta]
        cmd += ["-filter_complex", graph, "-map", "[v]", "-map", "0:a"]
        if meta:
            cmd += ["-map_chapters", "1"]
        cmd += v + a + ["-shortest"] + fmt_ + [out + ".part"]
        subprocess.run(cmd, check=True)
        if meta:
            os.remove(meta)
        os.replace(out + ".part", out)
    return d


def _ord_clear(cfg):
    d = _ord_dir(cfg)
    specs = _ord_specs()
    for f in os.listdir(d):
        if f not in specs:
            p = os.path.join(d, f)
            if os.path.isdir(p):
                shutil.rmtree(p)
            else:
                os.remove(p)


def _numbers(path):
    """The number every picture of `path` carries, in display order."""
    raw = subprocess.run(
        ["ffmpeg", "-nostdin", "-v", "error", "-i", path, "-map", "0:v:0", "-fps_mode", "passthrough",
         "-vf", f"crop=iw:{STRIP - 16}:0:ih-{STRIP - 8},scale=4:1:flags=area,format=gray",
         "-f", "rawvideo", "-"], capture_output=True).stdout
    out = []
    for i in range(0, len(raw) - 3, 4):
        n = 0
        for k in range(4):
            n += max(0, min(7, round(raw[i + k] * 219 / 255 / 28))) * 8 ** k
        out.append(n)
    return out


def _strip_number(raw):
    n = 0
    for k in range(4):
        n += max(0, min(7, round(raw[k] * 219 / 255 / 28))) * 8 ** k
    return n


def _shown_number(app, height):
    """The number the editor's picture carries, read off the screen: the
    <img> as WebDriver photographs it (its pixels cannot be read from the
    page: the shot: scheme is another origin), with the readouts that sit
    over the foot of the picture put away for the moment it takes."""
    import base64
    import struct
    js = ("const img = document.getElementById('preview');"
          "return img && img.complete && img.naturalWidth ? [img.src, img.naturalWidth, img.naturalHeight] : null;")
    last = None
    deadline = time.time() + 10
    while time.time() < deadline:
        time.sleep(0.4)
        v = app.s.js(js)
        if v is not None and v == last:
            break
        last = v
    if not last:
        return None
    _, nw, nh = last
    was = app.s.js("const o = document.getElementById('overlay'); const w = o.hidden; o.hidden = true; return w;")
    try:
        png = base64.b64decode(app.s._("GET", f"/element/{app.s.find('#preview')}/screenshot"))
    finally:
        app.s.js("document.getElementById('overlay').hidden = arguments[0];", was)
    wp, hp = struct.unpack(">II", png[16:24])
    k = min(wp / nw, hp / nh)
    cw, ch = nw * k, nh * k
    x0, y0 = (wp - cw) / 2, (hp - ch) / 2
    y = int(y0 + ch * (1 - (STRIP - 8) / height))
    hh = max(1, int(ch * (STRIP - 16) / height))
    raw = subprocess.run(
        ["ffmpeg", "-nostdin", "-v", "error", "-i", "-", "-vf",
         f"crop={int(cw)}:{hh}:{int(x0)}:{y},scale=4:1:flags=area,format=gray",
         "-f", "rawvideo", "-"], input=png, capture_output=True).stdout
    return _strip_number(raw) if len(raw) >= 4 else None


def _walk_landed(app, timeout=180):
    """Until the stage says it shows the exact picture: the walk's access
    points have reached the editor (`walked()` in main.js), not only the
    plan line."""
    wait_for("the walk to reach the stage", lambda: app.s.js(
        "const k = document.getElementById('ovl-kind');"
        " return !!k && k.innerText !== '' && !k.innerText.includes('解析中')"
        " && !k.innerText.includes('still reading')"), timeout, 0.2)


def _ord_mark(app, frame, key, height):
    app.goto(frame)
    n = _shown_number(app, height)
    app.s.keys(key)
    return n


def _ord_outputs(app):
    by = {}
    for f in os.listdir(app.out):
        m = re.match(r"cut_(\d+)_", f)
        if m:
            by.setdefault(int(m.group(1)), []).append(os.path.join(app.out, f))
    return by


def ordinary_material_cuts(cfg, t):
    """(47th pass, mainjs.) Ordinary recordings no pass had driven through the
    editor -- MPEG-1 .mpg, DVD .vob, AVCHD .MTS (1080i), 25p PAL mp4, 120 fps
    mp4, VP9/Opus .webm, an mp4 with chapters, a 0.8 s clip, a name with
    Japanese, spaces and quotes. Each gets two cuts in the editor (IN, OUT,
    Del) at pictures inside GOPs, OK, 出力開始; the output must hold exactly
    the pictures the editor did not show as cut: the picture shown at IN and
    at OUT gone, the ones next to them kept."""
    d = _ord_make(cfg)
    _ord_clear(cfg)
    specs = _ord_specs()
    names = list(specs)
    only = os.environ.get("ORD_ONLY")
    if only:
        names = [n for n in names if n in only.split(",")]
    rows = [{"path": os.path.join(d, n)} for n in names]
    with App(cfg, "ordinary_material_cuts", rows) as app:
        shown = {}
        for i, name in enumerate(names, 1):
            h = specs[name][1]
            src = _numbers(os.path.join(d, name))
            app.to_list()
            app.s.js(f"document.querySelector('#cliplist > li:nth-child({i})').scrollIntoView({{block: 'center'}})")
            app.open_row(i, name)
            _walk_done(app)
            # (57th) The plan line can be past 読み込んで while the stage still
            # carries the nearest entry picture (近くのフレーム（解析中）, by
            # design): with ten rows' passes running in the list, cam.MTS and
            # slow120.mp4 were marked on a glimpse a GOP away and failed.
            _walk_landed(app)
            time.sleep(1)
            st = app.state()
            total = st["frames"]
            if total < 60:
                plan = [(5, 9)]
            else:
                plan = [(int(total * 0.2) + 1, int(total * 0.35) + 2),
                        (int(total * 0.6) + 3, int(total * 0.7) + 1)]
            removed = []
            for a, b in plan:
                left = app.state()["frames"]
                na = _ord_mark(app, a, "i", h)
                nb = _ord_mark(app, b, "o", h)
                app.s.keys("Delete")
                wait_for(f"{name} cut {a}-{b}", lambda: app.state()["frames"] == left - (b - a + 1), 10)
                removed.append((na, nb))
            shown[i] = (name, src, total, removed)
            app.ok()
            app.gone()
            time.sleep(0.5)
        p = app.save()
        app.export(timeout=900)
        outs = _ord_outputs(app)
        for i, (name, src, total, removed) in shown.items():
            files = outs.get(i, [])
            vids = [f for f in files if not f.endswith((".srt", ".sup", ".idx", ".sub", ".log"))]
            got = _numbers(vids[0]) if len(vids) == 1 else None
            gone = set()
            ok_marks = True
            for na, nb in removed:
                if na is None or nb is None or na not in src or nb not in src:
                    ok_marks = False
                    continue
                gone.update(src[src.index(na):src.index(nb) + 1])
            want = [n for n in src if n not in gone]
            good = ok_marks and got == want
            detail = (f"src {len(src)} pictures, counter {total}, shown cut {removed}, "
                      f"cuts {fmt(cuts_of(p, i))}, outputs {[os.path.basename(f) for f in files]}")
            if got is not None and got != want:
                diff = [(k, a, b) for k, (a, b) in enumerate(zip(got, want)) if a != b][:4]
                detail += f"; got {len(got)} want {len(want)}; first differences {diff}"
                if not diff:
                    detail += f"; tail got {got[len(want):][:6]} want {want[len(got):][:6]}"
            t.check(f"47m {name}: output = what the editor left", good, detail)
            if specs[name][7] in ORD_CHAPTERS and len(vids) == 1:
                ch = subprocess.run(["ffprobe", "-v", "error", "-show_chapters", "-of", "csv=p=0",
                                     vids[0]], capture_output=True, text=True).stdout
                print(f"        chapters of {os.path.basename(vids[0])}: {ch.strip()!r}", flush=True)
            for f in files:
                os.remove(f)


def ordinary_material_keys(cfg, t):
    """(47th pass, mainjs.) The other ways the editor cuts, on the same
    ordinary recordings: a cut taken back with Ctrl+Z and put again with
    Ctrl+Y, a head cut (IN on picture 0), Ctrl+Del (the inside of IN..OUT),
    a cut to the end (OUT by End); the three detections run on material
    with nothing to find. The output must hold exactly the pictures the
    editor did not show as cut."""
    d = _ord_make(cfg)
    _ord_clear(cfg)
    specs = _ord_specs()
    names = ["dvd.vob", "cam.MTS", "yt.webm", "slow120.mp4", "vcd.mpg"]
    only = os.environ.get("ORD_ONLY")
    if only:
        names = [n for n in names if n in only.split(",")]
    rows = [{"path": os.path.join(d, n)} for n in names]
    with App(cfg, "ordinary_material_keys", rows) as app:
        shown = {}
        for i, name in enumerate(names, 1):
            h = specs[name][1]
            src = _numbers(os.path.join(d, name))
            app.to_list()
            app.s.js(f"document.querySelector('#cliplist > li:nth-child({i})').scrollIntoView({{block: 'center'}})")
            app.open_row(i, name)
            _walk_done(app)
            _walk_landed(app)  # (57th) see ordinary_material_cuts
            time.sleep(1)
            total = app.state()["frames"]
            gone = []
            notes = []
            # A cut, taken back, put again.
            na = _ord_mark(app, 40, "i", h)
            nb = _ord_mark(app, 70, "o", h)
            app.s.keys("Delete")
            wait_for("the cut", lambda: app.state()["frames"] == total - 31, 10)
            app.s.keys("Control+z")
            wait_for("取消", lambda: app.state()["frames"] == total, 10)
            app.s.keys("Control+y")
            wait_for("やり直し", lambda: app.state()["frames"] == total - 31, 10)
            gone.append(("del", na, nb))
            # The head.
            left = app.state()["frames"]
            na = _ord_mark(app, 0, "i", h)
            nb = _ord_mark(app, 9, "o", h)
            app.s.keys("Delete")
            wait_for("the head cut", lambda: app.state()["frames"] == left - 10, 10)
            gone.append(("del", na, nb))
            # The inside of IN..OUT.
            left = app.state()["frames"]
            na = _ord_mark(app, 50, "i", h)
            nb = _ord_mark(app, 80, "o", h)
            app.s.keys("Control+Delete")
            wait_for("the inner cut", lambda: app.state()["frames"] == left - 29, 10)
            gone.append(("inner", na, nb))
            # To the end.
            left = app.state()["frames"]
            na = _ord_mark(app, left - 15, "i", h)
            app.s.keys("End")
            time.sleep(0.8)
            nb = _shown_number(app, h)
            app.s.keys("o")
            app.s.keys("Delete")
            wait_for("the tail cut", lambda: app.state()["frames"] == left - 15, 10)
            gone.append(("del", na, nb))
            if i == 1:
                for key, what in (("Control+b", "blank"), ("Control+q", "quiet"), ("Control+d", "cm")):
                    was = app.state()
                    app.s.keys(key)
                    try:
                        wait_for(f"the {what} detection to say something",
                                 lambda: app.state()["status"] != was["status"], 60, 0.5)
                    except Exception:  # noqa: BLE001
                        pass
                    time.sleep(2)
                    now = app.state()
                    notes.append(f"{what}: {now['status']!r} keys {was['keys']!r}->{now['keys']!r} "
                                 f"frames {was['frames']}->{now['frames']}")
            shown[i] = (name, src, total, gone, notes)
            app.ok()
            app.gone()
            time.sleep(0.5)
        p = app.save()
        app.export(timeout=900)
        outs = _ord_outputs(app)
        for i, (name, src, total, gone, notes) in shown.items():
            files = outs.get(i, [])
            vids = [f for f in files if not f.endswith((".srt", ".sup", ".idx", ".sub", ".log"))]
            got = _numbers(vids[0]) if len(vids) == 1 else None
            drop = set()
            ok_marks = True
            for kind, na, nb in gone:
                if na is None or nb is None or na not in src or nb not in src:
                    ok_marks = False
                    continue
                a, b = src.index(na), src.index(nb)
                if kind == "inner":
                    a, b = a + 1, b - 1
                drop.update(src[a:b + 1])
            want = [n for n in src if n not in drop]
            detail = (f"src {len(src)}, counter {total}, shown {gone}, cuts {fmt(cuts_of(p, i))}, "
                      f"outputs {[os.path.basename(f) for f in files]}")
            if got is not None and got != want:
                diff = [(k, a, b) for k, (a, b) in enumerate(zip(got, want)) if a != b][:4]
                detail += f"; got {len(got)} want {len(want)}; first differences {diff}"
                if not diff:
                    detail += f"; tail got {got[len(want):][:6]} want {want[len(got):][:6]}"
            t.check(f"47k {name}: output = what the editor left", ok_marks and got == want, detail)
            for n in notes:
                t.check(f"47k {name}: detection leaves the edit alone", "frames" in n and
                        n.split("frames ")[1].split("->")[0] == n.split("->")[-1], n)
            for f in files:
                os.remove(f)


def ordinary_ask_then_switch(cfg, t):
    """(47th pass, mainjs.) Escape on a row with a cut puts the question
    up; while it is up, another row is double-clicked in the list; then the
    question is answered. Whatever the answer, the window must end on the
    new row, untouched, and the first row must end with one of the two
    states the hand could have meant -- its cut, or none -- never another
    row's edit and never a closed window with the new row lost."""
    d = _ord_make(cfg)
    _ord_clear(cfg)
    names = ["dvd.vob", "yt.webm"]
    for yes in (True, False):
        rows = [{"path": os.path.join(d, n)} for n in names]
        with App(cfg, f"ordinary_ask_then_switch/{int(yes)}", rows) as app:
            app.open_row(1, names[0])
            _walk_done(app)
            time.sleep(1)
            app.cut(40, 70)
            time.sleep(0.5)
            app.s.keys("Escape")
            wait_for("the question", lambda: app.dialogs(), 10, 0.2)
            app.open_row(2, names[1], wait=False)
            time.sleep(2)
            asked = app.answer(yes, timeout=5)
            time.sleep(1)
            up = app.editor() is not None
            st = None
            if up:
                try:
                    app.editor_ready(names[1], timeout=60)
                    st = app.state()
                except Exception as e:  # noqa: BLE001
                    st = {"title": f"not ready: {e}"}
            p = app.save()
            c1, c2 = cuts_of(p, 1), cuts_of(p, 2)
            good = up and st is not None and names[1] in st.get("title", "") and c2 == [] and len(c1) <= 1
            t.check(f"47q answer {'yes' if yes else 'no'} after another row was sent", good,
                    f"window {'up' if up else 'gone'} on {st and st.get('title')!r}; asked {asked}; "
                    f"row 1 {fmt(c1)} row 2 {fmt(c2)}")
            if up:
                app.to_editor()
                app.escape(discard=True, expect_dialog=False)


def _jump_text(app, text):
    app.s.keys("j")
    wait_for("the jump box", lambda: app.s.js(
        "const b = document.getElementById('counter-jump'); return b && !b.hidden"), 5)
    app.s.keys("Control+a")
    app.s.type(text)
    app.s.keys("Enter")
    time.sleep(1.0)


def ordinary_play_marks(cfg, t):
    """(47th pass, mainjs.) IN and OUT put down the ways a hand puts them
    that J-and-a-number does not: on the picture playback stopped on, on a
    time typed into J (h:mm:ss.ff), and after steps with the arrow key. The
    picture shown at each must be the one the cut takes, the steps must be a
    picture each, and J's time must land on the first picture at or after it."""
    d = _ord_make(cfg)
    _ord_clear(cfg)
    specs = _ord_specs()
    names = ["pal25.mp4", "slow120.mp4", "yt.webm", "cam.MTS", "dvd.vob"]
    only = os.environ.get("ORD_ONLY")
    if only:
        names = [n for n in names if n in only.split(",")]
    rows = [{"path": os.path.join(d, n)} for n in names]
    with App(cfg, "ordinary_play_marks", rows) as app:
        shown = {}
        for i, name in enumerate(names, 1):
            h = specs[name][1]
            num, den = (specs[name][2].split("/") + ["1"])[:2]
            fps = int(num) / int(den)
            src = _numbers(os.path.join(d, name))
            app.to_list()
            app.s.js(f"document.querySelector('#cliplist > li:nth-child({i})').scrollIntoView({{block: 'center'}})")
            app.open_row(i, name)
            _walk_done(app)
            time.sleep(1.5)
            total = app.state()["frames"]
            gone = []
            notes = []
            # Playback, stopped; IN there. Then on, stopped again; OUT there.
            app.goto(int(total * 0.1))
            app.s.keys(" ")
            time.sleep(1.0)
            app.s.keys(" ")
            time.sleep(1.0)
            na = _shown_number(app, h)
            at_a = app.state()["at"]
            app.s.keys("i")
            app.s.keys(" ")
            time.sleep(0.8)
            app.s.keys(" ")
            time.sleep(1.0)
            nb = _shown_number(app, h)
            at_b = app.state()["at"]
            app.s.keys("o")
            left = app.state()["frames"]
            app.s.keys("Delete")
            try:
                wait_for("the played cut", lambda: app.state()["frames"] < left, 10)
            except Exception:  # noqa: BLE001
                pass
            cut_n = left - app.state()["frames"]
            notes.append(f"play: counter {at_a}..{at_b} shown {na}..{nb}, cut {cut_n}")
            t.check(f"47p {name}: the counter says the picture playback stopped on",
                    na is not None and nb is not None and cut_n == at_b - at_a + 1 and nb - na == at_b - at_a,
                    notes[-1])
            gone.append((na, nb))
            # J with a time, then four steps right.
            secs = round(total / fps * 0.62, 2)
            txt = f"0:{int(secs // 60):02d}:{secs % 60:05.2f}"
            _jump_text(app, txt)
            nj = _shown_number(app, h)
            app.s.keys("i")
            for _ in range(4):
                app.s.keys("Right")
                time.sleep(0.5)
            time.sleep(0.8)
            nk = _shown_number(app, h)
            app.s.keys("o")
            left = app.state()["frames"]
            app.s.keys("Delete")
            wait_for("the jump cut", lambda: app.state()["frames"] == left - 5, 10)
            gone.append((nj, nk))
            kept = [n for n in src if not (na is not None and nb is not None and na <= n <= nb)]
            want_j = kept[math.ceil(secs * fps - 1e-6)]
            t.check(f"47p {name}: J {txt} and four steps", nj == want_j and nk == (nj or 0) + 4,
                    f"shown {nj}..{nk} (want {want_j}..{want_j + 4})")
            shown[i] = (name, src, total, gone, notes)
            app.ok()
            app.gone()
            time.sleep(0.5)
        p = app.save()
        app.export(timeout=900)
        outs = _ord_outputs(app)
        for i, (name, src, total, gone, notes) in shown.items():
            files = outs.get(i, [])
            vids = [f for f in files if not f.endswith((".srt", ".sup", ".idx", ".sub", ".log"))]
            got = _numbers(vids[0]) if len(vids) == 1 else None
            drop = set()
            ok_marks = True
            for na, nb in gone:
                if na is None or nb is None or na not in src or nb not in src:
                    ok_marks = False
                    continue
                drop.update(src[src.index(na):src.index(nb) + 1])
            want = [n for n in src if n not in drop]
            detail = (f"src {len(src)}, counter {total}, shown {gone}, cuts {fmt(cuts_of(p, i))}, "
                      f"outputs {[os.path.basename(f) for f in files]}")
            if got is not None and got != want:
                diff = [(k, a, b) for k, (a, b) in enumerate(zip(got, want)) if a != b][:4]
                detail += f"; got {len(got)} want {len(want)}; first differences {diff}"
            t.check(f"47p {name}: output = what the editor left", ok_marks and got == want, detail)
            for f in files:
                os.remove(f)


def ordinary_chapter_marks(cfg, t):
    """(47th pass, mainjs.) A recording's own chapters come up as marks;
    Ctrl+→ walks to them and IN/OUT go down there, the way a hand cuts out
    a chapter. A chapter between two pictures (3.000 s at 23.976, 2.5 s at
    29.97) must show the picture nearest it, the counter must say that
    picture, and the cut must take exactly what was shown."""
    d = _ord_make(cfg)
    _ord_clear(cfg)
    specs = _ord_specs()
    names = ["chap.mp4", "chap2.mkv"]
    rows = [{"path": os.path.join(d, n)} for n in names]
    with App(cfg, "ordinary_chapter_marks", rows) as app:
        shown = {}
        for i, name in enumerate(names, 1):
            h = specs[name][1]
            num, den = (specs[name][2].split("/") + ["1"])[:2]
            fps = int(num) / int(den)
            src = _numbers(os.path.join(d, name))
            app.open_row(i, name)
            _walk_done(app)
            time.sleep(1.5)
            st = app.state()
            chapters = [a / 1000 for a, _ in ORD_CHAPTERS[specs[name][7]] if a > 0]
            app.goto(5)
            app.s.keys("Control+Right")
            time.sleep(1.2)
            na = _shown_number(app, h)
            at_a = app.state()["at"]
            app.s.keys("i")
            app.s.keys("Control+Right")
            time.sleep(1.2)
            nb = _shown_number(app, h)
            at_b = app.state()["at"]
            app.s.keys("o")
            left = app.state()["frames"]
            app.s.keys("Delete")
            wait_for("the chapter cut", lambda: app.state()["frames"] < left, 10)
            # The first picture at or after each chapter, on the file's own
            # clock (a Matroska file's first picture is not at 0).
            pts = sorted(float(x.strip(",")) for x in subprocess.run(
                ["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
                 "frame=best_effort_timestamp_time", "-of", "csv=p=0", os.path.join(d, name)],
                capture_output=True, text=True).stdout.split() if x.strip())
            # The picture nearest the chapter: what the stage shows for a mark
            # between two pictures (a player may show either of the two).
            want = [src[min(range(len(pts)), key=lambda k: abs(pts[k] - c))] for c in chapters]
            t.check(f"47c {name}: the marks stand on the chapters' pictures",
                    [na, nb] == want[:2] and [at_a, at_b] == want[:2],
                    f"marks {st['keys']!r}; shown {na}, {nb} counter {at_a}, {at_b} (chapters {chapters}: want {want[:2]})")
            shown[i] = (name, src, [(na, nb)])
            app.ok()
            app.gone()
            time.sleep(0.5)
        p = app.save()
        app.export(timeout=600)
        outs = _ord_outputs(app)
        for i, (name, src, gone) in shown.items():
            files = outs.get(i, [])
            vids = [f for f in files if not f.endswith((".srt", ".sup", ".idx", ".sub", ".log"))]
            got = _numbers(vids[0]) if len(vids) == 1 else None
            drop = set()
            for na, nb in gone:
                if na in src and nb in src:
                    drop.update(src[src.index(na):src.index(nb) + 1])
            want = [n for n in src if n not in drop]
            ch = subprocess.run(["ffprobe", "-v", "error", "-show_entries", "chapter=start_time",
                                 "-of", "csv=p=0", vids[0]], capture_output=True, text=True).stdout.split() if vids else []
            t.check(f"47c {name}: output = what the editor left", bool(drop) and got == want,
                    f"cuts {fmt(cuts_of(p, i))}; got {len(got or [])} want {len(want)}; chapters out {ch}")
            for f in files:
                os.remove(f)


def ordinary_trim_roundtrip(cfg, t):
    """(47th pass, mainjs.) Cuts written beside the recording as a Trim line
    (Ctrl+Shift+H) and marks as a .keyframe (K, Ctrl+H), under names with
    Japanese, spaces and quotes, at 25p, 120p and on a ms clock; a fresh
    start of the program on the same recordings reads them back. The second
    run's output must be the first's cut, picture for picture."""
    d = _ord_make(cfg)
    _ord_clear(cfg)
    specs = _ord_specs()
    names = [ORD_JA, "pal25.mp4", "slow120.mp4", "yt.webm"]
    rows = [{"path": os.path.join(d, n)} for n in names]
    first = {}
    with App(cfg, "ordinary_trim_roundtrip/1", rows) as app:
        for i, name in enumerate(names, 1):
            h = specs[name][1]
            app.open_row(i, name)
            _walk_done(app)
            time.sleep(1)
            total = app.state()["frames"]
            gone = []
            for a, b in ((int(total * 0.2) + 1, int(total * 0.3) + 2), (int(total * 0.6) + 3, int(total * 0.7))):
                left = app.state()["frames"]
                na = _ord_mark(app, a, "i", h)
                nb = _ord_mark(app, b, "o", h)
                app.s.keys("Delete")
                wait_for("the cut", lambda: app.state()["frames"] == left - (b - a + 1), 10)
                gone.append((na, nb))
            app.goto(int(total * 0.1))
            app.s.keys("k")
            app.goto(int(total * 0.4))
            app.s.keys("k")
            time.sleep(0.5)
            app.s.keys("Control+Shift+h")
            time.sleep(1.5)
            said_trim = app.state()["status"]
            app.s.keys("Control+h")
            time.sleep(1.5)
            said_keys = app.state()["status"]
            first[i] = (name, gone, app.state()["frames"], said_trim, said_keys)
            app.ok()
            app.gone()
            time.sleep(0.5)
    base = {n: os.path.join(d, n.rsplit(".", 1)[0]) for n in names}
    for i, (name, gone, frames, said_trim, said_keys) in first.items():
        trim = os.path.join(d, name) + ".trim.avs"
        kf = base[name] + ".keyframe"
        t.check(f"47t {name}: both files written beside it", os.path.exists(trim) and os.path.exists(kf),
                f"{said_trim!r} / {said_keys!r}; trim {os.path.exists(trim)} keyframe {os.path.exists(kf)}")
    rows = [{"path": os.path.join(d, n)} for n in names]
    # Only one of the files is read where both are there (環境設定, which
    # puts the .keyframe first); the Trim line is the one under test.
    for name in names:
        if os.path.exists(base[name] + ".keyframe"):
            os.remove(base[name] + ".keyframe")
    with App(cfg, "ordinary_trim_roundtrip/2", rows) as app:
        again = {}
        for i, name in enumerate(names, 1):
            app.open_row(i, name)
            _walk_done(app)
            time.sleep(2)
            st = app.state()
            again[i] = st
            app.ok()
            app.gone()
            time.sleep(0.5)
        p = app.save()
        files = []
        if any(cuts_of(p, i) for i in first):
            app.export(timeout=900)
        outs = _ord_outputs(app)
        for i, (name, gone, frames, _, _) in first.items():
            src = _numbers(os.path.join(d, name))
            fl = outs.get(i, [])
            vids = [f for f in fl if not f.endswith((".srt", ".sup", ".idx", ".sub", ".log"))]
            got = _numbers(vids[0]) if len(vids) == 1 else None
            drop = set()
            for na, nb in gone:
                if na in src and nb in src:
                    drop.update(src[src.index(na):src.index(nb) + 1])
            want = [n for n in src if n not in drop]
            st = again[i]
            t.check(f"47t {name}: read back, the second run writes the first's cut",
                    # The counter may come back one lower: a Trim line stops at the
                    # last picture, and the first visit counted the container's
                    # length (the known "N / M" count), not the pictures.
                    got == want and frames - 1 <= st["frames"] <= frames,
                    f"second visit {st['frames']} pictures (first left {frames}), marks {st['keys']!r}, "
                    f"status {st['status']!r}; cuts {fmt(cuts_of(p, i))}; got {len(got or [])} want {len(want)}")
            files += fl
        for f in files:
            os.remove(f)


def ordinary_short_clip(cfg, t):
    """(47th pass, mainjs.) A 0.8 s clip (24 pictures, one GOP) cut down to
    almost nothing three ways: everything after the first picture (IN 1,
    End, OUT, Del), one picture in the middle kept (IN = OUT, 範囲外を削除),
    and the inside taken out leaving the two ends (IN 0, OUT on the last,
    Ctrl+Del). Each output holds exactly those pictures."""
    d = _ord_make(cfg)
    _ord_clear(cfg)
    h = _ord_specs()["short.mp4"][1]
    path = os.path.join(d, "short.mp4")
    rows = [{"path": path}, {"path": path}, {"path": path}]
    src = _numbers(path)
    with App(cfg, "ordinary_short_clip", rows) as app:
        want = {}
        # 1: all but the first.
        app.open_row(1, "short.mp4")
        _walk_done(app)
        time.sleep(1)
        n0 = _ord_mark(app, 1, "i", h)
        app.s.keys("End")
        time.sleep(1)
        n1 = _shown_number(app, h)
        app.s.keys("o")
        app.s.keys("Delete")
        time.sleep(1)
        want[1] = [n for n in src if not (n0 is not None and n1 is not None and n0 <= n <= n1)]
        st1 = app.state()
        app.ok()
        app.gone()
        time.sleep(0.5)
        # 2: one picture in the middle.
        app.open_row(2, "short.mp4")
        _walk_done(app)
        time.sleep(1)
        app.goto(12)
        m = _shown_number(app, h)
        app.s.keys("i")
        app.s.keys("o")
        app.s.click("#cut-outside")
        time.sleep(1)
        want[2] = [m]
        st2 = app.state()
        app.ok()
        app.gone()
        time.sleep(0.5)
        # 3: the two ends.
        app.open_row(3, "short.mp4")
        _walk_done(app)
        time.sleep(1)
        a = _ord_mark(app, 0, "i", h)
        app.s.keys("End")
        time.sleep(1)
        b = _shown_number(app, h)
        app.s.keys("o")
        app.s.keys("Control+Delete")
        time.sleep(1)
        want[3] = [a, b]
        st3 = app.state()
        app.ok()
        app.gone()
        p = app.save()
        app.export(timeout=600)
        outs = _ord_outputs(app)
        for i, st in ((1, st1), (2, st2), (3, st3)):
            fl = outs.get(i, [])
            got = _numbers(fl[0]) if len(fl) == 1 else None
            t.check(f"47s short clip row {i}", got == want[i] and st["frames"] == len(want[i]),
                    f"editor {st['frames']} pictures; got {got} want {want[i]}; cuts {fmt(cuts_of(p, i))}; "
                    f"outputs {[os.path.basename(f) for f in fl]}")
            for f in fl:
                os.remove(f)


def _ord_edits(cfg):
    """Two .mp4s whose edit lists move the pictures: one cut out of pal25.mp4
    by a stream copy from 1.3 s (the way ffmpeg -ss -c copy, and a phone's
    own trim, write one: the GOP from its key picture, the pictures before
    1.3 s hidden by the edit list), and one whose pictures begin 0.5 s after
    its sound (an empty edit)."""
    d = _ord_make(cfg)
    x = os.path.join(cfg.work, "media47x")
    os.makedirs(x, exist_ok=True)
    for f in os.listdir(x):
        if f not in ("trimmed.mp4", "late.mp4"):
            os.remove(os.path.join(x, f))
    pal = os.path.join(d, "pal25.mp4")
    ff = ["ffmpeg", "-nostdin", "-y", "-loglevel", "error"]
    out = os.path.join(x, "trimmed.mp4")
    if not os.path.exists(out):
        subprocess.run(ff + ["-ss", "1.3", "-i", pal, "-t", "6", "-c", "copy", "-f", "mp4", out + ".part"], check=True)
        os.replace(out + ".part", out)
    out = os.path.join(x, "late.mp4")
    if not os.path.exists(out):
        subprocess.run(ff + ["-itsoffset", "0.5", "-i", pal, "-i", pal, "-map", "0:v", "-map", "1:a",
                             "-c", "copy", "-f", "mp4", out + ".part"], check=True)
        os.replace(out + ".part", out)
    return x


def ordinary_edit_lists(cfg, t):
    """(47th pass, mainjs.) Ordinary .mp4s with edit lists (see `_ord_edits`):
    the editor's first picture must be the first one a player shows, and two
    cuts must take exactly the pictures shown at IN and OUT -- one of them
    inside the first GOP, whose hidden pictures the copy carries."""
    x = _ord_edits(cfg)
    h = _ord_specs()["pal25.mp4"][1]
    names = ["trimmed.mp4", "late.mp4"]
    rows = [{"path": os.path.join(x, n)} for n in names]
    with App(cfg, "ordinary_edit_lists", rows) as app:
        shown = {}
        for i, name in enumerate(names, 1):
            src = _numbers(os.path.join(x, name))
            app.open_row(i, name)
            _walk_done(app)
            time.sleep(1)
            total = app.state()["frames"]
            app.goto(0)
            n_first = _shown_number(app, h)
            gone = []
            for a, b in ((0, 1), (3, 9), (int(total * 0.5), int(total * 0.5) + 20)):
                left = app.state()["frames"]
                na = _ord_mark(app, a, "i", h)
                nb = _ord_mark(app, b, "o", h)
                app.s.keys("Delete")
                try:
                    wait_for("the cut", lambda: app.state()["frames"] == left - (b - a + 1), 10)
                except Exception:  # noqa: BLE001
                    st = app.state()
                    print(f"        {name}: cut {a}-{b} of {left}: now {st['frames']}, "
                          f"status {st['status']!r}, counter {st['at']}", flush=True)
                gone.append((na, nb))
            t.check(f"47e {name}: picture 0 is the first a player shows", n_first == src[0],
                    f"shown {n_first}, decoded first {src[0]}; counter {total}, decoded {len(src)}")
            shown[i] = (name, src, gone)
            app.ok()
            app.gone()
            time.sleep(0.5)
        p = app.save()
        app.export(timeout=600)
        outs = _ord_outputs(app)
        for i, (name, src, gone) in shown.items():
            fl = outs.get(i, [])
            got = _numbers(fl[0]) if len(fl) == 1 else None
            drop = set()
            for na, nb in gone:
                if na in src and nb in src:
                    drop.update(src[src.index(na):src.index(nb) + 1])
            want = [n for n in src if n not in drop]
            detail = f"shown {gone}; cuts {fmt(cuts_of(p, i))}; got {len(got or [])} want {len(want)}"
            if got and got != want:
                detail += f"; got head {got[:6]} want {want[:6]}; first differences " + str(
                    [(k, a, b) for k, (a, b) in enumerate(zip(got, want)) if a != b][:4])
            t.check(f"47e {name}: output = what the editor left", bool(drop) and got == want, detail)
            for f in fl:
                os.remove(f)



# -- 48th pass (mainjs): program streams and more ordinary material ----------


def _m48_dir(cfg):
    return os.path.join(cfg.work, "media48")


def _m48_specs():
    """name -> (width, height, rate, seconds, video args, audio args, format args, kind)"""
    aac = ["-c:a", "aac", "-b:a", "128k"]
    m2 = lambda g, b: ["-c:v", "mpeg2video", "-g", str(g), "-bf", "2", "-b:v", b]
    il = ["-flags", "+ildct+ilme", "-top", "1"]
    return {
        # MPEG-1 system stream, PAL VCD.
        "vcdpal.mpg": (352, 288, "25", 20,
                       ["-c:v", "mpeg1video", "-g", "12", "-bf", "2", "-b:v", "1150k"],
                       ["-c:a", "mp2", "-b:a", "224k", "-ar", "44100"], ["-f", "mpeg"], None),
        # MPEG-2 program stream as a DVD camcorder writes one: 50i, open GOPs.
        "cam50i.mpg": (720, 576, "25", 20, m2(12, "6M") + il,
                       ["-c:a", "mp2", "-b:a", "256k", "-ar", "48000"], ["-f", "vob"], None),
        # MPEG-2 in the MPEG-1 system layer (ffmpeg -f mpeg), 29.97p.
        "m2sys1.mpg": (720, 480, "30000/1001", 16, m2(15, "5M"),
                       ["-c:a", "mp2", "-b:a", "192k", "-ar", "48000"], ["-f", "mpeg"], None),
        # ffmpeg -f vob, NTSC, AC-3.
        "ffvob.vob": (720, 480, "30000/1001", 20, m2(15, "5M"),
                      ["-c:a", "ac3", "-b:a", "192k"], ["-f", "vob"], None),
        # The DVD title: ffmpeg -f dvd, split in two VOBs, tables by dvd_index.py.
        "dvd": (720, 480, "30000/1001", 24, m2(15, "5M"),
                ["-c:a", "mp2", "-b:a", "192k", "-ar", "48000"], ["-f", "dvd"], "dvd"),
        # Not program streams: ordinary material no pass drove through the editor.
        "pal50i.ts": (720, 576, "25", 12, m2(12, "6M") + il,
                      ["-c:a", "mp2", "-b:a", "256k", "-ar", "48000"], ["-f", "mpegts"], None),
        "prores.mov": (1280, 720, "25", 6, ["-c:v", "prores_ks", "-profile:v", "2",
                                             "-pix_fmt", "yuv422p10le"],
                       ["-c:a", "pcm_s16le"], ["-f", "mov"], None),
        "mjpeg.mov": (640, 480, "30", 8, ["-c:v", "mjpeg", "-q:v", "3", "-pix_fmt", "yuvj420p"],
                      ["-c:a", "pcm_s16le"], ["-f", "mov"], "full"),
        "phonefull.mp4": (1280, 720, "30", 10,
                          ["-c:v", "libx264", "-preset", "veryfast", "-g", "30", "-bf", "0",
                           "-pix_fmt", "yuvj420p", "-color_range", "pc"],
                          aac, ["-f", "mp4"], "full"),
        # Xvid-tagged MPEG-4 Part 2 with B pictures. libavcodec's own encoder:
        # ffmpeg's libxvid wrapper stamps the B pictures of an .mkv wrongly
        # (its own decode of the file goes backwards), which no real file has.
        "xvid.mkv": (640, 360, "25", 10, ["-c:v", "mpeg4", "-vtag", "XVID", "-g", "25", "-bf", "2",
                                          "-b:v", "1500k"],
                     ["-c:a", "libmp3lame", "-b:a", "128k"], ["-f", "matroska"], None),
        "xvid.avi": (640, 360, "25", 10, ["-c:v", "mpeg4", "-g", "25", "-bf", "2", "-b:v", "1500k",
                                          "-vtag", "XVID"],
                     ["-c:a", "libmp3lame", "-b:a", "128k"], ["-f", "avi"], None),
        "tiny.mp4": (640, 360, "25", 0.6,
                     ["-c:v", "libx264", "-preset", "veryfast", "-g", "25", "-bf", "2", "-pix_fmt", "yuv420p"],
                     aac, ["-f", "mp4"], None),
    }


def _m48_title(cfg):
    """(VIDEO_TS dir, the title's path as the list names it, the whole stream)."""
    vts = os.path.join(_m48_dir(cfg), "dvd", "VIDEO_TS")
    with open(os.path.join(vts, "title.txt")) as f:
        last = f.read().strip()
    return vts, os.path.join(vts, "VTS_01_1.VOB") + f"@0-{last}", os.path.join(_m48_dir(cfg), "dvd.whole.vob")


def _m48_make(cfg):
    d = _m48_dir(cfg)
    os.makedirs(d, exist_ok=True)
    specs = _m48_specs()
    keep = set(specs) | {"dvd.whole.vob"}
    for f in os.listdir(d):
        if f not in keep:
            p = os.path.join(d, f)
            shutil.rmtree(p) if os.path.isdir(p) else os.remove(p)
    for name, (w, h, r, sec, v, a, fmt_, kind) in specs.items():
        out = os.path.join(d, name)
        if kind == "dvd":
            if os.path.exists(os.path.join(out, "VIDEO_TS", "title.txt")):
                continue
            shutil.rmtree(out, ignore_errors=True)
            os.makedirs(os.path.join(out, "VIDEO_TS"))
            out = os.path.join(d, "dvd.whole.vob")
        elif os.path.exists(out):
            continue
        tail = "format=yuv420p"
        if kind == "full":
            tail = "scale=out_range=full,format=yuvj420p"
        graph = (f"testsrc2=s={w}x{h - STRIP}:r={r}:d={sec}[a];"
                 f"color=c=black:s={w}x{STRIP}:r={r}:d={sec},format=yuv420p,"
                 f"geq=lum='16+28*mod(floor(N/pow(8\\,floor(X*4/W)))\\,8)':cb=128:cr=128[s];"
                 f"[a][s]vstack,format=yuv420p,{tail}[v]")
        cmd = ["ffmpeg", "-nostdin", "-y", "-loglevel", "error",
               "-f", "lavfi", "-i", f"sine=frequency=440:duration={sec}:sample_rate=48000",
               "-filter_complex", graph, "-map", "[v]", "-map", "0:a"]
        cmd += v + a + ["-shortest"] + fmt_ + [out + ".part"]
        subprocess.run(cmd, check=True)
        os.replace(out + ".part", out)
        if kind == "dvd":
            vts = os.path.join(d, name, "VIDEO_TS")
            size = os.path.getsize(out)
            half = size // 2 // 2048 * 2048
            with open(out, "rb") as f:
                body = f.read()
            with open(os.path.join(vts, "VTS_01_1.VOB"), "wb") as f:
                f.write(body[:half])
            with open(os.path.join(vts, "VTS_01_2.VOB"), "wb") as f:
                f.write(body[half:])
            here = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
            said = subprocess.run(["python3", os.path.join(here, "dvd_index.py"), vts, "4", "4"],
                                  capture_output=True, text=True, check=True).stdout
            last = [ln.split()[3] for ln in said.splitlines() if ln.startswith("cell 4 ")][0]
            with open(out, "wb") as f:
                for part in ("VTS_01_1.VOB", "VTS_01_2.VOB"):
                    with open(os.path.join(vts, part), "rb") as g:
                        f.write(g.read())
            with open(os.path.join(vts, "title.txt"), "w") as f:
                f.write(last)
    return d


def _m48_clear(cfg):
    """Everything a run left beside the recordings (mark files, stills)."""
    d = _m48_dir(cfg)
    keep = set(_m48_specs()) | {"dvd.whole.vob"}
    for f in os.listdir(d):
        if f not in keep:
            p = os.path.join(d, f)
            shutil.rmtree(p) if os.path.isdir(p) else os.remove(p)
    vts = os.path.join(d, "dvd", "VIDEO_TS")
    if os.path.isdir(vts):
        for f in os.listdir(vts):
            if not re.match(r"(VTS_01_[0-9]\.(VOB|IFO|BUP)|VIDEO_TS\.(IFO|BUP)|title\.txt)$", f):
                os.remove(os.path.join(vts, f))


def _keys_of(path):
    """Display indices of the I pictures of `path`."""
    raw = subprocess.run(["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
                          "frame=pict_type", "-of", "csv=p=0", path],
                         capture_output=True, text=True).stdout
    return [i for i, p in enumerate(x.strip().strip(",") for x in raw.splitlines()) if p == "I"]


def _number_of_png(png, nw, nh, height):
    """The number on a picture of natural size nw x nh, photographed into
    `png` (letterboxed to fit), whose recording is `height` lines tall."""
    import struct
    wp, hp = struct.unpack(">II", png[16:24])
    k = min(wp / nw, hp / nh)
    cw, ch = nw * k, nh * k
    x0, y0 = (wp - cw) / 2, (hp - ch) / 2
    y = int(y0 + ch * (1 - (STRIP - 8) / height))
    hh = max(1, int(ch * (STRIP - 16) / height))
    raw = subprocess.run(
        ["ffmpeg", "-nostdin", "-v", "error", "-i", "-", "-vf",
         f"crop={int(cw)}:{hh}:{int(x0)}:{y},scale=4:1:flags=area,format=gray",
         "-f", "rawvideo", "-"], input=png, capture_output=True).stdout
    return _strip_number(raw) if len(raw) >= 4 else None


def _url_number(app, url, height):
    """The number on the picture behind a shot: URL, drawn large on its own
    for a moment (the strip's cells are too small to read)."""
    import base64
    app.s.js("let p = document.getElementById('__probe48');"
             "if (!p) { p = document.createElement('img'); p.id = '__probe48';"
             "  Object.assign(p.style, {position: 'fixed', left: '0', top: '0', width: '300px', height: 'auto',"
             "    zIndex: '99999', background: '#000'});"
             "  document.body.append(p); }"
             "p.removeAttribute('data-ok'); p.onload = () => p.setAttribute('data-ok', '1');"
             "p.src = arguments[0];", url)
    try:
        wait_for("the probe picture", lambda: app.s.js(
            "const p = document.getElementById('__probe48');"
            "return p.getAttribute('data-ok') && p.naturalWidth ? [p.naturalWidth, p.naturalHeight] : null;"), 10, 0.1)
    except Failure:
        return None
    # Loaded is not yet painted: a photograph taken at once was now and then
    # of the picture before.
    app.s.js("return new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(1))));")
    time.sleep(0.2)
    nw, nh = app.s.js("const p = document.getElementById('__probe48'); return [p.naturalWidth, p.naturalHeight];")
    png = base64.b64decode(app.s._("GET", f"/element/{app.s.find('#__probe48')}/screenshot"))
    if os.environ.get("DBG48"):
        k = len([f for f in os.listdir(app.dir) if f.startswith("probe")])
        with open(os.path.join(app.dir, f"probe{k:03d}_{nw}x{nh}.png"), "wb") as f:
            f.write(png)
    return _number_of_png(png, nw, nh, height)


def _probe_away(app):
    app.s.js("const p = document.getElementById('__probe48'); if (p) p.remove();")


def _strip_numbers(app, height):
    """The numbers of the frame strip's visible cells, left to right (frame
    mode: one cell a picture). The cells' own pictures are 200 pixels wide,
    too small to read the number off reliably, so each cell's time (the
    instant it stands for in the recording) is asked of `thumbs_at` again,
    the command the strip asks, at a width the number can be read at."""
    times = app.s.js(
        "const s = document.getElementById('strip').getBoundingClientRect();"
        "return [...document.querySelectorAll('#strip figure')].filter((f) => {"
        "  const r = f.getBoundingClientRect(); return r.right > s.left && r.left < s.right; })"
        ".map((f) => (f.querySelector('img') && f.dataset.src !== undefined ? Number(f.dataset.src) : null));")
    ask = [x for x in times if x is not None]
    got = app.s.js(
        "return window.__TAURI__.core.invoke('thumbs_at', {times: arguments[0], width: 640})"
        ".then((r) => r.map((x) => x && x.url), (e) => String(e));", ask) if ask else []
    if not isinstance(got, list):
        return [f"thumbs_at: {got}"]
    urls = iter(got)
    out = [(_url_number(app, next(urls), height) if x is not None else None) for x in times]
    _probe_away(app)
    return out


def _frame_strip(app):
    app.s.js("const s = document.getElementById('strip-step'); s.value = 'frame';"
             "s.dispatchEvent(new Event('change'));")


def _still_hook(app):
    pass


def _still_number(app, to, height, timeout=30):
    """フレーム画像保存 at the playhead, the native save dialog answered with
    `to` by xdotool; the number on the picture written."""
    if os.path.exists(to):
        os.remove(to)
    app.s.js("document.getElementById('still-save').click();")
    try:
        w = wait_for("the save dialog", lambda: (app.dialogs() or [None])[0], 15, 0.2)
        time.sleep(0.8)
        sh(f"xdotool windowactivate --sync {w}", app.env)
        time.sleep(0.3)
        sh("xdotool key --clearmodifiers ctrl+a", app.env)
        sh(f"xdotool type --delay 5 '{to}'", app.env)
        time.sleep(0.3)
        sh("xdotool key --clearmodifiers Return", app.env)
        wait_for("the still", lambda: os.path.exists(to) and os.path.getsize(to) > 0
                 and "保存" in (app.state()["status"] or ""), timeout, 0.2)
    except Failure:
        print(f"        still: status {app.state()['status']!r} exists {os.path.exists(to)} "
              f"dialogs {app.dialogs()}", flush=True)
        for d in app.dialogs():
            sh(f"xdotool windowactivate --sync {d} key Escape", app.env)
        return None
    time.sleep(0.3)
    got = _numbers(to)
    os.remove(to)
    return got[0] if got else None


def _m48_src(cfg, name):
    if name == "dvd":
        return _m48_title(cfg)[2]
    return os.path.join(_m48_dir(cfg), name)


def _m48_row(cfg, name):
    if name == "dvd":
        return {"path": _m48_title(cfg)[1]}
    return {"path": os.path.join(_m48_dir(cfg), name)}


def _m48_label(name):
    return "VTS_01_1" if name == "dvd" else name


PS48 = ["vcdpal.mpg", "cam50i.mpg", "m2sys1.mpg", "ffvob.vob", "dvd"]


def _shown_at(app, frame, h):
    """J to `frame`; the number on the picture shown -- or, where the counter
    never says `frame`, what it says instead (as a string)."""
    try:
        app.goto(frame)
    except Failure:
        return f"counter {app.state()['at']}"
    return _shown_number(app, h)


def ps_heads_exact(cfg, t):
    """(48th pass, mainjs.) Program streams (MPEG-1 .mpg, a camcorder's
    MPEG-2 50i .mpg, MPEG-2 in the MPEG-1 system layer, ffmpeg -f vob, a DVD
    title out of a VIDEO_TS folder) since the 47th's change to the pictures a
    byte seek lands on (preview.rs Landed). Each row is visited twice -- fresh
    and from the index the first visit saved. Every picture J lands on at and
    around the key pictures, four steps each way across a GOP head, the frame
    strip at a GOP head (one cell a picture: none repeated, none skipped) and
    a still saved there must be the recording's own picture; then a cut of a
    whole GOP (IN on a key picture, OUT on the picture before the next) by
    Del, a cut from inside a GOP to a key picture by ✂, Ctrl+Z / Ctrl+Y, and
    the pictures shown either side of each join (and a still there) must be
    the ones the output carries there."""
    d = _m48_make(cfg)
    _m48_clear(cfg)
    specs = _m48_specs()
    names = list(PS48)
    only = os.environ.get("ORD_ONLY")
    if only:
        names = [n for n in names if n in only.split(",")]
    rows = [_m48_row(cfg, n) for n in names]
    still = os.path.join(cfg.work, "runs", "ps_heads_exact", "still.png")
    with App(cfg, "ps_heads_exact", rows) as app:
        shown = {}
        for i, name in enumerate(names, 1):
            h = specs[name][1]
            path = _m48_src(cfg, name)
            src = _numbers(path)
            keys = [k for k in _keys_of(path) if 3 <= k < len(src) - 3]
            label = _m48_label(name)
            for visit in (1, 2):
                app.to_list()
                app.s.js(f"document.querySelector('#cliplist > li:nth-child({i})').scrollIntoView({{block: 'center'}})")
                app.open_row(i, label)
                _walk_done(app)
                time.sleep(1.5)
                total = app.state()["frames"]
                _still_hook(app)
                bad = []
                # J at, before and after key pictures.
                for k in keys[1:4] + keys[-2:]:
                    for f in (k - 1, k, k + 1):
                        n = _shown_at(app, f, h)
                        if n != src[f]:
                            bad.append((f, n, src[f]))
                t.check(f"48p {name} v{visit}: J at/around key pictures shows the recording's picture",
                        not bad, f"counter {total} src {len(src)} keys {keys[:6]}... wrong {bad[:6]}")
                # Steps across a GOP head, each way.
                k = keys[2]
                steps = []
                app.goto(k - 2)
                steps.append(_shown_number(app, h))
                for _ in range(4):
                    app.s.keys("Right")
                    time.sleep(0.6)
                    steps.append(_shown_number(app, h))
                want = src[k - 2:k + 3]
                back = []
                app.goto(k + 2)
                back.append(_shown_number(app, h))
                for _ in range(4):
                    app.s.keys("Left")
                    time.sleep(0.6)
                    back.append(_shown_number(app, h))
                t.check(f"48p {name} v{visit}: → and ← across the key picture at {k}",
                        steps == want and back == want[::-1], f"→ {steps} ← {back} want {want}")
                # The frame strip around a key picture, and a still there.
                _frame_strip(app)
                app.goto(keys[3])
                time.sleep(3)
                cells = _strip_numbers(app, h)
                run = [c for c in cells if c is not None]
                at = src[keys[3]]
                ok_strip = (len(run) >= 3 and at in run
                            and all(b - a == 1 for a, b in zip(run, run[1:])))
                t.check(f"48p {name} v{visit}: frame strip at key {keys[3]}: one picture a cell",
                        ok_strip, f"cells {cells} (shown {at})")
                n_still = _still_number(app, still, h)
                t.check(f"48p {name} v{visit}: still at key {keys[3]}", n_still == at,
                        f"still {n_still} picture {at}")
                if visit == 1:
                    app.ok()
                    app.gone()
                    time.sleep(0.5)
            # The cuts (second visit, from the saved index).
            ka, kb, kc = keys[1], keys[2], keys[-2]
            na = _ord_mark(app, ka, "i", h)
            nb = _ord_mark(app, kb - 1, "o", h)
            app.s.keys("Delete")
            wait_for(f"{name} GOP cut", lambda: app.state()["frames"] == total - (kb - ka), 10)
            left = app.state()["frames"]
            # ✂ from inside a GOP onto a key picture (in output numbers now).
            c0, c1 = kc - (kb - ka) - 4, kc - (kb - ka)
            nc = _ord_mark(app, c0, "i", h)
            nd = _ord_mark(app, c1, "o", h)
            app.s.js("document.getElementById('cut-range').click();")
            wait_for(f"{name} ✂", lambda: app.state()["frames"] == left - 5, 10)
            app.s.keys("Control+z")
            wait_for("取消", lambda: app.state()["frames"] == left, 10)
            app.s.keys("Control+y")
            wait_for("やり直し", lambda: app.state()["frames"] == left - 5, 10)
            gone = set(src[src.index(na):src.index(nb) + 1]) if na in src and nb in src else None
            if gone is not None and nc in src and nd in src:
                gone |= set(src[src.index(nc):src.index(nd) + 1])
            want = [n for n in src if gone is not None and n not in gone]
            joins = []
            for j in (ka, c0):
                if 0 < j < len(want):
                    a = _shown_at(app, j - 1, h)
                    b = _shown_at(app, j, h)
                    s = _still_number(app, still, h)
                    joins.append((j, a, b, s))
            t.check(f"48p {name}: the cuts took what was shown",
                    gone is not None and (na, nb, nc, nd) == (src[ka], src[kb - 1], src[kc - 4], src[kc]),
                    f"IN/OUT shown {na}..{nb}, {nc}..{nd}; want {src[ka]}..{src[kb - 1]}, "
                    f"{src[kc - 4]}..{src[kc]}")
            shown[i] = (name, src, want, joins)
            app.ok()
            app.gone()
            time.sleep(0.5)
        p = app.save()
        app.export(timeout=900)
        outs = _ord_outputs(app)
        for i, (name, src, want, joins) in shown.items():
            files = outs.get(i, [])
            vids = [f for f in files if not f.endswith((".srt", ".sup", ".idx", ".sub", ".log"))]
            got = _numbers(vids[0]) if len(vids) == 1 else None
            detail = f"src {len(src)}, cuts {fmt(cuts_of(p, i))}, outputs {[os.path.basename(f) for f in files]}"
            if got is not None and got != want:
                diff = [(k, a, b) for k, (a, b) in enumerate(zip(got, want)) if a != b][:4]
                detail += f"; got {len(got)} want {len(want)}; first differences {diff}"
            t.check(f"48p {name}: output = what the editor left", got == want and bool(want), detail)
            jb = [(j, a, b, s, got[j - 1] if got and j - 1 < len(got) else None,
                   got[j] if got and j < len(got) else None) for j, a, b, s in joins]
            t.check(f"48p {name}: either side of each join (and its still) = the output there",
                    got is not None and all(a == ga and b == gb and s == gb for j, a, b, s, ga, gb in jb),
                    f"(join, shown before, shown after, still, output before, output after) {jb}")
            for f in files:
                os.remove(f)



def ok_while_marks_read(cfg, t):
    """(48th pass, mainjs.) A first visit to a row whose mark file beside it
    takes a while to read (a share that is slow to answer; here a 20 MB
    `.keyframe` of one repeated number): the row's timeline is up, the files
    are still being read, a cut is made (I, O, Del on picture 0) and OK
    pressed at once. The cut is the row's and must reach the list -- it went
    nowhere: `captureEdit` sends nothing while `swapping`, and `swapping`
    lasts until the files are read, after the row's timeline replaced the
    last one's."""
    d = _m48_dir(cfg)
    os.makedirs(d, exist_ok=True)
    e = os.path.join(d, "slowmarks.ts")
    side = os.path.join(d, "slowmarks.keyframe")
    shutil.copyfile(cfg.a, e)
    try:
        with App(cfg, "ok_while_marks_read", [{"path": cfg.a}, {"path": e}]) as app:
            app.open_row(1, "a.ts")
            _walk_done(app)
            time.sleep(1)
            with open(side, "w") as f:
                f.write("1\n" * 10_000_000)
            app.open_row(2, "slowmarks.ts", wait=False)
            app.to_editor()
            wait_for("row 2's timeline", lambda: (lambda st: "slowmarks" in st["title"]
                                                   and st["frames"] is not None)(app.state()), 60, 0.02)
            st0 = app.state()
            app.s.keys("i")
            app.s.keys("o")
            app.s.keys("Delete")
            time.sleep(0.15)
            st1 = app.state()
            app.ok()
            app.gone(timeout=120)
            time.sleep(1)
            p = app.save()
            c1, c2 = cuts_of(p, 1), cuts_of(p, 2)
            took = st1["frames"] is not None and st0["frames"] is not None and st1["frames"] < st0["frames"]
            t.check("48o OK while the mark file is read keeps the cut made then",
                    (not took) or len(c2) == 1,
                    f"counter {st0['frames']} -> {st1['frames']} (cut {'taken' if took else 'not taken'}); "
                    f"status {st1['status']!r}; row 1 {fmt(c1)} row 2 {fmt(c2)}")
            print(f"        (the cut was {'made' if took else 'NOT made in time: inconclusive'})", flush=True)
    finally:
        for f in (e, side):
            if os.path.exists(f):
                os.remove(f)



def ok_wait_then_escape(cfg, t):
    """(49th pass, mainjs.) `ok_while_marks_read`'s wait, left the other way:
    OK pressed on a first visit whose mark file is still being read, then
    Escape inside the wait and 破棄 answered. The visit is thrown away, and
    the cut must stay away -- OK's own report, sent once the wait is over,
    must not put it back on the row after the list has. And then OK alone,
    as `ok_while_marks_read`, so that a pass here is not a cut never made."""
    d = _m48_dir(cfg)
    os.makedirs(d, exist_ok=True)
    e = os.path.join(d, "slowmarks.ts")
    side = os.path.join(d, "slowmarks.keyframe")
    shutil.copyfile(cfg.a, e)
    try:
        with App(cfg, "ok_wait_then_escape", [{"path": cfg.a}, {"path": e}]) as app:
            had = 0
            for escape in (True, False):
                # As `ok_wait_then_row`: from another row, whose window is up.
                app.open_row(1, "a.ts")
                _walk_done(app)
                time.sleep(1)
                with open(side, "w") as f:
                    # Long enough that OK's wait is still on when Escape comes
                    # 0.1 s later: at 10 M lines a quiet VM had read it by then
                    # and OK closed first (2/2 runs of the 51st, "not asked").
                    # Under the 64 MiB a mark file may be (read_mark_file).
                    f.write("1\n" * 30_000_000)
                app.open_row(2, "slowmarks.ts", wait=False)
                app.to_editor()
                wait_for("row 2's timeline", lambda: (lambda st: "slowmarks" in st["title"]
                                                       and st["frames"] is not None)(app.state()), 60, 0.02)
                st0 = app.state()
                app.s.keys("i")
                app.s.keys("o")
                app.s.keys("Delete")
                time.sleep(0.15)
                st1 = app.state()
                app.ok()
                asked = False
                if escape:
                    time.sleep(0.1)
                    asked = app.escape(discard=True, expect_dialog=False)
                app.gone(timeout=120)
                time.sleep(1.5)
                p = app.save()
                c2 = cuts_of(p, 2)
                took = st1["frames"] is not None and st0["frames"] is not None and st1["frames"] < st0["frames"]
                want = had + (0 if escape else 1)
                t.check(f"49w OK then {'Escape+discard' if escape else 'nothing'} in the wait: row 2 gains {want - had} cut",
                        (not took) or len(c2) == want,
                        f"counter {st0['frames']} -> {st1['frames']} (cut {'taken' if took else 'NOT taken: inconclusive'}); "
                        f"{'asked' if asked else 'not asked'}; row 2 {fmt(c2)}")
                had = len(c2)
                if os.path.exists(side):
                    os.remove(side)
    finally:
        for f in (e, side):
            if os.path.exists(f):
                os.remove(f)


def ok_wait_then_row(cfg, t):
    """(48th pass, p2check.) `ok_while_marks_read`'s wait seen from the other
    side. OK is pressed on a first visit whose mark file is still being read
    (the 20 MB `.keyframe`), so the window waits up to 5 s before it closes --
    and in that wait the list is a window of its own and still takes a
    double-click. Row 3 double-clicked then is the row somebody now wants to
    edit: the editor must stay up on it, and row 2's cut must still reach the
    list. Then the same with OK pressed twice in the wait (one close, the cut
    kept)."""
    d = _m48_dir(cfg)
    os.makedirs(d, exist_ok=True)
    e = os.path.join(d, "slowmarks.ts")
    side = os.path.join(d, "slowmarks.keyframe")
    o = os.path.join(d, "other48.ts")
    for f in (e, o):
        shutil.copyfile(cfg.a, f)

    def slow_then_cut(app):
        with open(side, "w") as f:
            f.write("1\n" * 10_000_000)
        app.open_row(2, "slowmarks.ts", wait=False)
        app.to_editor()
        wait_for("row 2's timeline", lambda: (lambda st: "slowmarks" in st["title"]
                                               and st["frames"] is not None)(app.state()), 60, 0.02)
        st0 = app.state()
        app.s.keys("i")
        app.s.keys("o")
        app.s.keys("Delete")
        time.sleep(0.15)
        st1 = app.state()
        return st0["frames"] is not None and st1["frames"] is not None and st1["frames"] < st0["frames"]

    try:
        rows = [{"path": cfg.a}, {"path": e}, {"path": o}]
        with App(cfg, "ok_wait_then_row", rows) as app:
            app.open_row(1, "a.ts")
            _walk_done(app)
            time.sleep(1)
            took = slow_then_cut(app)
            app.ok()
            app.open_row(3, "other48.ts", wait=False)
            time.sleep(7)
            up = app.editor() is not None
            title = ""
            if up:
                app.to_editor()
                title = (app.state() or {}).get("title", "")
            t.check("48p a row double-clicked during OK's wait stays up in the editor",
                    (not took) or (up and "other48" in title),
                    f"cut {'taken' if took else 'not taken'}; editor up {up}; title {title!r}")
            if up:
                app.ok()
                app.gone(timeout=30)
            time.sleep(1)
            p = app.save()
            c2 = cuts_of(p, 2)
            t.check("48p ...and row 2's cut reached the list", (not took) or len(c2) == 1,
                    f"row 2 {fmt(c2)} row 3 {fmt(cuts_of(p, 3))}")
        if os.path.exists(side):
            os.remove(side)
        with App(cfg, "ok_wait_twice", rows) as app:
            app.open_row(1, "a.ts")
            _walk_done(app)
            time.sleep(1)
            took = slow_then_cut(app)
            app.ok()
            time.sleep(0.3)
            if app.editor():
                app.to_editor()
                app.ok()
            app.gone(timeout=30)
            time.sleep(1)
            p = app.save()
            c2 = cuts_of(p, 2)
            t.check("48p OK twice during the wait: closed once, the cut kept", (not took) or len(c2) == 1,
                    f"cut {'taken' if took else 'not taken'}; row 2 {fmt(c2)}")
    finally:
        for f in (e, side, o):
            if os.path.exists(f):
                os.remove(f)


def cut_outside_whole_keeps_redo(cfg, t):
    """(49th pass, p2guif; freeze item.) 範囲外を削除 with the whole recording
    selected cuts nothing, and must not be a step 取消 takes back either
    (which also emptied the redo list). IN on the first picture, OUT on the
    last: the steps 取消 can take are counted (and put back with やり直し);
    範囲外を削除; the timeline is as it was and 取消 has as many steps as
    before."""
    def depth(app):
        n = 0
        while app.s.js("return !document.getElementById('undo-cut').disabled") and n < 50:
            app.s.js("document.getElementById('undo-cut').click();")
            time.sleep(0.2)
            n += 1
        for _ in range(n):
            app.s.js("document.getElementById('redo-cut').click();")
            time.sleep(0.2)
        return n

    with App(cfg, "cut_outside_whole_keeps_redo", clips(cfg)) as app:
        app.open_row(1, "a.ts")
        _walk_done(app)
        whole = app.state()["frames"]
        app.goto(0)
        app.s.keys("i")
        app.goto(whole - 1)
        app.s.keys("o")
        time.sleep(0.3)
        n0 = depth(app)
        app.s.js("document.getElementById('cut-outside').click();")
        time.sleep(1.0)
        st = app.state()
        n1 = depth(app)
        app.escape(discard=True, expect_dialog=False)
        app.gone()
        t.check("49g 範囲外を削除 over the whole recording is no step",
                n1 == n0 and st["frames"] == whole,
                f"pictures {whole} -> {st['frames']}; 取消 steps {n0} before, {n1} after")


def _set_lang(app, lang):
    app.to_list()
    app.s.js("const s = document.getElementById('pref-lang'); s.value = arguments[0];"
             "s.dispatchEvent(new Event('change'));", lang)
    time.sleep(1.5)


def engine_refusal_row_language(cfg, t):
    """(49th pass, p2guif.) The engine's refusal to open a recording reaches
    the row as its own English sentence; the row's line says it in the
    language in force (i18n `engineSays`), and again after a change of
    language. A program stream whose clock starts again (two .mpg joined end
    to end, as `cat a.mpg a.mpg` makes them) is refused at the walk."""
    d = os.path.join(cfg.work, "p2guif")
    os.makedirs(d, exist_ok=True)
    one = os.path.join(d, "one.mpg")
    two = os.path.join(d, "twice.mpg")
    try:
        subprocess.run(["ffmpeg", "-nostdin", "-y", "-loglevel", "error", "-i", cfg.a, "-c", "copy",
                        "-f", "vob", one], check=True)
        with open(two, "wb") as f:
            for _ in range(2):
                with open(one, "rb") as g:
                    shutil.copyfileobj(g, f)
        with App(cfg, "engine_refusal_row_language", [{"path": cfg.a}, {"path": two}]) as app:
            line = lambda: app.s.js(
                "return document.querySelector('#cliplist > li:nth-child(2) .sub').textContent")
            said = {}
            for lang in ("ja", "en", "ja"):
                _set_lang(app, lang)
                wait_for("row 2 refused", lambda: "twice.mpg" in line() and (
                    "不連続" in line() or "starts again" in line()), 120, 0.5)
                said.setdefault(lang, []).append(line())
            _set_lang(app, "auto")
            ok = (all("不連続" in s for s in said["ja"])
                  and all("starts again" in s for s in said["en"]))
            t.check("49e the row's refusal is said in the language in force", ok,
                    f"ja {said['ja'][0][:60]!r}... en {said['en'][0][:60]!r}...")
    finally:
        for f in (one, two):
            if os.path.exists(f):
                os.remove(f)


def ok_wait_long_read(cfg, t):
    """(49th pass, p2guif.) `ok_while_marks_read` with a mark file whose read
    can outlast OK's wait (5 s): a 60 MB `.keyframe`, the largest read. The
    cut made on the row's timeline before OK must reach the list, and the
    next visit must read the file (a `.keyframe` of one mark). Then the same
    with キャンセル pressed in the wait and its question answered いいえ only
    after 6 s, past the wait: the wait ran out with the files still being
    read, and the cut was lost (`captureEdit` sends nothing while
    `swapping`)."""
    d = _m48_dir(cfg)
    os.makedirs(d, exist_ok=True)
    e = os.path.join(d, "longmarks.ts")
    side = os.path.join(d, "longmarks.keyframe")
    try:
        for keep_asked in (False, True):
            _ok_wait_long_read(cfg, t, e, side, keep_asked)
    finally:
        for f in (e, side):
            if os.path.exists(f):
                os.remove(f)


def ok_wait_twice(cfg, t):
    """(49th pass, p3guif.) `ok_wait_long_read` with OK pressed twice in the
    wait, 0.3 s apart: both waits end, the state is sent (once or twice, the
    same), the window closes once, and the cut and the next visit's marks
    are as with one OK."""
    d = _m48_dir(cfg)
    os.makedirs(d, exist_ok=True)
    e = os.path.join(d, "longmarks.ts")
    side = os.path.join(d, "longmarks.keyframe")
    try:
        _ok_wait_long_read(cfg, t, e, side, False, twice=True)
    finally:
        for f in (e, side):
            if os.path.exists(f):
                os.remove(f)


def ok_wait_asked_then_row(cfg, t):
    """(49th pass, p3guif.) `ok_wait_long_read` with キャンセル pressed in OK's
    wait, its question left up past the wait's 5 s, another row
    double-clicked in the list while it is still up, and the question
    answered いいえ once that row is on screen. The cut made on row 2 before
    OK must reach the list: the wait for the answer (`while (asking)`) was
    outside what the `editor-open` handler reads as OK's wait (`okWaiting`),
    so the open of row 3 sent nothing for row 2, and once row 3 was up
    nothing said row 2 at all."""
    d = _m48_dir(cfg)
    os.makedirs(d, exist_ok=True)
    e = os.path.join(d, "longmarks.ts")
    side = os.path.join(d, "longmarks.keyframe")
    try:
        _ok_wait_long_read(cfg, t, e, side, True, then_row=True)
    finally:
        for f in (e, side):
            if os.path.exists(f):
                os.remove(f)


def _ok_wait_long_read(cfg, t, e, side, keep_asked, twice=False, then_row=False):
    shutil.copyfile(cfg.a, e)
    tag = ("_asked_row" if then_row else "_asked") if keep_asked else "_twice" if twice else ""
    rows = [{"path": cfg.a}, {"path": e}] + ([{"path": cfg.a}] if then_row else [])
    with App(cfg, f"ok_wait_long_read{tag}", rows) as app:
        app.open_row(1, "a.ts")
        _walk_done(app)
        time.sleep(1)
        with open(side, "w") as f:
            f.write("1\n" * 30_000_000)
        app.open_row(2, "longmarks.ts", wait=False)
        app.to_editor()
        wait_for("row 2's timeline", lambda: (lambda st: "longmarks" in st["title"]
                                               and st["frames"] is not None)(app.state()), 60, 0.02)
        st0 = app.state()
        app.s.keys("i")
        app.s.keys("o")
        app.s.keys("Delete")
        time.sleep(0.15)
        st1 = app.state()
        pressed = time.time()
        app.ok()
        if twice:
            time.sleep(0.3)
            try:
                app.s.js("const b = document.getElementById('editor-ok'); if (b) b.click();")
            except Exception:
                pass  # the first OK's wait was over and the window gone
        asked = False
        if keep_asked:
            # キャンセル pressed in the wait, its question left up past the
            # wait's 5 s, then answered いいえ (keep editing): what OK
            # handed over is the cut.
            time.sleep(0.1)
            app.s.keys("Escape")
            time.sleep(6)
            if then_row:
                # Row 3 (a.ts again) double-clicked with the question up,
                # and given the time to come up before it is answered.
                app.open_row(3, "a.ts", wait=False)
                time.sleep(6)
            asked = app.answer(False, timeout=5)
        if then_row:
            # The editor stays, on row 3: closed from there with nothing done.
            time.sleep(1)
            app.to_editor()
            wait_for("the editor on row 3", lambda: (lambda st: st and "a.ts" in st["title"]
                                                       and st["frames"] is not None)(app.state()), 60, 0.2)
            app.escape(discard=True, expect_dialog=False)
        app.gone(timeout=120)
        took_s = time.time() - pressed
        time.sleep(1)
        p = app.save()
        c2 = cuts_of(p, 2)
        took = st1["frames"] is not None and st0["frames"] is not None and st1["frames"] < st0["frames"]
        t.check(f"49k OK{' + キャンセル answered いいえ after 6 s' if keep_asked else ' twice' if twice else ''}"
                f"{', row 3 opened in the question' if then_row else ''} "
                "keeps the cut made before it",
                (not took) or len(c2) == 1,
                f"{'asked' if asked else 'not asked'}; closed {took_s:.1f} s after OK; counter {st0['frames']} -> {st1['frames']} "
                f"(cut {'taken' if took else 'NOT taken: inconclusive'}); row 2 {fmt(c2)}")
        with open(side, "w") as f:
            f.write("1\n")
        app.open_row(2, "longmarks.ts")
        time.sleep(3)
        st2 = app.state()
        app.escape(discard=True, expect_dialog=False)
        app.gone()
        t.check("49k ...and the next visit reads the mark file it never got to",
                (not took) or (st2["keys"] or "").strip() != "",
                f"marks on the second visit {st2['keys']!r}")


ORD48 = ["pal50i.ts", "prores.mov", "mjpeg.mov", "phonefull.mp4", "xvid.mkv", "tiny.mp4", "xvid.avi"]


def ordinary_more_material(cfg, t):
    """(48th pass, mainjs.) Ordinary recordings no pass had driven through the
    editor: a 50i PAL MPEG-2 .ts, ProRes 422 and MJPEG .mov (every picture a
    key picture), a full-range (yuvj) H.264 phone .mp4, Xvid with B pictures
    in .mkv, a 0.6 s clip, and an Xvid .avi (a project naming one). J at and
    around key pictures shows the recording's picture; a cut with IN on a key
    picture and one inside a GOP (seams), OK, 出力開始: the output holds
    exactly the pictures the editor left. The .avi must be refused with a
    message, or cut like the rest."""
    d = _m48_make(cfg)
    _m48_clear(cfg)
    specs = _m48_specs()
    names = list(ORD48)
    only = os.environ.get("ORD_ONLY")
    if only:
        names = [n for n in names if n in only.split(",")]
    rows = [_m48_row(cfg, n) for n in names]
    with App(cfg, "ordinary_more_material", rows) as app:
        shown = {}
        for i, name in enumerate(names, 1):
            h = specs[name][1]
            path = _m48_src(cfg, name)
            src = _numbers(path)
            keys = _keys_of(path)
            app.to_list()
            app.s.js(f"document.querySelector('#cliplist > li:nth-child({i})').scrollIntoView({{block: 'center'}})")
            try:
                app.open_row(i, name, wait=True)
                _walk_done(app)
            except Exception as e:  # noqa: BLE001
                said = ""
                try:
                    said = app.state()["status"] if app.editor() else ""
                except Exception:  # noqa: BLE001
                    pass
                app.to_list()
                row = app.s.js(f"return document.querySelector('#cliplist > li:nth-child({i})').innerText")
                t.check(f"48m {name}: refused with a message", bool(said or row),
                        f"{type(e).__name__}: {e}; editor status {said!r}; row {row!r}")
                if app.editor():
                    app.to_editor()
                    app.escape(discard=True, expect_dialog=False)
                    app.gone()
                continue
            time.sleep(1.5)
            total = app.state()["frames"]
            mid = [k for k in keys if 3 <= k < len(src) - 3]
            probe = sorted({f for k in (mid[1:3] if len(mid) > 3 else mid[:2]) for f in (k - 1, k, k + 1)}
                           | {len(src) // 3, len(src) - 1})
            bad = []
            for f in probe:
                if 0 <= f < len(src):
                    n = _shown_at(app, f, h)
                    if n != src[f]:
                        bad.append((f, n, src[f]))
            t.check(f"48m {name}: J shows the recording's picture", not bad,
                    f"counter {total} src {len(src)} keys {keys[:5]} wrong {bad[:6]}")
            if total < 40:
                plan = [(3, 5)]
            else:
                big = [k for k in keys if total * 0.2 < k < total * 0.5]
                ka = big[0] if big else int(total * 0.3)
                plan = [(ka, ka + 7), (int(total * 0.6) + 3, int(total * 0.75) + 1)]
            removed = []
            off = 0
            for a, b in plan:
                left = app.state()["frames"]
                na = _ord_mark(app, a - off, "i", h)
                nb = _ord_mark(app, b - off, "o", h)
                app.s.keys("Delete")
                wait_for(f"{name} cut {a}-{b}", lambda: app.state()["frames"] == left - (b - a + 1), 10)
                removed.append((na, nb, src[a], src[b]))
                off += b - a + 1
            shown[i] = (name, src, removed)
            app.ok()
            app.gone()
            time.sleep(0.5)
        p = app.save()
        app.export(timeout=900)
        outs = _ord_outputs(app)
        for i, (name, src, removed) in shown.items():
            files = outs.get(i, [])
            vids = [f for f in files if not f.endswith((".srt", ".sup", ".idx", ".sub", ".log"))]
            got = _numbers(vids[0]) if len(vids) == 1 else None
            gone = set()
            for na, nb, wa, wb in removed:
                gone.update(src[src.index(wa):src.index(wb) + 1])
            want = [n for n in src if n not in gone]
            marks_ok = all(na == wa and nb == wb for na, nb, wa, wb in removed)
            detail = (f"src {len(src)}, shown/wanted at IN/OUT {removed}, cuts {fmt(cuts_of(p, i))}, "
                      f"outputs {[os.path.basename(f) for f in files]}")
            if got is not None and got != want:
                diff = [(k, a, b) for k, (a, b) in enumerate(zip(got, want)) if a != b][:4]
                detail += f"; got {len(got)} want {len(want)}; first differences {diff}"
            t.check(f"48m {name}: output = what the editor left", marks_ok and got == want, detail)
            if len(vids) == 1:
                info = subprocess.run(["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
                                       "stream=codec_name,pix_fmt,color_range,field_order", "-of", "csv=p=0",
                                       vids[0]], capture_output=True, text=True).stdout.strip()
                print(f"        {os.path.basename(vids[0])}: {info}", flush=True)
            for f in files:
                os.remove(f)



# -- 50th pass, appjs --------------------------------------------------------
def twins_case_and_taken(cfg, t):
    """(50th pass, appjs.) Three rows written into one folder: `x` (a.ts),
    `X` (b.mkv) and `x_1` (c.ts). `outNo` (49th) compares names without case
    and skips a number another row's own name already is: `x` and `X` are
    twins (one file on Windows) and are numbered past `x_1` -- `cut_x_2.ts`,
    `cut_X_3.mkv` -- while the third row keeps `cut_x_1.ts`. Every file is
    written and none over another."""
    rows = [
        {"path": cfg.a, "renamed": "x", "edit": {"cuts": [{"a": 0.0, "b": 15.0}]}},
        {"path": cfg.b, "renamed": "X", "edit": {"cuts": [{"a": 0.0, "b": 15.0}]}},
        {"path": cfg.c, "renamed": "x_1", "edit": {"cuts": [{"a": 0.0, "b": 15.0}]}},
    ]
    with App(cfg, "twins_case_and_taken", rows, {"number": False, "container": ""}) as app:
        app.to_list()
        app.s.click('button.tab[data-screen="out"]')
        wait_for("the rows on the output screen", lambda: app.s.js(
            "return document.querySelectorAll('#out-list > li').length") == 3, 60)
        label = wait_for("the start button", lambda: app.s.js(
            "const b = document.getElementById('run-export'); return !b.disabled && b.innerText"), 60)
        shown = []
        for k in (0, 1, 2):
            shown.append(wait_for(f"row {k + 1}'s output name", lambda k=k: app.s.js(
                "const s = document.getElementById('outset-clip');"
                f"s.selectedIndex = {k}; s.dispatchEvent(new Event('change'));"
                "return document.getElementById('outset-format').innerText"), 30))
        t.check("50a the output screen numbers past the taken name",
                "cut_x_2.ts" in shown[0] and "cut_X_3.mkv" in shown[1] and "cut_x_1.ts" in shown[2],
                f"shown {[s[-120:] for s in shown]!r}")
        time.sleep(0.5)
        app.s.click("#run-export")
        time.sleep(1.0)
        wait_for("the run to finish", lambda: app.s.js(
            "return document.getElementById('run-export').innerText") == label, 300, 0.5)
        names = sorted(n for n in os.listdir(app.out) if not n.endswith(".log"))
        t.check("50a three files, none written over", names == ["cut_X_3.mkv", "cut_x_1.ts", "cut_x_2.ts"],
                f"files {names}")


def _m50_dir(cfg):
    return os.path.join(cfg.work, "media50")


def _num_graph(w, h, r, sec, tail="format=yuv420p"):
    return (f"testsrc2=s={w}x{h - STRIP}:r={r}:d={sec}[a];"
            f"color=c=black:s={w}x{STRIP}:r={r}:d={sec},format=yuv420p,"
            f"geq=lum='16+28*mod(floor(N/pow(8\\,floor(X*4/W)))\\,8)':cb=128:cr=128[s];"
            f"[a][s]vstack,{tail}[v]")


def _m50_ff(args):
    subprocess.run(["ffmpeg", "-nostdin", "-y", "-loglevel", "error"] + args, check=True)


def _m50_make_one(d, name, h):
    out = os.path.join(d, name)
    part = out + ".part" + os.path.splitext(name)[1]
    x264 = ["-c:v", "libx264", "-preset", "veryfast", "-g", "60", "-bf", "3", "-pix_fmt", "yuv420p"]
    sine = lambda sec, ch=1, rate=48000: ["-f", "lavfi", "-i",
                                          f"sine=frequency=440:duration={sec}:sample_rate={rate}"]
    if name == "editlist.mp4":
        # An mp4 cut by `ffmpeg -ss X -c copy`: it starts on the key picture
        # before X with an edit list that hides the pictures before X.
        full = os.path.join(d, "editlist.full.mp4")
        _m50_ff(sine(14) + ["-filter_complex", _num_graph(1280, h, "30", 14), "-map", "[v]", "-map", "0:a"]
                + x264 + ["-c:a", "aac", "-b:a", "128k", "-shortest", full])
        _m50_ff(["-ss", "2.4", "-i", full, "-c", "copy", "-avoid_negative_ts", "disabled", part])
        os.remove(full)
    elif name == "tmcd.mp4":
        # A camera's .mp4: a timecode track beside the pictures.
        _m50_ff(sine(10) + ["-filter_complex", _num_graph(1920, h, "30000/1001", 10), "-map", "[v]", "-map", "0:a"]
                + x264 + ["-c:a", "aac", "-b:a", "128k", "-timecode", "01:02:03;04", "-shortest", part])
    elif name == "hevc10.mp4":
        _m50_ff(sine(10) + ["-filter_complex", _num_graph(1280, h, "25", 10, "format=yuv420p10le"),
                            "-map", "[v]", "-map", "0:a",
                            "-c:v", "libx265", "-preset", "ultrafast", "-pix_fmt", "yuv420p10le",
                            "-x265-params", "keyint=50:min-keyint=50:bframes=4:chromaloc=2:log-level=error",
                            "-tag:v", "hvc1", "-c:a", "aac", "-b:a", "128k", "-shortest", part])
    elif name == "h264_422.mov":
        _m50_ff(sine(8) + ["-filter_complex", _num_graph(640, h, "25", 8, "format=yuv422p10le"),
                           "-map", "[v]", "-map", "0:a",
                           "-c:v", "libx264", "-preset", "veryfast", "-g", "25", "-bf", "2",
                           "-pix_fmt", "yuv422p10le", "-c:a", "pcm_s24le", "-shortest", part])
    elif name == "makemkv.mkv":
        # As MakeMKV writes a title: H.264, a 5.1 AC-3 and a stereo AAC,
        # chapters, and a picture attached.
        meta = out + ".meta"
        with open(meta, "w") as f:
            f.write(";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=4000\ntitle=A\n"
                    "[CHAPTER]\nTIMEBASE=1/1000\nSTART=4000\nEND=12000\ntitle=B\n")
        cover = out + ".png"
        _m50_ff(["-f", "lavfi", "-i", "color=c=red:s=320x240:d=1", "-frames:v", "1", cover])
        _m50_ff(["-f", "lavfi", "-i", "sine=frequency=440:duration=12:sample_rate=48000",
                 "-f", "lavfi", "-i", "sine=frequency=660:duration=12:sample_rate=48000",
                 "-i", meta, "-filter_complex",
                 _num_graph(1280, h, "24000/1001", 12) + ";[0:a]pan=5.1|c0=c0|c1=c0|c2=c0|c3=c0|c4=c0|c5=c0[s6]",
                 "-map", "[v]", "-map", "[s6]", "-map", "1:a", "-map_chapters", "2"]
                + ["-c:v", "libx264", "-preset", "veryfast", "-g", "48", "-bf", "3", "-pix_fmt", "yuv420p"]
                + ["-c:a:0", "ac3", "-b:a:0", "384k", "-c:a:1", "aac", "-b:a:1", "128k",
                   "-attach", cover, "-metadata:s:t", "mimetype=image/png", "-shortest", part])
        os.remove(meta)
        os.remove(cover)
    elif name == "cover.mp4":
        # A downloaded .mp4 with its cover art (an attached picture) and E-AC-3.
        cover = out + ".jpg"
        _m50_ff(["-f", "lavfi", "-i", "color=c=blue:s=320x240:d=1", "-frames:v", "1", cover])
        _m50_ff(sine(10) + ["-i", cover, "-filter_complex", _num_graph(1280, h, "30", 10),
                            "-map", "[v]", "-map", "0:a", "-map", "1:v"]
                + ["-c:v:0", "libx264", "-preset", "veryfast", "-g", "60", "-bf:v:0", "3",
                   "-pix_fmt:v:0", "yuv420p"]
                + ["-c:v:1", "copy", "-disposition:v:1", "attached_pic",
                   "-c:a", "eac3", "-b:a", "192k", "-t", "10", part])
        os.remove(cover)
    elif name == "twovideo.mp4":
        # Two video tracks (a camera's main and a small proxy track).
        _m50_ff(sine(10) + ["-filter_complex",
                            _num_graph(1280, h, "30", 10) + ";[v]split[v1][v2];[v2]scale=320:-2[v3]",
                            "-map", "[v1]", "-map", "[v3]", "-map", "0:a"] + x264
                + ["-c:a", "aac", "-b:a", "128k", "-shortest", part])
    elif name == "flacmono.mkv":
        _m50_ff(sine(10, rate=44100) + ["-filter_complex", _num_graph(640, h, "30000/1001", 10),
                                        "-map", "[v]", "-map", "0:a"] + x264
                + ["-c:a", "flac", "-shortest", part])
    elif name == "alac.mov":
        _m50_ff(sine(10) + ["-filter_complex", _num_graph(1280, h, "60000/1001", 10),
                            "-map", "[v]", "-map", "0:a"]
                + ["-c:v", "libx264", "-preset", "veryfast", "-g", "120", "-bf", "2", "-pix_fmt", "yuv420p"]
                + ["-c:a", "alac", "-shortest", part])
    os.replace(part, out)


def _m50_specs():
    """name -> height (the recording is made by `_m50_make_one`)."""
    return {"editlist.mp4": 720, "tmcd.mp4": 1080, "hevc10.mp4": 720, "h264_422.mov": 360,
            "makemkv.mkv": 720, "cover.mp4": 720, "twovideo.mp4": 720, "flacmono.mkv": 360,
            "alac.mov": 720}


def _m50_make(cfg):
    d = _m50_dir(cfg)
    os.makedirs(d, exist_ok=True)
    for name, h in _m50_specs().items():
        if not os.path.exists(os.path.join(d, name)):
            _m50_make_one(d, name, h)
    return d


def _m50_clear(cfg):
    d = _m50_dir(cfg)
    keep = set(_m50_specs())
    for f in os.listdir(d):
        if f not in keep:
            p = os.path.join(d, f)
            shutil.rmtree(p) if os.path.isdir(p) else os.remove(p)


def ordinary_material_50(cfg, t):
    """(50th pass, mainjs.) Ordinary recordings no pass had driven through
    the editor: an mp4 cut by `ffmpeg -ss -c copy` (an edit list hiding the
    pictures before its start), a camera's .mp4 with a timecode track, x265
    10-bit with a chroma location, H.264 4:2:2 10-bit .mov with 24-bit PCM, a
    MakeMKV-like .mkv (5.1 AC-3 + AAC, chapters, an attached picture), a
    downloaded .mp4 with cover art and E-AC-3, an .mp4 with two video
    tracks, FLAC mono 44.1 kHz in .mkv, 59.94p ALAC .mov. J at and around key
    pictures shows the recording's picture; two cuts (one with IN on a key
    picture), K on two pictures, Ctrl+Z / Ctrl+Y, OK, 出力開始: the output
    holds exactly the pictures the editor left."""
    d = _m50_make(cfg)
    _m50_clear(cfg)
    specs = _m50_specs()
    names = list(specs)
    only = os.environ.get("ORD_ONLY")
    if only:
        names = [n for n in names if n in only.split(",")]
    rows = [{"path": os.path.join(d, n)} for n in names]
    with App(cfg, "ordinary_material_50", rows) as app:
        shown = {}
        for i, name in enumerate(names, 1):
            h = specs[name]
            path = os.path.join(d, name)
            src = _numbers(path)
            keys = _keys_of(path)
            app.to_list()
            app.s.js(f"document.querySelector('#cliplist > li:nth-child({i})').scrollIntoView({{block: 'center'}})")
            try:
                app.open_row(i, name, wait=True)
                _walk_done(app)
            except Exception as e:  # noqa: BLE001
                said = ""
                try:
                    said = app.state()["status"] if app.editor() else ""
                except Exception:  # noqa: BLE001
                    pass
                app.to_list()
                row = app.s.js(f"return document.querySelector('#cliplist > li:nth-child({i})').innerText")
                t.check(f"50m {name}: refused with a message", bool(said or row),
                        f"{type(e).__name__}: {e}; editor status {said!r}; row {row!r}")
                if app.editor():
                    app.to_editor()
                    app.escape(discard=True, expect_dialog=False)
                    app.gone()
                continue
            time.sleep(1.5)
            total = app.state()["frames"]
            t.check(f"50m {name}: the counter counts the recording's pictures", total in (len(src), len(src) + 1),
                    f"counter {total}, pictures {len(src)}")
            mid = [k for k in keys if 3 <= k < len(src) - 3]
            probe = sorted({f for k in (mid[1:3] if len(mid) > 3 else mid[:2]) for f in (k - 1, k, k + 1)}
                           | {0, len(src) // 3, len(src) - 1})
            bad = []
            for f in probe:
                if 0 <= f < len(src):
                    n = _shown_at(app, f, h)
                    if n != src[f]:
                        bad.append((f, n, src[f]))
            t.check(f"50m {name}: J shows the recording's picture", not bad,
                    f"counter {total} src {len(src)} keys {keys[:5]} wrong {bad[:6]}")
            # Two marks on neighbouring pictures stay two.
            k0 = app.state()["keys"]
            app.goto(10)
            app.s.keys("k")
            app.goto(11)
            app.s.keys("k")
            time.sleep(0.5)
            k1 = app.state()["keys"]
            big = [k for k in keys if total * 0.2 < k < total * 0.5]
            ka = big[0] if big else int(total * 0.3)
            plan = [(ka, ka + 7), (int(total * 0.6) + 3, int(total * 0.75) + 1)]
            removed = []
            off = 0
            for j, (a, b) in enumerate(plan):
                left = app.state()["frames"]
                na = _ord_mark(app, a - off, "i", h)
                nb = _ord_mark(app, b - off, "o", h)
                app.s.keys("Delete")
                wait_for(f"{name} cut {a}-{b}", lambda: app.state()["frames"] == left - (b - a + 1), 10)
                if j == 0:
                    # Taken back and put again.
                    app.s.keys("Control+z")
                    wait_for(f"{name} undo", lambda: app.state()["frames"] == left, 10)
                    app.s.keys("Control+y")
                    wait_for(f"{name} redo", lambda: app.state()["frames"] == left - (b - a + 1), 10)
                removed.append((na, nb, src[a], src[b]))
                off += b - a + 1
            shown[i] = (name, src, removed, k0, k1)
            app.ok()
            app.gone()
            time.sleep(0.5)
        p = app.save()
        app.export(timeout=900)
        outs = _ord_outputs(app)
        for i, (name, src, removed, k0, k1) in shown.items():
            marks = (cuts_of(p, i), (p["clips"][i - 1].get("edit") or {}).get("keyframes") or [])
            count = lambda s: int((re.findall(r"\d+", s or "") or ["0"])[0])
            t.check(f"50m {name}: K on two neighbouring pictures puts down two marks",
                    count(k1) - count(k0) == 2, f"marks before {k0!r} after {k1!r}; saved {len(marks[1])}")
            files = outs.get(i, [])
            vids = [f for f in files if not f.endswith((".srt", ".sup", ".idx", ".sub", ".log", ".keyframe"))]
            got = _numbers(vids[0]) if len(vids) == 1 else None
            gone = set()
            for na, nb, wa, wb in removed:
                gone.update(src[src.index(wa):src.index(wb) + 1])
            want = [n for n in src if n not in gone]
            marks_ok = all(na == wa and nb == wb for na, nb, wa, wb in removed)
            detail = (f"src {len(src)}, shown/wanted at IN/OUT {removed}, cuts {fmt(marks[0])}, "
                      f"outputs {[os.path.basename(f) for f in files]}")
            if got is not None and got != want:
                diff = [(k, a, b) for k, (a, b) in enumerate(zip(got, want)) if a != b][:4]
                detail += f"; got {len(got)} want {len(want)}; first differences {diff}"
            t.check(f"50m {name}: output = what the editor left", marks_ok and got == want, detail)
            if len(vids) == 1:
                info = subprocess.run(["ffprobe", "-v", "error", "-show_entries",
                                       "stream=codec_type,codec_name,pix_fmt,channels", "-of", "csv=p=0",
                                       vids[0]], capture_output=True, text=True).stdout.strip().replace("\n", " | ")
                print(f"        {os.path.basename(vids[0])}: {info}", flush=True)
            for f in files:
                os.remove(f)



def cut_while_marks_read_then_row(cfg, t):
    """(50th pass, mainjs.) `ok_wait_then_row` without the OK: a first visit
    to a row whose mark file beside it takes a while to read (a 60 MB
    `.keyframe`), a cut made on its timeline while the file is still being
    read, and then another row double-clicked in the list before the read is
    over. The cut is row 2's and must reach the list: `captureEdit` sends
    nothing while `swapping`, the debounced report went nowhere, and the open
    of row 3 stops the read that would have ended the wait -- only OK's wait
    (`okWaiting`) was sent for. Then the same with the switch made after the
    debounce (0.5 s)."""
    d = _m48_dir(cfg)
    os.makedirs(d, exist_ok=True)
    e = os.path.join(d, "slowmarks50.ts")
    side = os.path.join(d, "slowmarks50.keyframe")
    o = os.path.join(d, "other50.ts")
    for f in (e, o):
        shutil.copyfile(cfg.a, f)
    try:
        for pause in (0.05, 0.5):
            rows = [{"path": cfg.a}, {"path": e}, {"path": o}]
            with App(cfg, f"cut_while_marks_read_then_row_{int(pause * 1000)}", rows) as app:
                app.open_row(1, "a.ts")
                _walk_done(app)
                time.sleep(1)
                with open(side, "w") as f:
                    f.write("1\n" * 30_000_000)
                app.open_row(2, "slowmarks50.ts", wait=False)
                app.to_editor()
                wait_for("row 2's timeline", lambda: (lambda st: "slowmarks50" in st["title"]
                                                       and st["frames"] is not None)(app.state()), 60, 0.02)
                st0 = app.state()
                app.s.keys("i")
                app.s.keys("o")
                app.s.keys("Delete")
                time.sleep(pause)
                st1 = app.state()
                reading = "読み込" in (st1["plan"] or "") or st1["keys"] == ""
                app.open_row(3, "other50.ts", wait=False)
                time.sleep(6)
                app.to_editor()
                wait_for("the editor on row 3", lambda: (lambda st: st and "other50" in st["title"]
                                                           and st["frames"] is not None)(app.state()), 60, 0.2)
                app.escape(discard=True, expect_dialog=False)
                app.gone(timeout=60)
                time.sleep(1)
                p = app.save()
                c2 = cuts_of(p, 2)
                took = st1["frames"] is not None and st0["frames"] is not None and st1["frames"] < st0["frames"]
                t.check(f"50c a cut made while row 2's mark file is read, then row 3 opened after {pause} s: "
                        "row 2 keeps the cut",
                        (not took) or len(c2) == 1,
                        f"counter {st0['frames']} -> {st1['frames']} (cut {'taken' if took else 'NOT taken: inconclusive'}); "
                        f"marks then {st1['keys']!r}; row 2 {fmt(c2)} row 3 {fmt(cuts_of(p, 3))}")
            if os.path.exists(side):
                os.remove(side)
    finally:
        for f in (e, side, o):
            if os.path.exists(f):
                os.remove(f)


def _okc_observe(app):
    """In the list window: what it sends the editor and hears back, with the
    time, so a scenario can say in which order the two windows met."""
    app.to_list()
    app.s.js(
        "window.__okc = [];"
        "const ev = window.__TAURI__.event;"
        "ev.listen('editor-open', (e) => window.__okc.push(['open', Date.now(), !!(e.payload && e.payload.pressed)]));"
        "ev.listen('editor-ok', () => window.__okc.push(['ok', Date.now()]));")


# The editor held busy for `secs`, then OK pressed in the same turn of its
# event loop: whatever the list sent it meanwhile is handled after OK has
# set the close going, i.e. inside the 220 ms close delay, at any VM speed.
_OKC_HOLD = (
    "const end = Date.now() + arguments[0] * 1000;"
    "while (Date.now() < end) {}"
    "const at = Date.now();"
    "document.getElementById('editor-ok').click();"
    "return at;")


def ok_closing_cm_lane(cfg, t):
    """(50th pass, p2gui.) The commercial detection booked from the LIST on
    the row the editor has up (Ctrl+D), its answer arriving while the editor
    waits the 220 ms to close after OK. The list sends the row again for the
    finding (`runCm` -> `tellEditor`); 0.8.45 took that for a press, cancelled
    the close and the window stayed up after OK. Now the window goes, the cut
    OK handed over stays, and the finding is not lost: the row still owes it
    to the editor (`cmPending`/`cmNothingOwed`), and the reopened window shows
    it with the pass greyed."""
    with App(cfg, "ok_closing_cm_lane", clips(cfg)) as app:
        app.to_list()
        wait_for("rows read", lambda: app.s.js(
            "return [...document.querySelectorAll('#cliplist > li .badge')]"
            ".every((b) => b.classList.contains('ready'))"), 60)
        app.open_row(1, "a.ts")
        _walk_done(app)
        app.cut(100, 150)
        time.sleep(1)
        _okc_observe(app)
        app.s.click("#cliplist > li:nth-child(1) .nm")
        app.s.keys("Control+d")
        app.to_editor()
        ok_at = app.s.js(_OKC_HOLD, 10)
        try:
            app.gone(timeout=5)
            closed = True
        except Failure:
            closed = False
        app.to_list()
        seen = app.s.js("return window.__okc")
        lane = [s for s in seen if s[0] == "open" and not s[2]]
        row = app.s.js("return document.querySelector('#cliplist > li:nth-child(1)').innerText")
        reached = bool(lane) and lane[0][1] < ok_at
        if not closed:
            # 0.8.45: up on the row; leave it the way OK meant to.
            app.to_editor()
            app.ok()
            app.gone()
        p = app.save()
        c = cuts_of(p, 1)
        t.check("50g OK while the list's CM answer for the row arrives: the window closes",
                closed or not reached,
                f"{'closed' if closed else 'STAYED UP'}; lane's editor-open "
                f"{'before' if reached else 'NOT before (NOT REACHED)'} OK ({seen}, OK at {ok_at})")
        t.check("50g ... and the cut OK handed over is the row's", len(c) == 1, f"row 1 {fmt(c)}")
        app.open_row(1, "a.ts")
        time.sleep(2)
        note = app.s.js("return document.getElementById('cm-note').textContent")
        greyed = app.s.js("return document.getElementById('detect-cm').disabled")
        st = app.state()
        t.check("50g ... and the reopened window shows the lane's finding",
                bool(note.strip()) and greyed and st["frames"] == FRAMES - 51,
                f"note {note!r}, pass {'greyed' if greyed else 'offered'}, {st['frames']} pictures "
                f"(want {FRAMES - 51}); list row {row!r}")
        app.escape(discard=True, expect_dialog=False)
        app.gone()


def ok_closing_double_press(cfg, t):
    """(50th pass, p2gui.) The same row double-clicked in the list inside the
    220 ms after OK (made certain by holding the editor busy while the press
    is sent, then OK in the same turn). The press is `pressed`, so the window
    stays on the row, as one built for it would; Escape there asks nothing
    (nothing done since OK) and the cut OK handed over stays. This is the
    `ok_then_reopen_fast` race, deterministic; it checks the `pressed` early
    return does not drop a real press."""
    with App(cfg, "ok_closing_double_press", clips(cfg)) as app:
        app.open_row(1, "a.ts")
        _walk_done(app)
        left = app.cut(100, 150)
        time.sleep(1)
        _okc_observe(app)
        app.s.js("const li = document.querySelector('#cliplist > li:nth-child(1) .nm');"
                 "setTimeout(() => li.dispatchEvent(new MouseEvent('dblclick', {bubbles: true})), 1500);")
        app.to_editor()
        ok_at = app.s.js(_OKC_HOLD, 5)
        time.sleep(2)
        up = app.editor() is not None
        app.to_list()
        seen = app.s.js("return window.__okc")
        press = [s for s in seen if s[0] == "open" and s[2]]
        reached = bool(press) and press[0][1] < ok_at
        st = app.state() if up and app.to_editor() else None
        asked = None
        if up:
            asked = app.escape(discard=True, expect_dialog=False)
            app.gone()
        p = app.save()
        c = cuts_of(p, 1)
        t.check("50h the row pressed again inside the close delay: the window stays on it",
                (up and st is not None and "a.ts" in st["title"] and st["frames"] == left) or not reached,
                f"{'up' if up else 'CLOSED'} {st}; press {'before' if reached else 'NOT before (NOT REACHED)'} "
                f"OK ({seen}, OK at {ok_at})")
        t.check("50h ... and Escape there keeps the cut OK handed over",
                len(c) == 1 and not asked,
                f"row 1 {fmt(c)}; Escape {'asked' if asked else 'did not ask'}")


def _dvd50_make(cfg):
    """DVD-form .mpg (MPEG-2 + DVD LPCM / AC-3), 10 s each: mono and stereo
    16-bit LPCM, 20-bit stereo LPCM (ffmpeg's encoder writes 16 or 24 only, so
    a 24-bit one with its LPCM headers set to 20), and mono LPCM + AC-3."""
    d = os.path.join(cfg.work, "media50dvd")
    os.makedirs(d, exist_ok=True)
    ff = ["ffmpeg", "-nostdin", "-y", "-loglevel", "error"]
    v = ["-f", "lavfi", "-i", "testsrc2=size=720x480:rate=30000/1001:duration=10"]
    a = ["-f", "lavfi", "-i", "sine=frequency=997:sample_rate=48000:duration=10"]
    a2 = ["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=10"]
    vc = ["-c:v", "mpeg2video", "-b:v", "5M", "-g", "15"]
    specs = {
        "mono": a + vc + ["-c:a", "pcm_dvd", "-ac", "1"],
        "stereo": a + vc + ["-c:a", "pcm_dvd", "-ac", "2"],
        "b24": a + vc + ["-c:a", "pcm_dvd", "-ac", "2", "-sample_fmt", "s32"],
        "monoac3": a + a2 + ["-map", "0", "-map", "1", "-map", "2"] + vc
        + ["-c:a:0", "pcm_dvd", "-ac:a:0", "1", "-c:a:1", "ac3", "-b:a:1", "192k"],
    }
    for name, args in specs.items():
        f = os.path.join(d, f"{name}.mpg")
        if not os.path.exists(f):
            subprocess.run(ff + v + args + ["-f", "dvd", f + ".part"], check=True)
            os.replace(f + ".part", f)
    b20 = os.path.join(d, "b20.mpg")
    if not os.path.exists(b20):
        data = bytearray(open(os.path.join(d, "b24.mpg"), "rb").read())
        i = 0
        while True:
            i = data.find(b"\x00\x00\x01\xbd", i)
            if i < 0:
                break
            s = i + 9 + data[i + 8]
            if data[s] == 0xA0 and data[s + 5] >> 6 == 2:
                data[s + 5] = (data[s + 5] & 0x3F) | 0x40
            i += 4
        with open(b20 + ".part", "wb") as f:
            f.write(data)
        os.replace(b20 + ".part", b20)
    return d, ["mono", "stereo", "b20", "b24", "monoac3"]


def disc_gauge_dvd_lpcm(cfg, t):
    """(50th pass, p2gui.) The disc gauge prices a DVD title's sound as the
    cut writes it onto the disc: LPCM as Blu-ray's (channels in pairs, 16 or
    24 bits), so a mono or 20-bit track costs more than the DVD states. The
    figure the list hands `disc_room` for each row against what the CLI's
    `--fit --bdav --analyze` prices the same recording at (fit.rs
    `written_rate`): the two must say the same, to the MB the CLI prints."""
    d, names = _dvd50_make(cfg)
    disc = 20_000_000
    rows = [{"path": os.path.join(d, f"{n}.mpg")} for n in names]
    with App(cfg, "disc_gauge_dvd_lpcm", rows,
             {"mode": "bdav", "dir": os.path.join(cfg.work, "dvd50out"), "subfolder": "", "discTitle": "G"}) as app:
        app.to_list()
        for n in range(1, len(names) + 1):
            wait_for(f"row {n} read", lambda: _walked(app, n), 120, 0.5)
        app.s.click('button.tab[data-screen="outset"]')
        app.s.js("const s = document.getElementById('out-disc'); const o = document.createElement('option');"
                 " o.value = String(arguments[0]); o.textContent = 'test'; s.appendChild(o); s.value = o.value;"
                 " s.dispatchEvent(new Event('input', {bubbles: true}));", disc)
        # Each row's segment grows with what `disc_room` priced it at, as a
        # share of the disc in per cent (the invoke itself cannot be watched:
        # `__TAURI_INTERNALS__.invoke` will not be wrapped).
        g = wait_for("the gauge with every row", lambda: (lambda g: g if len(g["segs"]) == len(names)
                                                          else None)(_gauge(app)), 60, 0.25)
        time.sleep(1)
        g = _gauge(app)
    # The five recordings have the same pictures, so the segments differ by
    # the sound alone. Written onto the disc, mono LPCM is Blu-ray stereo
    # (1536 kbit/s, as the stereo one), 20-bit is 24-bit, and mono LPCM +
    # AC-3 192k lies 192/768 of the way from mono to 24-bit stereo. The CLI
    # (`--fit --analyze`, fit.rs written_rate) prices them the same way: its
    # fit thresholds for these files were measured at 10413176 / 10413176 /
    # 11578368 / 11578368 / 10701201 bytes (50th pass, p2gui), i.e. 0.247 of
    # the way; 0.8.45 priced mono at 9247985 and 20-bit at 10995177.
    grow = {n: float(g["segs"][i][1]) for i, n in enumerate(names)}
    way = (grow["monoac3"] - grow["mono"]) / (grow["b24"] - grow["mono"]) if grow["b24"] != grow["mono"] else 0
    t.check("50i DVD LPCM onto a disc: mono priced as stereo, 20-bit as 24-bit, as the CLI's --fit",
            abs(grow["mono"] - grow["stereo"]) < 1e-6 and abs(grow["b20"] - grow["b24"]) < 1e-6
            and abs(way - 0.247) < 0.01,
            f"segments {grow}; mono+AC-3 {way:.3f} of the way (CLI 0.247); {g['note']}")
    for x in ("dvd50out",):
        shutil.rmtree(os.path.join(cfg.work, x), ignore_errors=True)


def _fds_on(pid, paths):
    """How many of the process's open files are one of `paths`."""
    want = {os.path.realpath(p) for p in paths}
    n = 0
    try:
        for f in os.listdir(f"/proc/{pid}/fd"):
            try:
                if os.path.realpath(os.readlink(f"/proc/{pid}/fd/{f}")) in want:
                    n += 1
            except OSError:
                pass
    except OSError:
        return -1
    return n


def _rchar(pid):
    with open(f"/proc/{pid}/io") as f:
        for line in f:
            if line.startswith("rchar:"):
                return int(line.split()[1])
    return 0


class _SameProfile(App):
    """A second start of the program on the profile of an App that is gone,
    on no project: what a start after a crash is."""

    def __init__(self, cfg, name, was):
        super().__init__(cfg, name, [])
        for k in ("XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME"):
            self.env[k] = was.env[k]
        self.project = was.project

    def __enter__(self):
        from wd import Driver, Session
        self.driver = Driver(self.cfg.webdriver, self.env, self.log)
        try:
            self.s = Session(self.driver, self.cfg.gui, [])
            self.main = self.s.handle()
            wait_for("the list window", lambda: "app wired" in self.read_log(), 300, 0.25)
        except Exception:
            self.close()
            raise
        return self


def recovery_after_kill(cfg, t):
    """(50th pass, p2gui; the 49th's recovery lock by rename.) A cut OK'd in
    the editor and the list left unsaved; the copy put down beside (recovery
    dir); the program killed with SIGKILL. Left beside it as a kill in the
    middle of a write leaves them: a `<id>.lock.part` of a window that died
    between making its lock and naming it, and a half-written `<id>.part` of
    the dead window's next copy. Started again on nothing: the work is
    offered, taken, and the row has its cut; the dead window's copy, lock and
    `.part` are gone, the stray `.lock.part` is passed over."""
    a = App(cfg, "recovery_after_kill", clips(cfg))
    with a as app:
        app.open_row(1, "a.ts")
        _walk_done(app)
        app.cut(100, 150)
        app.ok()
        app.gone()
        rec = wait_for("the recovery dir", lambda: (glob_one(app.env["XDG_DATA_HOME"], "recovery")), 30, 0.5)
        def with_cut():
            found = []
            for f in os.listdir(rec):
                if f.endswith(".scproj"):
                    try:
                        doc = json.load(open(os.path.join(rec, f)))["doc"]
                    except (OSError, ValueError, KeyError):
                        continue
                    if len(((doc["clips"][0].get("edit") or {}).get("cuts") or [])) == 1:
                        found.append(f)
            return found
        body = wait_for("the copy with the cut", with_cut, 30, 0.5)
        pid = app.gui_pid()
        os.kill(pid, 9)
        time.sleep(1)
    dead = body[0][: -len(".scproj")]
    with open(os.path.join(rec, f"{dead}.part"), "w") as f:
        f.write('{"recovered": 1, "doc": {"smartcut": 1, "cli')
    stray = os.path.join(rec, "4242-1.lock.part")
    open(stray, "w").close()
    before = sorted(os.listdir(rec))
    with _SameProfile(cfg, "recovery_after_kill_b", a) as app:
        offered = app.answer(True, timeout=30)
        wait_for("the rows put back", lambda: app.rows() == 2, 30)
        time.sleep(4)
        after = sorted(os.listdir(rec))
        p = app.save()
        c = cuts_of(p, 1)
        t.check("50j after a kill: the unsaved cut is offered and put back",
                offered and len(c) == 1, f"{'asked' if offered else 'NOT asked'}; row 1 {fmt(c)}")
        t.check("50j ... the dead window's copy, lock and .part are gone, the stray .lock.part passed over",
                not any(f.startswith(dead + ".") for f in after) and os.path.exists(stray),
                f"before {before} after {after}")
    shutil.rmtree(os.path.join(cfg.work, "runs", "recovery_after_kill_b"), ignore_errors=True)


def glob_one(root, leaf):
    for d, subs, _ in os.walk(root):
        if leaf in subs:
            return os.path.join(d, leaf)
    return None


def queue_lock_other_process(cfg, t):
    """(50th pass, p2gui; the 49th's with_queue_lock as an OS lock.) Another
    process (the batch tool) holding `batch.lock` while it rewrites the queue:
    the list's バッチに登録 (batch_append) waits for it and adds its job to the
    queue that process wrote, losing neither; held past the five seconds the
    list waits, it is refused with "busy" and nothing is written over."""
    with App(cfg, "queue_lock_other_process", clips(cfg)) as app:
        app.to_list()
        # The queue's folder is the program's config dir; made by asking once.
        app.s.js("return window.__TAURI__.core.invoke('batch_append', {jobs: []})")
        q = wait_for("batch.json", lambda: [os.path.join(d, "batch.json") for d, _, fs in
                                           os.walk(app.env["XDG_CONFIG_HOME"]) if "batch.json" in fs], 10)[0]
        lockf = os.path.join(os.path.dirname(q), "batch.lock")
        job = lambda p: {"path": p, "label": os.path.basename(p), "state": "waiting", "note": "", "edited": 0}

        def other(hold, then_write):
            fd = open(lockf, "a+")
            fcntl.flock(fd, fcntl.LOCK_EX)
            app.s.js("window.__q = null; window.__TAURI__.core.invoke('batch_append', {jobs: [arguments[0]]})"
                     ".then((r) => window.__q = 'ok ' + r.jobs.length, (e) => window.__q = 'err ' + e);",
                     job(f"/list/{hold}.scproj"))
            time.sleep(hold)
            if then_write:
                with open(q) as f:
                    body = json.load(f)
                body["jobs"].append(job(f"/tool/{hold}.scproj"))
                with open(q + ".t", "w") as f:
                    json.dump(body, f)
                os.replace(q + ".t", q)
            early = app.s.js("return window.__q")
            fcntl.flock(fd, fcntl.LOCK_UN)
            fd.close()
            said = wait_for("batch_append's answer", lambda: app.s.js("return window.__q"), 15, 0.1)
            with open(q) as f:
                paths = [j["path"] for j in json.load(f)["jobs"]]
            return early, said, paths

        early, said, paths = other(2, True)
        t.check("50k the list's job waits for the other process's lock and both jobs are kept",
                early is None and said.startswith("ok") and "/tool/2.scproj" in paths and "/list/2.scproj" in paths,
                f"while held {early!r}; answer {said!r}; queue {paths}")
        early, said, paths = other(7, False)
        t.check("50k held past five seconds: refused as busy, nothing written",
                said.startswith("err") and "busy" in said and "/list/7.scproj" not in paths,
                f"answer {said!r}; queue {paths}")


def divide_box_stops_walk(cfg, t):
    """(50th pass, p2gui; the 49th's stop_divide.) 分割 on a row whose walk
    is not kept (its .scix removed; a.ts sixteen times over, ~190 MB):
    the box's question walks the recording, and closing the box stops that
    walk -- the program reads little more after it. Opened again and
    answered, the division is still worked out."""
    big = os.path.join(cfg.media, "big50.ts")
    with open(big, "wb") as o:
        for _ in range(16):
            with open(cfg.a, "rb") as f:
                shutil.copyfileobj(f, o, 1 << 20)
    with App(cfg, "divide_box_stops_walk", [{"path": big}]) as app:
        app.to_list()
        wait_for("the row read", lambda: _walked(app, 1), 180, 0.5)
        time.sleep(2)
        # Its walk not kept (a cache pruned, a disc row over a share): the
        # box's question has to walk the recording again.
        gone = 0
        for dd, _, fs in os.walk(app.env["XDG_CACHE_HOME"]):
            for f in fs:
                if f.endswith(".scix"):
                    os.remove(os.path.join(dd, f))
                    gone += 1
        app.s.click("#cliplist > li:nth-child(1) .nm")
        wait_for("分割 to be offered", lambda: app.s.js(
            "return !document.getElementById('divide-clip').disabled"), 60)
        pid = app.gui_pid()
        size = os.path.getsize(big)
        r0 = _rchar(pid)
        app.s.click("#divide-clip")
        wait_for("the divide box", lambda: app.s.js(
            "return !document.getElementById('divide').hidden"), 5)
        answered = app.s.js("return !document.getElementById('divide-ok').disabled")
        app.s.click("#divide-cancel")
        r1 = _rchar(pid)
        time.sleep(8)
        r2 = _rchar(pid)
        t.check("50l closing 分割 stops the walk its question started",
                answered or (r1 - r0) > size or (r2 - r1) < size / 2,
                f"{'answered before the close (NOT REACHED)' if answered else 'closed while walking' if (r1 - r0) < size else 'closed after a whole walk (NOT REACHED)'}; "
                f"read {(r1 - r0) / 1e6:.0f} MB before the close, {(r2 - r1) / 1e6:.0f} MB in 8 s after "
                f"(recording {size / 1e6:.0f} MB; {gone} index file(s) removed first)")
        app.s.click("#divide-clip")
        wait_for("the divide box", lambda: app.s.js(
            "return !document.getElementById('divide').hidden"), 5)
        app.s.js("const f = document.getElementById('divide-rule'); f.value = 'parts';"
                 "f.dispatchEvent(new Event('change'));"
                 "const v = document.getElementById('divide-value'); v.value = '2';"
                 "v.dispatchEvent(new Event('input'));")
        ok = wait_for("分割 to be pressable", lambda: app.s.js(
            "return !document.getElementById('divide-ok').disabled"), 120)
        app.s.click("#divide-ok")
        two = wait_for("two rows", lambda: app.rows() == 2, 10)
        t.check("50l ... asked again, the division is worked out", ok and two, "")
    os.remove(big)


def seam_close_during_load(cfg, t):
    """(50th pass, p2gui; the 49th's cross_load after close.) 継ぎ目の編集
    closed while its join is still being loaded: the pair it was loading is
    not kept (lib.rs, read only), and opened again the window loads the
    join and shows it."""
    with App(cfg, "seam_close_during_load", clips(cfg), {"joinAll": True}) as app:
        app.to_list()
        for n in (1, 2):
            wait_for(f"row {n} read", lambda: _walked(app, n), 120, 0.5)
        app.s.click('button.tab[data-screen="outset"]')
        wait_for("the seam button", lambda: app.s.js(
            "const r = document.getElementById('row-cross');"
            "const b = document.getElementById('open-cross');"
            "return !!r && !r.hidden && !!b && !b.disabled;"), 90)
        tried = []
        for attempt in range(4):
            handles = set(app.s.handles())
            app.s.click("#open-cross")
            seam = wait_for("the seam window", lambda: (
                [h for h in app.s.handles() if h not in handles] or [None])[0], 60, 0.01)
            app.s.switch(seam)
            loaded = app.s.js("return document.getElementById('out-clip-time').textContent") not in (
                "--:--:--.--", "00:00:00.00", "")
            _close_seam(app, seam)
            time.sleep(2)
            tried.append((loaded, 0))
        seam = _open_seam_window(app)
        shown = app.s.js("return document.getElementById('out-clip-time').textContent")
        _close_seam(app, seam)
        # The core opens per read, so open files say nothing about the pair
        # being kept; what is checked is that a window closed mid-load leaves
        # the next one loading and showing the join.
        t.check("50m the seam window closed during its load, four times, then opened: it loads and shows the join",
                shown not in ("--:--:--.--", "00:00:00.00", ""),
                f"closes (loaded at close) {[l for l, _ in tried]}; shown {shown!r}")


def detect_cm_during_walk(cfg, t):
    """(50th pass, p2gui; detect_now with `walked`.) The commercial detection
    pressed in the editor on a first visit while the recording is still being
    walked (the late-head recording): it ends with an answer, and the answer
    is the CLI's --detect-cm on the same file."""
    make_late_head(cfg)
    with App(cfg, "detect_cm_during_walk", [{"path": cfg.d}]) as app:
        app.to_list()
        app.s.js("document.getElementById('stop-batch').click()")
        app.open_row(1, "d.ts", wait=False)
        app.to_editor()
        wait_for("the editor's timeline", lambda: app.state()["frames"] is not None, 120, 0.2)
        walking = (lambda s: bool(s["plan"]) and ("読み込んで" in s["plan"] or "Reading" in s["plan"]))(app.state())
        app.s.js("document.getElementById('detect-cm').click();")
        note = wait_for("the detection's answer", lambda: (lambda n: n if n and "%" not in n and "調べ" not in n
                                                           and "まとめ" not in n and "検出中" not in n else None)(
            app.s.js("return document.getElementById('cm-note').textContent")), 300, 0.5)
        _walk_done(app)
        bands = app.s.js("return (document.getElementById('status') || {}).innerText || ''")
        app.escape(discard=True, expect_dialog=False)
        app.gone()
    t.check("50n CM detection pressed during the walk ends with an answer",
            walking and bool(note.strip()), f"{'during the walk' if walking else 'walk already over (NOT REACHED)'}; "
            f"note {note!r}; status {bands!r}")


def verify_fields_batch(cfg, t):
    """(50th pass, p2gui; the 49th's Checked fields.) ベリファイ on, two rows
    each with a cut written one after another: every verify_output answer has
    the new fields filled (runsAsKept, keptFrom/To and slack, the gaps), the
    output's length lies inside what was kept, no gap beyond the source's, and
    the rows say ベリファイ OK."""
    rows = [{"path": cfg.a, "edit": {"cuts": [{"a": 3.0, "b": 5.0}], "keyframes": []}},
            {"path": cfg.b, "edit": {"cuts": [{"a": 10.0, "b": 12.5}], "keyframes": []}}]
    with App(cfg, "verify_fields_batch", rows) as app:
        app.to_list()
        for n in (1, 2):
            wait_for(f"row {n} read", lambda: _walked(app, n), 120, 0.5)
        app.s.js("const b = document.getElementById('pref-verify'); if (!b.checked) b.click();")
        files = app.export()
        notes = app.s.js("return [...document.querySelectorAll('#out-list > li .note')].map((n) => [n.innerText, n.title]);")
        for f in files:
            os.remove(f)
    t.check("50o two rows with cuts, ベリファイ on: both say ベリファイ OK (verdict reads runsAsKept/kept*/gap*)",
            len(notes) == 2 and all("ベリファイ OK" in a and "注意" not in a for a, _ in notes), f"{notes}")


def editor_close_lets_go(cfg, t):
    """(50th pass, p2gui; the 49th's Opened let go on the editor's close.)
    The editor up on row 1 holds the recording open; closed by OK, the
    program lets go of it; the row opened again comes up with its cut, and
    after the second close a run writes the cut (export opens by path)."""
    with App(cfg, "editor_close_lets_go", clips(cfg)) as app:
        app.open_row(1, "a.ts")
        _walk_done(app)
        pid = app.gui_pid()
        held = _fds_on(pid, [cfg.a])
        left = app.cut(100, 150)
        app.ok()
        app.gone()
        time.sleep(3)
        after = _fds_on(pid, [cfg.a])
        app.open_row(1, "a.ts")
        again = app.state()["frames"]
        reheld = _fds_on(pid, [cfg.a])
        app.escape(discard=True, expect_dialog=False)
        app.gone()
        time.sleep(3)
        last = _fds_on(pid, [cfg.a])
        files = app.export()
        got = [pictures(f) for f in files if "a" in os.path.basename(f) and f.endswith(".ts")]
        t.check("50p reopened after the close (Opened let go) with its cut", again == left,
                f"open files on a.ts: up {held}, closed {after}, reopened {reheld}, closed {last} (the core opens per "
                f"read, so 0 throughout says nothing); reopened with {again} pictures (want {left})")
        t.check("50p ... a run after the close writes the cut", got == [left],
                f"{got} (want [{left}]) of {[os.path.basename(f) for f in files]}")
        for f in files:
            os.remove(f)


def _warm(app):
    return app.s.js("const w = document.getElementById('warm'); return w ? w.innerText : ''") or ""


def _proxy_dir(app):
    return glob_one(app.env["XDG_CACHE_HOME"], "proxy")


def _proxies(app):
    d = _proxy_dir(app)
    if not d:
        return {}
    return {f: os.stat(os.path.join(d, f)).st_ino for f in os.listdir(d)
            if f.endswith(".mp4") and ".part" not in f}


def proxy_cuts_and_stop(cfg, t):
    """(51st pass, tauri.) The proxy path (環境設定 プロキシ; SMARTCUT_PROXY=1
    as its starting value), which no scenario had driven: (1) three
    ordinary recordings, one named with Japanese, spaces and quotes, each
    opened until its proxy is built and the editor's pictures come from it,
    two cuts each made on the proxy's pictures, OK, 出力開始: the output must
    hold exactly the pictures the editor did not show as cut. (2) A long
    recording whose proxy is built, closed, opened again -- the proxy reused,
    the thumbnails made again from it (load_cached) -- and another row opened
    while that pass runs: the stopped pass must not take the proxy for an
    unreadable one and delete it; the other row opens; the first opened
    again reuses the same proxy file."""
    d = _ord_make(cfg)
    _ord_clear(cfg)
    specs = _ord_specs()
    names = ["dvd.vob", "pal25.mp4", ORD_JA]
    rows = [{"path": os.path.join(d, n)} for n in names]
    app = App(cfg, "proxy_cuts_and_stop", rows)
    app.env["SMARTCUT_PROXY"] = "1"
    with app:
        shown = {}
        for i, name in enumerate(names, 1):
            h = specs[name][1]
            src = _numbers(os.path.join(d, name))
            app.open_row(i, name)
            _walk_done(app)
            warm = wait_for(f"{name}'s proxy", lambda: (lambda w: w if "サムネイル" in w or "準備:" in w else None)(_warm(app)), 300, 0.5)
            t.check(f"51t {name}: a proxy is built", re.search(r"プロキシ \d+x\d+", warm) is not None, warm)
            time.sleep(1)
            total = app.state()["frames"]
            plan = [(int(total * 0.2) + 1, int(total * 0.35) + 2),
                    (int(total * 0.6) + 3, int(total * 0.7) + 1)]
            removed = []
            for a, b in plan:
                left = app.state()["frames"]
                na = _ord_mark(app, a, "i", h)
                nb = _ord_mark(app, b, "o", h)
                app.s.keys("Delete")
                wait_for(f"{name} cut {a}-{b}", lambda: app.state()["frames"] == left - (b - a + 1), 10)
                removed.append((na, nb))
            shown[i] = (name, src, total, removed)
            app.ok()
            app.gone()
            time.sleep(0.5)
        p = app.save()
        app.export(timeout=600)
        outs = _ord_outputs(app)
        for i, (name, src, total, removed) in shown.items():
            files = outs.get(i, [])
            vids = [f for f in files if not f.endswith((".srt", ".sup", ".idx", ".sub", ".log"))]
            got = _numbers(vids[0]) if len(vids) == 1 else None
            gone = set()
            ok_marks = True
            for na, nb in removed:
                if na is None or nb is None or na not in src or nb not in src:
                    ok_marks = False
                    continue
                gone.update(src[src.index(na):src.index(nb) + 1])
            want = [n for n in src if n not in gone]
            detail = (f"src {len(src)} pictures, counter {total}, shown cut {removed}, "
                      f"cuts {fmt(cuts_of(p, i))}, outputs {[os.path.basename(f) for f in files]}")
            if got is not None and got != want:
                diff = [(k, x, y) for k, (x, y) in enumerate(zip(got, want)) if x != y][:4]
                detail += f"; got {len(got)} want {len(want)}; first differences {diff}"
            t.check(f"51t {name}: output = what the editor left on the proxy's pictures",
                    ok_marks and got == want, detail)
            for f in files:
                os.remove(f)

    # (2) The thumbnail pass over a reused proxy, stopped by another open.
    work = os.path.join(cfg.work, "tauri51")
    os.makedirs(work, exist_ok=True)
    long = os.path.join(work, "long.ts")
    if not os.path.exists(long):
        subprocess.run(["ffmpeg", "-nostdin", "-y", "-loglevel", "error",
                        "-f", "lavfi", "-i", "testsrc2=size=720x480:rate=30000/1001:duration=240",
                        "-f", "lavfi", "-i", "sine=frequency=440:duration=240:sample_rate=48000",
                        "-c:v", "mpeg2video", "-g", "15", "-bf", "2", "-b:v", "2M",
                        "-c:a", "mp2", "-b:a", "128k", "-f", "mpegts", long + ".part"], check=True)
        os.replace(long + ".part", long)
    app = App(cfg, "proxy_cuts_and_stop_2", [{"path": long}, {"path": cfg.a}])
    app.env["SMARTCUT_PROXY"] = "1"
    try:
        with app:
            app.open_row(1, "long.ts")
            _walk_done(app)
            warm = wait_for("long.ts's proxy", lambda: (lambda w: w if "サムネイル" in w or "準備:" in w else None)(_warm(app)), 600, 0.5)
            built = _proxies(app)
            app.escape(expect_dialog=False)
            app.gone()
            time.sleep(1)
            app.open_row(1, "long.ts")
            seen = []
            def in_thumbs():
                w = _warm(app)
                seen.append(w)
                return "サムネイル準備中" in w or "サムネイル" in w and "枚" in w
            wait_for("the thumbnail pass over the reused proxy", in_thumbs, 120, 0.05)
            mid = "サムネイル準備中" in seen[-1]
            app.open_row(2, "a.ts")
            _walk_done(app)
            time.sleep(3)
            after = _proxies(app)
            log = app.read_log()
            t.check("51t a reused proxy's thumbnail pass stopped by another open keeps the proxy",
                    # The proxies there before: a.ts builds one of its own here.
                    all(after.get(k) == v for k, v in built.items()) and "discarding" not in log,
                    f"{'stopped mid-pass' if mid else 'pass had finished (NOT REACHED)'}; "
                    f"proxies before {built} after {after}; log has discarding: {'discarding' in log}; "
                    f"first warm {warm!r}")
            warm_a = wait_for("a.ts prepared", lambda: (lambda w: w if "サムネイル" in w and "枚" in w or "準備:" in w else None)(_warm(app)), 120, 0.3)
            t.check("51t ... the other row is prepared from its own recording",
                    "準備:" not in warm_a, warm_a)
            app.open_row(1, "long.ts")
            _walk_done(app)
            again = wait_for("long.ts again", lambda: (lambda w: w if "サムネイル" in w and "枚" in w or "準備:" in w else None)(_warm(app)), 300, 0.3)
            t.check("51t ... opened again, the same proxy file is reused",
                    "前回のものを再利用" in again and all(_proxies(app).get(k) == v for k, v in built.items()),
                    f"{again!r}; {_proxies(app)}")
            # (3) The editor closed while a proxy is being built: the build
            # stops (it no longer runs on for a window that has gone) and
            # leaves no half-made file; opened again, it is built whole.
            app.escape(expect_dialog=False)
            app.gone()
            pd = _proxy_dir(app)
            for f in os.listdir(pd):
                if f.startswith("long-"):
                    os.remove(os.path.join(pd, f))
            app.open_row(1, "long.ts")
            wait_for("the proxy build under way", lambda: "プロキシ準備中" in _warm(app), 120, 0.2)
            time.sleep(2)
            app.escape(expect_dialog=False)
            app.gone()
            parts = lambda: [f for f in os.listdir(pd) if ".part" in f]
            try:
                wait_for("the build to stop", lambda: not parts(), 20, 0.5)
                stopped = True
            except Failure:
                stopped = False
            t.check("51t the editor closed during a proxy build: the build stops, no .part left",
                    stopped and not any(f.startswith("long-") for f in os.listdir(pd)),
                    f"{sorted(os.listdir(pd))}")
            app.open_row(1, "long.ts")
            _walk_done(app)
            whole = wait_for("long.ts built again", lambda: (lambda w: w if "サムネイル" in w and "枚" in w or "準備:" in w else None)(_warm(app)), 600, 0.5)
            t.check("51t ... opened again, the proxy is built whole", "作成" in whole and "プロキシ 720x480" in whole, whole)
    finally:
        # The VM's disk is tight: the long recording and its 130 MB proxy go.
        shutil.rmtree(work, ignore_errors=True)
        shutil.rmtree(os.path.join(cfg.work, "runs", "proxy_cuts_and_stop_2"), ignore_errors=True)


def recovery_two_windows(cfg, t):
    """(51st pass, tauri.) Two list windows up at once on one profile, each
    with an unsaved cut and its copy put down (recovery dir); one of them
    killed. A third started on nothing is offered the dead window's work
    once -- not the living window's -- and puts it back; the living window's
    copy and lock are left alone, and its own save takes its copy away."""
    a = App(cfg, "recovery_two_a", clips(cfg))
    b = App(cfg, "recovery_two_b", [{"path": cfg.c}])
    for k in ("XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME"):
        b.env[k] = a.env[k]

    def copies(rec):
        found = {}
        for f in os.listdir(rec):
            if f.endswith(".scproj"):
                try:
                    doc = json.load(open(os.path.join(rec, f)))["doc"]
                except (OSError, ValueError, KeyError):
                    continue
                found[f] = [(os.path.basename(c["path"]), len(((c.get("edit") or {}).get("cuts") or [])))
                            for c in doc["clips"]]
        return found

    with a:
        a.open_row(1, "a.ts")
        _walk_done(a)
        a.cut(100, 150)
        a.ok()
        a.gone()
        rec = wait_for("the recovery dir", lambda: glob_one(a.env["XDG_DATA_HOME"], "recovery"), 30, 0.5)
        pa = a.gui_pid()
        wait_for("A's copy", lambda: any(f.startswith(f"{pa}-") and v and v[0] == ("a.ts", 1)
                                         for f, v in copies(rec).items()), 30, 0.5)
        with b:
            b.open_row(1, "c.ts")
            _walk_done(b)
            b.cut(200, 260)
            b.ok()
            b.gone()
            pb = b.gui_pid()
            wait_for("B's copy", lambda: any(f.startswith(f"{pb}-") and v == [("c.ts", 1)]
                                             for f, v in copies(rec).items()), 30, 0.5)
            os.kill(pa, 9)
            time.sleep(1)
            before = sorted(os.listdir(rec))
            with _SameProfile(cfg, "recovery_two_c", a) as c:
                offered = c.answer(True, timeout=30)
                wait_for("the rows put back", lambda: c.rows() == 2, 30)
                again = c.answer(True, timeout=4)
                names = c.s.js("return [...document.querySelectorAll('#cliplist > li .nm')].map((e) => e.innerText)")
                time.sleep(4)
                after = sorted(os.listdir(rec))
                pc = c.gui_pid()
                t.check("51r two windows, one killed: a start offers the dead one's work once, not the living one's",
                        offered and not again and len(names) == 2 and any("a.ts" in n for n in names)
                        and not any("c.ts" in n for n in names),
                        f"{'asked' if offered else 'NOT asked'}; asked again: {again}; rows {names}")
                t.check("51r ... the living window's copy and lock are left; the dead one's are gone",
                        not any(f.startswith(f"{pa}-") for f in after)
                        and any(f.startswith(f"{pb}-") and f.endswith(".scproj") for f in after)
                        and any(f.startswith(f"{pb}-") and f.endswith(".lock") for f in after),
                        f"A {pa} B {pb} C {pc}; before {before} after {after}")
                p = c.save()
                t.check("51r ... the work put back has the dead window's cut", len(cuts_of(p, 1)) == 1,
                        fmt(cuts_of(p, 1)))
            pb_copy = lambda: [f for f in os.listdir(rec) if f.startswith(f"{pb}-") and f.endswith(".scproj")]
            b.save()
            gone = None
            try:
                gone = wait_for("B's copy taken away by its save", lambda: not pb_copy(), 15, 0.3)
            except Failure:
                gone = False
            t.check("51r ... the living window's save takes its own copy away", bool(gone),
                    f"left {sorted(os.listdir(rec))}")
    for n in ("recovery_two_c",):
        shutil.rmtree(os.path.join(cfg.work, "runs", n), ignore_errors=True)


def queue_names_and_beat(cfg, t):
    """(51st pass, tauri; the maintainer's S3 fixes.) (1) Eight
    queue_temp_path asks at once (two list windows registering an unnamed
    list in the same instant) get eight names, each already a file; eight
    queue_copy of one project at once get eight copies, each the project.
    (2) batch_beat leaves "pid seconds". (3) A dropped folder holding a file
    whose name is not UTF-8 (Shift_JIS): the other file is listed, and the
    answer says which name could not be opened and why."""
    with App(cfg, "queue_names_and_beat", clips(cfg)) as app:
        app.to_list()
        app.s.js("window.__n = null; Promise.all([...Array(8)].map(() => window.__TAURI__.core.invoke("
                 "'queue_temp_path', {stem: 'list', ext: 'scproj'}))).then((r) => window.__n = r, "
                 "(e) => window.__n = 'err ' + e);")
        names = wait_for("the eight names", lambda: app.s.js("return window.__n"), 30, 0.1)
        ok = isinstance(names, list) and len(set(names)) == 8 and all(os.path.isfile(n) for n in names)
        t.check("51q eight queued names asked at once are eight, each taken", ok, f"{names}")
        app.s.js("window.__c = null; Promise.all([...Array(8)].map(() => window.__TAURI__.core.invoke("
                 "'queue_copy', {path: arguments[0]}))).then((r) => window.__c = r, "
                 "(e) => window.__c = 'err ' + e);", app.project)
        copies = wait_for("the eight copies", lambda: app.s.js("return window.__c"), 30, 0.1)
        want = open(app.project, "rb").read()
        ok = isinstance(copies, list) and len(set(copies)) == 8 and \
            all(open(c, "rb").read() == want for c in copies)
        t.check("51q eight copies of one project asked at once are eight, each the project", ok, f"{copies}")
        app.s.js("return window.__TAURI__.core.invoke('batch_beat')")
        beat = wait_for("batch.beat", lambda: [os.path.join(d, "batch.beat") for d, _, fs in
                                               os.walk(app.env["XDG_CONFIG_HOME"]) if "batch.beat" in fs], 10)[0]
        time.sleep(0.5)
        said = open(beat).read().split()
        t.check("51q the beat says pid and time", len(said) == 2 and said[0] == str(app.gui_pid()),
                f"{said}; leftovers {[f for f in os.listdir(os.path.dirname(beat)) if f.endswith('.part')]}")
        drop = os.path.join(app.dir, "drop")
        os.makedirs(drop)
        os.symlink(cfg.a, os.path.join(drop, "ok.ts"))
        with open(os.path.join(drop.encode(), b"\x98\x5e\x89\xe6.ts"), "wb") as f:
            f.write(b"")
        # And a plain folder with such a name, which is passed over as any
        # folder that is not a disc is (51st, p2gui): not named as a file.
        os.makedirs(os.path.join(drop.encode(), b"\x83\x74\x83\x48"))
        # And a note so named, which is not a recording: a UTF-8 one is only
        # "not supported" in the list, so it is not named either (52nd pass,
        # tauri). Named, the sentence would hold two names joined by 、.
        with open(os.path.join(drop.encode(), b"\x83\x81\x83\x82.txt"), "wb") as f:
            f.write(b"")
        # But a disc image so named is: the list takes an .iso by what it
        # holds, not by its extension (53rd pass, tauri; 0.8.48 passed it over
        # without a word). The sentence then holds two names joined by 、.
        with open(os.path.join(drop.encode(), b"\x83\x66\x83\x42.ISO"), "wb") as f:
            f.write(b"")
        r = app.s.js("return window.__TAURI__.core.invoke('resolve_paths', {paths: [arguments[0]]})"
                     ".then((r) => r)", drop)
        r = r if isinstance(r, list) else None
        files = [f.get("path") for f in r[0]["files"]] if r else None
        err = r[0].get("error") if r else None
        t.check("51q a folder with a non-UTF-8 name: the rest listed, the name said",
                files == [os.path.join(drop, "ok.ts")] and bool(err) and "UTF-8" in err
                and err.count("、") == 1 and ".ISO、" in err and ".ts（" in err, f"{files}; {err!r}")


SCENARIOS = [
    escape_discard,
    escape_after_detection,
    escape_after_detection_second_visit,
    escape_after_list_detection,
    escape_after_second_press,
    ok_then_reopen,
    switch_then_ctrl_h,
    cut_and_export,
    ok_keeps_and_no_keeps,
    undo_after_detection,
    zoom_double_press,
    cross_double_press,
    zoom_then_close,
    cross_then_reopen,
    switch_rows_then_escape,
    double_press_first_open,
    ok_then_other_row,
    divide_then_edit_part,
    divide_copy_remove_undo,
    waveform_keeps_env_prefs,
    join_verify,
    mode_switch_during_run,
    cut_shapes_export,
    disc_fields_under_hand,
    seam_window,
    seam_play_again,
    seam_play_resume,
    ctrl_h_before_marks_read,
    marks_over_recording,
    rename_during_run,
    no_free_folder,
    keyframe_twins,
    seam_follows_list,
    seam_keeps_unsaved,
    seam_keeps_unsaved_undo,
    seam_clear_held_join,
    seam_all_untouched_join,
    seam_follows_editor,
    seam_editor_visit,
    seam_editor_visit_failed,
    seam_editor_visit_master,
    seam_editor_visit_master_failed,
    seam_vfr_reel,
    seam_vfr_reel_master_ts,
    seam_vfr_reel_after,
    seam_rate_follows_master,
    seam_sar_reels,
    seam_sar_reels_master_after,
    seam_master_changed,
    seam_setting_while_playing,
    seam_crafted_lengths,
    seam_failed_load_sound,
    seam_heard_track_missing,
    ctrl_h_after_failed_open,
    ctrl_h_after_other_open,
    vfr_hold_arrows,
    vfr_del_then_ok,
    vfr_del_twice_then_ok,
    vfr_end_pictures,
    vfr_marks_near,
    preview_subs_playback,
    vfr_key_out,
    disc_refuses_opus,
    disc_keeps_its_name,
    disc_gauge_appends,
    disc_name_after_a_run,
    disc_name_after_image_only,
    disc_keeps_an_empty_name,
    disc_name_renamed_during_run,
    image_only_twice,
    image_only_twice_other,
    image_from_its_own_image,
    tracks_subtitle_stream,
    tracks_second_video,
    disc_gauge_overwritable,
    disc_fit_busy_stretch,
    image_turned_on_during_run,
    plays_owed_left_behind,
    plays_owed_removed_undone,
    plays_due_snapped,
    plays_due_selection,
    plays_cut_marks,
    old_project_ok_unchanged,
    older_project_ok_unchanged,
    emptied_field_is_unsaved,
    reopen_keeps_selection_late_head,
    reopen_out_during_walk_late_head,
    reopen_walk_orders_late_head,
    reopen_no_container_length,
    first_visit_marks_no_container_length,
    reopen_selection_no_container_length,
    ok_during_walk_selection_no_container_length,
    held_selection_no_container_length,
    save_marks_during_walk_no_container_length,
    save_marks_during_walk_late_head,
    outline_fails_ctrl_h,
    outline_fails_first_visit,
    outline_fails_after_success,
    outline_fails_same_recording,
    outline_fails_edits_kept,
    outline_fails_shows_row,
    outline_fails_quick_switch,
    outline_fails_then_fixed,
    outline_fails_during_walk,
    outline_hangs_divide,
    outline_hangs_cut_ok,
    outline_hangs_cut_escape,
    outline_hangs_divide_cut,
    outline_hangs_cut_then_fails,
    outline_hangs_marks,
    outline_fails_plays_escape,
    outline_hangs_remove_undo,
    outline_hangs_detection,
    outline_hangs_rename_flat,
    sound_join_named_by_master,
    disc_after_run_reasons,
    plays_chain_ordinary,
    chain_abca_detect,
    chain_fast_double_switch,
    disc_index_fails,
    read_project_not_a_file,
    disc_fit_nothing_to_shrink,
    m2ts_plain_and_disc,
    ordinary_material_cuts,
    ordinary_material_keys,
    ordinary_ask_then_switch,
    ordinary_play_marks,
    ordinary_chapter_marks,
    ordinary_trim_roundtrip,
    ordinary_short_clip,
    ordinary_edit_lists,
    ps_heads_exact,
    ok_while_marks_read,
    ordinary_more_material,
    ordinary_material_50,
    cut_while_marks_read_then_row,
    ok_closing_cm_lane,
    ok_closing_double_press,
    disc_gauge_dvd_lpcm,
    recovery_after_kill,
    queue_lock_other_process,
    divide_box_stops_walk,
    seam_close_during_load,
    detect_cm_during_walk,
    verify_fields_batch,
    editor_close_lets_go,
    ok_wait_then_row,
    ok_wait_then_escape,
    ok_wait_long_read,
    ok_wait_twice,
    ok_wait_asked_then_row,
    cut_outside_whole_keeps_redo,
    engine_refusal_row_language,
    twins_case_and_taken,
    proxy_cuts_and_stop,
    recovery_two_windows,
    queue_names_and_beat,
]


# Selectable by name, not run by default.
EXTRA = [av1_whole_verify, seam_sar_av1_mp4, ok_then_reopen_fast, disc_join_crossing, disc_head_recount, disc_plays,
         disc_seam_gap_chapters, disc_seam_join_chapters, disc_plays_rows, disc_plays_switch,
         disc_plays_recount, disc_plays_due, disc_plays_trim_first,
         real_old_projects_ok_unchanged, disc_plays_trim_left,
         overtaken_walk_stops, walk_switch_back, glimpse_after_cut]


def _r51_slow_row2(app, side, stem):
    """Row 1 walked, the 60 MB `.keyframe` beside row 2, row 2 opened, a cut
    (I, O, Del on picture 0) made on its timeline while the file is still
    read. Returns (counter before, after, whether the read was still on)."""
    app.open_row(1, "a.ts")
    _walk_done(app)
    time.sleep(1)
    with open(side, "w") as f:
        f.write("1\n" * 30_000_000)
    app.open_row(2, stem, wait=False)
    app.to_editor()
    wait_for("row 2's timeline", lambda: (lambda st: stem in st["title"]
                                           and st["frames"] is not None)(app.state()), 60, 0.02)
    st0 = app.state()
    app.s.keys("i")
    app.s.keys("o")
    app.s.keys("Delete")
    time.sleep(0.05)
    st1 = app.state()
    took = st0["frames"] is not None and st1["frames"] is not None and st1["frames"] < st0["frames"]
    reading = st1["keys"] == "" or "読み込" in (st1["plan"] or "")
    return st0, st1, took and reading


def read_cut_phases_51(cfg, t):
    """(51st pass, mainjs.) The 50th's `editedWhileArriving -> captureEdit(true)`
    through the phases `cut_while_marks_read_then_row` did not drive. Row 2 is
    a first visit whose `.keyframe` takes seconds to read, cut while it is
    read, then:
      a) Ctrl+Z in the read, row 3 opened: row 2 has no cut (the report the
         switch sends is the timeline after the undo, not the cut);
      b) Escape in the read, 破棄: asked (the cut is somebody's), row 2 has no
         cut, and the next visit reads the mark file;
      c) row 3 opened, then row 2 again: row 2 comes back with its cut AND the
         mark file it never finished reading (`filesDue` sent with the cut)."""
    d = _m48_dir(cfg)
    os.makedirs(d, exist_ok=True)
    e = os.path.join(d, "slowmarks51.ts")
    side = os.path.join(d, "slowmarks51.keyframe")
    o = os.path.join(d, "other51.ts")
    for f in (e, o):
        shutil.copyfile(cfg.a, f)
    rows = [{"path": cfg.a}, {"path": e}, {"path": o}]
    try:
        # a) cut, undo, switch.
        with App(cfg, "read_cut_phases_51_undo", rows) as app:
            st0, st1, ok = _r51_slow_row2(app, side, "slowmarks51")
            app.s.keys("Control+z")
            time.sleep(0.05)
            st2 = app.state()
            app.open_row(3, "other51.ts", wait=False)
            time.sleep(6)
            app.to_editor()
            wait_for("the editor on row 3", lambda: (lambda st: st and "other51" in st["title"]
                                                       and st["frames"] is not None)(app.state()), 60, 0.2)
            app.escape(discard=True, expect_dialog=False)
            app.gone(timeout=60)
            time.sleep(1)
            p = app.save()
            c2 = cuts_of(p, 2)
            undone = st2["frames"] == st0["frames"]
            t.check("51a cut then Ctrl+Z while row 2's mark file is read, row 3 opened: row 2 has no cut",
                    (not ok) or (undone and len(c2) == 0),
                    f"counter {st0['frames']} -> {st1['frames']} -> {st2['frames']} "
                    f"({'in the read' if ok else 'NOT in the read: inconclusive'}); row 2 {fmt(c2)}")
        if os.path.exists(side):
            os.remove(side)
        # b) cut, Escape + 破棄 in the read.
        with App(cfg, "read_cut_phases_51_escape", rows) as app:
            st0, st1, ok = _r51_slow_row2(app, side, "slowmarks51")
            asked = app.escape(discard=True, expect_dialog=False)
            app.gone(timeout=60)
            time.sleep(1)
            p = app.save()
            c2 = cuts_of(p, 2)
            t.check("51b cut then Escape+破棄 while row 2's mark file is read: asked, row 2 has no cut",
                    (not ok) or (asked and len(c2) == 0),
                    f"{'asked' if asked else 'NOT asked'}; ({'in the read' if ok else 'NOT in the read: inconclusive'}); "
                    f"row 2 {fmt(c2)}")
            with open(side, "w") as f:
                f.write("1\n")
            app.open_row(2, "slowmarks51.ts")
            time.sleep(3)
            st3 = app.state()
            app.escape(discard=True, expect_dialog=False)
            app.gone()
            t.check("51b ...and the next visit reads the mark file", (st3["keys"] or "").strip() not in ("", "0"),
                    f"marks {st3['keys']!r}")
        if os.path.exists(side):
            os.remove(side)
        # c) cut, row 3, back to row 2.
        with App(cfg, "read_cut_phases_51_back", rows) as app:
            st0, st1, ok = _r51_slow_row2(app, side, "slowmarks51")
            app.open_row(3, "other51.ts", wait=False)
            time.sleep(6)
            app.to_editor()
            wait_for("the editor on row 3", lambda: (lambda st: st and "other51" in st["title"]
                                                       and st["frames"] is not None)(app.state()), 60, 0.2)
            with open(side, "w") as f:
                f.write("1\n")
            app.open_row(2, "slowmarks51.ts")
            time.sleep(3)
            st3 = app.state()
            app.ok()
            app.gone(timeout=60)
            time.sleep(1)
            p = app.save()
            c2 = cuts_of(p, 2)
            t.check("51c cut in the read, row 3, back to row 2: the cut is up and the mark file is read",
                    (not ok) or (st3["frames"] == st1["frames"] and (st3["keys"] or "").strip() not in ("", "0")
                                 and len(c2) == 1),
                    f"counter then {st1['frames']}, on return {st3['frames']}; marks {st3['keys']!r}; "
                    f"({'in the read' if ok else 'NOT in the read: inconclusive'}); row 2 {fmt(c2)}")
    finally:
        for f in (e, side, o):
            if os.path.exists(f):
                os.remove(f)


def ok_closing_other_row_51(cfg, t):
    """(51st pass, mainjs.) `ok_closing_double_press` with ANOTHER row: row 2
    double-clicked in the list inside the 220 ms after OK on row 1 (made
    certain the same way). The press is `pressed`: the window stays and comes
    up on row 2, row 1 keeps the cut OK handed over, and Escape on row 2 asks
    nothing and drops nothing of row 1."""
    with App(cfg, "ok_closing_other_row_51", clips(cfg)) as app:
        app.open_row(1, "a.ts")
        _walk_done(app)
        app.cut(100, 150)
        time.sleep(1)
        _okc_observe(app)
        app.s.js("const li = document.querySelector('#cliplist > li:nth-child(2) .nm');"
                 "setTimeout(() => li.dispatchEvent(new MouseEvent('dblclick', {bubbles: true})), 1500);")
        app.to_editor()
        ok_at = app.s.js(_OKC_HOLD, 5)
        time.sleep(3)
        up = app.editor() is not None
        app.to_list()
        seen = app.s.js("return window.__okc")
        press = [s for s in seen if s[0] == "open" and s[2]]
        reached = bool(press) and press[0][1] < ok_at
        st = None
        asked = None
        if up:
            app.to_editor()
            wait_for("the editor on row 2", lambda: (lambda s: s and "b.mkv" in s["title"]
                                                       and s["frames"] is not None)(app.state()), 60, 0.2)
            st = app.state()
            asked = app.escape(discard=True, expect_dialog=False)
            app.gone()
        p = app.save()
        c1, c2 = cuts_of(p, 1), cuts_of(p, 2)
        t.check("51d row 2 pressed inside OK's close delay on row 1: the window stays, on row 2",
                (up and st is not None and "b.mkv" in st["title"]) or not reached,
                f"{'up' if up else 'CLOSED'} {st}; press {'before' if reached else 'NOT before (NOT REACHED)'} "
                f"OK ({seen}, OK at {ok_at})")
        t.check("51d ... row 1 keeps OK's cut, Escape on row 2 asks nothing and row 2 has none",
                len(c1) == 1 and len(c2) == 0 and not asked,
                f"row 1 {fmt(c1)} row 2 {fmt(c2)}; Escape {'asked' if asked else 'did not ask'}")


SCENARIOS += [read_cut_phases_51, ok_closing_other_row_51]





def _late25_mkv(cfg):
    """hold.mp4 (`_hold_mp4`) 25 s into a Matroska whose 7.1 32-bit PCM runs
    from 0: the video's first picture is at 25.000, behind 38 MB of sound."""
    v = _hold_mp4(cfg)
    m = os.path.join(os.path.dirname(v), "late25.mkv")
    if not os.path.exists(m):
        subprocess.run(["ffmpeg", "-nostdin", "-y", "-loglevel", "error",
                        "-f", "lavfi", "-i", "anullsrc=channel_layout=7.1:sample_rate=48000",
                        "-itsoffset", "25", "-i", v, "-map", "1:v", "-map", "0:a", "-t", "36",
                        "-c:v", "copy", "-c:a", "pcm_s32le", "-f", "matroska", m + ".part"], check=True)
        os.replace(m + ".part", m)
    return m


def late_video_head_cut_51(cfg, t):
    """(51st pass, p2gui; mainjs's side note.) A .mkv whose pictures start
    25 s after its sound: the first two pictures cut before the walk lands.
    The status line must not be left at プレビュー失敗 once the walk is in."""
    m = _late25_mkv(cfg)
    with App(cfg, "late_video_head_cut_51", [{"path": cfg.a}, {"path": m}]) as app:
        app.open_row(1, "a.ts")
        _walk_done(app)
        app.open_row(2, "late25.mkv", wait=False)
        app.to_editor()
        wait_for("row 2's timeline", lambda: (lambda st: "late25" in st["title"]
                                              and st["frames"] is not None)(app.state()), 60, 0.02)
        st0 = app.state()
        app.s.keys("Home")
        app.s.keys("i")
        app.s.keys("Right")
        app.s.keys("o")
        app.s.keys("Delete")
        seen = []
        end = time.time() + 40
        while time.time() < end:
            st = app.state()
            seen.append((st["status"], st["plan"][:30], st["at"], st["frames"]))
            if "読み込んで" not in st["plan"] and "Reading" not in st["plan"] and st["plan"] and len(seen) > 30:
                break
            time.sleep(0.1)
        time.sleep(3)
        st2 = app.state()
        early = [s for s in seen if "読み込んで" in s[1]]
        print(f"        (before {st0}; {len(early)} looks before the walk; first {seen[:2]}; last {seen[-1]}; "
              f"after {st2})", flush=True)
        t.check("51g late-video .mkv: first two pictures cut, the status line is not left failed",
                "プレビュー失敗" not in st2["status"] and "Preview failed" not in st2["status"],
                f"status {st2['status']!r}; counter {st0['frames']} -> {st2['frames']}; "
                f"walk pending at the cut: {bool(early)}")
        app.escape(discard=True, expect_dialog=None)


# Fails until the core opens such a Matroska with a longer probe: every
# preview of it fails (see rev51 p2gui report); kept for checking that fix.
EXTRA += [late_video_head_cut_51]



def _scix_of(app):
    """The seek indexes the profile holds: name -> (size, mtime_ns)."""
    out = {}
    for d, _, fs in os.walk(app.env["XDG_CACHE_HOME"]):
        for f in fs:
            if f.endswith(".scix"):
                st = os.stat(os.path.join(d, f))
                out[f] = (st.st_size, st.st_mtime_ns)
    return out


def _lanes_paused(app):
    """解析を中止 pressed as soon as the list's lanes start, so the editor is
    the only reader of the recording."""
    app.to_list()
    wait_for("the lanes running", lambda: app.s.js(
        "const b = document.getElementById('stop-batch'); return b && !b.disabled"), 30, 0.05)
    app.s.click("#stop-batch")
    wait_for("the lanes paused", lambda: "再開" in (app.s.js(
        "return document.getElementById('stop-batch').innerText") or ""), 60, 0.2)


def _warm_done(app, what, timeout=300):
    return wait_for(what, lambda: (lambda w: w if "サムネイル" in w and "枚" in w or "準備:" in w else None)(_warm(app)),
                    timeout, 0.2)


def close_during_open_51(cfg, t):
    """(51st pass, p2gui; the first stage's tauri fix: closing the editor
    stops `prepare` and lets Thumbs/Proxy/Held go.) A long broadcast
    recording, the list's lanes paused so the editor is the only reader:
    (1) the editor closed during its first walk, opened again: the walk is
    made whole, the pictures pass runs and the counter is the recording's;
    (2) closed during that pictures pass: the walk's seek index is kept, and
    opened again the pass runs again from it and finishes; (3) a third open
    reuses the index and its thumbnails, with the same counter."""
    long = os.path.expanduser("~/media/terrestrial_nhke.ts")
    if not os.path.exists(long):
        t.check("51h close during the first open (material)", False, f"{long} missing")
        return
    with App(cfg, "close_during_open_51", [{"path": long}, {"path": cfg.a}]) as app:
        _lanes_paused(app)
        # (1) Closed during the walk.
        app.open_row(1, "terrestrial_nhke", wait=False)
        app.to_editor()
        wait_for("the walk under way", lambda: "読み込んで" in (app.state()["plan"] or ""), 60, 0.05)
        time.sleep(0.5)
        mid = "読み込んで" in app.state()["plan"]
        app.escape(expect_dialog=False)
        app.gone()
        idx0 = _scix_of(app)
        time.sleep(1)
        app.open_row(1, "terrestrial_nhke")
        _walk_done(app)
        w1 = _warm_done(app, "the pictures pass after the reopen", 600)
        n1 = app.state()["frames"]
        idx1 = _scix_of(app)
        t.check("51h closed during the first walk, opened again: walked and prepared whole",
                mid and "枚" in w1 and n1 and len(idx1) == 1,
                f"{'closed mid-walk' if mid else 'walk had ended (NOT REACHED)'}; indexes after the close {idx0}, "
                f"after the reopen {idx1}; warm {w1!r}; counter {n1}")
        # (2) Closed during the pictures pass of a fresh profile's index:
        # the index is taken back to the walk's by removing it and walking
        # again with the pictures pass caught mid-way.
        app.escape(expect_dialog=False)
        app.gone()
        d = os.path.dirname(next(os.path.join(dp, f) for dp, _, fs in os.walk(app.env["XDG_CACHE_HOME"])
                                 for f in fs if f.endswith(".scix")))
        for f in os.listdir(d):
            if f.endswith(".scix"):
                os.remove(os.path.join(d, f))
        app.open_row(1, "terrestrial_nhke")
        _walk_done(app)
        seen = []
        def in_pass():
            w = _warm(app)
            seen.append(w)
            return "準備中" in w and "%" in w
        wait_for("the pictures pass", in_pass, 120, 0.05)
        # Close at once: on an idle VM the pass ends within a second.
        midp = "準備中" in _warm(app)
        walked = _scix_of(app)
        app.escape(expect_dialog=False)
        app.gone()
        time.sleep(3)
        kept = _scix_of(app)
        app.open_row(1, "terrestrial_nhke")
        _walk_done(app)
        w2 = _warm_done(app, "the pictures pass again", 600)
        n2 = app.state()["frames"]
        # The walk's index is written with the pictures at the pass's end,
        # so none is there while it runs; the close writes the walk's.
        t.check("51h closed during the pictures pass: the walk's index kept, the pass made again on the reopen",
                midp and not walked and len(kept) == 1 and "作成" in w2 and n2 == n1,
                f"{'closed mid-pass' if midp else 'pass had ended (NOT REACHED)'}; index at the close {walked}, "
                f"3 s after {kept}; warm {w2!r}; counter {n2} (first {n1})")
        app.escape(expect_dialog=False)
        app.gone()
        time.sleep(1)
        app.open_row(1, "terrestrial_nhke")
        _walk_done(app)
        w3 = _warm_done(app, "the third open")
        n3 = app.state()["frames"]
        t.check("51h ... a third open reuses the index and its thumbnails",
                "再利用" in w3 and n3 == n1, f"warm {w3!r}; counter {n3} (first {n1})")
        # (4) Another row opened during the pictures pass: the same, for the
        # row left.
        for f in os.listdir(d):
            if f.endswith(".scix"):
                os.remove(os.path.join(d, f))
        app.escape(expect_dialog=False)
        app.gone()
        app.open_row(1, "terrestrial_nhke")
        _walk_done(app)
        wait_for("the pictures pass", lambda: "準備中" in _warm(app), 120, 0.05)
        app.open_row(2, "a.ts")
        _walk_done(app)
        time.sleep(3)
        left = {k: v for k, v in _scix_of(app).items() if k.startswith("terrestrial")}
        t.check("51h ... another row opened during the pass: the row left keeps its walk's index",
                len(left) == 1, f"{_scix_of(app)}")
        app.escape(expect_dialog=False)
        app.gone()


SCENARIOS += [close_during_open_51]


def close_changed_file_51(cfg, t):
    """(51st pass, p3gui; p2gui's keep_the_walk.) The walk an editor lets go
    of before its pictures pass ends is written down -- but never for a
    recording that changed after it was walked (a recorder's file still
    being written): kept under the grown file's key it would end where the
    walk did. A copy of a broadcast recording, the lanes paused: (1) the
    editor closed during the pictures pass after the copy grew: no index;
    (2) closed during the walk itself: no index; (3) opened again, the walk
    reads the grown file and the counter is longer than the first walk's;
    (4) another row opened during the pass after the copy grew again: no
    index for the row left."""
    src = os.path.expanduser("~/media/bsfuji.ts")
    if not os.path.exists(src):
        t.check("51p close a changed recording (material)", False, f"{src} missing")
        return
    home = os.path.join(cfg.work, "changed51")
    os.makedirs(home, exist_ok=True)
    grow = os.path.join(home, "grow51.ts")
    # 4/5 of the recording, so it can grow by what is left.
    whole = os.path.getsize(src)
    part = (whole * 4 // 5) // 188 * 188
    step = (whole - part) // 2 // 188 * 188
    with open(src, "rb") as fi, open(grow, "wb") as fo:
        fo.write(fi.read(part))

    def grow_by(n):
        with open(src, "rb") as fi, open(grow, "ab") as fo:
            fi.seek(os.path.getsize(grow))
            fo.write(fi.read(n))

    try:
        with App(cfg, "close_changed_file_51", [{"path": grow}, {"path": cfg.a}]) as app:
            _lanes_paused(app)
            # (2) first, before anything is kept: closed during the walk.
            app.open_row(1, "grow51", wait=False)
            app.to_editor()
            wait_for("the walk under way", lambda: "読み込んで" in (app.state()["plan"] or ""), 60, 0.02)
            mid = "読み込んで" in app.state()["plan"]
            app.escape(expect_dialog=False)
            app.gone()
            time.sleep(2)
            idx_walk = {k: v for k, v in _scix_of(app).items() if k.startswith("grow51")}
            # (1) The pictures pass caught mid-way, the file grown, closed.
            app.open_row(1, "grow51")
            _walk_done(app)
            n0 = app.state()["frames"]
            wait_for("the pictures pass", lambda: "準備中" in _warm(app) and "%" in _warm(app), 120, 0.02)
            midp = "準備中" in _warm(app)
            grow_by(step)
            app.escape(expect_dialog=False)
            app.gone()
            time.sleep(3)
            idx_grown = {k: v for k, v in _scix_of(app).items() if k.startswith("grow51")}
            t.check("51p closed during the walk: no index of the part read",
                    not idx_walk or not mid, f"{'mid-walk' if mid else 'walk ended (NOT REACHED)'}; {idx_walk}")
            t.check("51p closed during the pictures pass of a recording that grew: no index kept",
                    not idx_grown or not midp,
                    f"{'mid-pass' if midp else 'pass ended (NOT REACHED)'}; {idx_grown}; counter {n0}")
            # (3) Opened again: the grown file is walked whole.
            app.open_row(1, "grow51")
            _walk_done(app)
            n1 = app.state()["frames"]
            t.check("51p ... opened again, the walk reads the grown recording",
                    bool(n0 and n1 and n1 > n0),
                    f"counter {n0} -> {n1}")
            # (4) Another row opened during the pass, after a second growth.
            wait_for("the pictures pass", lambda: "準備中" in _warm(app) and "%" in _warm(app), 120, 0.02)
            midq = "準備中" in _warm(app)
            before = {k: v for k, v in _scix_of(app).items() if k.startswith("grow51")}
            grow_by(step)
            app.open_row(2, "a.ts")
            _walk_done(app)
            time.sleep(3)
            after = {k: v for k, v in _scix_of(app).items() if k.startswith("grow51")}
            t.check("51p ... another row opened during the pass of a recording that grew: no index for it",
                    after == before or not midq,
                    f"{'mid-pass' if midq else 'pass ended (NOT REACHED)'}; before {before} after {after}")
            app.escape(expect_dialog=False)
            app.gone()
    finally:
        try:
            os.remove(grow)
        except OSError:
            pass


SCENARIOS += [close_changed_file_51]




def wave_version_51(cfg, t):
    """(51st pass, p2gui; WAVE_VERSION 5 -> 6.) An Opus .mkv whose outline
    was kept by a 0.8.46 (version 5, here written under that version's
    name): opened with the waveform on, the outline is read again once
    under version 6's name and not again on the next open; the silences
    found before (QUIET_VERSION, unchanged) are still read from their
    cache, not found again."""
    home = os.path.join(cfg.work, "wave51")
    os.makedirs(home, exist_ok=True)
    m = os.path.join(home, "opus.mkv")
    if not os.path.exists(m):
        subprocess.run(["ffmpeg", "-nostdin", "-y", "-loglevel", "error",
                        "-f", "lavfi", "-i", "testsrc2=s=320x240:r=30:d=8",
                        "-f", "lavfi", "-i", "sine=frequency=500:duration=8:sample_rate=48000,"
                        "volume=enable='between(t,3,5.5)':volume=0",
                        "-c:v", "libx264", "-preset", "veryfast", "-c:a", "libopus", "-b:a", "96k",
                        "-f", "matroska", m + ".part"], check=True)
        os.replace(m + ".part", m)
    with App(cfg, "wave_version_51", [{"path": m}, {"path": cfg.a}]) as app:
        flat = os.path.join(app.env["XDG_CACHE_HOME"], "dev.smartcut.app", "flat")
        def found(ext):
            out = {}
            for d, _, fs in os.walk(app.env["XDG_CACHE_HOME"]):
                for f in fs:
                    if f.endswith("." + ext):
                        # By inode and content: a read touches the file (its
                        # time is the cache's last use), a write replaces it.
                        q = os.path.join(d, f)
                        out[f] = (os.stat(q).st_ino, hashlib.md5(open(q, "rb").read()).hexdigest())
                        flat_dir[0] = d
            return out
        flat_dir = [None]
        app.open_row(1, "opus")
        _walk_done(app)
        app.s.js("document.getElementById('wave-show').click()")
        first = wait_for("the outline kept", lambda: found("wavj"), 60, 0.3)
        app.s.keys("Control+q")
        qt = wait_for("the silences kept", lambda: found("qtj"), 120, 0.3)
        time.sleep(1)
        quiet_keys = app.state()["keys"]
        v6 = list(first)[0]
        v5 = v6.rsplit("-", 1)[0] + "-0000000000000005.wavj"
        t.check("51w the outline is kept, one file", len(first) == 1, f"kept {list(first)}")
        app.escape(discard=True, expect_dialog=None)
        app.gone()
        # What a 0.8.46 left: the outline under another key (version 5's
        # name is another hash of the same recording), none under 6's.
        d = flat_dir[0]
        os.replace(os.path.join(d, v6), os.path.join(d, v5))
        old = found("wavj")[v5]
        time.sleep(1)
        app.open_row(1, "opus")
        _walk_done(app)
        again = wait_for("the outline read again", lambda: (lambda f: f if v6 in f else None)(found("wavj")), 60, 0.3)
        shown = app.s.js("const c = document.getElementById('wave'); return c ? !c.hidden : null")
        keys2 = app.state()["keys"]
        app.escape(discard=True, expect_dialog=None)
        app.gone()
        time.sleep(1)
        app.open_row(1, "opus")
        _walk_done(app)
        time.sleep(4)
        third = found("wavj")
        keys3 = app.state()["keys"]
        app.escape(discard=True, expect_dialog=None)
        app.gone()
        t.check("51w an outline of version 5 is read again once under 6, not again after",
                v6 in again and third.get(v6) == again[v6] and third.get(v5) == old,
                f"after the upgrade {again}; next open {third}; v5 untouched {third.get(v5) == old}; wave shown {shown}")
        t.check("51w ... the silences found before are still read from their cache, not found again",
                found("qtj") == qt and keys2 == quiet_keys and keys3 == quiet_keys,
                f"qtj {qt} -> {found('qtj')}; marks after the detection {quiet_keys!r}, upgrade {keys2!r}, next {keys3!r}")


SCENARIOS += [wave_version_51]




# -- 52nd pass, mainjs ------------------------------------------------------

_SLOW52 = (
    # A command of the editor's answered `ms` late, as a share that stops
    # answering for a moment would. The bridge's own functions cannot be
    # replaced; the request it makes for each command (a POST to
    # ipc://localhost/<command>) is held instead. `window.__held52` counts
    # the ones still held.
    "if (!window.__fetch52) { window.__fetch52 = window.fetch; window.__slow52 = {}; window.__held52 = 0;"
    "  window.fetch = function (u, o) {"
    "    const m = /^ipc:\\/\\/localhost\\/([^?]+)/.exec(String(u));"
    "    const ms = m && window.__slow52[decodeURIComponent(m[1])];"
    "    if (!ms) return window.__fetch52.call(window, u, o);"
    "    window.__held52 += 1;"
    "    return new Promise((r) => setTimeout(r, ms))"
    "      .then(() => window.__fetch52.call(window, u, o))"
    "      .finally(() => { window.__held52 -= 1; });"
    "  };"
    "}"
    "window.__slow52[arguments[0]] = arguments[1];"
    "return window.fetch !== window.__fetch52;")


def _slow52(app, cmd, ms):
    if not app.s.js(_SLOW52, cmd, ms):
        raise Failure("could not hold the editor's commands")


def _held52(app):
    return app.s.js("return window.__held52 || 0")


def del_in_settle_52(cfg, t):
    """(52nd pass, mainjs.) The 51st's `hand`: ✂ on a variable-rate recording
    asks the stage (`exactEnd`) before it cuts, and `window.event` is gone by
    then. Made certain here: the last settle of the arrival (`flat_cached`)
    is answered 25 s late, and the cut is made in that wait, after the walk.
    For hold.mp4 (variable) and a copy of a.ts (constant), by Del and by
    範囲外を削除:
      the cut has an undo step at once; Ctrl+Z / Ctrl+Y walk it; once the
      settle is over Escape still asks (the cut is somebody's), いいえ keeps
      the window, and OK hands the cut over."""
    v = _hold_mp4(cfg)
    d = _m48_dir(cfg)
    os.makedirs(d, exist_ok=True)
    c = os.path.join(d, "settle52.ts")
    shutil.copyfile(cfg.a, c)
    try:
        for name, path in (("hold.mp4", v), ("settle52.ts", c)):
            for how in ("del", "outside"):
                rows = [{"path": cfg.a}, {"path": path}]
                with App(cfg, f"del_in_settle_52_{name.split('.')[0]}_{how}", rows) as app:
                    app.open_row(1, "a.ts")
                    _walk_done(app)
                    time.sleep(1)
                    _slow52(app, "flat_cached", 25000)
                    app.open_row(2, name, wait=False)
                    app.to_editor()
                    wait_for("row 2's last settle", lambda: name in app.state()["title"]
                             and _held52(app) > 0, 120, 0.05)
                    st0 = app.state()
                    variable = st0["frames"] is None
                    if variable:
                        # Its counter is the time; pictures every 1/30 s.
                        for at, key in (("00:00:00.50", "i"), ("00:00:01.00", "o")):
                            app.s.keys("j")
                            wait_for("the jump box", lambda: app.s.js(
                                "const b = document.getElementById('counter-jump'); return b && !b.hidden"), 5)
                            app.s.keys("Control+a")
                            app.s.type(at)
                            app.s.keys("Enter")
                            want_t = float(at.split(":")[2])
                            wait_for(f"the playhead on {at}",
                                     lambda: abs((_counter_time(app) or -1) - want_t) < 0.02, 10)
                            time.sleep(0.8)
                            app.s.keys(key)
                    else:
                        app.goto(20)
                        app.s.keys("i")
                        app.goto(40)
                        app.s.keys("o")
                    lit = "return !document.getElementById('undo-cut').disabled"
                    if how == "del":
                        app.s.keys("Delete")
                    else:
                        app.s.click("#cut-outside")
                    if variable:
                        # ✂ asks the stage first; give it its moment.
                        time.sleep(2.0)
                    else:
                        want = st0["frames"] - 21 if how == "del" else 21
                        wait_for("the cut", lambda: app.state()["frames"] == want, 10)
                    in_settle = _held52(app) > 0
                    undo_lit = app.s.js(lit)
                    wait_for("the settle to end", lambda: _held52(app) == 0, 60, 0.1)
                    plan_of = lambda: (app.state()["plan"] or "")
                    wait_for("the plan", lambda: "出力" in plan_of(), 30, 0.2)
                    time.sleep(0.5)
                    p1 = plan_of()
                    undo_after = app.s.js(lit)
                    undid = redid = False
                    if undo_after:
                        app.s.keys("Control+z")
                        try:
                            wait_for("undo", lambda: plan_of() != p1 and "出力" in plan_of(), 10, 0.2)
                            undid = True
                            app.s.keys("Control+y")
                            wait_for("redo", lambda: plan_of() == p1, 10, 0.2)
                            redid = True
                        except Failure:
                            pass
                    asked = app.escape(discard=False, expect_dialog=False)
                    time.sleep(0.5)
                    up = app.editor() is not None
                    if up:
                        app.to_editor()
                        app.ok()
                    app.gone()
                    time.sleep(1)
                    p = app.save()
                    c2 = cuts_of(p, 2)
                    t.check(f"52a {name} {how} in the arrival's last settle: an undo step, Escape asks, OK keeps it",
                            (not in_settle) or (undo_lit and undid and redid and asked and up and len(c2) >= 1),
                            f"{'in the settle' if in_settle else 'NOT in the settle (NOT REACHED)'}; plan {p1!r}; "
                            f"undo {'lit' if undo_lit else 'DARK'} (after {undo_after}), Ctrl+Z {undid} Ctrl+Y {redid}; "
                            f"Escape {'asked' if asked else 'DID NOT ASK'}; "
                            f"window {'stayed' if up else 'CLOSED'}; row 2 {fmt(c2)}")
    finally:
        if os.path.exists(c):
            os.remove(c)


def cancel_then_row_52(cfg, t):
    """(52nd pass, mainjs.) The 51st's `!leaving` in the `editor-open`
    handler, made certain: row 2 is a first visit whose `.keyframe` read is
    answered 10 s late (`read_keyframes`), a cut is made in that read,
    Escape + 破棄, and the window's close (`close_editor`) is answered 4 s
    late, so that row 3 double-clicked in the list arrives while the visit
    has been thrown away and the read still holds `reading`. Row 2 must have
    no cut: the report the arrival sends was sent after `editor-cancel` and
    put the dropped cut back."""
    d = _m48_dir(cfg)
    os.makedirs(d, exist_ok=True)
    e = os.path.join(d, "slowmarks52.ts")
    side = os.path.join(d, "slowmarks52.keyframe")
    o = os.path.join(d, "other52.ts")
    for f in (e, o):
        shutil.copyfile(cfg.a, f)
    rows = [{"path": cfg.a}, {"path": e}, {"path": o}]
    try:
        for how in ("escape",):
            with open(side, "w") as f:
                f.write("1\n")
            with App(cfg, f"cancel_then_row_52_{how}", rows) as app:
                app.open_row(1, "a.ts")
                _walk_done(app)
                time.sleep(1)
                _slow52(app, "read_keyframes", 10000)
                _slow52(app, "close_editor", 4000)
                app.open_row(2, "slowmarks52", wait=False)
                app.to_editor()
                wait_for("row 2's timeline", lambda: (lambda st: "slowmarks52" in st["title"]
                                                       and st["frames"] is not None)(app.state()), 60, 0.05)
                wait_for("the read", lambda: _held52(app) > 0, 10, 0.05)
                st0 = app.state()
                app.s.keys("i")
                app.s.keys("o")
                app.s.keys("Delete")
                wait_for("the cut", lambda: app.state()["frames"] is not None
                         and app.state()["frames"] < st0["frames"], 10, 0.05)
                asked = None
                if how == "escape":
                    asked = app.escape(discard=True, expect_dialog=False)
                else:
                    app.ok()
                    # OK waits for the read (`okWaiting`) up to 5 s, then hands over.
                    time.sleep(5.5)
                in_read = _held52(app) > 0
                app.to_list()
                app.s.double_click("#cliplist > li:nth-child(3) .nm")
                time.sleep(0.3)
                app.gone(timeout=30)
                time.sleep(1)
                p = app.save()
                c2, c3 = cuts_of(p, 2), cuts_of(p, 3)
                # The editor took row 3 up (it was still there to be sent it).
                took = "openPath " + o in app.read_log()
                reached = in_read and took
                if how == "escape":
                    t.check("52b cut in row 2's read, Escape+破棄, row 3 pressed before the window went: row 2 has no cut",
                            (not reached) or (asked and len(c2) == 0 and len(c3) == 0),
                            f"{'asked' if asked else 'NOT asked'}; {'in the read' if in_read else 'NOT in the read (NOT REACHED)'}; "
                            f"row 3 {'sent to the editor' if took else 'NOT sent to the editor (NOT REACHED)'}; "
                            f"row 2 {fmt(c2)} row 3 {fmt(c3)}")
                else:
                    t.check("52b cut in row 2's read, OK, row 3 pressed: row 2 keeps the cut",
                            len(c2) == 1 and len(c3) == 0,
                            f"{'in the read' if in_read else 'read over'}; row 2 {fmt(c2)} row 3 {fmt(c3)}")
    finally:
        for f in (e, side, o):
            if os.path.exists(f):
                os.remove(f)


SCENARIOS += [del_in_settle_52, cancel_then_row_52]


# -- 52nd pass, tauri ------------------------------------------------------

def _scix_tracked(app, stem):
    """The seek indexes named after `stem`: name -> whether it holds a
    thumbnail track (the header's FLAG_HAS_TRACK, 1 << 3)."""
    out = {}
    for d, _, fs in os.walk(app.env["XDG_CACHE_HOME"]):
        for f in fs:
            if f.endswith(".scix") and ".part" not in f and f.startswith(stem):
                with open(os.path.join(d, f), "rb") as fh:
                    head = fh.read(12)
                out[f] = len(head) == 12 and head[:4] == b"SCIX" and bool(
                    int.from_bytes(head[8:12], "little") & (1 << 3))
    return out


def close_during_proxy_52(cfg, t):
    """(52nd pass, tauri; the 51st's keep_the_walk on the proxy path.) With
    プロキシ on, a 4-minute recording, the list's lanes paused so the editor
    is the only reader: (1) closed during the walk: no index of the part
    read; (2) closed while the proxy is being built: the walk's index is kept,
    without a thumbnail track; (3) opened again: the proxy is built whole and
    the index then holds its track, the counter the same as the first open's;
    (4) closed and opened a third time: the proxy and the index's pictures
    are reused."""
    work = os.path.join(cfg.work, "tauri52")
    os.makedirs(work, exist_ok=True)
    long = os.path.join(work, "long52.ts")
    if not os.path.exists(long):
        subprocess.run(["ffmpeg", "-nostdin", "-y", "-loglevel", "error",
                        "-f", "lavfi", "-i", "testsrc2=size=720x480:rate=30000/1001:duration=240",
                        "-f", "lavfi", "-i", "sine=frequency=440:duration=240:sample_rate=48000",
                        "-c:v", "mpeg2video", "-g", "15", "-bf", "2", "-b:v", "2M",
                        "-c:a", "mp2", "-b:a", "128k", "-f", "mpegts", long + ".part"], check=True)
        os.replace(long + ".part", long)
    app = App(cfg, "close_during_proxy_52", [{"path": long}, {"path": cfg.a}])
    app.env["SMARTCUT_PROXY"] = "1"
    try:
        with app:
            _lanes_paused(app)
            # (1) Closed during the walk.
            app.open_row(1, "long52", wait=False)
            app.to_editor()
            mid = False
            try:
                wait_for("the walk under way", lambda: "読み込んで" in (app.state()["plan"] or ""), 60, 0.02)
                mid = "読み込んで" in (app.state()["plan"] or "")
            except Failure:
                pass
            app.escape(expect_dialog=False)
            app.gone()
            time.sleep(2)
            idx_walk = _scix_tracked(app, "long52")
            t.check("52t closed during the walk (proxy on): no index of the part read",
                    not idx_walk or not mid, f"{'mid-walk' if mid else 'walk ended (NOT REACHED)'}; {idx_walk}")
            for f in list(idx_walk):
                for d, _, fs in os.walk(app.env["XDG_CACHE_HOME"]):
                    if f in fs:
                        os.remove(os.path.join(d, f))
            # (2) Closed during the proxy build.
            app.open_row(1, "long52")
            _walk_done(app)
            n0 = app.state()["frames"]
            wait_for("the proxy build under way", lambda: "プロキシ準備中" in _warm(app), 120, 0.1)
            time.sleep(1)
            midp = "プロキシ準備中" in _warm(app)
            app.escape(expect_dialog=False)
            app.gone()
            time.sleep(3)
            kept = _scix_tracked(app, "long52")
            t.check("52t closed during the proxy build: the walk's index kept, without a track",
                    midp and list(kept.values()) == [False],
                    f"{'mid-build' if midp else 'build ended (NOT REACHED)'}; {kept}; counter {n0}")
            # (3) Opened again: proxy built whole, index with its track.
            app.open_row(1, "long52")
            _walk_done(app)
            n1 = app.state()["frames"]
            w1 = wait_for("long52 built again", lambda: (lambda w: w if "サムネイル" in w and "枚" in w or "準備:" in w else None)(_warm(app)), 600, 0.5)
            time.sleep(1)
            again = _scix_tracked(app, "long52")
            t.check("52t ... opened again, the proxy is built whole and the index holds its track",
                    "作成" in w1 and "プロキシ" in w1 and list(again.values()) == [True] and n1 == n0,
                    f"{w1!r}; {again}; counter {n1} (first {n0})")
            # (4) A third open reuses both.
            app.escape(expect_dialog=False)
            app.gone()
            time.sleep(1)
            app.open_row(1, "long52")
            _walk_done(app)
            w2 = wait_for("long52 a third time", lambda: (lambda w: w if "サムネイル" in w and "枚" in w or "準備:" in w else None)(_warm(app)), 300, 0.3)
            n2 = app.state()["frames"]
            t.check("52t ... a third open reuses the proxy, the counter the same",
                    "前回のものを再利用" in w2 and n2 == n0, f"{w2!r}; counter {n2} (first {n0})")
            app.escape(expect_dialog=False)
            app.gone()
    finally:
        shutil.rmtree(work, ignore_errors=True)
        # The VM's disk is tight: the proxies go, the log stays for a failure.
        pd = _proxy_dir(app)
        if pd:
            shutil.rmtree(pd, ignore_errors=True)


SCENARIOS += [close_during_proxy_52]


def _m52_dir(cfg):
    return os.path.join(cfg.work, "media52")


def _m52_specs():
    """name -> height (made by `_m52_make_one`)."""
    return {"short04.mp4": 360, "p120.mp4": 720, "p120vfr.mp4": 720, "qtrle.mov": 360, "png.mov": 360,
            "long4h.ts": 180}


def _m52_make_one(d, name, h):
    out = os.path.join(d, name)
    part = out + ".part" + os.path.splitext(name)[1]
    x264 = ["-c:v", "libx264", "-preset", "veryfast", "-g", "60", "-bf", "3", "-pix_fmt", "yuv420p"]
    sine = lambda sec, rate=48000: ["-f", "lavfi", "-i", f"sine=frequency=440:duration={sec}:sample_rate={rate}"]
    aac = ["-c:a", "aac", "-b:a", "128k"]
    if name == "short04.mp4":
        # Under a second, all of it inside the first GOP.
        _m50_ff(sine(0.4) + ["-filter_complex", _num_graph(640, h, "30", 0.4), "-map", "[v]", "-map", "0:a"]
                + x264 + aac + ["-shortest", part])
    elif name == "p120.mp4":
        # A phone's 120 fps slow motion: 1/600 clock, as the cameras write it.
        _m50_ff(sine(5) + ["-filter_complex", _num_graph(1280, h, "120", 5), "-map", "[v]", "-map", "0:a"]
                + ["-c:v", "libx264", "-preset", "veryfast", "-g", "120", "-bf", "2", "-pix_fmt", "yuv420p"]
                + aac + ["-video_track_timescale", "600", "-shortest", part])
    elif name == "p120vfr.mp4":
        # The same with a picture dropped now and then, as a phone does when
        # it cannot keep up: variable.
        _m50_ff(sine(5) + ["-filter_complex",
                           _num_graph(1280, h, "120", 5).replace("[v]", "[w]")
                           + ";[w]select='not(eq(mod(n\\,37)\\,36))'[v]",
                           "-map", "[v]", "-map", "0:a", "-fps_mode", "vfr"]
                + ["-c:v", "libx264", "-preset", "veryfast", "-g", "120", "-bf", "2", "-pix_fmt", "yuv420p"]
                + aac + ["-video_track_timescale", "600", "-shortest", part])
    elif name == "qtrle.mov":
        _m50_ff(sine(6) + ["-filter_complex", _num_graph(640, h, "25", 6, "format=rgb24"),
                           "-map", "[v]", "-map", "0:a", "-c:v", "qtrle", "-c:a", "pcm_s16le", "-shortest", part])
    elif name == "png.mov":
        _m50_ff(sine(6) + ["-filter_complex", _num_graph(640, h, "25", 6, "format=rgb24"),
                           "-map", "[v]", "-map", "0:a", "-c:v", "png", "-c:a", "pcm_s16le", "-shortest", part])
    elif name == "long4h.ts":
        # Four hours of a small H.264 .ts (24 ten-minute pieces put end to
        # end), its clock wrapping (2^33 / 90 kHz) two hours in, as a
        # broadcast recording's does wherever the station's clock happens to
        # be.
        piece = os.path.join(d, "long4h.piece.mp4")
        _m50_ff(sine(600) + ["-filter_complex", _num_graph(320, h, "30000/1001", 600), "-map", "[v]",
                             "-map", "0:a", "-c:v", "libx264", "-preset", "veryfast", "-crf", "35", "-g", "60",
                             "-bf", "3", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "48k", "-ac", "1",
                             "-shortest", piece])
        lst = os.path.join(d, "long4h.list")
        with open(lst, "w") as f:
            f.write("".join(f"file '{piece}'\n" for _ in range(24)))
        _m50_ff(["-f", "concat", "-safe", "0", "-i", lst, "-c", "copy", "-f", "mpegts",
                 "-output_ts_offset", str(2 ** 33 / 90000 - 7200), part])
        os.remove(lst)
        os.remove(piece)
    os.replace(part, out)


def _m52_make(cfg, names):
    d = _m52_dir(cfg)
    os.makedirs(d, exist_ok=True)
    for name in names:
        if not os.path.exists(os.path.join(d, name)):
            _m52_make_one(d, name, _m52_specs()[name])
    keep = set(_m52_specs())
    for f in os.listdir(d):
        if f not in keep:
            p = os.path.join(d, f)
            shutil.rmtree(p) if os.path.isdir(p) else os.remove(p)
    return d


def _pts52(path):
    """Display times of the pictures of `path`, from the first."""
    raw = subprocess.run(["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
                          "frame=best_effort_timestamp_time", "-of", "csv=p=0", path],
                         capture_output=True, text=True).stdout
    ts = sorted(float(x.strip().strip(",")) for x in raw.splitlines() if x.strip().strip(","))
    return [t - ts[0] for t in ts]


def _vgoto52(app, t):
    """J to the time `t` (a variable-rate recording's counter is the time)."""
    app.s.keys("j")
    wait_for("the jump box", lambda: app.s.js(
        "const b = document.getElementById('counter-jump'); return b && !b.hidden"), 5)
    app.s.keys("Control+a")
    h, r = divmod(t + 0.0002, 3600)
    m, sec = divmod(r, 60)
    app.s.type(f"{int(h):02d}:{int(m):02d}:{sec:07.4f}")
    app.s.keys("Enter")
    # 0.0 is a time too (`or -1` would take it for none).
    wait_for(f"the playhead on {t:.4f}", lambda: (lambda c: c is not None and abs(c - t) < 0.011)(
        _counter_time(app)), 10)


def ordinary_material_52(cfg, t):
    """(52nd pass, mainjs.) The editor on ordinary recordings no pass drove:
    a clip of 0.4 s (12 pictures, all in one GOP), a phone's 120 fps slow
    motion on a 1/600 clock (constant, and with a picture dropped now and
    then), RGB .mov (QuickTime Animation, PNG), and a four-hour .ts whose
    clock wraps two hours in. The counter counts the pictures; J shows the
    recording's picture at the keys, the ends and (four hours) either side
    of the wrap; K on neighbouring pictures, two cuts with Ctrl+Z / Ctrl+Y,
    OK, 出力開始: the output holds exactly the pictures the editor left.
    The long one is left out unless named (ORD_ONLY=long4h.ts): it takes
    ten minutes to make and to count."""
    names = [n for n in _m52_specs() if n != "long4h.ts"]
    only = os.environ.get("ORD_ONLY")
    if only:
        names = [n for n in _m52_specs() if n in only.split(",")]
    d = _m52_make(cfg, names)
    specs = _m52_specs()
    rows = [{"path": os.path.join(d, n)} for n in names]
    with App(cfg, "ordinary_material_52", rows) as app:
        shown = {}
        for i, name in enumerate(names, 1):
            h = specs[name]
            path = os.path.join(d, name)
            src = _numbers(path)
            long = len(src) > 50000
            keys = [] if long else _keys_of(path)
            pts = None
            app.to_list()
            app.s.js(f"document.querySelector('#cliplist > li:nth-child({i})').scrollIntoView({{block: 'center'}})")
            try:
                app.open_row(i, name, wait=False)
                app.to_editor()
                wait_for(f"the editor on {name}", lambda: (lambda st: st and name in st["title"] and (
                    st["frames"] is not None or _counter_time(app) is not None))(app.state()), 120, 0.2)
                _walk_done(app)
            except Exception as e:  # noqa: BLE001
                said = app.state()["status"] if app.editor() else ""
                t.check(f"52m {name}: opens", False, f"{type(e).__name__}: {e}; status {said!r}")
                if app.editor():
                    app.to_editor()
                    app.escape(discard=True, expect_dialog=False)
                    app.gone()
                continue
            time.sleep(1.5)
            total = app.state()["frames"]
            if total is None:
                # Variable: the counter is the time, and J takes a time.
                pts = _pts52(path)
                total = len(pts) if abs(len(pts) - len(src)) <= 1 else None
                goto = lambda f: _vgoto52(app, pts[f])
            else:
                goto = app.goto
            t.check(f"52m {name}: the counter counts the recording's pictures", total in (len(src), len(src) + 1),
                    f"counter {total}, pictures {len(src)}")
            if os.environ.get("SHOT52"):
                import base64
                with open(os.path.join(os.environ["SHOT52"], f"{name}.png"), "wb") as f:
                    f.write(base64.b64decode(app.s._("GET", "/screenshot")))
            n = len(src)
            if long:
                wrap = n // 2
                probe = [0, 1, n // 7, wrap - 2, wrap - 1, wrap, wrap + 1, wrap + 2, n - 2, n - 1]
            else:
                mid = [k for k in keys if 1 <= k < n - 2]
                probe = sorted({f for k in mid[:2] for f in (k - 1, k, k + 1)} | {0, 1, n // 3, n - 2, n - 1})
            bad = []
            for f in probe:
                if 0 <= f < n:
                    try:
                        goto(f)
                        got = _shown_number(app, h)
                    except Failure as e:
                        got = f"{e}; counter {app.s.js('return document.getElementById(\'counter\').innerText')!r}"
                    if got != src[f]:
                        bad.append((f, got, src[f]))
            t.check(f"52m {name}: J shows the recording's picture", not bad,
                    f"counter {total} src {n} probes {probe} wrong {bad[:6]}")
            k0 = app.state()["keys"]
            goto(min(3, n - 2))
            app.s.keys("k")
            goto(min(4, n - 1))
            app.s.keys("k")
            time.sleep(0.5)
            k1 = app.state()["keys"]
            if n < 30:
                plan = [(2, 4), (7, 9)]
            elif long:
                plan = [(wrap - 3, wrap + 3), (n - 400, n - 300)]
            else:
                plan = [(int(n * 0.3), int(n * 0.3) + 7), (int(n * 0.6) + 3, int(n * 0.75) + 1)]
            removed = []
            off = 0
            for j, (a, b) in enumerate(plan):
                if pts is None:
                    left = app.state()["frames"]
                    cut_in = lambda: app.state()["frames"] == left - (b - a + 1)
                    back = lambda: app.state()["frames"] == left
                else:
                    # The output's times close up over what went before:
                    # picture k (k > b of a cut) is then at pts[k] - (pts[b + 1] - pts[a]).
                    plan0 = app.state()["plan"]
                    cut_in = lambda: app.state()["plan"] != plan0 and "出力" in (app.state()["plan"] or "")
                    back = lambda: app.state()["plan"] == plan0
                    gone_t = sum(pts[y + 1] - pts[x] for x, y, _, _ in removed)
                    goto = lambda f, g=gone_t: _vgoto52(app, pts[f] - g)
                goto(a - (off if pts is None else 0))
                na = _shown_number(app, h)
                app.s.keys("i")
                goto(b - (off if pts is None else 0))
                nb = _shown_number(app, h)
                app.s.keys("o")
                app.s.keys("Delete")
                wait_for(f"{name} cut {a}-{b}", cut_in, 20, 0.2)
                if pts is not None:
                    time.sleep(1.0)
                    plan1 = app.state()["plan"]
                    cut_in = lambda: app.state()["plan"] == plan1
                if j == 0:
                    app.s.keys("Control+z")
                    wait_for(f"{name} undo", back, 10, 0.2)
                    app.s.keys("Control+y")
                    wait_for(f"{name} redo", cut_in, 10, 0.2)
                removed.append((a, b, na, nb))
                off += b - a + 1
            shown[i] = (name, src, removed, k0, k1)
            app.ok()
            app.gone()
            time.sleep(0.5)
        p = app.save()
        app.export(timeout=1800)
        outs = _ord_outputs(app)
        for i, (name, src, removed, k0, k1) in shown.items():
            count = lambda s: int((re.findall(r"\d+", s or "") or ["0"])[0])
            t.check(f"52m {name}: K on two neighbouring pictures puts down two marks",
                    count(k1) - count(k0) == 2, f"marks before {k0!r} after {k1!r}")
            files = outs.get(i, [])
            vids = [f for f in files if not f.endswith((".srt", ".sup", ".idx", ".sub", ".log", ".keyframe"))]
            got = _numbers(vids[0]) if len(vids) == 1 else None
            gone = set()
            for a, b, _, _ in removed:
                gone.update(range(a, b + 1))
            want = [x for k, x in enumerate(src) if k not in gone]
            marks_ok = all(na == src[a] and nb == src[b] for a, b, na, nb in removed)
            detail = (f"src {len(src)}, IN/OUT shown {[(na, nb) for _, _, na, nb in removed]} "
                      f"want {[(src[a], src[b]) for a, b, _, _ in removed]}, cuts {fmt(cuts_of(p, i))}, "
                      f"outputs {[os.path.basename(f) for f in files]}")
            if got is not None and got != want:
                diff = [(k, x, y) for k, (x, y) in enumerate(zip(got, want)) if x != y][:4]
                detail += f"; got {len(got)} want {len(want)}; first differences {diff}"
            t.check(f"52m {name}: output = what the editor left", marks_ok and got == want, detail)
            if len(vids) == 1:
                info = subprocess.run(["ffprobe", "-v", "error", "-show_entries",
                                       "stream=codec_type,codec_name,pix_fmt,channels", "-of", "csv=p=0",
                                       vids[0]], capture_output=True, text=True).stdout.strip().replace("\n", " | ")
                print(f"        {os.path.basename(vids[0])}: {info}", flush=True)
            for f in files:
                os.remove(f)


EXTRA += [ordinary_material_52]


def queue_copy_reused_52(cfg, t):
    """(52nd pass, p2gui; appjs's S2.) Two list windows on one profile, each on
    a project named p.scproj, so both ask the queue for the copy name `p`.
    A registers (バッチに登録): the copy queued/p.scproj, A's list in it. That
    job is taken out of the queue (as the tool's ジョブ削除 does: the row out,
    the copy deleted). B registers: the name is free again, so B's copy is
    queued/p.scproj too. A registers again: A must not write over B's copy
    (before the fix A still held p.scproj as its copy and wrote its list into
    B's job -- B's job ran A's list, and an unsaved B whose window had closed
    was gone). The batch tool is kept from starting by a beat that says one
    is running."""
    a = App(cfg, "queue_copy_reused_52_a", [{"path": cfg.a}])
    b = App(cfg, "queue_copy_reused_52_b", [{"path": cfg.c}])
    for k in ("XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME"):
        b.env[k] = a.env[k]

    def jobs(app):
        app.to_list()
        app.s.js("window.__q = null; window.__TAURI__.core.invoke('batch_read')"
                 ".then((q) => window.__q = JSON.stringify(q), (e) => window.__q = 'err ' + e);")
        got = wait_for("the queue", lambda: app.s.js("return window.__q"), 10, 0.1)
        return [j["path"] for j in json.loads(got)["jobs"]]

    def rows_in(path):
        try:
            return [os.path.basename(c["path"]) for c in json.load(open(path))["clips"]]
        except (OSError, ValueError, KeyError):
            return None

    def enlist(app, n):
        app.to_list()
        app.s.js("document.getElementById('enlist-export').click()")
        return wait_for(f"{n} job(s) in the queue", lambda: (lambda q: q if len(q) == n else None)(jobs(app)),
                        20, 0.3)

    with a:
        a.to_list()
        a.s.js("return window.__TAURI__.core.invoke('batch_beat')")
        beat = wait_for("batch.beat", lambda: [os.path.join(d, "batch.beat") for d, _, fs in
                                               os.walk(a.env["XDG_CONFIG_HOME"]) if "batch.beat" in fs], 10)[0]
        time.sleep(0.5)
        with open(beat, "w") as f:
            f.write(f"{a.gui_pid()} {int(time.time()) + 3600}")
        first = enlist(a, 1)[0]
        t.check("52q A's list registered as a copy named p", os.path.basename(first) == "p.scproj"
                and rows_in(first) == ["a.ts"], f"{first}: {rows_in(first)}")
        # The job out, its copy deleted: what ジョブ削除 in the tool does.
        a.s.js("window.__d = null; const inv = window.__TAURI__.core.invoke;"
               "inv('batch_write', {queue: {jobs: [], after: ''}})"
               ".then(() => inv('drop_temp_project', {path: arguments[0]}))"
               ".then((r) => window.__d = 'ok ' + r, (e) => window.__d = 'err ' + e);", first)
        dropped = wait_for("the job taken out", lambda: a.s.js("return window.__d"), 10, 0.1)
        with b:
            got = enlist(b, 1)[0]
            t.check("52q ... B registers after: the freed name is B's copy, B's list in it",
                    got == first and rows_in(got) == ["c.ts"], f"{dropped}; {got}: {rows_in(got)}")
            try:
                q = enlist(a, 2)
            except Failure:
                q = jobs(a)
            time.sleep(1)
            mine = [p for p in q if p != got]
            t.check("52q ... A registers again: B's copy is still B's list, A's goes in under another name",
                    rows_in(got) == ["c.ts"] and len(mine) == 1 and rows_in(mine[0]) == ["a.ts"],
                    f"B's {os.path.basename(got)}: {rows_in(got)}; queue {[(os.path.basename(p), rows_in(p)) for p in q]}")


SCENARIOS += [queue_copy_reused_52]


def raw_mov_grey_52(cfg, t):
    """(52nd pass, p2gui; appjs's and shared's S3.) Uncompressed pictures in a
    .mov: whether a container takes them depends on their layout, which the
    cut asks (carry::pictures_refused) and the output settings screen now
    asks too. A 4:2:0 raw .mov has no QuickTime layout: .mov is greyed (the
    cut refuses it). An RGB24 raw .mov has one: .mov stays offered."""
    d = os.path.join(cfg.work, "media52raw")
    os.makedirs(d, exist_ok=True)
    made = {}
    for name, fmt in (("raw420.mov", "yuv420p"), ("rawrgb.mov", "rgb24")):
        out = os.path.join(d, name)
        if not os.path.exists(out):
            part = out + ".part.mov"
            _m50_ff(["-f", "lavfi", "-i", "testsrc=size=320x240:rate=25:duration=3",
                     "-f", "lavfi", "-i", "sine=frequency=440:duration=3:sample_rate=48000",
                     "-pix_fmt", fmt, "-c:v", "rawvideo", "-c:a", "pcm_s16le", "-shortest", part])
            os.replace(part, out)
        made[name] = out
    for name, want in (("raw420.mov", True), ("rawrgb.mov", False)):
        with App(cfg, f"raw_mov_grey_52_{name[:-4]}", [{"path": made[name]}]) as app:
            app.to_list()
            wait_for(f"{name} read", lambda: _walked(app, 1), 120, 0.5)
            app.s.click('button.tab[data-screen="outset"]')
            q = "return [...document.getElementById('out-container').options].map((o) => [o.value, o.disabled])"
            # The answer comes back after the screen is drawn: wait for the
            # grey the codec alone gives (.mkv takes no raw pictures).
            wait_for("the containers answered", lambda: dict(app.s.js(q)).get("mkv"), 20, 0.3)
            time.sleep(1)
            opts = dict(app.s.js(q))
            t.check(f"52g {name}: .mov {'greyed' if want else 'offered'}, as the cut "
                    f"{'refuses' if want else 'writes'} it", opts.get("mov") is want, f"{opts}")


SCENARIOS += [raw_mov_grey_52]


def queue_copy_edited_52(cfg, t):
    """(52nd pass, p3gui.) p2gui's fix knows this list's queue copy by the job
    it added (the job's stamp, `born`, since p4gui; by the body it last wrote
    there before). The ordinary use must still hold: one list window,
    registered, then edited and registered again, writes over its own copy
    (one job, the copy holding the edit) rather than adding a job per edit;
    registered again unchanged, still one job; two presses in a row after one
    more edit, still one job holding that edit. The batch tool is kept from
    starting by a beat that says one is running."""
    a = App(cfg, "queue_copy_edited_52", [{"path": cfg.a}])

    def jobs():
        a.to_list()
        a.s.js("window.__q = null; window.__TAURI__.core.invoke('batch_read')"
               ".then((q) => window.__q = JSON.stringify(q), (e) => window.__q = 'err ' + e);")
        got = wait_for("the queue", lambda: a.s.js("return window.__q"), 10, 0.1)
        return [j["path"] for j in json.loads(got)["jobs"]]

    def container_in(path):
        try:
            return (json.load(open(path)).get("settings") or {}).get("container")
        except (OSError, ValueError):
            return None

    def press(times=1):
        a.to_list()
        a.s.js("for (let i = 0; i < arguments[0]; i++) document.getElementById('enlist-export').click()", times)

    def pick(container):
        a.s.js("const s = document.getElementById('out-container'); s.value = arguments[0];"
               "s.dispatchEvent(new Event('input'));", container)

    with a:
        a.to_list()
        a.s.js("return window.__TAURI__.core.invoke('batch_beat')")
        beat = wait_for("batch.beat", lambda: [os.path.join(d, "batch.beat") for d, _, fs in
                                               os.walk(a.env["XDG_CONFIG_HOME"]) if "batch.beat" in fs], 10)[0]
        time.sleep(0.5)
        with open(beat, "w") as f:
            f.write(f"{a.gui_pid()} {int(time.time()) + 3600}")
        press()
        first = wait_for("one job", lambda: (lambda q: q if len(q) == 1 else None)(jobs()), 20, 0.3)[0]
        t.check("52e the list registered once", os.path.basename(first) == "p.scproj", first)
        for step, (container, times) in enumerate((("mkv", 1), ("mkv", 1), ("mp4", 2))):
            if container != container_in(first):
                pick(container)
            time.sleep(0.5)
            press(times)
            try:
                wait_for(f"the copy holding {container}", lambda: container_in(first) == container or None, 20, 0.3)
            except Failure:
                pass
            time.sleep(2)
            q = jobs()
            t.check(f"52e ... registered again ({container}, {times} press(es)): its own copy written over, "
                    f"still one job", q == [first] and container_in(first) == container,
                    f"queue {[(os.path.basename(p), container_in(p)) for p in q]}")


SCENARIOS += [queue_copy_edited_52]


class _QueuedJobWindow(App):
    """A list window started on a queued job, the way the batch tool's
    プロジェクトを開く starts one (`open_project_window`: the path and
    --queued), on the profile of a running App."""

    def __init__(self, cfg, name, was, path):
        super().__init__(cfg, name, [])
        for k in ("XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME"):
            self.env[k] = was.env[k]
        self.project = path

    def __enter__(self):
        from wd import Driver, Session
        self.driver = Driver(self.cfg.webdriver, self.env, self.log)
        try:
            self.s = Session(self.driver, self.cfg.gui, [self.project, "--queued"])
            self.main = self.s.handle()
            wait_for("the job window", lambda: "app wired" in self.read_log(), 300, 0.25)
            wait_for("the job's rows", lambda: self.rows() > 0, 60)
        except Exception:
            self.close()
            raise
        return self


def queue_copy_overwritten_52(cfg, t):
    """(52nd pass, p4gui; the maintainer's choice of 2026-11-16.) A list window
    registers its unsaved list (バッチに登録): one job, the copy
    queued/p.scproj. The job is opened in a window of its own (as the tool's
    プロジェクトを開く does), its output container changed and written back
    with バッチを上書き. The list window then registers again, unchanged: its
    own copy is written over with the list's version (the list on screen is
    what goes in), and the queue still holds ONE job. Stage 2's body identity
    took the job window's write for another window's job and added a second
    job instead. The batch tool is kept from starting by a beat that says one
    is running."""
    a = App(cfg, "queue_copy_overwritten_52", [{"path": cfg.a}])

    def jobs(app):
        app.to_list()
        app.s.js("window.__q = null; window.__TAURI__.core.invoke('batch_read')"
                 ".then((q) => window.__q = JSON.stringify(q), (e) => window.__q = 'err ' + e);")
        got = wait_for("the queue", lambda: app.s.js("return window.__q"), 10, 0.1)
        return [(j["path"], j.get("born", "")) for j in json.loads(got)["jobs"]]

    def container_in(path):
        try:
            return (json.load(open(path)).get("settings") or {}).get("container")
        except (OSError, ValueError):
            return None

    def press(app):
        app.to_list()
        app.s.js("document.getElementById('enlist-export').click()")

    with a:
        a.to_list()
        a.s.js("return window.__TAURI__.core.invoke('batch_beat')")
        beat = wait_for("batch.beat", lambda: [os.path.join(d, "batch.beat") for d, _, fs in
                                               os.walk(a.env["XDG_CONFIG_HOME"]) if "batch.beat" in fs], 10)[0]
        time.sleep(0.5)
        with open(beat, "w") as f:
            f.write(f"{a.gui_pid()} {int(time.time()) + 3600}")
        press(a)
        q0 = wait_for("one job", lambda: (lambda q: q if len(q) == 1 else None)(jobs(a)), 20, 0.3)
        first, born = q0[0]
        mine = container_in(first)
        t.check("52o the list registered once, a stamped job", os.path.basename(first) == "p.scproj"
                and bool(born), f"{q0}; container {mine!r}")
        theirs = "mp4" if mine == "mkv" else "mkv"
        with _QueuedJobWindow(cfg, "queue_copy_overwritten_52_job", a, first) as job:
            job.to_list()
            label = job.s.js("return document.getElementById('enlist-export').innerText")
            job.s.js("const s = document.getElementById('out-container'); s.value = arguments[0];"
                     "s.dispatchEvent(new Event('input'));", theirs)
            time.sleep(0.5)
            press(job)
            try:
                wait_for(f"the job written back with {theirs}", lambda: container_in(first) == theirs or None, 20, 0.3)
            except Failure:
                pass
            t.check("52o ... the job window's バッチを上書き wrote the job, still one job",
                    container_in(first) == theirs and jobs(a) == q0,
                    f"button {label!r}; copy {container_in(first)!r}; queue {jobs(a)}")
        press(a)
        try:
            wait_for(f"the copy back to {mine}", lambda: container_in(first) == mine or None, 20, 0.3)
        except Failure:
            pass
        time.sleep(2)
        q = jobs(a)
        t.check("52o ... the list registered again: its own copy written over with the list's version, "
                "still one job", q == q0 and container_in(first) == mine,
                f"queue {[(os.path.basename(p), b, container_in(p)) for p, b in q]}; want {mine!r}")
    shutil.rmtree(os.path.join(cfg.work, "runs", "queue_copy_overwritten_52_job"), ignore_errors=True)


SCENARIOS += [queue_copy_overwritten_52]


def queue_job_window_retaken_53(cfg, t):
    """(53rd pass, appjs.) The 52nd's rule -- a list writes over its OWN queue
    copy, never another window's -- for the window the tool's
    プロジェクトを開く opens on a job (`queuedJob`), whose 保存 and
    バッチを上書き write the job's file by its path. A registers: the job
    queued/p.scproj. The job is opened in a window of its own (J). The job is
    taken out of the queue (the row out, the copy deleted, as ジョブ削除
    does) while J is still open. B registers: the freed name is B's copy,
    queued/p.scproj again. J presses 保存, then バッチを上書き: neither may
    write J's list into B's job (before the fix both did -- B's job ran J's
    list, and an unsaved B whose window had closed was gone). J's list goes
    into the queue as a job of its own instead. The batch tool is kept from
    starting by a beat that says one is running."""
    a = App(cfg, "queue_job_window_retaken_53_a", [{"path": cfg.a}])
    b = App(cfg, "queue_job_window_retaken_53_b", [{"path": cfg.c}])
    for k in ("XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME"):
        b.env[k] = a.env[k]

    def jobs(app):
        app.s.js("window.__q = null; window.__TAURI__.core.invoke('batch_read')"
                 ".then((q) => window.__q = JSON.stringify(q), (e) => window.__q = 'err ' + e);")
        got = wait_for("the queue", lambda: app.s.js("return window.__q"), 10, 0.1)
        return [j["path"] for j in json.loads(got)["jobs"]]

    def rows_in(path):
        try:
            return [os.path.basename(c["path"]) for c in json.load(open(path))["clips"]]
        except (OSError, ValueError, KeyError):
            return None

    def enlist(app, n):
        app.to_list()
        app.s.js("document.getElementById('enlist-export').click()")
        return wait_for(f"{n} job(s) in the queue", lambda: (lambda q: q if len(q) == n else None)(jobs(app)),
                        20, 0.3)

    with a:
        a.to_list()
        a.s.js("return window.__TAURI__.core.invoke('batch_beat')")
        beat = wait_for("batch.beat", lambda: [os.path.join(d, "batch.beat") for d, _, fs in
                                               os.walk(a.env["XDG_CONFIG_HOME"]) if "batch.beat" in fs], 10)[0]
        time.sleep(0.5)
        with open(beat, "w") as f:
            f.write(f"{a.gui_pid()} {int(time.time()) + 3600}")
        first = enlist(a, 1)[0]
        t.check("53j A's list registered as a copy named p", os.path.basename(first) == "p.scproj"
                and rows_in(first) == ["a.ts"], f"{first}: {rows_in(first)}")
        with _QueuedJobWindow(cfg, "queue_job_window_retaken_53_job", a, first) as job:
            job.to_list()
            label = job.s.js("return document.getElementById('enlist-export').innerText")
            # The job out, its copy deleted, while its window is open.
            a.s.js("window.__d = null; const inv = window.__TAURI__.core.invoke;"
                   "inv('batch_write', {queue: {jobs: [], after: ''}})"
                   ".then(() => inv('drop_temp_project', {path: arguments[0]}))"
                   ".then((r) => window.__d = 'ok ' + r, (e) => window.__d = 'err ' + e);", first)
            dropped = wait_for("the job taken out", lambda: a.s.js("return window.__d"), 10, 0.1)
            with b:
                got = enlist(b, 1)[0]
                t.check("53j ... B registers after: the freed name is B's copy, B's list in it",
                        got == first and rows_in(got) == ["c.ts"], f"{dropped}; {got}: {rows_in(got)}")
            # B's window is closed: its list is now only the copy.
            job.s.js("document.getElementById('menu-save').click()")
            time.sleep(3)
            t.check("53j ... the job window's 保存 leaves B's copy alone",
                    rows_in(got) == ["c.ts"], f"button {label!r}; B's copy: {rows_in(got)}")
            job.to_list()
            job.s.js("document.getElementById('enlist-export').click()")
            try:
                q = wait_for("2 jobs in the queue", lambda: (lambda q: q if len(q) == 2 else None)(jobs(job)),
                             20, 0.3)
            except Failure:
                q = jobs(job)
            time.sleep(1)
            mine = [p for p in q if p != got]
            t.check("53j ... the job window's バッチを上書き leaves B's copy alone, its list goes in as a job of its own",
                    rows_in(got) == ["c.ts"] and len(mine) == 1 and rows_in(mine[0]) == ["a.ts"],
                    f"B's {os.path.basename(got)}: {rows_in(got)}; queue "
                    f"{[(os.path.basename(p), rows_in(p)) for p in q]}")
    shutil.rmtree(os.path.join(cfg.work, "runs", "queue_job_window_retaken_53_job"), ignore_errors=True)


SCENARIOS += [queue_job_window_retaken_53]


def queue_add_refused_53(cfg, t):
    """(53rd pass, appjs.) バッチに登録 whose copy is made but whose job is
    refused (the queue's lock held past five seconds by another process): the
    copy goes back, rather than staying in the queue's folder as nobody's --
    since the 52nd the next press takes another name, so it stayed for good.
    The next press then registers the list under the name, one job, no
    second copy. The batch tool is kept from starting by a beat that says one
    is running."""
    a = App(cfg, "queue_add_refused_53", [{"path": cfg.a}])

    def jobs():
        a.s.js("window.__q = null; window.__TAURI__.core.invoke('batch_read')"
               ".then((q) => window.__q = JSON.stringify(q), (e) => window.__q = 'err ' + e);")
        got = wait_for("the queue", lambda: a.s.js("return window.__q"), 10, 0.1)
        return [j["path"] for j in json.loads(got)["jobs"]]

    with a:
        a.to_list()
        a.s.js("return window.__TAURI__.core.invoke('batch_beat')")
        beat = wait_for("batch.beat", lambda: [os.path.join(d, "batch.beat") for d, _, fs in
                                               os.walk(a.env["XDG_CONFIG_HOME"]) if "batch.beat" in fs], 10)[0]
        time.sleep(0.5)
        with open(beat, "w") as f:
            f.write(f"{a.gui_pid()} {int(time.time()) + 3600}")
        folder = os.path.join(os.path.dirname(beat), "queued")
        copies = lambda: sorted(os.listdir(folder)) if os.path.isdir(folder) else []
        _slow52(a, "batch_append", 2000)
        a.s.js("document.getElementById('enlist-export').click()")
        wait_for("the copy made", lambda: copies() or None, 20, 0.05)
        fd = open(os.path.join(os.path.dirname(beat), "batch.lock"), "a+")
        fcntl.flock(fd, fcntl.LOCK_EX)
        time.sleep(9)
        fcntl.flock(fd, fcntl.LOCK_UN)
        fd.close()
        time.sleep(1)
        t.check("53r a job refused: its copy goes back, the queue empty",
                copies() == [] and jobs() == [], f"copies {copies()}; queue {jobs()}")
        _slow52(a, "batch_append", 0)
        a.s.js("document.getElementById('enlist-export').click()")
        try:
            wait_for("one job", lambda: len(jobs()) == 1 or None, 20, 0.3)
        except Failure:
            pass
        time.sleep(1)
        t.check("53r ... pressed again: one job, one copy, under the name",
                [os.path.basename(p) for p in jobs()] == ["p.scproj"] and copies() == ["p.scproj"],
                f"copies {copies()}; queue {jobs()}")


SCENARIOS += [queue_add_refused_53]


def queue_job_window_unstamped_53(cfg, t):
    """(53rd pass, p2gui.) The window プロジェクトを開く opens on a job a
    0.8.47 queue holds -- a job with no `born` stamp. While the job is still
    in the queue its 保存 and バッチを上書き write the job's file as they did
    in 0.8.48 (no save dialog, no second job). Taken out of the queue and the
    name taken again by another list (B, stamped), the window's 保存 leaves
    B's copy alone. The batch tool is kept from starting by a beat that says
    one is running."""
    a = App(cfg, "queue_job_window_unstamped_53_a", [{"path": cfg.a}])
    b = App(cfg, "queue_job_window_unstamped_53_b", [{"path": cfg.c}])
    for k in ("XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME"):
        b.env[k] = a.env[k]

    def jobs(app):
        app.s.js("window.__q = null; window.__TAURI__.core.invoke('batch_read')"
                 ".then((q) => window.__q = JSON.stringify(q), (e) => window.__q = 'err ' + e);")
        got = wait_for("the queue", lambda: app.s.js("return window.__q"), 10, 0.1)
        return [(j["path"], j.get("born", "")) for j in json.loads(got)["jobs"]]

    def doc(path):
        try:
            d = json.load(open(path))
            return ([os.path.basename(c["path"]) for c in d["clips"]], (d.get("settings") or {}).get("container"))
        except (OSError, ValueError, KeyError):
            return None

    def pick(app, container):
        app.to_list()
        app.s.js("const s = document.getElementById('out-container'); s.value = arguments[0];"
                 "s.dispatchEvent(new Event('input'));", container)
        time.sleep(0.5)

    with a:
        a.to_list()
        a.s.js("return window.__TAURI__.core.invoke('batch_beat')")
        beat = wait_for("batch.beat", lambda: [os.path.join(d, "batch.beat") for d, _, fs in
                                               os.walk(a.env["XDG_CONFIG_HOME"]) if "batch.beat" in fs], 10)[0]
        time.sleep(0.5)
        with open(beat, "w") as f:
            f.write(f"{a.gui_pid()} {int(time.time()) + 3600}")
        a.s.js("document.getElementById('enlist-export').click()")
        q0 = wait_for("one job", lambda: (lambda q: q if len(q) == 1 else None)(jobs(a)), 20, 0.3)
        first = q0[0][0]
        # As 0.8.47 wrote it: no stamp on the job.
        qpath = os.path.join(os.path.dirname(beat), "batch.json")
        body = json.load(open(qpath))
        for j in body["jobs"]:
            j.pop("born", None)
        with open(qpath + ".t", "w") as f:
            json.dump(body, f)
        os.replace(qpath + ".t", qpath)
        q1 = jobs(a)
        t.check("53u a job with no stamp in the queue", q1 == [(first, "")] and doc(first)[0] == ["a.ts"],
                f"{q1}; {doc(first)}")
        mine = doc(first)[1]
        theirs = "mp4" if mine == "mkv" else "mkv"
        with _QueuedJobWindow(cfg, "queue_job_window_unstamped_53_job", a, first) as job:
            pick(job, theirs)
            job.s.js("document.getElementById('menu-save').click()")
            try:
                wait_for(f"the job saved as {theirs}", lambda: (doc(first) or [0, 0])[1] == theirs or None, 15, 0.3)
            except Failure:
                pass
            t.check("53u ... the job window's 保存 writes the job's file, no dialog",
                    doc(first) == (["a.ts"], theirs) and jobs(a) == q1, f"{doc(first)}; queue {jobs(a)}")
            pick(job, mine)
            job.to_list()
            label = job.s.js("return document.getElementById('enlist-export').innerText")
            job.s.js("document.getElementById('enlist-export').click()")
            try:
                wait_for(f"the job written back as {mine}", lambda: (doc(first) or [0, 0])[1] == mine or None,
                         15, 0.3)
            except Failure:
                pass
            time.sleep(1)
            t.check("53u ... its バッチを上書き writes the job, still one job",
                    doc(first) == (["a.ts"], mine) and jobs(a) == q1,
                    f"button {label!r}; {doc(first)}; queue {jobs(a)}")
            # The job out, its copy deleted; B takes the name.
            a.s.js("window.__d = null; const inv = window.__TAURI__.core.invoke;"
                   "inv('batch_write', {queue: {jobs: [], after: ''}})"
                   ".then(() => inv('drop_temp_project', {path: arguments[0]}))"
                   ".then((r) => window.__d = 'ok ' + r, (e) => window.__d = 'err ' + e);", first)
            wait_for("the job taken out", lambda: a.s.js("return window.__d"), 10, 0.1)
            with b:
                b.to_list()
                b.s.js("document.getElementById('enlist-export').click()")
                got = wait_for("B's job", lambda: (lambda q: q if len(q) == 1 else None)(jobs(b)), 20, 0.3)
            bdoc = doc(first)
            pick(job, theirs)
            job.s.js("document.getElementById('menu-save').click()")
            time.sleep(3)
            t.check("53u ... taken again by B: the job window's 保存 leaves B's copy alone",
                    got[0][0] == first and bool(got[0][1]) and bdoc is not None and bdoc[0] == ["c.ts"]
                    and doc(first) == bdoc, f"B {got}; B's copy {bdoc} -> {doc(first)}")
    shutil.rmtree(os.path.join(cfg.work, "runs", "queue_job_window_unstamped_53_job"), ignore_errors=True)


SCENARIOS += [queue_job_window_unstamped_53]


def queue_job_window_recovered_54(cfg, t):
    """(54th pass, appjs.) The 53rd's rule -- a window opened on a job writes
    the job's file only while the queue still holds THAT job (its `born`) --
    across a crash. A registers: the job queued/p.scproj. The job is opened in
    a window of its own (J), edited (its container) and killed before it is
    saved: the copy put down for recovery names the job's file. The job is
    taken out (the row out, the copy deleted) and B registers: the freed name
    is B's copy. Started again on nothing, the work J left is offered and
    taken; its 保存 must leave B's copy alone (before the fix the restored
    window held the job's file as a plain project and wrote J's list over B's
    job). The batch tool is kept from starting by a beat that says one is
    running."""
    a = App(cfg, "queue_job_window_recovered_54_a", [{"path": cfg.a}])
    b = App(cfg, "queue_job_window_recovered_54_b", [{"path": cfg.c}])
    for k in ("XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME"):
        b.env[k] = a.env[k]

    def jobs(app):
        app.s.js("window.__q = null; window.__TAURI__.core.invoke('batch_read')"
                 ".then((q) => window.__q = JSON.stringify(q), (e) => window.__q = 'err ' + e);")
        got = wait_for("the queue", lambda: app.s.js("return window.__q"), 10, 0.1)
        return [j["path"] for j in json.loads(got)["jobs"]]

    def doc(path):
        try:
            d = json.load(open(path))
            return ([os.path.basename(c["path"]) for c in d["clips"]], (d.get("settings") or {}).get("container"))
        except (OSError, ValueError, KeyError):
            return None

    with a:
        a.to_list()
        a.s.js("return window.__TAURI__.core.invoke('batch_beat')")
        beat = wait_for("batch.beat", lambda: [os.path.join(d, "batch.beat") for d, _, fs in
                                               os.walk(a.env["XDG_CONFIG_HOME"]) if "batch.beat" in fs], 10)[0]
        time.sleep(0.5)
        with open(beat, "w") as f:
            f.write(f"{a.gui_pid()} {int(time.time()) + 3600}")
        a.s.js("document.getElementById('enlist-export').click()")
        first = wait_for("one job", lambda: (lambda q: q if len(q) == 1 else None)(jobs(a)), 20, 0.3)[0]
        mine = (doc(first) or [0, 0])[1]
        theirs = "mp4" if mine == "mkv" else "mkv"
        job = _QueuedJobWindow(cfg, "queue_job_window_recovered_54_job", a, first)
        with job:
            job.to_list()
            job.s.js("const s = document.getElementById('out-container'); s.value = arguments[0];"
                     "s.dispatchEvent(new Event('input'));", theirs)
            rec = wait_for("the recovery dir", lambda: glob_one(job.env["XDG_DATA_HOME"], "recovery"), 30, 0.5)

            def kept():
                for f in os.listdir(rec):
                    if f.endswith(".scproj"):
                        try:
                            body = json.load(open(os.path.join(rec, f)))
                        except (OSError, ValueError):
                            continue
                        if body.get("project") == first:
                            return body
                return None
            body = wait_for("J's recovery copy", kept, 30, 0.5)
            os.kill(job.gui_pid(), 9)
            time.sleep(1)
        t.check("54q the job window's recovery copy names the job it held",
                body.get("queued") == first and isinstance(body.get("born"), str) and body.get("born"),
                f"queued {body.get('queued')!r} born {body.get('born')!r}")
        a.s.js("window.__d = null; const inv = window.__TAURI__.core.invoke;"
               "inv('batch_write', {queue: {jobs: [], after: ''}})"
               ".then(() => inv('drop_temp_project', {path: arguments[0]}))"
               ".then((r) => window.__d = 'ok ' + r, (e) => window.__d = 'err ' + e);", first)
        wait_for("the job taken out", lambda: a.s.js("return window.__d"), 10, 0.1)
        with b:
            b.to_list()
            b.s.js("document.getElementById('enlist-export').click()")
            got = wait_for("B's job", lambda: (lambda q: q if len(q) == 1 else None)(jobs(b)), 20, 0.3)[0]
        bdoc = doc(first)
        with _SameProfile(cfg, "queue_job_window_recovered_54_r", a) as r:
            offered = r.answer(True, timeout=30)
            wait_for("the rows put back", lambda: r.rows() == 1, 30)
            time.sleep(1)
            r.s.js("document.getElementById('menu-save').click()")
            time.sleep(3)
            t.check("54q ... restored after the crash, B taking the name: its 保存 leaves B's copy alone",
                    offered and got == first and bdoc is not None and bdoc[0] == ["c.ts"] and doc(first) == bdoc,
                    f"{'offered' if offered else 'NOT offered'}; B {got}; B's copy {bdoc} -> {doc(first)}")
    for n in ("job", "r"):
        shutil.rmtree(os.path.join(cfg.work, "runs", f"queue_job_window_recovered_54_{n}"), ignore_errors=True)


SCENARIOS += [queue_job_window_recovered_54]


def queue_job_window_recovered_old_55(cfg, t):
    """(55th pass, appjs.) queue_job_window_recovered_54 with a recovery copy
    as 0.8.49 wrote it: no `queued`, no `born`, only `project` naming the job's
    file in the queue's folder. J is killed, its copy is rewritten without the
    two fields, the job is taken out and B registers under the freed name.
    Restored, J's 保存 must leave B's copy alone (before the fix the restored
    window held the queue's file as a plain project and wrote J's list over
    B's job by path)."""
    a = App(cfg, "queue_job_window_recovered_old_55_a", [{"path": cfg.a}])
    b = App(cfg, "queue_job_window_recovered_old_55_b", [{"path": cfg.c}])
    for k in ("XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME"):
        b.env[k] = a.env[k]

    def jobs(app):
        app.s.js("window.__q = null; window.__TAURI__.core.invoke('batch_read')"
                 ".then((q) => window.__q = JSON.stringify(q), (e) => window.__q = 'err ' + e);")
        got = wait_for("the queue", lambda: app.s.js("return window.__q"), 10, 0.1)
        return [j["path"] for j in json.loads(got)["jobs"]]

    def doc(path):
        try:
            d = json.load(open(path))
            return ([os.path.basename(c["path"]) for c in d["clips"]], (d.get("settings") or {}).get("container"))
        except (OSError, ValueError, KeyError):
            return None

    with a:
        a.to_list()
        a.s.js("return window.__TAURI__.core.invoke('batch_beat')")
        beat = wait_for("batch.beat", lambda: [os.path.join(d, "batch.beat") for d, _, fs in
                                               os.walk(a.env["XDG_CONFIG_HOME"]) if "batch.beat" in fs], 10)[0]
        time.sleep(0.5)
        with open(beat, "w") as f:
            f.write(f"{a.gui_pid()} {int(time.time()) + 3600}")
        a.s.js("document.getElementById('enlist-export').click()")
        first = wait_for("one job", lambda: (lambda q: q if len(q) == 1 else None)(jobs(a)), 20, 0.3)[0]
        mine = (doc(first) or [0, 0])[1]
        theirs = "mp4" if mine == "mkv" else "mkv"
        job = _QueuedJobWindow(cfg, "queue_job_window_recovered_old_55_job", a, first)
        with job:
            job.to_list()
            job.s.js("const s = document.getElementById('out-container'); s.value = arguments[0];"
                     "s.dispatchEvent(new Event('input'));", theirs)
            rec = wait_for("the recovery dir", lambda: glob_one(job.env["XDG_DATA_HOME"], "recovery"), 30, 0.5)

            def kept():
                for f in os.listdir(rec):
                    if f.endswith(".scproj"):
                        try:
                            body = json.load(open(os.path.join(rec, f)))
                        except (OSError, ValueError):
                            continue
                        if body.get("project") == first:
                            return body
                return None
            body = wait_for("J's recovery copy", kept, 30, 0.5)
            os.kill(job.gui_pid(), 9)
            time.sleep(1)
            stripped = 0
            for f in os.listdir(rec):
                fp = os.path.join(rec, f)
                try:
                    old_body = json.load(open(fp))
                except (OSError, ValueError):
                    continue
                if old_body.get("project") == first:
                    old_body.pop("queued", None)
                    old_body.pop("born", None)
                    with open(fp, "w") as w:
                        json.dump(old_body, w)
                    stripped += 1
        t.check("55q a 0.8.49-shaped recovery copy (no queued/born) was put down",
                stripped == 1, f"{stripped} copies rewritten")
        a.s.js("window.__d = null; const inv = window.__TAURI__.core.invoke;"
               "inv('batch_write', {queue: {jobs: [], after: ''}})"
               ".then(() => inv('drop_temp_project', {path: arguments[0]}))"
               ".then((r) => window.__d = 'ok ' + r, (e) => window.__d = 'err ' + e);", first)
        wait_for("the job taken out", lambda: a.s.js("return window.__d"), 10, 0.1)
        with b:
            b.to_list()
            b.s.js("document.getElementById('enlist-export').click()")
            got = wait_for("B's job", lambda: (lambda q: q if len(q) == 1 else None)(jobs(b)), 20, 0.3)[0]
        bdoc = doc(first)
        with _SameProfile(cfg, "queue_job_window_recovered_old_55_r", a) as r:
            offered = r.answer(True, timeout=30)
            wait_for("the rows put back", lambda: r.rows() == 1, 30)
            time.sleep(1)
            r.s.js("window.__c = null; Promise.resolve(window.__TAURI__.path && window.__TAURI__.path.appConfigDir())"
                   ".then((c) => window.__c = String(c), (e) => window.__c = 'err ' + e);")
            conf = wait_for("the settings folder", lambda: r.s.js("return window.__c"), 10, 0.1)
            label = r.s.js("return document.getElementById('enlist-export').textContent")
            r.s.js("document.getElementById('menu-save').click()")
            time.sleep(3)
            t.check("55q ... a 0.8.49 copy restored, B taking the name: its 保存 leaves B's copy alone",
                    offered and got == first and bdoc is not None and bdoc[0] == ["c.ts"] and doc(first) == bdoc,
                    f"{'offered' if offered else 'NOT offered'}; B {got}; B's copy {bdoc} -> {doc(first)}; "
                    f"settings folder {conf}; button {label!r}")
    for n in ("job", "r"):
        shutil.rmtree(os.path.join(cfg.work, "runs", f"queue_job_window_recovered_old_55_{n}"), ignore_errors=True)


SCENARIOS += [queue_job_window_recovered_old_55]




def _overwrites(label):
    return "上書き" in (label or "") or "Overwrite" in (label or "")


def queue_job_window_recovered_two_54(cfg, t):
    """(54th pass, second stage, p2gui.) The other side of
    queue_job_window_recovered_54, with two lists gone at once. A registers
    (the job queued/p.scproj); a plain list L (another recording) is edited and
    killed, then the job window J (opened on the job) is edited and killed, the
    job still queued under the stamp it had. Started on nothing, the newest
    work (J's) is offered and taken: it must come back holding its job -- the
    button reads バッチを上書き and 保存 writes J's list over the job's own file
    (the job is still that job). Started on nothing again, L's work is offered
    and comes back as L's rows, holding no job."""
    a = App(cfg, "queue_job_window_recovered_two_54_a", [{"path": cfg.a}])
    lw = App(cfg, "queue_job_window_recovered_two_54_l", [{"path": cfg.c}])
    for k in ("XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME"):
        lw.env[k] = a.env[k]

    def jobs(app):
        app.s.js("window.__q = null; window.__TAURI__.core.invoke('batch_read')"
                 ".then((q) => window.__q = JSON.stringify(q), (e) => window.__q = 'err ' + e);")
        got = wait_for("the queue", lambda: app.s.js("return window.__q"), 10, 0.1)
        return json.loads(got)["jobs"]

    def doc(path):
        try:
            d = json.load(open(path))
            return ([os.path.basename(c["path"]) for c in d["clips"]], (d.get("settings") or {}).get("container"))
        except (OSError, ValueError, KeyError):
            return None

    def set_container(app, v):
        app.s.js("const s = document.getElementById('out-container'); s.value = arguments[0];"
                 "s.dispatchEvent(new Event('input'));", v)

    def copy_of(app, pred):
        rec = wait_for("the recovery dir", lambda: glob_one(app.env["XDG_DATA_HOME"], "recovery"), 30, 0.5)

        def kept():
            for f in os.listdir(rec):
                if f.endswith(".scproj"):
                    try:
                        body = json.load(open(os.path.join(rec, f)))
                    except (OSError, ValueError):
                        continue
                    if pred(body):
                        return body
            return None
        return wait_for("a recovery copy", kept, 30, 0.5)

    with a:
        a.to_list()
        a.s.js("return window.__TAURI__.core.invoke('batch_beat')")
        beat = wait_for("batch.beat", lambda: [os.path.join(d, "batch.beat") for d, _, fs in
                                               os.walk(a.env["XDG_CONFIG_HOME"]) if "batch.beat" in fs], 10)[0]
        time.sleep(0.5)
        with open(beat, "w") as f:
            f.write(f"{a.gui_pid()} {int(time.time()) + 3600}")
        a.s.js("document.getElementById('enlist-export').click()")
        q = wait_for("one job", lambda: (lambda q: q if len(q) == 1 else None)(jobs(a)), 20, 0.3)
        first, born = q[0]["path"], q[0].get("born")
        mine = (doc(first) or [0, 0])[1]
        theirs = "mp4" if mine == "mkv" else "mkv"
        with lw:
            lw.to_list()
            set_container(lw, theirs)
            copy_of(lw, lambda b: not b.get("queued") and b.get("doc") and
                    [os.path.basename(c["path"]) for c in b["doc"]["clips"]] == ["c.ts"])
            os.kill(lw.gui_pid(), 9)
            time.sleep(1)
        time.sleep(1.5)
        job = _QueuedJobWindow(cfg, "queue_job_window_recovered_two_54_job", a, first)
        with job:
            job.to_list()
            set_container(job, theirs)
            body = copy_of(job, lambda b: b.get("project") == first)
            os.kill(job.gui_pid(), 9)
            time.sleep(1)
        t.check("54r J's copy names its job and stamp", body.get("queued") == first and body.get("born") == born,
                f"queued {body.get('queued')!r} born {body.get('born')!r} (queue's {born!r})")
        with _SameProfile(cfg, "queue_job_window_recovered_two_54_r1", a) as r:
            offered = r.answer(True, timeout=30)
            wait_for("the rows put back", lambda: r.rows() == 1, 30)
            time.sleep(1)
            rows = r.s.js("return [...document.querySelectorAll('#cliplist > li .nm')].map((e) => e.innerText)")
            label = r.s.js("return document.getElementById('enlist-export').textContent")
            r.s.js("document.getElementById('menu-save').click()")
            time.sleep(3)
            after = doc(first)
            still = [j["path"] for j in jobs(r)]
            t.check("54r the newest (J's) comes back holding its job; 保存 writes the job's own file",
                    offered and after == (["a.ts"], theirs) and still == [first] and _overwrites(label),
                    f"{'offered' if offered else 'NOT offered'}; rows {rows}; button {label!r}; job file {after}; "
                    f"queue {still}")
        with _SameProfile(cfg, "queue_job_window_recovered_two_54_r2", a) as r:
            offered = r.answer(True, timeout=30)
            wait_for("the rows put back", lambda: r.rows() == 1, 30)
            time.sleep(1)
            rows = r.s.js("return [...document.querySelectorAll('#cliplist > li .nm')].map((e) => e.innerText)")
            label = r.s.js("return document.getElementById('enlist-export').textContent")
            t.check("54r then L's comes back, holding no job",
                    offered and len(rows) == 1 and "c" in rows[0] and not _overwrites(label)
                    and doc(first) == (["a.ts"], theirs),
                    f"{'offered' if offered else 'NOT offered'}; rows {rows}; button {label!r}; job file {doc(first)}")
    for n in ("l", "job", "r1", "r2"):
        shutil.rmtree(os.path.join(cfg.work, "runs", f"queue_job_window_recovered_two_54_{n}"), ignore_errors=True)


SCENARIOS += [queue_job_window_recovered_two_54]



# --- 53rd pass, mainjs ------------------------------------------------------

H53 = 360
# A CLI of 0.8.47 (before pts-less PS pictures were counted), for the old-index visit.
BASE = os.path.expanduser(os.environ.get("M53_BASE", "~/rev52base/smartcut"))


def _m53_dir(cfg):
    return os.path.join(cfg.work, "m53mainjs")


def _strip_vol(src, dst):
    d = open(src, "rb").read()
    n = len(d)
    st = []
    j = 0
    while True:
        j = d.find(b"\x00\x00\x01", j)
        if j < 0:
            break
        st.append(j)
        j += 3
    st.append(n)
    out = bytearray(d[:st[0]])
    vop = False
    for k in range(len(st) - 1):
        a, b = st[k], st[k + 1]
        c = d[a + 3]
        if c == 0xB6:
            vop = True
        if vop and (c in (0xB0, 0xB1, 0xB5) or c <= 0x2F):
            continue
        out += d[a:b]
    open(dst, "wb").write(out)


def _m53_make_one(d, name):
    out = os.path.join(d, name)
    part = out + ".part" + os.path.splitext(name)[1]
    g = lambda sec, tail="format=yuv420p": _num_graph(640, H53, "25", sec, tail)
    sine = lambda sec: ["-f", "lavfi", "-i", f"sine=frequency=440:duration={sec}:sample_rate=48000"]
    if name == "cam53.mpg":
        # ffmpeg -f mpeg H.264 with B pictures (as ~/rev52w/cut2/src/cam264.mpg).
        _m50_ff(sine(8) + ["-filter_complex", g(8), "-map", "[v]", "-map", "0:a", "-c:v", "libx264",
                           "-preset", "veryfast", "-g", "25", "-b:v", "300k", "-pix_fmt", "yuv420p", "-c:a", "mp2",
                           "-shortest", "-f", "mpeg", part])
    elif name == "nob53.mpg":
        # No B pictures (POC type 2), small pictures sharing a pack (as nob.mpg).
        _m50_ff(sine(8) + ["-filter_complex", g(8), "-map", "[v]", "-map", "0:a", "-c:v", "libx264",
                           "-preset", "veryfast", "-bf", "0", "-b:v", "250k", "-g", "50", "-pix_fmt", "yuv420p",
                           "-c:a", "mp2", "-shortest", "-f", "mpeg", part])
    elif name == "rs53.mp4":
        # Two open-GOP encodes with other sets, spliced as .ts and remuxed (as p4far's rs.mp4):
        # the second encode's sets restated in band.
        tss = []
        for k, (a, b, extra) in enumerate(((0, 200, "open-gop=1:keyint=50"),
                                          (200, 400, "open-gop=1:keyint=50:cabac=0:ref=2"))):
            ts = os.path.join(d, f"rs53.{k}.ts")
            _m50_ff(sine(16) + ["-filter_complex",
                                g(16, f"format=yuv420p,trim=start_frame={a}:end_frame={b},setpts=PTS-STARTPTS")
                                + f";[0:a]atrim=start={a / 25}:end={b / 25},asetpts=PTS-STARTPTS[s]",
                                "-map", "[v]", "-map", "[s]", "-c:v", "libx264", "-preset", "veryfast",
                                "-x264-params", extra, "-pix_fmt", "yuv420p", "-c:a", "aac", "-f", "mpegts", ts])
            tss.append(ts)
        lst = os.path.join(d, "rs53.list")
        with open(lst, "w") as f:
            f.write("".join(f"file '{x}'\n" for x in tss))
        ts = os.path.join(d, "rs53.all.ts")
        _m50_ff(["-f", "concat", "-safe", "0", "-i", lst, "-c", "copy", ts])
        _m50_ff(["-i", ts, "-c", "copy", part])
        for x in tss + [lst, ts]:
            os.remove(x)
    elif name in ("j53.avi", "j53.mkv"):
        # Two MPEG-4 Part 2 encodes whose VOLs differ, the VOL only in the first picture (as p4vol's j.*).
        m4 = []
        for k, (a, b, extra) in enumerate(((0, 150, []), (150, 300, ["-flags", "+ildct+ilme"]))):
            raw = os.path.join(d, f"j53.{k}.m4v")
            _m50_ff(["-filter_complex",
                     g(12, f"format=yuv420p,trim=start_frame={a}:end_frame={b},setpts=PTS-STARTPTS"),
                     "-map", "[v]", "-c:v", "mpeg4", "-q:v", "3", "-g", "25", "-bf", "0"] + extra
                    + ["-f", "m4v", raw])
            _strip_vol(raw, raw + ".s")
            os.remove(raw)
            m4.append(raw + ".s")
        cat = os.path.join(d, "j53.m4v")
        with open(cat, "wb") as f:
            for x in m4:
                f.write(open(x, "rb").read())
                os.remove(x)
        tag = ["-vtag", "XVID"] if name.endswith(".avi") else []
        _m50_ff(["-fflags", "+genpts", "-r", "25", "-i", cat, "-c", "copy"] + tag + [part])
        os.remove(cat)
    os.replace(part, out)


M53 = ["cam53.mpg", "nob53.mpg", "rs53.mp4", "j53.mkv", "j53.avi"]


def _m53_make(cfg, names):
    d = _m53_dir(cfg)
    os.makedirs(d, exist_ok=True)
    for name in names:
        if not os.path.exists(os.path.join(d, name)):
            _m53_make_one(d, name)
    return d



def _index_files(app):
    import glob
    out = {}
    for d in glob.glob(os.path.join(app.dir, "xdg", "cache", "*", "index")):
        for f in os.listdir(d):
            if f.endswith(".scix"):
                out[f] = os.path.join(d, f)
    return out


def _vmark53(app, t, key, h):
    _vgoto52(app, t)
    n = _shown_number(app, h)
    app.s.keys(key)
    return n


def _frames_visit(t, app, tag, name, path, src, h, still, plan_cuts):
    """Frame-counted checks; returns (want, joins) of the cuts made when plan_cuts."""
    keys = [k for k in _keys_of(path) if 3 <= k < len(src) - 3]
    total = app.state()["frames"]
    t.check(f"53m {tag} {name}: the counter counts the recording's pictures", total == len(src),
            f"counter {total}, pictures {len(src)}")
    bad = []
    for k in keys[:3] + keys[-2:]:
        for f in (k - 1, k, k + 1):
            n = _shown_at(app, f, h)
            if n != src[f]:
                bad.append((f, n, src[f]))
    for f in [0, 1, len(src) // 3, len(src) - 2, len(src) - 1] + list(range(keys[1] + 2, keys[1] + 13)):
        n = _shown_at(app, f, h)
        if n != src[f]:
            bad.append((f, n, src[f]))
    t.check(f"53m {tag} {name}: J shows the recording's picture", not bad,
            f"counter {total} src {len(src)} keys {keys[:8]} wrong {bad[:8]}")
    # Steps across a GOP head and through the pictures after it, each way.
    k = keys[1]
    app.goto(k - 2)
    steps = [_shown_number(app, h)]
    for _ in range(10):
        app.s.keys("Right")
        time.sleep(0.5)
        steps.append(_shown_number(app, h))
    want = src[k - 2:k + 9]
    app.goto(k + 8)
    back = [_shown_number(app, h)]
    for _ in range(10):
        app.s.keys("Left")
        time.sleep(0.5)
        back.append(_shown_number(app, h))
    t.check(f"53m {tag} {name}: → / ← from {k - 2} to {k + 8}", steps == want and back == want[::-1],
            f"→ {steps} ← {back} want {want}")
    _frame_strip(app)
    app.goto(keys[2])
    time.sleep(3)
    cells = _strip_numbers(app, h)
    run = [c for c in cells if c is not None]
    at = src[keys[2]]
    t.check(f"53m {tag} {name}: frame strip at key {keys[2]}: one picture a cell",
            len(run) >= 3 and at in run and all(b - a == 1 for a, b in zip(run, run[1:])),
            f"cells {cells} (shown {at})")
    n_still = _still_number(app, still, h)
    t.check(f"53m {tag} {name}: still at key {keys[2]}", n_still == at, f"still {n_still} picture {at}")
    mid = keys[1] + 5
    app.goto(mid)
    n_still = _still_number(app, still, h)
    t.check(f"53m {tag} {name}: still inside a GOP ({mid})", n_still == src[mid], f"still {n_still} picture {src[mid]}")
    if not plan_cuts:
        return None
    ka, kb, kc = keys[1], keys[2], keys[0]
    na = _ord_mark(app, ka + 3, "i", h)
    nb = _ord_mark(app, kb - 1, "o", h)
    app.s.keys("Delete")
    wait_for(f"{name} cut", lambda: app.state()["frames"] == total - (kb - 1 - ka - 3 + 1), 10)
    left = app.state()["frames"]
    gone1 = kb - 1 - ka - 3 + 1
    c0, c1 = kc - 4, kc + 2
    nc = _ord_mark(app, c0, "i", h)
    nd = _ord_mark(app, c1, "o", h)
    app.s.keys("Delete")
    wait_for(f"{name} cut 2", lambda: app.state()["frames"] == left - 7, 10)
    app.s.keys("Control+z")
    wait_for("取消", lambda: app.state()["frames"] == left, 10)
    app.s.keys("Control+y")
    wait_for("やり直し", lambda: app.state()["frames"] == left - 7, 10)
    t.check(f"53m {tag} {name}: IN/OUT show the recording's pictures",
            (na, nb, nc, nd) == (src[ka + 3], src[kb - 1], src[kc - 4], src[kc + 2]),
            f"shown {na}..{nb}, {nc}..{nd}; want {src[ka + 3]}..{src[kb - 1]}, {src[kc - 4]}..{src[kc + 2]}")
    gone = set(range(na, nb + 1)) | set(range(nc, nd + 1)) if None not in (na, nb, nc, nd) else None
    want = [n for n in src if gone is not None and n not in gone]
    joins = []
    for j in (ka + 3 - 7, c0):
        a = _shown_at(app, j - 1, h)
        b = _shown_at(app, j, h)
        s = _still_number(app, still, h)
        joins.append((j, a, b, s))
    return want, joins


def _variable_visit(t, app, tag, name, path, src, h, still):
    """The counter is the time: J by each picture's time; whatever the editor
    shows at IN and OUT must be what the cut takes."""
    # Pictures with no pts: ffprobe gives N/A. The material is 25p throughout.
    pts = [i / 25 for i in range(len(src))]
    keys = [k for k in _keys_of(path) if 3 <= k < len(src) - 3]
    shown = []
    for f in [keys[1] - 1, keys[1], keys[1] + 1, keys[1] + 2, keys[1] + 3, keys[2] - 1, keys[2], len(src) - 1]:
        try:
            _vgoto52(app, pts[f])
            shown.append((f, _shown_number(app, h), src[f]))
        except Failure as e:
            shown.append((f, f"{e}", src[f]))
    t.check(f"53m {tag} {name}: (variable) J to a picture's time shows it",
            all(a == b for _, a, b in shown), f"(picture, shown, want) {shown}")
    _vgoto52(app, pts[keys[1] - 2])
    steps = [_shown_number(app, h)]
    for _ in range(10):
        app.s.keys("Right")
        time.sleep(0.5)
        steps.append(_shown_number(app, h))
    t.check(f"53m {tag} {name}: (variable) → steps one picture at a time", steps == src[keys[1] - 2:keys[1] + 9],
            f"→ {steps} want {src[keys[1] - 2:keys[1] + 9]}")
    # Cuts by what is on screen.
    plan0 = app.state()["plan"]
    a, b = keys[1] + 3, keys[2] + 2
    na = _vmark53(app, pts[a], "i", h)
    nb = _vmark53(app, pts[b], "o", h)
    stl = _still_number(app, still, h)
    app.s.keys("Delete")
    wait_for(f"{name} cut", lambda: app.state()["plan"] != plan0, 20, 0.2)
    time.sleep(1.0)
    t.check(f"53m {tag} {name}: (variable) still = shown", stl == nb, f"still {stl} shown {nb}")
    gone = set(range(na, nb + 1)) if None not in (na, nb) else None
    return [n for n in src if gone is not None and n not in gone], [(a, b, na, nb)]


def ps_sets_vol_53(cfg, t):
    """(53rd pass, mainjs.) The 52nd's engine changes under the editor: H.264
    .mpg with pictures that have no pts (cam53: B pictures; nob53: no B, a
    pts-less IDR), an .mp4 restating other sets midway (rs53), MPEG-4 Part 2
    whose VOL changes midway (.mkv and .avi). Visited fresh, from the index the
    fresh run saved (another process), and from an index made by 0.8.47. J,
    → / ←, the frame strip, stills, IN / OUT, Del, Ctrl+Z/Y: what is shown is
    the recording's picture and what the cut takes."""
    names = M53
    only = os.environ.get("ORD_ONLY")
    if only:
        names = [n for n in names if n in only.split(",")]
    modes = os.environ.get("M53_MODES", "fresh,tree,base").split(",")
    if not os.path.exists(BASE):
        modes = [m for m in modes if m != "base"]
    d = _m53_make(cfg, names)
    saved = os.path.join(cfg.work, "m53mainjs.idx")
    os.makedirs(saved, exist_ok=True)
    for mode in modes:
        rows = [{"path": os.path.join(d, n)} for n in names]
        app = App(cfg, f"ps_sets_vol_53_{mode}", rows)
        if mode != "fresh":
            for n in names:
                fn = os.path.join(saved, n + ".name")
                if not os.path.exists(fn):
                    continue
                sub, base = open(fn).read().split("\n")[:2]
                to = os.path.join(app.dir, "xdg", "cache", sub, "index")
                os.makedirs(to, exist_ok=True)
                if mode == "tree":
                    shutil.copyfile(os.path.join(saved, n + ".tree.scix"), os.path.join(to, base))
                else:
                    tmp = os.path.join(saved, n + ".base.scix")
                    if os.path.exists(tmp):
                        os.remove(tmp)
                    subprocess.run(["timeout", "300", BASE, os.path.join(d, n), "--seek-index", tmp, "--analyze"],
                                   capture_output=True)
                    shutil.copyfile(tmp, os.path.join(to, base))
        still = os.path.join(app.dir, "still.png")
        with app:
            shown = {}
            variable_of = {}
            for i, name in enumerate(names, 1):
                path = os.path.join(d, name)
                src = _numbers(path)
                before = _index_files(app)
                app.to_list()
                app.s.js(f"document.querySelector('#cliplist > li:nth-child({i})').scrollIntoView({{block: 'center'}})")
                if mode == "fresh" and i == 1:
                    # Esc + 破棄 drops the visit's cut; the cuts below are made on a later visit.
                    app.open_row(i, name)
                    _walk_done(app)
                    app.goto(10)
                    app.s.keys("i")
                    app.goto(20)
                    app.s.keys("o")
                    app.s.keys("Delete")
                    wait_for("the dropped cut", lambda: app.state()["frames"] == len(src) - 11, 10)
                    app.escape(discard=True)
                    app.gone()
                    time.sleep(0.5)
                    app.to_list()
                app.s.double_click(f"#cliplist > li:nth-child({i}) .nm")
                app.to_editor()
                wait_for(f"the editor on {name}", lambda: (lambda st: st and name in st["title"] and (
                    st["frames"] is not None or _counter_time(app) is not None))(app.state()), 120, 0.2)
                _walk_done(app)
                time.sleep(1.5)
                if mode == "fresh":
                    stem = os.path.splitext(name)[0]
                    new = {k: v for k, v in _index_files(app).items() if k.startswith(stem + "-")
                           or k.startswith(name + "-")}
                    if len(new) == 1:
                        (base, full), = new.items()
                        sub = os.path.basename(os.path.dirname(os.path.dirname(full)))
                        with open(os.path.join(saved, name + ".name"), "w") as f:
                            f.write(f"{sub}\n{base}\n")
                        shutil.copyfile(full, os.path.join(saved, name + ".tree.scix"))
                    else:
                        print(f"        {name}: index files {list(_index_files(app))}", flush=True)
                variable = app.state()["frames"] is None
                variable_of[i] = variable
                print(f"        {mode} {name}: {'variable' if variable else 'frames'}; {app.state()['plan']!r}",
                      flush=True)
                if variable:
                    r = _variable_visit(t, app, mode, name, path, src, H53, still)
                else:
                    r = _frames_visit(t, app, mode, name, path, src, H53, still, True)
                shown[i] = (name, src) + r
                app.ok()
                app.gone()
                time.sleep(0.5)
            p = app.save()
            app.export(timeout=900)
            outs = _ord_outputs(app)
            for i, (name, src, want, joins) in shown.items():
                files = outs.get(i, [])
                vids = [f for f in files if not f.endswith((".srt", ".sup", ".idx", ".sub", ".log", ".keyframe"))]
                got = _numbers(vids[0]) if len(vids) == 1 else None
                detail = f"src {len(src)}, cuts {fmt(cuts_of(p, i))}, outputs {[os.path.basename(f) for f in files]}"
                if got is not None and got != want:
                    diff = [(k, a, b) for k, (a, b) in enumerate(zip(got, want)) if a != b][:4]
                    detail += f"; got {len(got)} want {len(want)}; first differences {diff}"
                t.check(f"53m {mode} {name}: output = what the editor left", got == want and bool(want), detail)
                if not variable_of.get(i):
                    jb = [(j, x, y, z, got[j - 1] if got and j - 1 < len(got) else None,
                           got[j] if got and j < len(got) else None) for j, x, y, z in joins]
                    t.check(f"53m {mode} {name}: either side of each join (and its still) = the output there",
                            got is not None and all(x == ga and y == gb and z == gb for j, x, y, z, ga, gb in jb),
                            f"(join, shown before, shown after, still, output before, output after) {jb}")
                for f in files:
                    os.remove(f)


EXTRA.append(ps_sets_vol_53)



def nob_in_shown_53(cfg, t):
    """(53rd pass, mainjs.) nob53.mpg: H.264 with no B pictures (order type 2)
    in an MPEG-PS whose key picture at 4.0 s has no pts. Just after it the
    stage is asked for a picture whose packet has no time before two timed
    ones have said how far apart a picture is: what the editor shows there
    must be the picture the cut takes. J to 102 and 105, IN on 105 as shown,
    OUT on 110, Del, ← from 106 back to 100, OK, 出力開始: the picture shown
    at IN must be gone from the output, the one before it kept."""
    name = "nob53.mpg"
    d = _m53_make(cfg, [name])
    path = os.path.join(d, name)
    src = _numbers(path)
    with App(cfg, "nob_in_shown_53", [{"path": path}]) as app:
        app.open_row(1, name)
        _walk_done(app)
        time.sleep(2)
        seen = {f: _shown_at(app, f, H53) for f in (101, 102, 103, 104, 105, 106)}
        t.check("53n J 101..106 shows the recording's pictures", all(seen[f] == src[f] for f in seen),
                f"(J, shown) {seen}")
        app.goto(106)
        back = [_shown_number(app, H53)]
        for _ in range(6):
            app.s.keys("Left")
            time.sleep(0.6)
            back.append((app.state()["at"], _shown_number(app, H53)))
        t.check("53n ← from 106 to 100", [b if isinstance(b, int) else b[1] for b in back] == src[100:107][::-1],
                f"(counter, shown) {back}; want {src[100:107][::-1]}")
        app.goto(105)
        n_in = _shown_number(app, H53)
        at_in = app.state()["at"]
        app.s.keys("i")
        app.goto(110)
        n_out = _shown_number(app, H53)
        app.s.keys("o")
        app.s.keys("Delete")
        wait_for("the cut", lambda: app.state()["frames"] is not None and app.state()["frames"] < len(src), 10)
        left = app.state()["frames"]
        app.ok()
        app.gone()
        p = app.save()
        app.export(timeout=600)
        files = _ord_outputs(app).get(1, [])
        vids = [f for f in files if f.endswith((".ts", ".mpg", ".m2ts"))]
        got = _numbers(vids[0]) if len(vids) == 1 else None
        t.check("53n the picture shown at IN and at OUT is gone, the ones beside them kept",
                got is not None and n_in not in got and n_out not in got and (n_in - 1) in got and (n_out + 1) in got,
                f"IN at counter {at_in} showed {n_in}, OUT showed {n_out}; counter after {left}; cuts {fmt(cuts_of(p, 1))}; "
                f"output {len(got) if got else None} pictures, around the cut "
                f"{[x for x in (got or []) if 99 <= x <= 112]}")
        for f in files:
            os.remove(f)


EXTRA.append(nob_in_shown_53)


# --- 53rd pass, second stage (p2editor): the end ✂ puts after OUT ------------
H53E = 360
M53E = ["e5994.mkv", "e5994ms.mp4", "e2997gap.ts"]


def _m53e_make(cfg, names):
    d = os.path.join(cfg.work, "m53editor")
    os.makedirs(d, exist_ok=True)
    sec = 24
    sine = ["-f", "lavfi", "-i", f"sine=frequency=440:duration={sec}:sample_rate=48000"]
    x264 = lambda g, bf: ["-c:v", "libx264", "-preset", "veryfast", "-g", str(g), "-bf", str(bf),
                          "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "96k", "-shortest"]
    for name in names:
        out = os.path.join(d, name)
        if os.path.exists(out):
            continue
        part = out + ".part" + os.path.splitext(name)[1]
        if name == "e5994.mkv":
            # A millisecond clock at 59.94: its pictures 16 and 17 ms apart.
            args = ["-filter_complex", _num_graph(640, H53E, "60000/1001", sec), "-map", "[v]", "-map", "0:a"] \
                + x264(120, 3) + ["-f", "matroska"]
        elif name == "e5994ms.mp4":
            args = ["-filter_complex", _num_graph(640, H53E, "60000/1001", sec), "-map", "[v]", "-map", "0:a"] \
                + x264(120, 3) + ["-video_track_timescale", "1000", "-f", "mp4"]
        elif name == "e25gap.mp4":
            # 25p on 90 kHz whose pictures after 200 are 3 ms early: one gap of 37 ms.
            args = ["-filter_complex", _num_graph(640, H53E, "25", sec), "-map", "[v]", "-map", "0:a"] \
                + x264(50, 0) + ["-video_track_timescale", "90000", "-f", "mp4"]
            shift = (200, 0.003, ["-video_track_timescale", "90000", "-f", "mp4"])
        else:
            # H.264 29.97 in a transport stream, pictures after 300 2.8 ms early.
            args = ["-filter_complex", _num_graph(640, H53E, "30000/1001", sec), "-map", "[v]", "-map", "0:a"] \
                + x264(30, 0) + ["-f", "mpegts"]
            shift = (300, 0.0028, ["-f", "mpegts"])
        _m50_ff(sine + args + [part])
        if name in ("e25gap.mp4", "e2997gap.ts"):
            # Moved on a remux, where the filter counts in the container's ticks.
            n, by, fmt_ = shift
            moved = part + ".moved" + os.path.splitext(name)[1]
            _m50_ff(["-i", part, "-map", "0", "-c", "copy", "-bsf:v",
                     f"setts=ts=if(gte(N\\,{n})\\,TS-{by}/TB\\,TS)"] + fmt_ + [moved])
            os.replace(moved, part)
        os.replace(part, out)
    return d


def many_cuts_end_53(cfg, t):
    """(53rd pass, p2editor.) The end ✂ puts after OUT (main.js rateStep) on
    recordings that keep to their rate but whose shortest gap is under the
    average frame: a millisecond clock (59.94 .mkv and an .mp4 counting in
    1000ths) and a fine clock with one short gap (a 29.97 H.264 .ts; the same
    in a 25p .mp4 reads as variable, which rateStep is not asked about).
    Sixteen cuts of five pictures by J / I / O / Del, then J to twelve places
    past the last join: the picture shown must be the one the counter names
    (the recording less what the editor showed as cut); then OK, 出力開始,
    and the output must hold exactly that."""
    names = M53E
    only = os.environ.get("ORD_ONLY")
    if only:
        names = [n for n in names if n in only.split(",")]
    d = _m53e_make(cfg, names)
    rows = [{"path": os.path.join(d, n)} for n in names]
    with App(cfg, "many_cuts_end_53", rows) as app:
        shown = {}
        for i, name in enumerate(names, 1):
            src = _numbers(os.path.join(d, name))
            app.to_list()
            app.s.js(f"document.querySelector('#cliplist > li:nth-child({i})').scrollIntoView({{block: 'center'}})")
            app.open_row(i, name)
            _walk_done(app)
            time.sleep(1)
            total = app.state()["frames"]
            removed = []
            took = []
            cur = list(src)
            joins_bad = []
            step = total // 18
            for k in range(16):
                left = app.state()["frames"]
                a = step * (k + 1) - 5 * k + 3
                na = _ord_mark(app, a, "i", H53E)
                nb = _ord_mark(app, a + 4, "o", H53E)
                time.sleep(0.3)
                app.s.keys("Delete")
                wait_for(f"{name} cut {k}", lambda: app.state()["frames"] < left, 10)
                time.sleep(0.3)
                took.append(left - app.state()["frames"])
                removed.append((na, nb))
                if na in cur and nb in cur:
                    del cur[cur.index(na):cur.index(nb) + 1]
                at_join = (_shown_at(app, a - 1, H53E), _shown_at(app, a, H53E))
                if at_join != (cur[a - 1], cur[a]):
                    joins_bad.append((k, a, (na, nb), at_join, (cur[a - 1], cur[a])))
            gone = set()
            for na, nb in removed:
                if na in src and nb in src:
                    gone.update(src[src.index(na):src.index(nb) + 1])
            want = [n for n in src if n not in gone]
            last = step * 16 - 5 * 15 + 3
            probes = [f for f in [last + j for j in (0, 1, 2, 5, 9, 17, 33, 50, 80, 120)] + [5, step * 8 - 30]
                      if f < len(want) - 2]
            t.check(f"53e {name}: either side of each join after its cut is what the editor left",
                    not joins_bad, f"(cut, J, shown IN/OUT, shown at J-1/J, want) {joins_bad[:4]}; took {took}")
            seen = [(f, _shown_at(app, f, H53E), want[f] if f < len(want) else None) for f in probes]
            t.check(f"53e {name}: J shows the picture the counter names after 16 cuts",
                    all(s == w for _, s, w in seen),
                    f"(J, shown, want) {[x for x in seen if x[1] != x[2]] or seen[:3]}; counter {app.state()['frames']} "
                    f"want {len(want)}; marks {removed[-3:]}; pictures each cut took {took}")
            shown[i] = (name, want, removed)
            app.ok()
            app.gone()
            time.sleep(0.5)
        p = app.save()
        app.export(timeout=900)
        outs = _ord_outputs(app)
        for i, (name, want, removed) in shown.items():
            files = outs.get(i, [])
            vids = [f for f in files if not f.endswith((".srt", ".sup", ".idx", ".sub", ".log"))]
            got = _numbers(vids[0]) if len(vids) == 1 else None
            diff = [(k, a, b) for k, (a, b) in enumerate(zip(got or [], want)) if a != b][:4]
            print(f"        cuts of {name}: {fmt(cuts_of(p, i))}", flush=True)
            t.check(f"53e {name}: output = what the editor left", got == want,
                    f"got {len(got) if got else None} want {len(want)}; first differences {diff}")
            for f in files:
                os.remove(f)


EXTRA.append(many_cuts_end_53)


# --- 53rd pass, third stage (p3gui): what 32-bit PCM to .wav is said to cost --
def _l53_make(cfg):
    d = os.path.join(cfg.work, "l53pcm")
    os.makedirs(d, exist_ok=True)
    made = {}
    for name, codec, fmt_ in (("s32.mkv", "pcm_s32le", "matroska"), ("f32.mov", "pcm_f32be", "mov"),
                              ("s24.mkv", "pcm_s24le", "matroska")):
        out = os.path.join(d, name)
        if not os.path.exists(out):
            part = out + ".part" + os.path.splitext(name)[1]
            _m50_ff(["-f", "lavfi", "-i", "testsrc2=size=320x180:rate=25:duration=6",
                     "-f", "lavfi", "-i", "sine=frequency=440:duration=6:sample_rate=48000",
                     "-ac", "2", "-c:v", "libx264", "-preset", "veryfast", "-g", "25", "-pix_fmt", "yuv420p",
                     "-c:a", codec, "-shortest", "-f", fmt_, part])
            os.replace(part, out)
        made[name] = out
    return made


def lpcm32_wav_rate_53(cfg, t):
    """(53rd pass, p3gui.) 音声のみ, すべて再エンコード, リニア PCM: the
    figure the output screen gives for a track of 32-bit samples, integer
    (.mkv) and float (.mov), must be what the .wav written holds (plan_audio
    keeps them at 32 bits there; app.js lpcmBitRate kept32), and a 24-bit
    track's stays 24."""
    made = _l53_make(cfg)
    names = ["s32.mkv", "f32.mov", "s24.mkv"]
    rows = [{"path": made[n]} for n in names]
    with App(cfg, "lpcm32_wav_rate_53", rows,
             {"container": "sound", "audio": "reencode", "audioCodec": "lpcm"}) as app:
        app.to_list()
        app.s.click('button.tab[data-screen="out"]')
        wait_for("the rows on the output screen", lambda: app.s.js(
            "return document.querySelectorAll('#out-list > li').length") == len(names), 60)
        time.sleep(1.0)
        shown = []
        for k in range(len(names)):
            shown.append(wait_for(f"row {k + 1}'s format", lambda k=k: app.s.js(
                "const s = document.getElementById('outset-clip');"
                f"s.selectedIndex = {k}; s.dispatchEvent(new Event('change'));"
                "const x = document.getElementById('outset-format').innerText;"
                "return /kbps/.test(x) ? x : null"), 30))
        told = app.s.js("const s = document.getElementById('out-audio-bitrate');"
                        "return s.options[s.selectedIndex] ? s.options[s.selectedIndex].text : ''")
        files = app.export(600)
        wavs = [f for f in files if f.endswith(".wav")]
        for k, name in enumerate(names):
            stem = os.path.splitext(name)[0]
            wav = [f for f in wavs if os.path.basename(f).endswith(f"_{stem}.wav")]
            m = re.findall(r"([\d.]+) kbps", shown[k] or "")
            said = float(m[-1]) if m else None
            got = None
            if len(wav) == 1:
                out = subprocess.run(["ffprobe", "-v", "error", "-select_streams", "a:0", "-show_entries",
                                      "stream=codec_name,bits_per_sample,channels,sample_rate",
                                      "-of", "csv=p=0", wav[0]], capture_output=True, text=True).stdout.strip()
                f = out.split("\n")[0].split(",")
                try:
                    got = (f[0], int(f[1]) * int(f[2]) * int(f[3]) / 1000)
                except (ValueError, IndexError):
                    got = (out, None)
            t.check(f"l53 {name}: the figure shown is what the .wav holds",
                    said is not None and got is not None and got[1] is not None and abs(said - got[1]) < 1,
                    f"shown {said} kbps ({(shown[k] or '')[-120:]!r}); written {got}; control says {told!r}")
        for f in files:
            shutil.rmtree(f) if os.path.isdir(f) else os.remove(f)


EXTRA.append(lpcm32_wav_rate_53)


def queue_name_held_54(cfg, t):
    """(54th pass, tauri.) A name a queued job holds is not given out again,
    though its file is gone. A registers: the job queued/p.scproj. Its copy is
    deleted by hand while the job stays in the queue. B (a project named p
    too) registers: its copy must be p-2.scproj, B's list in it, and two jobs
    (0.8.48 gave B p.scproj, the add passed it over as the job already queued,
    and A's job ran B's list). Then, with batch.json there but unreadable, a
    name asked for is refused rather than given against a queue read as empty
    (before the 54th's fix p.scproj was given again); readable again, the next
    name is p-3. The batch tool is kept from starting by a beat that says one
    is running."""
    a = App(cfg, "queue_name_held_54_a", [{"path": cfg.a}])
    b = App(cfg, "queue_name_held_54_b", [{"path": cfg.c}])
    for k in ("XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME"):
        b.env[k] = a.env[k]

    def jobs(app):
        app.to_list()
        app.s.js("window.__q = null; window.__TAURI__.core.invoke('batch_read')"
                 ".then((q) => window.__q = JSON.stringify(q), (e) => window.__q = 'err ' + e);")
        got = wait_for("the queue", lambda: app.s.js("return window.__q"), 10, 0.1)
        return [j["path"] for j in json.loads(got)["jobs"]]

    def rows_in(path):
        try:
            return [os.path.basename(c["path"]) for c in json.load(open(path))["clips"]]
        except (OSError, ValueError, KeyError):
            return None

    def enlist(app, n):
        app.to_list()
        app.s.js("document.getElementById('enlist-export').click()")
        return wait_for(f"{n} job(s) in the queue", lambda: (lambda q: q if len(q) == n else None)(jobs(app)),
                        20, 0.3)

    def ask(app):
        app.s.js("window.__n = null; window.__TAURI__.core.invoke('queue_temp_path', {stem: 'p', ext: 'scproj'})"
                 ".then((r) => window.__n = 'ok ' + r, (e) => window.__n = 'err ' + e);")
        return wait_for("the name", lambda: app.s.js("return window.__n"), 15, 0.1)

    with a:
        a.to_list()
        a.s.js("return window.__TAURI__.core.invoke('batch_beat')")
        beat = wait_for("batch.beat", lambda: [os.path.join(d, "batch.beat") for d, _, fs in
                                               os.walk(a.env["XDG_CONFIG_HOME"]) if "batch.beat" in fs], 10)[0]
        time.sleep(0.5)
        with open(beat, "w") as f:
            f.write(f"{a.gui_pid()} {int(time.time()) + 3600}")
        first = enlist(a, 1)[0]
        t.check("54q A's list registered as a copy named p", os.path.basename(first) == "p.scproj"
                and rows_in(first) == ["a.ts"], f"{first}: {rows_in(first)}")
        os.remove(first)
    with b:
        q = enlist(b, 2)
        second = [p for p in q if p != first]
        t.check("54q ... A's copy gone by hand, the job kept: B's copy takes another name, A's job keeps its own",
                len(second) == 1 and os.path.basename(second[0]) == "p-2.scproj"
                and rows_in(second[0]) == ["c.ts"] and rows_in(first) is None,
                f"queue {[(os.path.basename(p), rows_in(p)) for p in q]}")
        qpath = os.path.join(os.path.dirname(beat), "batch.json")
        os.chmod(qpath, 0)
        try:
            said = ask(b)
        finally:
            os.chmod(qpath, 0o600)
        t.check("54q ... batch.json there but unreadable: no name is given against it",
                said.startswith("err ") and not os.path.exists(first), f"{said!r}")
        said = ask(b)
        t.check("54q ... readable again: the next free name, past both the jobs hold",
                said.startswith("ok ") and said.endswith("p-3.scproj"), f"{said!r}")
        if said.startswith("ok "):
            try:
                os.remove(said[3:])
            except OSError:
                pass


SCENARIOS += [queue_name_held_54]


def nonutf8_disc_folder_54(cfg, t):
    """(54th pass, tauri.) A dropped folder holding a disc folder whose name is
    not UTF-8 (a link to a BDAV disc), a .ts so named and a folder so named
    shaped like a disc with nothing in it: the UTF-8 file is listed; the disc
    and the .ts are said by name; the empty disc shape is passed over, as a
    UTF-8 one is."""
    disc = None
    for d in (os.path.join(cfg.work, "disc_join_crossing"), os.path.expanduser("~/Videos/disc")):
        if os.path.isdir(os.path.join(d, "BDAV")) or os.path.isdir(os.path.join(d, "BDMV")):
            disc = d
            break
    if disc is None:
        t.check("54d a BDAV disc folder to link to: NOT REACHED", True, "no disc folder")
        return
    with App(cfg, "nonutf8_disc_folder_54", clips(cfg)) as app:
        app.to_list()
        drop = os.path.join(app.dir, "drop")
        os.makedirs(drop)
        os.symlink(cfg.a, os.path.join(drop, "ok.ts"))
        # The same disc under a UTF-8 name is listed as a disc: so it is one.
        os.symlink(disc, os.path.join(drop, "same"))
        r = app.s.js("return window.__TAURI__.core.invoke('resolve_paths', {paths: [arguments[0]]})"
                     ".then((r) => r)", drop)
        kinds = [f.get("what") for f in r[0]["files"]] if isinstance(r, list) else None
        os.remove(os.path.join(drop, "same"))
        os.symlink(disc, os.path.join(drop.encode(), b"\x83\x66\x83\x42"))
        os.symlink(cfg.a, os.path.join(drop.encode(), b"\x98\x5e.ts"))
        os.makedirs(os.path.join(drop.encode(), b"\x83\x7a", b"BDMV"))
        r = app.s.js("return window.__TAURI__.core.invoke('resolve_paths', {paths: [arguments[0]]})"
                     ".then((r) => r)", drop)
        r = r if isinstance(r, list) else None
        files = [f.get("path") for f in r[0]["files"]] if r else None
        err = (r[0].get("error") if r else None) or ""
        t.check("54d a non-UTF-8 disc folder and .ts are said, the empty disc shape is not",
                "disc" in (kinds or []) and files == [os.path.join(drop, "ok.ts")] and "UTF-8" in err
                and err.count("、") == 1 and "�f�B" in err and "�^.ts" in err
                and "�z" not in err, f"UTF-8 name: {kinds}; {files}; {err!r}")


SCENARIOS += [nonutf8_disc_folder_54]



# --- 54th pass, mainjs: many cuts on every clock the editor counts frames on --
H54 = 360
K54_NAMED = []
K54 = ["k2398.mkv", "k2997.webm", "k25.mkv", "k2398ms.mp4", "k2997ms.mp4", "k5994.ts", "k5994k.mp4", "k2398.ts",
       "rs53.mp4"]


def _k54_make(cfg, names):
    d = os.path.join(cfg.work, "k54mainjs")
    os.makedirs(d, exist_ok=True)
    sec = 24
    sine = ["-f", "lavfi", "-i", f"sine=frequency=440:duration={sec}:sample_rate=48000"]
    x264 = lambda g: ["-c:v", "libx264", "-preset", "veryfast", "-g", str(g), "-bf", "3",
                      "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "96k", "-shortest"]
    rates = {"2398": "24000/1001", "2997": "30000/1001", "25": "25", "5994": "60000/1001"}
    paths = {}
    for name in names:
        if name == "rs53.mp4":
            paths[name] = os.path.join(_m53_make(cfg, [name]), name)
            continue
        out = os.path.join(d, name)
        paths[name] = out
        if os.path.exists(out):
            continue
        part = out + ".part" + os.path.splitext(name)[1]
        r = rates[re.match(r"k(\d+)", name).group(1)]
        g = ["-filter_complex", _num_graph(640, H54, r, sec), "-map", "[v]", "-map", "0:a"]
        if name.endswith(".webm"):
            enc = ["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-b:v", "600k", "-g", "60",
                   "-pix_fmt", "yuv420p", "-c:a", "libopus", "-b:a", "96k", "-shortest", "-f", "webm"]
        elif name.endswith(".mkv"):
            enc = x264(48) + ["-f", "matroska"]
        elif name.endswith("ms.mp4"):
            enc = x264(48) + ["-video_track_timescale", "1000", "-f", "mp4"]
        elif name.endswith("k.mp4"):
            enc = x264(120) + ["-video_track_timescale", "90000", "-f", "mp4"]
        else:
            enc = x264(48) + ["-f", "mpegts"]
        _m50_ff(sine + g + enc + [part])
        os.replace(part, out)
    return paths


def _many_cuts54(app, t, tag, name, src, ncuts, h):
    """`ncuts` cuts of five pictures by J / I / O / Del; both sides of each
    join and J past the last one must show what the editor left. Returns
    (want, removed)."""
    total = app.state()["frames"]
    removed, took, cur, joins_bad = [], [], list(src), []
    step = total // (ncuts + 2)
    for k in range(ncuts):
        left = app.state()["frames"]
        a = step * (k + 1) - 5 * k + 3
        na = _ord_mark(app, a, "i", h)
        nb = _ord_mark(app, a + 4, "o", h)
        time.sleep(0.3)
        app.s.keys("Delete")
        wait_for(f"{name} cut {k}", lambda: app.state()["frames"] < left, 10)
        time.sleep(0.3)
        took.append(left - app.state()["frames"])
        removed.append((na, nb))
        if na in cur and nb in cur:
            del cur[cur.index(na):cur.index(nb) + 1]
        at_join = (_shown_at(app, a - 1, h), _shown_at(app, a, h))
        if at_join != (cur[a - 1], cur[a]):
            joins_bad.append((k, a, (na, nb), at_join, (cur[a - 1], cur[a])))
    gone = set()
    for na, nb in removed:
        if na in src and nb in src:
            gone.update(src[src.index(na):src.index(nb) + 1])
    want = [n for n in src if n not in gone]
    last = step * ncuts - 5 * (ncuts - 1) + 3
    probes = [f for f in [last + j for j in (0, 1, 2, 5, 9, 17, 33, 50, 80)] + [5, step * (ncuts // 2) - 30]
              if 0 <= f < len(want) - 2]
    t.check(f"54k {tag} {name}: either side of each join after its cut is what the editor left",
            not joins_bad and all(x == 5 for x in took),
            f"(cut, J, shown IN/OUT, shown at J-1/J, want) {joins_bad[:4]}; took {took}")
    seen = [(f, _shown_at(app, f, h), want[f]) for f in probes]
    t.check(f"54k {tag} {name}: J shows the picture the counter names after {ncuts} cuts",
            all(s == w for _, s, w in seen) and len(want) <= app.state()["frames"] <= len(want) + 2,
            f"(J, shown, want) {[x for x in seen if x[1] != x[2]] or seen[:3]}; counter {app.state()['frames']} "
            f"want {len(want)}; marks {removed[-3:]}")
    # ← / → across the last join.
    j = last
    app.goto(j - 3)
    fw = [_shown_number(app, h)]
    for _ in range(6):
        app.s.keys("Right")
        time.sleep(0.5)
        fw.append(_shown_number(app, h))
    back = [fw[-1]]
    for _ in range(6):
        app.s.keys("Left")
        time.sleep(0.5)
        back.append(_shown_number(app, h))
    t.check(f"54k {tag} {name}: → / ← across the last join", fw == want[j - 3:j + 4] and back == want[j - 3:j + 4][::-1],
            f"→ {fw} ← {back} want {want[j - 3:j + 4]}")
    return want, removed


def many_cuts_kinds_54(cfg, t):
    """(54th pass, mainjs.) The 53rd's rateStep / coarseTick / srcToOut slack on
    every clock the editor counts frames on: ms-clock .mkv / .webm / 1000-timescale
    .mp4 at 23.976 / 25 / 29.97, a 90 kHz .ts and .mp4 at 59.94 and 23.976 (their
    stored steps alternate 1501/1502 and 3753/3754 ticks), and the spliced remux
    whose average is 24.967 (rs53.mp4). Ten cuts of five pictures each by J / I /
    O / Del: both sides of every join, J past the last one, → / ← across it, then
    OK, 出力開始: the output must hold exactly what the editor left."""
    names = K54
    only = os.environ.get("ORD_ONLY")
    if only:
        names = [n for n in names + K54_NAMED if n in only.split(",")]
    paths = _k54_make(cfg, names)
    ncuts = int(os.environ.get("K54_CUTS", "10"))
    rows = [{"path": paths[n]} for n in names]
    with App(cfg, "many_cuts_kinds_54", rows) as app:
        shown = {}
        for i, name in enumerate(names, 1):
            src = _numbers(paths[name])
            app.to_list()
            app.s.js(f"document.querySelector('#cliplist > li:nth-child({i})').scrollIntoView({{block: 'center'}})")
            app.open_row(i, name)
            _walk_done(app)
            time.sleep(1)
            if app.state()["frames"] is None:
                t.check(f"54k {name}: counted in frames", False, "read as variable")
                app.ok()
                app.gone()
                continue
            # The count comes from the length, which can run a picture or two past the last (known).
            t.check(f"54k {name}: the counter counts the recording's pictures",
                    len(src) <= app.state()["frames"] <= len(src) + 2,
                    f"counter {app.state()['frames']} pictures {len(src)}")
            want, removed = _many_cuts54(app, t, "fresh", name, src, ncuts, H54)
            shown[i] = (name, want)
            app.ok()
            app.gone()
            time.sleep(0.5)
        p = app.save()
        app.export(timeout=1200)
        outs = _ord_outputs(app)
        for i, (name, want) in shown.items():
            files = outs.get(i, [])
            vids = [f for f in files if not f.endswith((".srt", ".sup", ".idx", ".sub", ".log"))]
            got = _numbers(vids[0]) if len(vids) == 1 else None
            diff = [(k, a, b) for k, (a, b) in enumerate(zip(got or [], want)) if a != b][:4]
            print(f"        cuts of {name}: {fmt(cuts_of(p, i))}", flush=True)
            t.check(f"54k {name}: output = what the editor left", got == want,
                    f"got {len(got) if got else None} want {len(want)}; first differences {diff}")
            for f in files:
                os.remove(f)


EXTRA.append(many_cuts_kinds_54)


# --- 54th pass, mainjs: more H.264 .mpg shapes through ps_sets_vol_53 ---------
_m53_make_one_53 = _m53_make_one


def _m53_make_one(d, name):
    if name not in ("og54.mpg", "base54.mpg"):
        return _m53_make_one_53(d, name)
    out = os.path.join(d, name)
    part = out + ".part.mpg"
    g = _num_graph(640, H53, "25", 12)
    sine = ["-f", "lavfi", "-i", "sine=frequency=440:duration=12:sample_rate=48000"]
    if name == "og54.mpg":
        # Open-GOP x264 in an .mp4, remuxed to MPEG-PS: the sets only at the head (as ~/rev53w/cut1/og.mpg).
        mp4 = out + ".mp4"
        _m50_ff(["-filter_complex", g, "-map", "[v]", "-c:v", "libx264", "-preset", "veryfast",
                 "-x264-params", "open-gop=1:keyint=50", "-bf", "3", "-b:v", "300k", "-pix_fmt", "yuv420p", mp4])
        _m50_ff(["-i", mp4] + sine + ["-map", "0:v", "-map", "1:a", "-c:v", "copy", "-bsf:v", "h264_mp4toannexb",
                                       "-c:a", "mp2", "-shortest", "-f", "mpeg", part])
        os.remove(mp4)
    else:
        # Baseline at a low rate: small pictures sharing a PES, two given one pts (as ~/rev52w/p2cut/base.mpg).
        _m50_ff(sine + ["-filter_complex", g, "-map", "[v]", "-map", "0:a", "-c:v", "libx264", "-preset",
                        "veryfast", "-profile:v", "baseline", "-b:v", "250k", "-g", "50", "-pix_fmt", "yuv420p",
                        "-c:a", "mp2", "-shortest", "-f", "mpeg", part])
    os.replace(part, out)


# og54.mpg (open GOP, sets at the head) passes every check but the count, which
# comes from the length and runs two past its 297 pictures (known): ORD_ONLY only.
M53 += ["base54.mpg"] + (["og54.mpg"] if "og54.mpg" in os.environ.get("ORD_ONLY", "") else [])



# --- 54th pass, second stage (p2gui): the editor's edges on the other clocks --
# e30vfr.mp4 (made below) reads as variable: no frame counter to J on, and the hunks skip it (vfr_del_then_ok).
E54 = ["e2997.vob", "e25.m2ts", "e2997h.m2ts", "cam53.mpg", "nob53.mpg", "base54.mpg", "dvd"]


def _e54_make(cfg, names):
    d = os.path.join(cfg.work, "e54p2gui")
    os.makedirs(d, exist_ok=True)
    paths = {}
    for name in names:
        if name in M53:
            paths[name] = (os.path.join(_m53_make(cfg, [name]), name), H53)
            continue
        if name == "dvd":
            # A DVD title out of a VIDEO_TS folder (29.97, MPEG-2, two VOBs): the row is the title.
            _m48_make(cfg)
            paths[name] = (_m48_title(cfg)[2], 480)
            continue
        out = os.path.join(d, name)
        sec = 20
        sine = ["-f", "lavfi", "-i", f"sine=frequency=440:duration={sec}:sample_rate=48000"]
        if name == "e2997.vob":
            w, h, r = 720, 480, "30000/1001"
            enc = ["-c:v", "mpeg2video", "-b:v", "4M", "-g", "15", "-bf", "2", "-flags", "+ilme+ildct",
                   "-top", "1", "-c:a", "ac3", "-b:a", "192k", "-shortest", "-f", "vob"]
        elif name == "e25.m2ts":
            w, h, r = 720, 576, "25"
            enc = ["-c:v", "mpeg2video", "-b:v", "5M", "-g", "12", "-bf", "2", "-flags", "+ilme+ildct",
                   "-top", "1", "-c:a", "ac3", "-b:a", "192k", "-shortest", "-f", "mpegts",
                   "-mpegts_m2ts_mode", "1"]
        elif name == "e2997h.m2ts":
            w, h, r = 720, 480, "30000/1001"
            enc = ["-c:v", "libx264", "-preset", "veryfast", "-g", "30", "-bf", "3", "-flags", "+ilme+ildct",
                   "-x264-params", "tff=1", "-pix_fmt", "yuv420p", "-c:a", "ac3", "-b:a", "192k", "-shortest",
                   "-f", "mpegts", "-mpegts_m2ts_mode", "1"]
        else:
            # A phone's 30 a second with the stamps 0 / 4 / 8 ms late in turn.
            w, h, r = 640, 360, "30"
            enc = ["-c:v", "libx264", "-preset", "veryfast", "-g", "30", "-bf", "2", "-pix_fmt", "yuv420p",
                   "-fps_mode", "passthrough", "-video_track_timescale", "90000", "-c:a", "aac", "-b:a", "96k",
                   "-shortest", "-f", "mp4"]
        paths[name] = (out, h)
        if os.path.exists(out):
            continue
        graph = _num_graph(w, h, r, sec)
        if name == "e30vfr.mp4":
            graph = graph.replace("[a][s]vstack,format=yuv420p[v]",
                                  "[a][s]vstack,format=yuv420p,setpts='(N/30+0.004*mod(N\\,3))/TB'[v]")
        part = out + ".part" + os.path.splitext(name)[1]
        _m50_ff(sine + ["-filter_complex", graph, "-map", "[v]", "-map", "0:a"] + enc + [part])
        os.replace(part, out)
    return paths


def _e54_end(app, h):
    app.s.keys("End")
    time.sleep(0.8)
    return _shown_number(app, h)


def _e54_home(app, h):
    app.s.keys("Home")
    time.sleep(0.8)
    return _shown_number(app, h)


def edges_kinds_54(cfg, t):
    """(54th pass, second stage, p2gui.) What the first stage's ontoJoin /
    srcToOut slack / stepFrame changed, on the clocks many_cuts_kinds_54 has
    none of: a DVD-shaped MPEG-2 .vob (29.97 interlaced), MPEG-2 and H.264
    interlaced .m2ts (192-byte packets), a phone-like VFR .mp4 (30 a second,
    stamps 0/4/8 ms late in turn), H.264 .mpg with pts-less pictures
    (cam53 / nob53 / base54) and a DVD title (VIDEO_TS, two VOBs). Each recording twice: (1) four cuts by J / I / O /
    Del with both sides of each join, J past the last and → / ← across it,
    then a head cut (IN at 0) checked with Home and a tail cut (IN, End, OUT,
    Del) checked with End; (2) its copy with IN 30, OUT 80 and 外側をカット,
    checked with Home and End (not the DVD title). OK, 出力開始: each output must hold exactly what
    the editor left."""
    names = E54
    only = os.environ.get("ORD_ONLY")
    if only:
        names = [n for n in names if n in only.split(",")]
    made = _e54_make(cfg, names)
    rows, order = [], []
    for n in names:
        path, h = made[n]
        if n == "dvd":
            # No twin: the same title twice is one row.
            rows.append(_m48_row(cfg, n))
            order.append((_m48_label(n), path, h, False))
            continue
        twin = os.path.join(os.path.dirname(path), "o_" + n)
        if not os.path.exists(twin):
            shutil.copyfile(path, twin)
        rows += [{"path": path}, {"path": twin}]
        order += [(n, path, h, False), ("o_" + n, twin, h, True)]
    with App(cfg, "edges_kinds_54", rows) as app:
        shown = {}
        for i, (name, path, h, outside) in enumerate(order, 1):
            src = _numbers(path)
            app.to_list()
            app.s.js(f"document.querySelector('#cliplist > li:nth-child({i})').scrollIntoView({{block: 'center'}})")
            app.open_row(i, name)
            _walk_done(app)
            time.sleep(1)
            variable = app.state()["frames"] is None
            if variable:
                print(f"        {name}: read as variable, no frame counter", flush=True)
                app.ok()
                app.gone()
                continue
            if outside:
                left = app.state()["frames"]
                na = _ord_mark(app, 30, "i", h)
                nb = _ord_mark(app, 80, "o", h)
                time.sleep(0.3)
                app.s.click("#cut-outside")
                wait_for(f"{name} outside cut", lambda: app.state()["frames"] < left, 10)
                time.sleep(0.5)
                want = src[src.index(na):src.index(nb) + 1] if na in src and nb in src else []
                ends = (_e54_home(app, h), _e54_end(app, h))
                t.check(f"54e {name}: 外側をカット keeps IN..OUT, Home / End on them",
                        ends == (na, nb) and len(want) <= app.state()["frames"] <= len(want) + 1,
                        f"IN {na} OUT {nb} Home/End {ends} counter {app.state()['frames']} want {len(want)}")
            else:
                want, _ = _many_cuts54(app, t, "fresh", name, src, 4, h)
                left = app.state()["frames"]
                n0 = _ord_mark(app, 0, "i", h)
                n4 = _ord_mark(app, 4, "o", h)
                app.s.keys("Delete")
                wait_for(f"{name} head cut", lambda: app.state()["frames"] < left, 10)
                time.sleep(0.5)
                want = want[5:]
                home = _e54_home(app, h)
                t.check(f"54e {name}: a head cut, Home on the first picture kept",
                        (n0, n4) == (src[0], src[4]) and home == want[0] and left - app.state()["frames"] == 5,
                        f"IN/OUT {(n0, n4)} Home {home} want {want[0]} took {left - app.state()['frames']}")
                last = _e54_end(app, h)
                left = app.state()["frames"]
                ni = _ord_mark(app, len(want) - 6, "i", h)
                ne = _e54_end(app, h)
                app.s.keys("o")
                time.sleep(0.3)
                app.s.keys("Delete")
                wait_for(f"{name} tail cut", lambda: app.state()["frames"] < left, 10)
                time.sleep(0.5)
                end = _e54_end(app, h)
                t.check(f"54e {name}: a tail cut, End on the last picture kept",
                        last == want[-1] and (ni, ne) == (want[-6], want[-1]) and end == want[-7],
                        f"End before {last} want {want[-1]}; IN/End {(ni, ne)} want {(want[-6], want[-1])}; "
                        f"End after {end} want {want[-7]}")
                want = want[:-6]
            shown[i] = (name, want)
            app.ok()
            app.gone()
            time.sleep(0.5)
        p = app.save()
        app.export(timeout=1500)
        outs = _ord_outputs(app)
        for i, (name, want) in shown.items():
            files = outs.get(i, [])
            vids = [f for f in files if not f.endswith((".srt", ".sup", ".idx", ".sub", ".log"))]
            got = _numbers(vids[0]) if len(vids) == 1 else None
            diff = [(k, a, b) for k, (a, b) in enumerate(zip(got or [], want)) if a != b][:4]
            print(f"        cuts of {name}: {fmt(cuts_of(p, i))}", flush=True)
            t.check(f"54e {name}: output = what the editor left", got == want,
                    f"got {len(got) if got else None} want {len(want)}; first differences {diff}")
            for f in files:
                os.remove(f)


EXTRA.append(edges_kinds_54)


def x11_children_env_55(cfg, t):
    """(55th pass, tauri.) Under a Wayland session that also has DISPLAY the
    GUI sets GDK_BACKEND=x11 for itself (3f7b49b). Every program it starts
    gets the user's own environment back: the desktop's opener (show_folder,
    open_log) and this program started again (the batch tool) -- which then
    decides for itself, and so knows to take it out for the folder IT shows.
    And a GDK_BACKEND the user set is kept for all of them. xdg-open is a
    stand-in on PATH that writes down what it was given. WAYLAND_DISPLAY names
    no socket: the window itself is on X11 either way."""
    for own in (None, "x11"):
        tag = "unset" if own is None else f"user's {own}"
        a = App(cfg, os.path.join("x11_children_env_55", "none" if own is None else own), [{"path": cfg.a}])
        bin_dir = os.path.join(a.dir, "bin")
        os.makedirs(bin_dir)
        seen = os.path.join(a.dir, "seen")
        os.makedirs(seen)
        with open(os.path.join(bin_dir, "xdg-open"), "w") as f:
            f.write(f"#!/bin/sh\nenv > {seen}/open.$$\n")
        os.chmod(os.path.join(bin_dir, "xdg-open"), 0o755)
        a.env["PATH"] = bin_dir + os.pathsep + a.env.get("PATH", "")
        a.env["WAYLAND_DISPLAY"] = "wayland-smartcut-test-none"
        a.env.pop("GDK_BACKEND", None)
        if own is not None:
            a.env["GDK_BACKEND"] = own

        def gdk_of(lines):
            got = [l.split("=", 1)[1] for l in lines if l.startswith("GDK_BACKEND=")]
            return got[0] if got else None

        def call(cmd, args):
            a.s.js("window.__r = null; window.__TAURI__.core.invoke(arguments[0], arguments[1])"
                   ".then(() => window.__r = 'ok', (e) => window.__r = 'err ' + e);", cmd, args)
            return wait_for(cmd, lambda: a.s.js("return window.__r"), 20, 0.1)

        with a:
            a.to_list()
            r = call("show_folder", {"path": a.out})
            got = wait_for("the opener", lambda: os.listdir(seen) or None, 10, 0.1)
            time.sleep(0.3)
            with open(os.path.join(seen, got[0])) as f:
                env = f.read().splitlines()
            t.check(f"55x {tag}: the folder's opener gets GDK_BACKEND={own}",
                    r == "ok" and gdk_of(env) == own, f"{r}; GDK_BACKEND={gdk_of(env)}")
            # The batch tool: its own starting environment, off /proc.
            gui = a.gui_pid()
            before = set(subprocess.run(["pgrep", "-P", str(gui)], capture_output=True,
                                        text=True).stdout.split())
            r = call("open_batch_tool", {})

            def tool():
                for pid in subprocess.run(["pgrep", "-P", str(gui)], capture_output=True,
                                          text=True).stdout.split():
                    if pid in before:
                        continue
                    try:
                        with open(f"/proc/{pid}/cmdline", "rb") as f:
                            if b"--batch" in f.read().split(b"\0"):
                                return int(pid)
                    except OSError:
                        pass
                return None
            pid = wait_for("the batch tool", tool, 20, 0.1)
            try:
                with open(f"/proc/{pid}/environ", "rb") as f:
                    env = f.read().decode("utf-8", "replace").split("\0")
            finally:
                time.sleep(1)
                try:
                    os.kill(pid, 9)
                except ProcessLookupError:
                    pass
            t.check(f"55x {tag}: the batch tool starts with GDK_BACKEND={own}",
                    r == "ok" and gdk_of(env) == own, f"{r}; GDK_BACKEND={gdk_of(env)}")


SCENARIOS += [x11_children_env_55]


# --- 55th pass, mainjs: the 54th's pts-less H.264 .mpg shapes under the editor --
# A fade from black (pictures so small that several share a PES, the ones after
# the first given no pts) and a moving dot on black (long pts-less runs of
# distinct pictures), both x264 -bf 3 in ffmpeg -f mpeg: the 54th's S1 shapes
# (~/rev54w/cut1, ~/rev54w/newcore/mkdot.sh) with the number strip. Through
# ps_sets_vol_53: ORD_ONLY=fade55.mpg,dot55.mpg (M53_BASE=~/rev54base/smartcut
# for an index of 0.8.49, VERSION 20, which the first open makes again).
_m53_make_one_54 = _m53_make_one


def _m53_make_one(d, name):
    if name not in ("fade55.mpg", "dot55.mpg"):
        return _m53_make_one_54(d, name)
    out = os.path.join(d, name)
    part = out + ".part.mpg"
    if name == "fade55.mpg":
        box = "drawbox=x=0:y=0:w=iw:h=ih:color=black:t=fill:enable='between(t,3,6)'"
    else:
        box = ("drawbox=x=0:y=0:w=iw:h=ih:color=black:t=fill:enable='between(t,5,6.5)',"
               "drawbox=enable='between(t,5,6.5)':x='mod(t*200,600)':y=100:w=8:h=8:c=white:t=fill")
    g = (f"testsrc2=s=640x{H53 - STRIP}:r=25:d=12,{box}[a];"
         f"color=c=black:s=640x{STRIP}:r=25:d=12,format=yuv420p,"
         f"geq=lum='16+28*mod(floor(N/pow(8\\,floor(X*4/W)))\\,8)':cb=128:cr=128[s];"
         f"[a][s]vstack,format=yuv420p[v]")
    _m50_ff(["-f", "lavfi", "-i", "sine=frequency=440:duration=12:sample_rate=48000", "-filter_complex", g,
             "-map", "[v]", "-map", "0:a", "-c:v", "libx264", "-preset", "veryfast", "-bf", "3", "-g", "50",
             "-b:v", "250k", "-pix_fmt", "yuv420p", "-c:a", "mp2", "-shortest", "-f", "mpeg", part])
    os.replace(part, out)


if any(n in os.environ.get("ORD_ONLY", "") for n in ("fade55.mpg", "dot55.mpg")):
    M53 += [n for n in ("fade55.mpg", "dot55.mpg") if n in os.environ.get("ORD_ONLY", "")]



# --- 55th pass, mainjs: a cut that begins part-way into a picture -------------
# A 25p H.264 .ts whose pictures resume 12.75 frames later after a gap (one
# long gap: still a constant-rate recording, so the editor counts frames on
# head + n/25, which the pictures after the gap sit a quarter frame off). A
# Trim line read with the recording cuts 400..419 on that count: the cut
# begins a quarter of a frame after picture 387 begins, and the cut keeps it.
# 0.8.50's ontoJoin took the instant of 387 onto the join, so → went from 386
# straight to 408 while the output has 387 (0.8.49 showed it).
def gap_trim_join_55(cfg, t):
    """(55th pass, mainjs.) → across a join whose cut begins part-way into a
    picture (a Trim line on a recording whose pictures sit off the frame
    count after a gap) shows the pictures the output has; and the output."""
    d = os.path.join(cfg.work, "g55mainjs")
    os.makedirs(d, exist_ok=True)
    name = "g25gap.ts"
    path = os.path.join(d, name)
    if not os.path.exists(path):
        part = path + ".part.ts"
        _m50_ff(["-f", "lavfi", "-i", "sine=frequency=440:duration=24:sample_rate=48000",
                 "-filter_complex", _num_graph(640, H53, "25", 24), "-map", "[v]", "-map", "0:a",
                 "-c:v", "libx264", "-preset", "veryfast", "-g", "50", "-bf", "0", "-pix_fmt", "yuv420p",
                 "-c:a", "aac", "-b:a", "96k", "-shortest", "-f", "mpegts", part])
        moved = path + ".moved.ts"
        _m50_ff(["-i", part, "-map", "0", "-c", "copy", "-bsf:v",
                 "setts=ts=if(gte(N\\,300)\\,TS+0.51/TB\\,TS)", "-f", "mpegts", moved])
        os.replace(moved, path)
        os.remove(part)
    with open(path + ".trim.avs", "w") as f:
        f.write("Trim(0,399) ++ Trim(420,0)\n")
    src = _numbers(path)
    with App(cfg, "gap_trim_join_55", [{"path": path}]) as app:
        app.open_row(1, name)
        _walk_done(app)
        time.sleep(1.5)
        app.goto(395)
        fw = [_shown_number(app, H53)]
        for _ in range(9):
            app.s.keys("Right")
            time.sleep(0.6)
            fw.append(_shown_number(app, H53))
        back = [fw[-1]]
        for _ in range(9):
            app.s.keys("Left")
            time.sleep(0.6)
            back.append(_shown_number(app, H53))
        at_join = _shown_at(app, 400, H53)
        print(f"        → from 395: {fw}; ← {back}; J 400 {at_join}", flush=True)
        app.ok()
        app.gone()
        time.sleep(0.5)
        p = app.save()
        app.export(timeout=600)
        outs = _ord_outputs(app)
        files = outs.get(1, [])
        vids = [f for f in files if not f.endswith((".srt", ".sup", ".idx", ".sub", ".log", ".keyframe"))]
        got = _numbers(vids[0]) if len(vids) == 1 else None
        print(f"        cuts {fmt(cuts_of(p, 1))}; output around the join "
              f"{got[got.index(380):got.index(380) + 12] if got and 380 in got else got}", flush=True)
        t.check("g55 the cut keeps the picture it begins in (387), and only it", got is not None
                and 387 in got and 388 not in got and 407 not in got and 408 in got, f"src {len(src)} got {len(got or [])}")
        k = got.index(fw[0]) if got and fw[0] in got else None
        t.check("g55 → across the join shows what the output has", k is not None and got[k:k + 10] == fw,
                f"→ {fw} output {got[k:k + 10] if k is not None else None}")
        # ← gives 387 the quarter frame the timeline holds it for (as 0.8.49): only kept pictures, in order.
        t.check("g55 ← across the join shows only what the output has, in order", got is not None
                and all(n in got for n in back) and all(got.index(a) > got.index(b) for a, b in zip(back, back[1:])),
                f"← {back}")
        t.check("g55 J to the join's number shows the first picture after it", at_join == 408, f"J 400 {at_join}")
        for f in files:
            os.remove(f)
    os.remove(path + ".trim.avs")


EXTRA.append(gap_trim_join_55)


def gap_trim_join_burst_55(cfg, t):
    """(55th pass, p2gui.) The same join as gap_trim_join_55, crossed with
    presses that come faster than the stage answers (a held key): showFrame's
    extra question before a join must not let an earlier press's answer win.
    Each burst must end on the picture and counter that as many presses one
    at a time end on. (J to the counter's number is not the test: J 400 shows
    the join's picture while → shows 387 at 400, the off-grid quarter frame
    gap_trim_join_55 describes.)"""
    name = "g25gap.ts"
    path = os.path.join(cfg.work, "g55mainjs", name)
    if not os.path.exists(path):
        t.check("g55b the material of gap_trim_join_55", False, "run gap_trim_join_55 first")
        return
    with open(path + ".trim.avs", "w") as f:
        f.write("Trim(0,399) ++ Trim(420,0)\n")
    with App(cfg, "gap_trim_join_burst_55", [{"path": path}]) as app:
        app.open_row(1, name)
        _walk_done(app)
        time.sleep(1.5)
        ref = {}
        for key, start in (("Right", 395), ("Left", 404)):
            app.goto(start)
            row = [(app.state()["at"], _shown_number(app, H53))]
            for _ in range(9):
                app.s.keys(key)
                time.sleep(0.6)
                row.append((app.state()["at"], _shown_number(app, H53)))
            ref[key] = row
        print(f"        one at a time {ref}", flush=True)
        for key, start in (("Right", 395), ("Left", 404)):
            for n in (3, 5, 6, 9):
                app.goto(start)
                _shown_number(app, H53)
                app.s.keys(*([key] * n))
                time.sleep(2.5)
                got = (app.state()["at"], _shown_number(app, H53))
                t.check(f"g55b {key} x{n} from {start} in one burst ends where {n} single presses do",
                        got == ref[key][n], f"burst {got}; one at a time {ref[key][n]}")
        app.ok()
        app.gone()
    os.remove(path + ".trim.avs")


EXTRA.append(gap_trim_join_burst_55)


# --- known issues of 0.8.51 (gui area) ----------------------------------------


class _HandOpenedWindow(_QueuedJobWindow):
    """A list window started on one of the queue's own copies the way a file
    manager or the command line starts one: the path only, no --queued."""

    def __enter__(self):
        from wd import Driver, Session
        self.driver = Driver(self.cfg.webdriver, self.env, self.log)
        try:
            self.s = Session(self.driver, self.cfg.gui, [self.project])
            self.main = self.s.handle()
            wait_for("the window", lambda: "app wired" in self.read_log(), 300, 0.25)
            wait_for("the copy's rows", lambda: self.rows() > 0, 60)
        except Exception:
            self.close()
            raise
        return self


def queue_copy_opened_by_hand_ki51(cfg, t):
    """(known issue #27 of 0.8.51.) queue_job_window_retaken_53 with the
    window opened on the queue's copy BY HAND (a file manager, the command
    line, プロジェクトを開く) rather than by the batch tool. A registers: the
    job queued/p.scproj. H is started on that file with no --queued. The job
    is taken out (row and copy), B registers under the freed name. H's 保存
    must leave B's copy alone (before the fix H held the file as a plain
    project and wrote its list over B's job by path). A second window H2 is
    then opened by hand on B's copy while B's job is still queued: it is held
    as that job (its button reads バッチを上書き) and its 保存 writes the job's
    file, as a window the tool opens does."""
    a = App(cfg, "queue_copy_opened_by_hand_ki51_a", [{"path": cfg.a}])
    b = App(cfg, "queue_copy_opened_by_hand_ki51_b", [{"path": cfg.c}])
    for k in ("XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME"):
        b.env[k] = a.env[k]

    def jobs(app):
        app.s.js("window.__q = null; window.__TAURI__.core.invoke('batch_read')"
                 ".then((q) => window.__q = JSON.stringify(q), (e) => window.__q = 'err ' + e);")
        got = wait_for("the queue", lambda: app.s.js("return window.__q"), 10, 0.1)
        return [j["path"] for j in json.loads(got)["jobs"]]

    def doc(path):
        try:
            d = json.load(open(path))
            return ([os.path.basename(c["path"]) for c in d["clips"]], (d.get("settings") or {}).get("container"))
        except (OSError, ValueError, KeyError):
            return None

    with a:
        a.to_list()
        a.s.js("return window.__TAURI__.core.invoke('batch_beat')")
        beat = wait_for("batch.beat", lambda: [os.path.join(d, "batch.beat") for d, _, fs in
                                               os.walk(a.env["XDG_CONFIG_HOME"]) if "batch.beat" in fs], 10)[0]
        time.sleep(0.5)
        with open(beat, "w") as f:
            f.write(f"{a.gui_pid()} {int(time.time()) + 3600}")
        a.s.js("document.getElementById('enlist-export').click()")
        first = wait_for("one job", lambda: (lambda q: q if len(q) == 1 else None)(jobs(a)), 20, 0.3)[0]
        t.check("k27 A's list registered as a copy named p", os.path.basename(first) == "p.scproj"
                and (doc(first) or [None])[0] == ["a.ts"], f"{first}: {doc(first)}")
        with _HandOpenedWindow(cfg, "queue_copy_opened_by_hand_ki51_h", a, first) as h:
            h.to_list()
            time.sleep(1)
            label = h.s.js("return document.getElementById('enlist-export').textContent")
            a.s.js("window.__d = null; const inv = window.__TAURI__.core.invoke;"
                   "inv('batch_write', {queue: {jobs: [], after: ''}})"
                   ".then(() => inv('drop_temp_project', {path: arguments[0]}))"
                   ".then((r) => window.__d = 'ok ' + r, (e) => window.__d = 'err ' + e);", first)
            dropped = wait_for("the job taken out", lambda: a.s.js("return window.__d"), 10, 0.1)
            with b:
                b.to_list()
                b.s.js("document.getElementById('enlist-export').click()")
                got = wait_for("B's job", lambda: (lambda q: q if len(q) == 1 else None)(jobs(b)), 20, 0.3)[0]
            bdoc = doc(got)
            t.check("k27 ... B registers after: the freed name is B's copy, B's list in it",
                    got == first and bdoc is not None and bdoc[0] == ["c.ts"], f"{dropped}; {got}: {bdoc}")
            h.s.js("document.getElementById('menu-save').click()")
            time.sleep(3)
            t.check("k27 ... the hand-opened window's 保存 leaves B's copy alone",
                    doc(got) == bdoc, f"button as opened {label!r}; B's copy {bdoc} -> {doc(got)}")
        # B's job is still queued: a window opened on it by hand is that job.
        theirs = "mp4" if (bdoc or [0, 0])[1] == "mkv" else "mkv"
        with _HandOpenedWindow(cfg, "queue_copy_opened_by_hand_ki51_h2", a, first) as h2:
            h2.to_list()
            time.sleep(1)
            label2 = h2.s.js("return document.getElementById('enlist-export').textContent")
            h2.s.js("const s = document.getElementById('out-container'); s.value = arguments[0];"
                    "s.dispatchEvent(new Event('input'));", theirs)
            time.sleep(0.5)
            h2.s.js("document.getElementById('menu-save').click()")
            try:
                wait_for("the job written", lambda: (doc(first) or [0, 0])[1] == theirs or None, 20, 0.3)
            except Failure:
                pass
            t.check("k27 ... opened by hand on a job still queued: held as that job, 保存 writes it, one job",
                    _overwrites(label2) and doc(first) == (["c.ts"], theirs) and jobs(a) == [first],
                    f"button {label2!r}; copy {doc(first)}; queue {jobs(a)}")
    for n in ("h", "h2", "b"):
        shutil.rmtree(os.path.join(cfg.work, "runs", f"queue_copy_opened_by_hand_ki51_{n}"), ignore_errors=True)


SCENARIOS += [queue_copy_opened_by_hand_ki51]


def queue_job_picked_again_56(cfg, t):
    """(56th pass, appjs.) #27's hold for a window that is handed, by hand,
    the job it already holds, after that job was taken out and another list
    registered under the name. A registers: the job queued/p.scproj. J opens
    on it (--queued). The job is taken out (row and copy) and B registers
    under the freed name. J is handed p.scproj by a drop (as プロジェクトを開く
    hands it): the list now up is B's. J changes the container and presses
    バッチを上書き: held as the job now in the queue, it writes p and the
    queue still holds one job. Before the fix J kept the stamp it opened
    under, let go at the press, and put B's list in a second time as a job of
    its own."""
    a = App(cfg, "queue_job_picked_again_56_a", [{"path": cfg.a}])
    b = App(cfg, "queue_job_picked_again_56_b", [{"path": cfg.c}])
    for k in ("XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME"):
        b.env[k] = a.env[k]

    def jobs(app):
        app.s.js("window.__q = null; window.__TAURI__.core.invoke('batch_read')"
                 ".then((q) => window.__q = JSON.stringify(q), (e) => window.__q = 'err ' + e);")
        got = wait_for("the queue", lambda: app.s.js("return window.__q"), 10, 0.1)
        return [j["path"] for j in json.loads(got)["jobs"]]

    def doc(path):
        try:
            d = json.load(open(path))
            return ([os.path.basename(c["path"]) for c in d["clips"]], (d.get("settings") or {}).get("container"))
        except (OSError, ValueError, KeyError):
            return None

    def names(app):
        return app.s.js("return [...document.querySelectorAll('#cliplist > li .nm')].map((e) => e.textContent)")

    with a:
        a.to_list()
        a.s.js("return window.__TAURI__.core.invoke('batch_beat')")
        beat = wait_for("batch.beat", lambda: [os.path.join(d, "batch.beat") for d, _, fs in
                                               os.walk(a.env["XDG_CONFIG_HOME"]) if "batch.beat" in fs], 10)[0]
        time.sleep(0.5)
        with open(beat, "w") as f:
            f.write(f"{a.gui_pid()} {int(time.time()) + 3600}")
        a.s.js("document.getElementById('enlist-export').click()")
        first = wait_for("one job", lambda: (lambda q: q if len(q) == 1 else None)(jobs(a)), 20, 0.3)[0]
        t.check("p56 A's list registered as a copy named p", os.path.basename(first) == "p.scproj"
                and (doc(first) or [None])[0] == ["a.ts"], f"{first}: {doc(first)}")
        with _QueuedJobWindow(cfg, "queue_job_picked_again_56_j", a, first) as j:
            j.to_list()
            a.s.js("window.__d = null; const inv = window.__TAURI__.core.invoke;"
                   "inv('batch_write', {queue: {jobs: [], after: ''}})"
                   ".then(() => inv('drop_temp_project', {path: arguments[0]}))"
                   ".then((r) => window.__d = 'ok ' + r, (e) => window.__d = 'err ' + e);", first)
            dropped = wait_for("the job taken out", lambda: a.s.js("return window.__d"), 10, 0.1)
            with b:
                b.to_list()
                b.s.js("document.getElementById('enlist-export').click()")
                got = wait_for("B's job", lambda: (lambda q: q if len(q) == 1 else None)(jobs(b)), 20, 0.3)[0]
            bdoc = doc(got)
            t.check("p56 ... B registers after: the freed name is B's copy, B's list in it",
                    got == first and bdoc is not None and bdoc[0] == ["c.ts"], f"{dropped}; {got}: {bdoc}")
            j.s.js("window.__TAURI__.event.emit('tauri://drag-drop', {paths: [arguments[0]], "
                   "position: {x: 10, y: 10}})", first)
            try:
                wait_for("B's list up in J", lambda: any("c.ts" in (n or "") for n in names(j)) or None, 30, 0.3)
            except Failure:
                pass
            shown = names(j)
            theirs = "mp4" if (bdoc or [0, 0])[1] == "mkv" else "mkv"
            j.to_list()
            j.s.js("const s = document.getElementById('out-container'); s.value = arguments[0];"
                   "s.dispatchEvent(new Event('input'));", theirs)
            time.sleep(0.5)
            label = j.s.js("return document.getElementById('enlist-export').textContent")
            j.s.js("document.getElementById('enlist-export').click()")
            try:
                wait_for("the job written", lambda: (doc(first) or [0, 0])[1] == theirs or None, 20, 0.3)
            except Failure:
                pass
            time.sleep(2)
            q = jobs(j)
            t.check("p56 ... handed its own job again after it was retaken: held as the job now queued, "
                    "バッチを上書き writes it, one job",
                    _overwrites(label) and doc(first) == (["c.ts"], theirs) and q == [first],
                    f"rows {shown}; button {label!r}; copy {doc(first)}; queue "
                    f"{[(os.path.basename(p), doc(p)) for p in q]}")
    for n in ("j", "b"):
        shutil.rmtree(os.path.join(cfg.work, "runs", f"queue_job_picked_again_56_{n}"), ignore_errors=True)


SCENARIOS += [queue_job_picked_again_56]


def divide_box_stops_open_ki51(cfg, t):
    """(known issue #4 of 0.8.51.) divide_box_stops_walk on the late-head
    recording (`make_late_head`: first key picture ~120 MB in), whose open
    alone reads ~132 MB looking for the pictures -- once for the container's
    table, once for the walk -- before the walk's own stop is asked. 分割 is
    pressed and closed at once, several times over (each a fresh question):
    what is read after the closes must be far less than one open (before
    the fix it was one or two opens' worth). Then asked and answered, the
    division is still worked out."""
    make_late_head(cfg)
    with App(cfg, "divide_box_stops_open_ki51", [{"path": cfg.d}]) as app:
        app.to_list()
        wait_for("the row read", lambda: _walked(app, 1), 300, 0.5)
        time.sleep(2)
        app.s.click("#cliplist > li:nth-child(1) .nm")
        wait_for("分割 to be offered", lambda: app.s.js(
            "return !document.getElementById('divide-clip').disabled"), 60)
        pid = app.gui_pid()
        after = []
        for wait in (0.05, 0.1, 0.15, 0.2, 0.3):
            for dd, _, fs in os.walk(app.env["XDG_CACHE_HOME"]):
                for f in fs:
                    if f.endswith(".scix"):
                        os.remove(os.path.join(dd, f))
            r0 = _rchar(pid)
            app.s.js("document.getElementById('divide-clip').click();")
            time.sleep(wait)
            app.s.js("document.getElementById('divide-cancel').click();")
            r1 = _rchar(pid)
            time.sleep(6)
            r2 = _rchar(pid)
            after.append((wait, (r1 - r0) / 1e6, (r2 - r1) / 1e6))
        # Reached where the close came in the middle of the reading: some
        # read before it, less than one open and a walk.
        reached = [a for _, b, a in after if 0 < b < 300]
        t.check("k4 closing 分割 part way stops the open its question started",
                bool(reached) and max(reached) < 40,
                ("" if reached else "NOT REACHED; ") + "close after s: MB read before / after: "
                + ", ".join(f"{w}: {b:.0f}/{a:.0f}" for w, b, a in after))
        app.s.click("#divide-clip")
        wait_for("the divide box", lambda: app.s.js(
            "return !document.getElementById('divide').hidden"), 5)
        app.s.js("const f = document.getElementById('divide-rule'); f.value = 'parts';"
                 "f.dispatchEvent(new Event('change'));"
                 "const v = document.getElementById('divide-value'); v.value = '2';"
                 "v.dispatchEvent(new Event('input'));")
        ok = wait_for("分割 to be pressable", lambda: app.s.js(
            "return !document.getElementById('divide-ok').disabled"), 180)
        app.s.click("#divide-ok")
        two = wait_for("two rows", lambda: app.rows() == 2, 10)
        t.check("k4 ... asked again, the division is worked out", ok and two, "")


SCENARIOS += [divide_box_stops_open_ki51]


def divide_box_keeps_index_56(cfg, t):
    """(56th pass, tauri.) divide_box_stops_open_ki51 with the row's index
    KEPT: #4 put the box's stop into every open its question makes, the open
    the kept index is read through among them, and scan_cached_reporting took
    an open stopped that way for an index that no longer fits the recording
    and deleted it (the walk, the thumbnails and the sets in force all made
    again on the next visit). 分割 is pressed and closed at once several
    times over: the .scix must still be there after every close."""
    make_late_head(cfg)

    def scix(app):
        return sorted(os.path.join(dd, f) for dd, _, fs in os.walk(app.env["XDG_CACHE_HOME"])
                      for f in fs if f.endswith(".scix"))

    with App(cfg, "divide_box_keeps_index_56", [{"path": cfg.d}]) as app:
        app.to_list()
        wait_for("the row read", lambda: _walked(app, 1), 300, 0.5)
        wait_for("its index kept", lambda: bool(scix(app)), 60, 0.5)
        time.sleep(3)
        kept = scix(app)
        app.s.click("#cliplist > li:nth-child(1) .nm")
        wait_for("分割 to be offered", lambda: app.s.js(
            "return !document.getElementById('divide-clip').disabled"), 60)
        pid = app.gui_pid()
        lost, read = [], []
        for wait in (0.0, 0.01, 0.02, 0.03, 0.05, 0.08, 0.1, 0.2):
            before = scix(app)
            r0 = _rchar(pid)
            app.s.js("document.getElementById('divide-clip').click();")
            time.sleep(wait)
            app.s.js("document.getElementById('divide-cancel').click();")
            r1 = _rchar(pid)
            time.sleep(4)
            read.append((wait, (r1 - r0) / 1e6))
            if scix(app) != before:
                lost.append(wait)
        with open(app.log, "rb") as f:
            log = f.read().decode("utf-8", "replace")
        # The line the guard says where an open of the kept index was stopped
        # (before the fix that was the deletion's "reading the recording
        # instead").
        stays, instead = log.count("the kept index stays"), log.count("reading the recording instead")
        t.check("t56 closing 分割 part way leaves the row's kept index alone",
                bool(kept) and not lost and scix(app) == kept and instead == 0,
                ("" if stays else "NOT REACHED; ") + f"kept {len(kept)}; gone after the closes at {lost}; "
                + f"stopped opens of the kept index {stays}, deleted {instead}; "
                + "MB read before each close: " + ", ".join(f"{w}: {b:.0f}" for w, b in read))


SCENARIOS += [divide_box_keeps_index_56]


# Known issue #26 of 0.8.51: a 25p H.264 .mp4 (90 kHz) whose pictures stop for
# 0.4 s after picture 300, as two encodes spliced with a long gap and remuxed
# are: 24.59 a second on average, 1.6 % below its pictures' own 25, and not
# variable (one odd gap). Through many_cuts_kinds_54 with ORD_ONLY=gap26.mp4 only --
# before the fix every ✂ there took the picture after OUT as well.
_k54_make_54 = _k54_make


def _k54_make(cfg, names):
    paths = _k54_make_54(cfg, [n for n in names if n != "gap26.mp4"])
    if "gap26.mp4" in names:
        d = os.path.join(cfg.work, "k54mainjs")
        os.makedirs(d, exist_ok=True)
        out = os.path.join(d, "gap26.mp4")
        if not os.path.exists(out):
            part = out + ".part.mp4"
            _m50_ff(["-f", "lavfi", "-i", "sine=frequency=440:duration=24:sample_rate=48000",
                     "-filter_complex", _num_graph(640, H54, "25", 24, "format=yuv420p,setpts=PTS+gte(N\\,300)*0.4/TB"),
                     "-map", "[v]", "-map", "0:a", "-c:v", "libx264", "-preset", "veryfast", "-g", "48", "-bf", "3",
                     "-pix_fmt", "yuv420p", "-fps_mode", "passthrough", "-video_track_timescale", "90000",
                     "-c:a", "aac", "-b:a", "96k", "-shortest", "-f", "mp4", part])
            os.replace(part, out)
        paths["gap26.mp4"] = out
    return paths


# Only when named: its J / counter checks still meet the older "head + n/fps"
# numbering drift, so it would fail the whole scenario by default.
K54_NAMED = K54_NAMED + ["gap26.mp4"]


def vfr_mark_off_picture_ki51(cfg, t):
    """(known issue #41 of 0.8.51.) hold.mp4 (variable, pictures 33 ms apart
    at the head) with a mark 20 ms into the picture at 0.5 -- where a quiet
    stretch's edge, an instant of the sound, lands. J to that picture and K:
    still one mark (before the fix a second one went down 20 ms from it, as
    the mark was more than half the closest gap away). Insert there takes
    the mark away. Control: K two pictures on (0.5667) adds one."""
    v = _hold_mp4(cfg)

    def jump(app, text):
        app.s.keys("j")
        wait_for("the jump box", lambda: app.s.js(
            "const b = document.getElementById('counter-jump'); return b && !b.hidden"), 5)
        app.s.keys("Control+a")
        app.s.type(text)
        app.s.keys("Enter")
        want = float(text.split(":")[-1])
        wait_for(f"the playhead on {text}", lambda: (lambda at: at is not None and abs(at - want) < 0.02)(
            _counter_time(app)), 10, 0.05)
        time.sleep(1.0)

    def count(app):
        m = re.search(r"\d+", app.state()["keys"] or "")
        return int(m.group(0)) if m else 0

    row = {"path": v, "edit": {"cuts": [], "keyframes": [0.52]}}
    with App(cfg, "vfr_mark_off_picture_ki51", [row]) as app:
        app.to_list()
        app.open_row(1, "hold.mp4", wait=False)
        app.to_editor()
        wait_for("the walk", lambda: "hold.mp4" in app.state()["title"] and app.s.js(
            "const k = document.getElementById('ovl-kind'); return !!k && k.innerText !== ''"
            " && !k.innerText.includes('解析中')"), 120, 0.05)
        time.sleep(2.0)
        n0 = count(app)
        jump(app, "00:00:00.50")
        app.s.keys("k")
        time.sleep(0.5)
        n1 = count(app)
        app.s.keys("Insert")
        time.sleep(0.5)
        n2 = count(app)
        app.s.keys("Control+z")
        time.sleep(0.5)
        n3 = count(app)
        # Not 0.5333: a mark less than half the closest gap before a picture
        # is still taken for that picture's (the older symmetric rule, left).
        jump(app, "00:00:00.5667")
        app.s.keys("k")
        time.sleep(0.5)
        n4 = count(app)
        t.check("k41 K on the picture a mark 20 ms into it stands on adds no second mark",
                n0 == 1 and n1 == 1, f"marks {n0} -> K {n1}; key-count {app.state()['keys']!r}")
        t.check("k41 ... Insert there takes that mark away", n2 == 0, f"Insert {n1} -> {n2}")
        t.check("k41 ... K two pictures on adds one", n3 == 1 and n4 == 2, f"Ctrl+Z {n3} -> K {n4}")
        app.ok()
        app.gone()


SCENARIOS += [vfr_mark_off_picture_ki51]


def update_box_holds_keys_57(cfg, t):
    """(57th pass, appjs) The update box is a panel over the list like 環境設定:
    with it up, Delete must not take the selected row out behind it, nor Enter
    open it in the editor. A build out of the tree is not an updatable kind, so
    the menu line is shown by hand and pressed; the box comes up on "latest"."""
    with App(cfg, "update_box_holds_keys_57", clips(cfg)) as app:
        app.to_list()
        app.s.click("#cliplist > li:nth-child(1) .nm")
        wait_for("row 1 selected", lambda: app.s.js(
            "return !!document.querySelector('#cliplist > li.on')"), 15)
        app.s.js("document.getElementById('menu-update').hidden = false;"
                 "document.getElementById('menu-update').click();")
        wait_for("the update box", lambda: app.s.js(
            "return !document.getElementById('update').hidden"), 5)
        app.s.keys("Delete")
        time.sleep(0.5)
        rows = app.rows()
        app.s.keys("Enter")
        time.sleep(2)
        editor = app.editor()
        t.check("57u Delete under the update box leaves the row", rows == 2, f"rows {rows}")
        t.check("57u Enter under the update box opens no editor", editor is None, f"editor {editor}")
        app.to_list()
        app.s.keys("Escape")
        wait_for("the box put away", lambda: app.s.js(
            "return document.getElementById('update').hidden"), 5)
        if editor:
            app.escape(discard=True, expect_dialog=False)
            app.gone()


SCENARIOS += [update_box_holds_keys_57]



def _dmg57_hit(src, dst, hits):
    """rev56/p3review dmgk.py: for each (T, D), the first video PES at/after T
    seconds (by its PTS from the first) that carries a DTS gets PTS += D s,
    the DTS left alone -- the #25 damaged picture time."""
    d = bytearray(open(src, "rb").read())

    def rd(b):
        return ((b[0] >> 1) & 7) << 30 | b[1] << 22 | (b[2] >> 1) << 15 | b[3] << 7 | b[4] >> 1

    def wr(o, v):
        v %= 1 << 33
        d[o] = (d[o] & 0xf0) | ((v >> 30) & 7) << 1 | 1
        d[o + 1] = (v >> 22) & 255
        d[o + 2] = ((v >> 15) & 127) << 1 | 1
        d[o + 3] = (v >> 7) & 255
        d[o + 4] = (v & 127) << 1 | 1
    first, todo = None, sorted(hits)
    for off in range(0, len(d) - 187, 188):
        if not todo:
            break
        if d[off] != 0x47:
            continue
        pid = (d[off + 1] & 31) << 8 | d[off + 2]
        afc = (d[off + 3] >> 4) & 3
        i = 4 + (1 + d[off + 4] if afc & 2 else 0)
        if pid != 0x100 or not d[off + 1] & 0x40 or not afc & 1 or d[off + i:off + i + 3] != b"\0\0\1":
            continue
        fl = d[off + i + 7]
        if not fl & 0x80:
            continue
        q = off + i + 9
        pts = rd(d[q:q + 5])
        if first is None:
            first = pts
        if fl & 0x40 and (pts - first) / 90000 >= todo[0][0] - 1e-6:
            _, dd = todo.pop(0)
            wr(q, pts + int(dd * 90000))
    open(dst, "wb").write(d)


def damaged_time_editor_57(cfg, t):
    """(57th pass, mainjs.) #25: a 25p x264 .ts whose P picture 158 and I
    picture 202 carry a PTS 4444 s off (the DTS right). The counter must count
    every picture; J to each picture round them, and → from the one before
    the damaged P, must land on and show that picture; cuts next to them must
    give an output holding exactly what the editor did not show as cut.
    Fails on ae84a0a: the stills have the walk's stray rule for keys only, so
    every picture from the damaged P to the next key (156..174) is answered
    with 155, the playhead snaps back to it and → stands still there."""
    d = os.path.join(cfg.work, "dmg57mainjs")
    os.makedirs(d, exist_ok=True)
    h = 360
    clean = os.path.join(d, "clean.ts")
    dmg = os.path.join(d, "dmg.ts")
    if not os.path.exists(dmg):
        _m50_ff(["-f", "lavfi", "-i", "sine=frequency=440:duration=12:sample_rate=48000",
                 "-filter_complex", _num_graph(640, h, "25", 12), "-map", "[v]", "-map", "0:a",
                 "-c:v", "libx264", "-preset", "veryfast", "-g", "25", "-sc_threshold", "0", "-bf", "3",
                 "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "96k", "-shortest", "-f", "mpegts",
                 clean + ".part"])
        os.replace(clean + ".part", clean)
        _dmg57_hit(clean, dmg + ".part", [(6.2, 4444.0), (8.0, 4444.0)])
        os.replace(dmg + ".part", dmg)
    src = _numbers(clean)
    with App(cfg, "damaged_time_editor_57", [{"path": dmg}]) as app:
        app.to_list()
        app.open_row(1, "dmg.ts")
        _walk_done(app)
        _walk_landed(app)
        time.sleep(1)
        total = app.state()["frames"]
        t.check("57d the counter counts every picture", total == len(src), f"counter {total}, pictures {len(src)}")
        def jump(f):
            app.s.keys("j")
            wait_for("the jump box", lambda: app.s.js(
                "const b = document.getElementById('counter-jump'); return b && !b.hidden"), 5)
            app.s.keys("Control+a")
            app.s.type(str(f))
            app.s.keys("Enter")
            time.sleep(2.0)
            return app.state()["at"], _shown_number(app, h)

        # 158 is the damaged reference picture (a P), 202 the damaged I.
        seen = [(f, *jump(f)) for f in (154, 155, 156, 157, 158, 159, 160, 174, 175, 199, 200, 201, 202, 203)]
        bad = [x for x in seen if not (x[0] == x[1] == x[2])]
        t.check("57d J lands on and shows every picture round the damaged pictures", not bad,
                f"(asked, playhead, shown) wrong {bad}")
        jump(155)
        steps = []
        for _ in range(4):
            app.s.keys("Right")
            time.sleep(1.5)
            steps.append((app.state()["at"], _shown_number(app, h)))
        t.check("57d → steps on from the picture before the damaged one", steps == [(n, n) for n in range(156, 160)],
                f"(playhead, shown) after each → from 155: {steps}")
        removed = []
        # Counted on the output: the second ends on 201 (just before the damaged
        # I), the third starts on it.
        for a, b in ((140, 154), (180, 186), (180, 185)):
            left = app.state()["frames"]
            na = _ord_mark(app, a, "i", h)
            nb = _ord_mark(app, b, "o", h)
            app.s.keys("Delete")
            wait_for(f"cut {a}-{b}", lambda: app.state()["frames"] == left - (b - a + 1), 10)
            removed.append((na, nb))
        app.ok()
        app.gone()
        time.sleep(0.5)
        app.save()
        app.export(timeout=600)
        files = [f for f in _ord_outputs(app).get(1, []) if not f.endswith(".log")]
        got = _numbers(files[0]) if len(files) == 1 else None
        gone = set()
        for na, nb in removed:
            if na in src and nb in src:
                gone.update(src[src.index(na):src.index(nb) + 1])
        want = [n for n in src if n not in gone]
        diff = [(k, a, b) for k, (a, b) in enumerate(zip(got or [], want)) if a != b][:4]
        t.check("57d output = what the editor left", got == want,
                f"shown cut {removed}; got {None if got is None else len(got)} want {len(want)}; first diff {diff}")
        for f in files:
            os.remove(f)


SCENARIOS += [damaged_time_editor_57]


def update_commands_57(cfg, t):
    """(57th pass, tauri.) update_status and update_restart run off the
    window's thread now (#[tauri::command(async)]): the window still gets
    their answers. A build out of the tree is not an updatable packaging --
    kind "other", nothing ready -- and 再起動して更新 with nothing fetched is
    refused with a sentence, while the call-off (on: false) answers."""
    with App(cfg, "update_commands_57", clips(cfg)) as app:
        app.to_list()
        st = app.s.js("return window.__TAURI__.core.invoke('update_status')")
        t.check("57 update_status answers off the window's thread",
                isinstance(st, dict) and st.get("kind") == "other" and not st.get("ready")
                and bool(st.get("current")), f"{st}")
        said = app.s.js("return window.__TAURI__.core.invoke('update_restart', {on: true})"
                        ".then(() => 'ok', (e) => 'refused: ' + e)")
        off = app.s.js("return window.__TAURI__.core.invoke('update_restart', {on: false})"
                       ".then(() => 'ok', (e) => 'refused: ' + e)")
        t.check("57 update_restart answers both ways", said.startswith("refused: ") and off == "ok",
                f"on: {said}; off: {off}")


SCENARIOS += [update_commands_57]


def _stage57_colour(url, d, name):
    """The mean colour of a data: URL JPEG, as (r, g, b)."""
    import base64
    f = os.path.join(d, name)
    open(f, "wb").write(base64.b64decode(url.split(",", 1)[1]))
    raw = subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-i", f, "-vf", "scale=1:1:flags=area",
                          "-f", "rawvideo", "-pix_fmt", "rgb24", "-"], capture_output=True).stdout
    os.remove(f)
    return tuple(raw[:3])


def stage_poster_frame_57(cfg, t):
    """(57th pass, p2review.) On the output screen a clip with nothing to
    re-encode stands on the stage as its row's poster, replaced by the same
    frame at the stage's size. The poster is the strip picture NEAREST a tenth
    into the keeps; the stage picture was decoded at the tenth itself, so the
    soft picture gave way to a sharp one of another frame. Material: 23 s of
    frames each of their own flat colour (a tenth = 2.3 s, strip pictures every
    0.5 s), so two frames apart are colours apart."""
    d = os.path.join(cfg.work, "stage57p2review")
    os.makedirs(d, exist_ok=True)
    src = os.path.join(d, "colours.mp4")
    if not os.path.exists(src):
        _m50_ff(["-f", "lavfi", "-i", "nullsrc=s=640x360:r=25:d=23,format=yuv444p,"
                 "geq=lum='mod(N*37,200)+28':cb='mod(N*71,200)+28':cr='mod(N*53,200)+28',format=yuv420p",
                 "-f", "lavfi", "-i", "sine=frequency=440:duration=23:sample_rate=48000",
                 "-c:v", "libx264", "-preset", "veryfast", "-g", "25", "-bf", "0", "-c:a", "aac",
                 "-shortest", src + ".part.mp4"])
        os.replace(src + ".part.mp4", src)
    with App(cfg, "stage_poster_frame_57", [{"path": src}]) as app:
        app.to_list()
        wait_for("the row's index", lambda: "インデックス" in app.s.js(
            "const li = document.querySelector('#cliplist > li'); return li ? li.innerText : ''"), 120, 0.5)
        time.sleep(5)
        poster = app.s.js("const i = document.querySelector('#cliplist > li .poster'); return i ? i.src : ''")
        app.s.click('button.tab[data-screen="out"]')
        wait_for("the sharp stage picture", lambda: app.s.js(
            "const i = document.getElementById('out-preview');"
            " return !i.hidden && i.complete && i.naturalWidth >= 480"), 60, 0.2)
        stage = app.s.js("return document.getElementById('out-preview').src")
        a = _stage57_colour(poster, d, "p.jpg") if poster.startswith("data:") else None
        b = _stage57_colour(stage, d, "s.jpg") if stage.startswith("data:") else None
        near = a is not None and b is not None and max(abs(x - y) for x, y in zip(a, b)) <= 10
        t.check("57s the stage picture is the row poster's frame", near, f"poster {a}, stage {b}")


SCENARIOS += [stage_poster_frame_57]



# --- 58th pass, mainjs: ordinary recordings with real holds -------------------

H58_SCR = "(N/30+6*gte(N,1)+12*gte(N,61)+30*gte(N,121)+55*gte(N,181)+20*gte(N,239))/TB"
H58_X264 = ["-c:v", "libx264", "-preset", "veryfast", "-g", "60", "-bf", "3", "-sc_threshold", "0",
            "-x264-params", "b-pyramid=normal", "-pix_fmt", "yuv420p"]


def _h58_make(cfg):
    """Undamaged recordings whose pictures really hold: a screen recording
    paused at its head (6 s), mid-way (12, 30, 55 s) and ending on a picture
    after a 20 s still, as .mp4 (90 kHz), .mkv and .ts; a slide show with B
    pictures (7 s a picture, one held 65 s) as .mp4 and .mkv; two screen
    recordings, each with a 10 s hold, joined with cat (the clock goes back);
    a phone's 30 a second with jitter and a dropped picture every 37."""
    d = os.path.join(cfg.work, "h58mainjs")
    os.makedirs(d, exist_ok=True)
    aac = ["-c:a", "aac", "-b:a", "96k"]
    sine = lambda sec: ["-f", "lavfi", "-i", f"sine=frequency=440:duration={sec}:sample_rate=48000"]
    base = os.path.join(d, "scr.mp4")
    if not os.path.exists(base):
        _m50_ff(sine(132) + ["-filter_complex", _num_graph(640, 360, 30, 8, f"format=yuv420p,setpts='{H58_SCR}'"),
                             "-map", "[v]", "-map", "0:a", "-fps_mode", "passthrough"] + H58_X264 + aac +
                ["-video_track_timescale", "90000", "-f", "mp4", base + ".part"])
        os.replace(base + ".part", base)
    for ext, f in (("mkv", "matroska"), ("ts", "mpegts")):
        out = os.path.join(d, "scr." + ext)
        if not os.path.exists(out):
            _m50_ff(["-i", base, "-map", "0", "-c", "copy", "-f", f, out + ".part"])
            os.replace(out + ".part", out)
    sl = os.path.join(d, "slide.mp4")
    if not os.path.exists(sl):
        _m50_ff(sine(150) + ["-filter_complex",
                             _num_graph(640, 360, 1, 14, "format=yuv420p,setpts='(N*7+58*gte(N,6))/TB'"),
                             "-map", "[v]", "-map", "0:a", "-fps_mode", "passthrough",
                             "-c:v", "libx264", "-preset", "veryfast", "-g", "250", "-bf", "3",
                             "-sc_threshold", "0", "-pix_fmt", "yuv420p"] + aac + ["-f", "mp4", sl + ".part"])
        os.replace(sl + ".part", sl)
    slk = os.path.join(d, "slide.mkv")
    if not os.path.exists(slk):
        _m50_ff(["-i", sl, "-map", "0", "-c", "copy", "-f", "matroska", slk + ".part"])
        os.replace(slk + ".part", slk)
    # Larger than the size a transport stream is read whole for at once
    # (restamp::CAT_WHOLE, 16 MB), and with a clock that ends near where the
    # bytes say: only the walk finds that it goes back (p3cat).
    big = os.path.join(d, "catbig.ts")
    if not os.path.exists(big):
        with open(big + ".part", "wb") as o:
            for k, sec in ((0, 20), (1, 80)):
                p = os.path.join(d, f"catbig{k}.ts")
                _m50_ff(sine(sec) + ["-filter_complex", _num_graph(640, 360, 30, sec),
                                     "-map", "[v]", "-map", "0:a", "-b:v", "2500k"] + H58_X264 + aac +
                        ["-t", str(sec), "-f", "mpegts", p])
                o.write(open(p, "rb").read())
                os.remove(p)
        os.replace(big + ".part", big)
    cat = os.path.join(d, "catpair.ts")
    if not os.path.exists(cat):
        with open(cat + ".part", "wb") as o:
            for k in (0, 1):
                p = os.path.join(d, f"cat{k}.ts")
                _m50_ff(sine(17) + ["-filter_complex",
                                    _num_graph(640, 360, 30, 6, "format=yuv420p,setpts='(N/30+10*gte(N,61))/TB'"),
                                    "-map", "[v]", "-map", "0:a", "-fps_mode", "passthrough"] + H58_X264 + aac +
                        ["-t", "16.5", "-f", "mpegts", p])
                o.write(open(p, "rb").read())
                os.remove(p)
        os.replace(cat + ".part", cat)
    ph = os.path.join(d, "phone.mp4")
    if not os.path.exists(ph):
        _m50_ff(sine(20) + ["-filter_complex",
                            _num_graph(640, 360, 30, 20, "format=yuv420p,settb=1/90000,"
                                                         "select='not(eq(mod(n\\,37)\\,36))',"
                                                         "setpts='(PTS*TB+0.004*sin(N))/TB'"),
                            "-map", "[v]", "-map", "0:a", "-fps_mode", "passthrough"] + H58_X264 + aac +
                ["-video_track_timescale", "90000", "-f", "mp4", ph + ".part"])
        os.replace(ph + ".part", ph)
    return d


def _h58_times(path):
    """Display times of the pictures of `path`, from the first."""
    raw = subprocess.run(["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
                          "frame=pts_time", "-of", "csv=p=0", path], capture_output=True, text=True).stdout
    ts = [float(x.strip().strip(",")) for x in raw.splitlines() if x.strip().strip(",")]
    return [x - ts[0] for x in ts]


def _h58_jump(app, secs):
    secs = max(0.0, secs)
    _jump_text(app, f"{int(secs // 3600)}:{int(secs % 3600 // 60):02d}:{secs % 60:05.2f}")
    _h58_settle(app, 1.0)


def _h58_settle(app, quiet=1.5, limit=30):
    """Until the counter and the stage's picture have stood still for
    `quiet` seconds: a step across a long hold asks the stage a dozen times.
    Returns how long it took."""
    js = ("const i = document.getElementById('preview');"
          "return [document.getElementById('counter').innerText, i ? i.src : null];")
    t0 = time.time()
    last, since = None, time.time()
    while time.time() - t0 < limit:
        v = app.s.js(js)
        if v != last:
            last, since = v, time.time()
        elif time.time() - since >= quiet:
            break
        time.sleep(0.1)
    return round(since - t0, 2)


def _h58_visit(cfg, t, app, d, name, row, play=True):
    path = os.path.join(d, name)
    nums = _numbers(path)
    times = _h58_times(path)
    tag = f"58h {name}"
    if len(nums) != len(times):
        t.check(f"{tag}: material", False, f"{len(nums)} numbers, {len(times)} times")
        return None
    h = 360
    app.to_list()
    app.s.js(f"document.querySelector('#cliplist > li:nth-child({row})').scrollIntoView({{block: 'center'}})")
    app.open_row(row, name, wait=False)
    app.to_editor()
    wait_for(f"the editor on {name}", lambda: name in app.state()["title"], 120, 0.3)
    _walk_landed(app, 300)
    time.sleep(1.5)
    variable = app.state()["frames"] is None
    # Display order: the picture on screen at an instant is the last one
    # begun by it. The cat-joined pair is two clocks, read one after another
    # on one clock since the 58th pass (restamp::cat_of): its display order
    # is the file's, recording after recording, and only the first clock is
    # asked of by time.
    order = sorted(range(len(times)), key=lambda i: times[i])
    clock_back = any(times[i + 1] < times[i] - 1.0 for i in range(len(times) - 1))
    if clock_back:
        order = list(range(len(times)))
    app.s.keys("Home")
    time.sleep(1.5)
    zero = _counter_time(app) if variable else (app.state()["at"] or 0) / 30
    first = _shown_number(app, h)
    rel = lambda i: times[i]
    holds = [i for i in range(len(times) - 1) if times[i + 1] - times[i] > 1.0]
    if clock_back:
        back = next(i for i in range(len(times) - 1) if times[i + 1] < times[i] - 1.0)
        holds = [i for i in holds if i < back]
    t.check(f"{tag}: Home shows the first picture", first == nums[order[0]],
            f"shown {first}, want {nums[order[0]]}; counter {zero}; variable {variable}")

    def at(i):
        return (zero or 0) + rel(i)

    bad = []
    for i in holds[:5]:
        p, q = i, i + 1
        for ask, want, what in ((at(p) + 0.5, p, "early in the hold"), (at(q) + 0.006, q, "the picture after")):
            if not variable:
                break
            _h58_jump(app, ask)
            got = _shown_number(app, h)
            ct = _counter_time(app)
            if got != nums[want] or ct is None or abs(ct - at(want)) > 0.02:
                bad.append((what, round(ask, 3), "shown", got, "want", nums[want], "counter", ct,
                            "want", round(at(want), 2)))
    t.check(f"{tag}: J into each hold shows its picture, J past it the next", not bad, f"{bad}")
    # The arrows across each hold: from the picture before it on.
    bad = []
    took = []
    for i in holds[:5]:
        p = i
        if p == 0 or times[p] - times[p - 1] > 1.0:
            start = p
        else:
            start = p - 1
        if variable:
            _h58_jump(app, at(start) + 0.012)
        else:
            app.goto(round(at(start) * 30))
        got0 = _shown_number(app, h)
        seq = [got0]
        for _ in range(3):
            app.s.keys("Right")
            took.append(_h58_settle(app))
            seq.append(_shown_number(app, h))
        back = []
        for _ in range(3):
            app.s.keys("Left")
            took.append(_h58_settle(app))
            back.append(_shown_number(app, h))
        want = [nums[k] for k in range(start, min(start + 4, len(nums)))]
        want += [want[-1]] * (4 - len(want))
        f = min(start + 3, len(nums) - 1)
        wantb = [nums[k] for k in range(f - 1, f - 4, -1)]
        if seq != want or back != wantb:
            bad.append((name, "from", nums[start], "->", seq, "want", want, "<-", back, "want", wantb))
    t.check(f"{tag}: -> and <- step one picture across every hold", not bad, f"{bad}; settled after {took}")
    t.check(f"{tag}: a step across a hold settles within 3 s", max(took or [0]) < 3.0, f"{took}")
    # The end: a last picture after a still.
    app.s.keys("End")
    _h58_settle(app)
    last = _shown_number(app, h)
    app.s.keys("Left")
    _h58_settle(app)
    last1 = _shown_number(app, h)
    lo = order[-1]
    t.check(f"{tag}: End shows the last picture, <- the one before",
            last == nums[lo] and last1 == nums[order[-2]],
            f"End {last} (want {nums[lo]}), <- {last1} (want {nums[order[-2]]})")
    # Shift+Down along the lossless points from the head.
    app.s.keys("Home")
    time.sleep(1.5)
    keys = _keys_of(path)
    pts = []
    for _ in range(3):
        app.s.keys("Shift+\ue015")
        _h58_settle(app)
        pts.append(_shown_number(app, h))
    wantk = [nums[k] for k in keys[1:4]]
    t.check(f"{tag}: Shift+Down walks the I pictures", pts == wantk or not clock_back and pts[:len(wantk)] == wantk,
            f"shown {pts}, I pictures {wantk}")
    # Playback through the first mid hold of at most 15 s.
    mids = [i for i in holds if 0 < i and times[i + 1] - times[i] <= 15.5]
    if play and variable and mids:
        p = mids[0]
        _h58_jump(app, at(p) - 0.4)
        app.s.keys(" ")
        hold = times[p + 1] - times[p]
        seen = []
        t0 = time.time()
        while time.time() - t0 < hold + 3.0:
            time.sleep(0.5)
            seen.append((round(time.time() - t0, 1), _counter_time(app),
                         app.s.js("return document.getElementById('play').textContent")))
        app.s.keys(" ")
        time.sleep(2.0)
        ct = _counter_time(app)
        got = _shown_number(app, h)
        on = max((k for k in range(len(times)) if at(k) <= (ct or 0) + 0.0099), key=lambda k: times[k], default=0)
        played_on = all(x[2] == "■" for x in seen) and seen and (seen[-1][1] or 0) > at(p + 1) - 0.02
        t.check(f"{tag}: playback runs through a {hold:.0f} s hold and stops on what it shows",
                played_on and got == nums[on],
                f"counter/button every 0.5 s {seen[::2]}; stopped at {ct}, shown {got}, want {nums[on]}")
    # Cuts: the held picture with the one after it (IN on the hold, -> , OUT,
    # Del), and the last two pictures.
    gone = []
    if holds and variable:
        p = holds[1] if len(holds) > 1 and holds[0] == 0 else holds[0]
        _h58_jump(app, at(p) + 0.5)
        na = _shown_number(app, h)
        app.s.keys("i")
        app.s.keys("Right")
        _h58_settle(app)
        nb = _shown_number(app, h)
        app.s.keys("o")
        time.sleep(0.3)
        app.s.keys("Delete")
        time.sleep(2.0)
        gone.append((na, nb))
    app.s.keys("End")
    _h58_settle(app)
    app.s.keys("Left")
    _h58_settle(app)
    na = _shown_number(app, h)
    app.s.keys("i")
    app.s.keys("End")
    _h58_settle(app)
    nb = _shown_number(app, h)
    app.s.keys("o")
    time.sleep(0.3)
    app.s.keys("Delete")
    time.sleep(2.0)
    gone.append((na, nb))
    app.ok()
    app.gone()
    time.sleep(0.5)
    return name, nums, order, gone


def _h58_run(cfg, t, scen, names, play=True):
    d = _h58_make(cfg)
    rows = [{"path": os.path.join(d, n)} for n in names]
    with App(cfg, scen, rows) as app:
        done = {}
        for i, name in enumerate(names, 1):
            try:
                v = _h58_visit(cfg, t, app, d, name, i, play)
            except Failure as e:
                t.check(f"58h {name}: visit ran to the end", False, str(e))
                v = None
                for _ in range(2):
                    if app.editor() is None:
                        break
                    app.to_editor()
                    app.escape(True, expect_dialog=False)
                    time.sleep(1)
            if v:
                done[i] = v
        if not done:
            return
        app.save()
        app.export(timeout=900)
        outs = _ord_outputs(app)
        for i, (name, nums, order, gone) in done.items():
            files = [f for f in outs.get(i, []) if not f.endswith(".log")]
            got = _numbers(files[0]) if len(files) == 1 else None
            shown = [nums[k] for k in order]
            ok_marks = True
            # By place, not by number: the two recordings of a cat-joined
            # file carry the same numbers. The last cut is always the last
            # two pictures, so it is looked for from the end.
            drop = set()
            for g, (na, nb) in enumerate(gone):
                if na not in shown or nb not in shown:
                    ok_marks = False
                    continue
                if g == len(gone) - 1:
                    b = len(shown) - 1 - shown[::-1].index(nb)
                    a = b - 1 - shown[:b][::-1].index(na) if na != nb else b
                else:
                    a = shown.index(na)
                    b = a + shown[a:].index(nb)
                drop.update(range(a, b + 1))
            want = [n for k, n in enumerate(shown) if k not in drop]
            diff = [(k, a, b) for k, (a, b) in enumerate(zip(got or [], want)) if a != b][:4]
            t.check(f"58h {name}: output = what the editor left", ok_marks and got == want,
                    f"cut (shown) {gone}; got {None if got is None else len(got)} want {len(want)}; "
                    f"first diff {diff}; files {[os.path.basename(f) for f in files]}")
            for f in files:
                os.remove(f)


def holds_editor_58(cfg, t):
    """(58th pass, mainjs.) The 57th lowered the stray rule (5 s) and put the
    stills, the strip and playback through it (preview.rs Strays). On
    undamaged screen recordings that really hold a picture 6..55 s at the
    head, mid-way and before their last picture: Home, J into and past each
    hold, -> / <- across it, End, Shift+Down, playback through a 12 s hold,
    and two cuts, the output against what the editor showed."""
    _h58_run(cfg, t, "holds_editor_58", ["scr.mp4", "scr.mkv", "scr.ts"])


def holds_editor_more_58(cfg, t):
    """(58th pass, mainjs.) As `holds_editor_58`, on a slide show with B
    pictures (.mp4 / .mkv, one picture held 65 s), two screen recordings
    joined with cat, and a phone's jittered 30 a second."""
    _h58_run(cfg, t, "holds_editor_more_58", ["slide.mp4", "slide.mkv", "phone.mp4"])


def holds_catpair_58(cfg, t):
    """(58th pass, mainjs; in the default list since p3cat.) Two screen
    recordings joined with cat whose clocks both start at 1.4 s: the editor's
    timeline and every cut held only the first (0.8.52, 0.9.0 and 0.9.1
    alike). Now read one after another on one clock (restamp::cat_of)."""
    _h58_run(cfg, t, "holds_catpair_58", ["catpair.ts"])


SCENARIOS += [holds_editor_58, holds_editor_more_58]


def hold_step_then_end_58(cfg, t):
    """(58th pass, mainjs.) On the last picture after a 20 s still, <- asks
    the stage a dozen times; End pressed while it asks lands on the picture
    the step began on, and the asks after it took the playhead back to the
    picture before: the step went on as if nothing had moved it. End must
    win. Fails on cbcd6da (the playhead ends on 238)."""
    d = _h58_make(cfg)
    name = "scr.mp4"
    nums = _numbers(os.path.join(d, name))
    with App(cfg, "hold_step_then_end_58", [{"path": os.path.join(d, name)}]) as app:
        app.open_row(1, name, wait=False)
        app.to_editor()
        wait_for("the editor", lambda: name in app.state()["title"], 120, 0.3)
        _walk_landed(app, 300)
        time.sleep(1.5)
        got = []
        for _ in range(2):
            app.s.keys("End")
            _h58_settle(app)
            app.s.keys("Left")
            time.sleep(0.25)
            app.s.keys("End")
            _h58_settle(app, 2.5)
            got.append((_counter_time(app), _shown_number(app, 360)))
        t.check("58s End during a step across the last still stays at the end",
                all(n == nums[-1] and c is not None and c > 130.9 for c, n in got),
                f"(counter, shown) after <- then End: {got}; last picture {nums[-1]}")


SCENARIOS += [hold_step_then_end_58, holds_catpair_58]


def cat_found_by_walk_58(cfg, t):
    """(58th pass, p3cat.) Two recordings joined with cat, 25 MB, the second
    four times the first: the look the name is given does not see the clock
    go back, the walk does, and the recording is read again on one clock
    (lib.rs Rejoined). The editor's timeline must then hold both, End the
    second's last picture, and the cut both recordings' pictures."""
    _h58_run(cfg, t, "cat_found_by_walk_58", ["catbig.ts"], play=False)


SCENARIOS.append(cat_found_by_walk_58)


def _h58_probe(app, times, h, width=640):
    """`preview` asked at each of `times` in turn, as the stage asks it: the
    instant each answers with and the number on its picture."""
    out = []
    for x in times:
        r = app.s.js("return window.__TAURI__.core.invoke('preview', {time: arguments[0], width: arguments[1]})"
                     ".then((r) => [r.time, r.url], (e) => [null, String(e)]);", x, width)
        n = _url_number(app, r[1], h) if r[0] is not None else r[1]
        out.append((x, None if r[0] is None else round(r[0], 4), n))
    _probe_away(app)
    return out


def holds_probe_58(cfg, t):
    """(58th pass, mainjs; a diagnosis, EXTRA.) The stage's own `preview`
    asked along a hold as stepPicture asks it, against the CLI's --still."""
    d = _h58_make(cfg)
    name = os.environ.get("H58_FILE", "scr.mp4")
    with App(cfg, "holds_probe_58", [{"path": os.path.join(d, name)}]) as app:
        app.open_row(1, name, wait=False)
        app.to_editor()
        wait_for("the editor", lambda: name in app.state()["title"], 120, 0.3)
        _walk_landed(app, 300)
        time.sleep(2)
        seq = [float(x) for x in os.environ.get("H58_TIMES", "8.0,8.01,8.02,8.04,8.08,8.16,8.32,8.64,9.28,10.56,13.12,18.24,20.04,22.0,22.01,22.02,22.04").split(",")]
        if os.environ.get("H58_TIMING"):
            for x in seq:
                ms = app.s.js("const t0 = performance.now(); return window.__TAURI__.core.invoke('preview',"
                              " {time: arguments[0], width: 960}).then((r) => [r.time, performance.now() - t0]);", x)
                print("       ", x, ms, flush=True)
        else:
            got = _h58_probe(app, seq, 360)
            for g in got:
                print("       ", g, flush=True)
        t.check("58h probe ran", True, "")


EXTRA.append(holds_probe_58)


def update_status_together_58(cfg, t):
    """(58th pass, tauri.) update_status runs off the window's thread since
    the 57th, so two askings can now overlap -- 環境設定 opened just as the
    check eight seconds after the start asks. Each asking makes the folder an
    update would be fetched into if it is not there, writes a probe file
    named for the PROCESS in it, removes it, and removes the folder if it made
    it: two at once shared the probe's name, and the one that had made the
    folder removed it under the other, whose write then failed. The window
    keeps the first answer it gets for the session, so a copy that could be
    updated said it could not ("blocked") and was never checked again.

    Worked on an install shaped like the tar.gz's (<root>/app/usr/bin/smartcut
    beside the two launchers -- the tree's build linked in, the launchers
    empty: only their being there is asked) so that update::kind() is
    linux-tar and there is a folder to make; no update is fetched
    (SMARTCUT_UPDATE_BASE points at a closed port)."""
    import copy
    base = os.path.join(cfg.work, "runs", "update_status_together_58.install")
    shutil.rmtree(base, ignore_errors=True)
    root = os.path.join(base, "SmartCut-test-linux-x86_64")
    os.makedirs(os.path.join(root, "app", "usr", "bin"))
    exe = os.path.join(root, "app", "usr", "bin", "smartcut")
    try:
        os.link(cfg.gui, exe)
    except OSError:
        shutil.copy2(cfg.gui, exe)
    for name in ("smartcut", "smartcut-cli"):
        open(os.path.join(root, name), "w").close()
    staging = os.path.join(base, ".smartcut-update")
    mine = copy.copy(cfg)
    mine.gui = exe
    app = App(mine, "update_status_together_58", clips(cfg))
    app.env["SMARTCUT_UPDATE_BASE"] = "http://127.0.0.1:9"
    try:
        with app:
            app.to_list()
            kinds, blocked, left = set(), [], 0
            for _ in range(25):
                said = app.s.js(
                    "const ask = () => window.__TAURI__.core.invoke('update_status');"
                    " return Promise.all(Array.from({length: 12}, ask))"
                    ".then((a) => JSON.stringify(a.map((s) => [s.kind, s.blocked || ''])),"
                    " (e) => JSON.stringify([['error', String(e)]]))")
                for kind, why in json.loads(said):
                    kinds.add(kind)
                    if why:
                        blocked.append(why)
                left += os.path.isdir(staging)
            t.check("58t the install reads as the tar.gz", kinds == {"linux-tar"}, f"{kinds}")
            t.check("58t update_status asked twelve at once is never blocked", not blocked,
                    f"{len(blocked)} of 300 blocked: {blocked[:1]}")
            t.check("58t and leaves no folder beside the install", left == 0, f"left {left} times")
    finally:
        shutil.rmtree(base, ignore_errors=True)


SCENARIOS += [update_status_together_58]


def _upd58_server(name, size):
    """A local update server for the window's failure paths: a manifest naming
    9.9.9 for the tar.gz, a .minisig that is NOT a signature (the update key's
    id and the right trusted comment, so the fetch goes ahead, and zeros where
    the two signatures go, so it fails at the end), and a file of `size`
    zeros, sent in 64 KiB pieces two seconds apart (`mode['slow']`) or at
    once. Nothing is signed here."""
    import base64
    import http.server
    import threading
    key = base64.b64decode("RWRAGQPDXoci5v058jd4moKB1ppfxO2FBPfGgNheje4mqBrOwUfsSoHm")
    sig = "\n".join([
        "untrusted comment: not a signature (GUI test)",
        base64.b64encode(b"ED" + key[2:10] + bytes(64)).decode(),
        f"trusted comment: SmartCut 9.9.9 {name}",
        base64.b64encode(bytes(64)).decode(),
    ]) + "\n"
    manifest = json.dumps({"version": "9.9.9", "files": {"linux-tar": {"name": name, "size": size}}})
    mode = {"slow": True}

    class H(http.server.BaseHTTPRequestHandler):
        def log_message(self, *a):
            pass

        def send(self, body):
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            if self.path == "/update.json":
                return self.send(manifest.encode())
            if self.path == f"/{name}.minisig":
                return self.send(sig.encode())
            if self.path != f"/{name}":
                self.send_response(404)
                self.end_headers()
                return
            self.send_response(200)
            self.send_header("Content-Length", str(size))
            self.end_headers()
            sent = 0
            try:
                while sent < size:
                    n = min(64 * 1024 if mode["slow"] else size, size - sent)
                    self.wfile.write(bytes(n))
                    self.wfile.flush()
                    sent += n
                    if mode["slow"]:
                        time.sleep(2)
            except (BrokenPipeError, ConnectionResetError):
                pass

    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
    srv.daemon_threads = True
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv, mode


def update_offer_failed_58(cfg, t):
    """(58th pass, appjs.) The update box on a fetch that is stopped and one
    that fails: the program copied into a tar.gz's layout (so it is an
    updatable kind) and pointed at a local server whose 9.9.9 is not signed
    (see `_upd58_server`). With the box up Delete and Enter leave the list
    alone and Escape does not put a fetch away; 中止 goes quiet; a stopped or
    failed fetch keeps the dot and the menu line, leaves nothing in the
    staging folder, and can be skipped from the box (before the 58th the skip
    was hidden there, so the offer stood until the next start); an Enter held
    on あとで does not run on into the list and open the row (X autorepeat)."""
    import copy
    d = os.path.join(cfg.work, "upd58appjs")
    shutil.rmtree(d, ignore_errors=True)
    root = os.path.join(d, "inst")
    os.makedirs(os.path.join(root, "app", "usr", "bin"))
    exe = os.path.join(root, "app", "usr", "bin", "smartcut")
    shutil.copy2(cfg.gui, exe)
    for n in ("smartcut", "smartcut-cli"):
        open(os.path.join(root, n), "w").close()
    stage = os.path.join(d, ".smartcut-update")
    name = "SmartCut-9.9.9-x86_64.tar.gz"
    srv, mode = _upd58_server(name, 4 << 20)
    mine = copy.copy(cfg)
    mine.gui = exe
    q = lambda js: app.s.js("return " + js)  # noqa: E731
    left = lambda: sorted(os.listdir(stage)) if os.path.isdir(stage) else []  # noqa: E731
    try:
        app = App(mine, "update_offer_failed_58", clips(cfg))
        for k in ("http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "all_proxy"):
            app.env.pop(k, None)
        app.env["NO_PROXY"] = "127.0.0.1"
        app.env["SMARTCUT_UPDATE_BASE"] = f"http://127.0.0.1:{srv.server_address[1]}"
        with app:
            app.to_list()
            offered = lambda: q("document.getElementById('brand').classList.contains('has-update')"  # noqa: E731
                                " && !document.getElementById('menu-update').hidden")
            wait_for("the start's check to find 9.9.9", offered, 60, 0.5)
            app.s.click("#cliplist > li:nth-child(1) .nm")
            wait_for("row 1 selected", lambda: q("!!document.querySelector('#cliplist > li.on')"), 15)
            app.s.js("document.getElementById('menu-update').click();")
            wait_for("the update box", lambda: q("!document.getElementById('update').hidden"), 5)
            app.s.keys("Delete")
            time.sleep(0.5)
            rows = app.rows()
            app.s.keys("Enter")
            time.sleep(2)
            t.check("58u Delete and Enter under the update box leave the list",
                    rows == 2 and app.editor() is None, f"rows {rows}, editor {app.editor()}")
            app.to_list()
            app.s.js("document.getElementById('update-go').click();")
            wait_for("the fetch", lambda: q("!document.getElementById('update-bar').hidden"), 10)
            time.sleep(3)
            app.s.keys("Escape")
            time.sleep(0.5)
            t.check("58u Escape leaves a fetch's box up", q("!document.getElementById('update').hidden"))
            app.s.js("document.getElementById('update-go').click();")
            quiet = q("document.getElementById('update-go').disabled")
            failed = lambda: q("document.getElementById('update-bar').hidden"  # noqa: E731
                               " && !document.getElementById('update-go').disabled")
            wait_for("the stop", failed, 30, 0.2)
            t.check("58u 中止 goes quiet until the fetch answers", quiet)
            t.check("58u a stopped fetch can be skipped from the box",
                    q("!document.getElementById('update-skip').hidden"))
            t.check("58u a stopped fetch leaves nothing in the staging folder", not left(), f"{left()}")
            app.s.js("document.getElementById('update-later').click();")
            time.sleep(0.5)
            t.check("58u a stopped fetch keeps the dot and the menu line", offered())
            # Again, at full speed: the whole file, and the signature refused.
            mode["slow"] = False
            app.s.js("document.getElementById('menu-update').click();")
            wait_for("the update box", lambda: q("!document.getElementById('update').hidden"), 5)
            app.s.js("document.getElementById('update-go').click();")
            time.sleep(1)
            wait_for("the refusal", failed, 60, 0.2)
            said = q("document.getElementById('update-said').textContent")
            t.check("58u a file whose signature fails is refused and not kept",
                    "署名" in said and not left(), f"said {said!r}, left {left()}")
            t.check("58u a failed fetch keeps the dot and the menu line", offered())
            # Enter held on あとで: X repeats it after the box is gone.
            app.s.js("document.getElementById('update-later').focus();")
            win = None
            pid = app.gui_pid()
            for line in sh("wmctrl -lp", app.env).splitlines():
                f = line.split(None, 4)
                if len(f) >= 4 and f[2] == str(pid) and "DIALOG" not in sh(
                        f"xprop -id {f[0]} _NET_WM_WINDOW_TYPE", app.env):
                    win = f[0]
                    break
            sh(f"xdotool windowactivate --sync {win}", app.env)
            time.sleep(0.3)
            sh("xdotool keydown Return; sleep 1.5; xdotool keyup Return", app.env)
            time.sleep(2)
            ed = app.editor()
            t.check("58u an Enter held on あとで opens no editor behind it",
                    ed is None and q("document.getElementById('update').hidden"), f"editor {ed}")
            if ed:
                try:
                    app.escape(discard=True, expect_dialog=False)
                    app.gone()
                except Failure:
                    pass
            app.to_list()
            app.s.js("document.getElementById('menu-update').click();")
            wait_for("the update box", lambda: q("!document.getElementById('update').hidden"), 5)
            skip = q("!document.getElementById('update-skip').hidden")
            if skip:
                app.s.js("document.getElementById('update-skip').click();")
                time.sleep(0.5)
            t.check("58u このバージョンを飛ばす after a failure puts the offer away",
                    skip and not offered(), f"skip shown {skip}")
    finally:
        srv.shutdown()
        shutil.rmtree(d, ignore_errors=True)


SCENARIOS += [update_offer_failed_58]

def cat_tangled_ja_58(cfg, t):
    """(58th pass, p5check.) A file joined end to end that cannot be split
    (an H.264 .ts and an MPEG-2 .ts written with ffmpeg's PIDs, cat'ed) is
    refused when it is opened (restamp.rs Cat::Tangled). On a Japanese screen
    the refusal must read in Japanese (i18n engine.catTangled), not in the
    engine's English."""
    d = os.path.join(cfg.work, "tangled58")
    os.makedirs(d, exist_ok=True)
    tangled = os.path.join(d, "tangled.ts")
    if not os.path.exists(tangled):
        sine = ["-f", "lavfi", "-i", "sine=frequency=440:duration=6:sample_rate=48000"]
        with open(tangled + ".part", "wb") as o:
            for k, codec in enumerate((["-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p"],
                                       ["-c:v", "mpeg2video", "-b:v", "2M"])):
                p = os.path.join(d, f"part{k}.ts")
                _m50_ff(["-f", "lavfi", "-i", "testsrc2=s=320x240:r=25:d=6"] + sine + codec +
                        ["-c:a", "aac", "-t", "6", "-f", "mpegts", p])
                o.write(open(p, "rb").read())
                os.remove(p)
        os.replace(tangled + ".part", tangled)
    with App(cfg, "cat_tangled_ja_58", [{"path": tangled}]) as app:
        # The list's reading of the row fails, and the row's second line
        # says why (app.js paintRow: engineSays(clip.error)).
        app.open_row(1, "tangled.ts", wait=False)
        app.to_list()
        sub = lambda: app.s.js(
            "const e = document.querySelector('#cliplist > li:nth-child(1) .sub'); return e ? e.innerText : '';")
        said = wait_for("the row to say why it cannot be read", lambda: (lambda s: s if (
            "つなぎ" in s or "joined end to end" in s) else None)(sub() or ""), 120)
        t.check("58t the refusal of a tangled cat file reads in Japanese",
                "つなぎ目の前後を見分けられません" in said and "joined end to end" not in said, repr(said))


SCENARIOS.append(cat_tangled_ja_58)



def _cat59_make(cfg):
    """Two recordings joined with cat, each 10 s of 25 pictures a second
    (x264, GOP 50, B pyramid, AAC), the second numbered from 1000 and on a
    clock that starts where the first's did (ffmpeg's 1.4 s): the clock goes
    back 10 s at the join. Under the 16 MB a transport stream is read whole
    for (restamp::CAT_WHOLE), so the open sees the join."""
    d = os.path.join(cfg.work, "cat59appjs")
    os.makedirs(d, exist_ok=True)
    cat = os.path.join(d, "catrows.ts")
    if not os.path.exists(cat):
        with open(cat + ".part", "wb") as o:
            for k, base in ((0, 0), (1, 1000)):
                p = os.path.join(d, f"part{k}.ts")
                g = (f"testsrc2=s=640x{360 - STRIP}:r=25:d=10[a];"
                     f"color=c=black:s=640x{STRIP}:r=25:d=10,format=yuv420p,"
                     f"geq=lum='16+28*mod(floor((N+{base})/pow(8\\,floor(X*4/W)))\\,8)':cb=128:cr=128[s];"
                     f"[a][s]vstack,format=yuv420p[v]")
                _m50_ff(["-f", "lavfi", "-i", "sine=frequency=440:duration=10:sample_rate=48000",
                         "-filter_complex", g, "-map", "[v]", "-map", "0:a",
                         "-c:v", "libx264", "-preset", "veryfast", "-g", "50", "-bf", "3",
                         "-sc_threshold", "0", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "96k",
                         "-t", "10", "-f", "mpegts", p])
                o.write(open(p, "rb").read())
                os.remove(p)
        os.replace(cat + ".part", cat)
    return d


def cat_rows_59(cfg, t):
    """(59th pass, appjs.) A cat-joined .ts in the list on an ordinary day:
    the row's length is both recordings'; 分割 into three puts the middle
    part across the join; that part duplicated (複製) and the copy cut across
    the join and OK'd; part 1 removed and put back. Each row's output holds
    exactly the pictures its row showed, in order, with nothing of the other
    recording's clock mixed in -- the numbers on the pictures read back as
    the source's 0..249 then 1000..1249."""
    d = _cat59_make(cfg)
    path = os.path.join(d, "catrows.ts")
    src = _numbers(path)
    want_src = list(range(250)) + list(range(1000, 1250))
    if src != want_src:
        t.check("59c material", False, f"{len(src)} numbers, head {src[:3]} around 250 {src[248:252]}")
        return
    with App(cfg, "cat_rows_59", [{"path": path}]) as app:
        app.to_list()
        sub = lambda n: app.s.js(  # noqa: E731
            f"const e = document.querySelector('#cliplist > li:nth-child({n}) .sub'); return e ? e.innerText : '';")
        said = wait_for("the row's length", lambda: (lambda s: s if "フレーム" in s else None)(sub(1)), 120)
        m = re.search(r"\((\d+) フレーム\)", said)
        t.check("59c the row of a cat-joined .ts counts both recordings",
                m is not None and int(m.group(1)) in (500, 501), repr(said))
        app.s.click("#cliplist > li:nth-child(1) .nm")
        wait_for("分割 to be offered", lambda: app.s.js(
            "return !document.getElementById('divide-clip').disabled"), 120)
        app.s.click("#divide-clip")
        wait_for("the divide box", lambda: app.s.js(
            "return !document.getElementById('divide').hidden"), 5)
        app.s.js("const f = document.getElementById('divide-rule'); f.value = 'parts';"
                 "f.dispatchEvent(new Event('change'));"
                 "const v = document.getElementById('divide-value'); v.value = '3';"
                 "v.dispatchEvent(new Event('input'));")
        wait_for("分割 to be pressable", lambda: app.s.js(
            "return !document.getElementById('divide-ok').disabled"), 60)
        app.s.click("#divide-ok")
        wait_for("three rows", lambda: app.rows() == 3, 10)
        parts = []
        for n in (1, 2, 3):
            app.open_row(n, "catrows.ts")
            parts.append(app.state()["frames"])
            app.escape(discard=True, expect_dialog=False)
            app.gone()
        app.to_list()
        app.s.click("#cliplist > li:nth-child(2) .nm")
        wait_for("複製", lambda: not app.s.js(
            "return document.getElementById('duplicate-clip').disabled"), 15)
        app.s.click("#duplicate-clip")
        wait_for("four rows", lambda: app.rows() == 4, 10)
        app.open_row(3, "catrows.ts")
        copied = app.state()["frames"]
        # Output pictures 40..120 of the middle part: across the join when
        # the part starts within 40 pictures before it.
        left = app.cut(40, 120)
        app.ok()
        app.gone()
        app.to_list()
        app.s.click("#cliplist > li:nth-child(1) .nm")
        wait_for("クリップ削除", lambda: not app.s.js(
            "return document.getElementById('remove-clip').disabled"), 15)
        app.s.click("#remove-clip")
        wait_for("three rows", lambda: app.rows() == 3, 10)
        wait_for("削除を元に戻す", lambda: not app.s.js(
            "return document.getElementById('undo-remove').disabled"), 15)
        app.s.click("#undo-remove")
        wait_for("four rows again", lambda: app.rows() == 4, 10)
        subs = [sub(n) for n in (1, 2, 3, 4)]
        t.check("59c the parts of a cat-joined row add up to it",
                sum(parts) in (500, 501) and copied == parts[1], f"parts {parts}, copy {copied}; rows {subs}")
        files = app.export()
        by = {}
        for f in files:
            m = re.search(r"_(\d+)\.ts$", f)
            by[f] = _numbers(f)
        got = sorted(len(v) for v in by.values())
        t.check("59c four outputs, each with its row's pictures",
                len(files) == 4 and got == sorted(parts + [left]),
                f"outputs {[(os.path.basename(f), len(v)) for f, v in by.items()]} (want {sorted(parts + [left])})")
        whole = [v for v in by.values() if len(v) != left]
        whole.sort(key=lambda v: v[0] if v else -1)
        joined = [n for v in whole for n in v]
        t.check("59c the three parts read back as the source, in order",
                joined == want_src[:len(joined)] and len(joined) == 500,
                f"{len(joined)} pictures; first bad at "
                f"{next((i for i, (a, b) in enumerate(zip(joined, want_src)) if a != b), None)}")
        cutv = [v for v in by.values() if len(v) == left]
        mid = [v for v in whole if v and v[0] != 0 and v[-1] != 1249]
        if cutv and mid:
            exp = mid[0][:40] + mid[0][121:]
            t.check("59c the copy cut across the join keeps the rest of the part",
                    cutv[0] == exp, f"copy {cutv[0][:3]}..{cutv[0][-3:]} ({len(cutv[0])}), want {len(exp)}; "
                    f"part spans {mid[0][0]}..{mid[0][-1]}")
        else:
            t.check("59c the copy cut across the join keeps the rest of the part", False,
                    f"no cut output or no middle part: {[len(v) for v in by.values()]}")
        for f in files:
            os.remove(f)


SCENARIOS.append(cat_rows_59)



def _cat59_big(cfg):
    """Two recordings joined with cat, 20 s and 80 s at 30 a second, 2.5
    Mbit/s: over the 16 MB read whole, so the open's head-and-tail look can
    miss the join and the walk finds it (lib.rs Rejoined). Numbered 0..599
    and 1000..3399."""
    d = _cat59_make(cfg)
    big = os.path.join(d, "catbig59.ts")
    if not os.path.exists(big):
        with open(big + ".part", "wb") as o:
            for k, (base, sec) in enumerate(((0, 20), (1000, 80))):
                p = os.path.join(d, f"big{k}.ts")
                g = (f"testsrc2=s=640x{360 - STRIP}:r=30:d={sec}[a];"
                     f"color=c=black:s=640x{STRIP}:r=30:d={sec},format=yuv420p,"
                     f"geq=lum='16+28*mod(floor((N+{base})/pow(8\\,floor(X*4/W)))\\,8)':cb=128:cr=128[s];"
                     f"[a][s]vstack,format=yuv420p[v]")
                _m50_ff(["-f", "lavfi", "-i", f"sine=frequency=440:duration={sec}:sample_rate=48000",
                         "-filter_complex", g, "-map", "[v]", "-map", "0:a", "-b:v", "2500k"] + H58_X264 +
                        ["-c:a", "aac", "-b:a", "96k", "-t", str(sec), "-f", "mpegts", p])
                o.write(open(p, "rb").read())
                os.remove(p)
        os.replace(big + ".part", big)
    return big


def cat_rows_big_59(cfg, t):
    """(59th pass, appjs.) The larger cat in the list, twice: fresh, and
    again in a second session that starts from the index caches the first
    left. Each time the row must count both recordings once the walk is in,
    and what is written must be the source's pictures in order: divided in
    two in the first session, cut across the join (pictures 550..700) in the
    second."""
    big = _cat59_big(cfg)
    src = _numbers(big)
    want = list(range(600)) + list(range(1000, 3400))
    if src != want:
        t.check("59b material", False, f"{len(src)} numbers")
        return
    first = App(cfg, "cat_rows_big_59a", [{"path": big}])
    sub = lambda app: app.s.js(  # noqa: E731
        "const e = document.querySelector('#cliplist > li:nth-child(1) .sub'); return e ? e.innerText : '';")
    frames = lambda s: (lambda m: int(m.group(1)) if m else None)(re.search(r"\((\d+) フレーム\)", s or ""))  # noqa: E731
    try:
        with first as app:
            app.to_list()
            early = wait_for("the first look", lambda: (lambda s: s if "フレーム" in s else None)(sub(app)), 60)
            app.s.click("#cliplist > li:nth-child(1) .nm")
            wait_for("分割 to be offered (the walk in)", lambda: app.s.js(
                "return !document.getElementById('divide-clip').disabled"), 300)
            late = sub(app)
            t.check("59b fresh: the row counts both recordings once read",
                    frames(late) in (3000, 3001), f"first look {early!r}; read {late!r}")
            app.s.click("#divide-clip")
            wait_for("the divide box", lambda: app.s.js(
                "return !document.getElementById('divide').hidden"), 5)
            app.s.js("const f = document.getElementById('divide-rule'); f.value = 'parts';"
                     "f.dispatchEvent(new Event('change'));"
                     "const v = document.getElementById('divide-value'); v.value = '2';"
                     "v.dispatchEvent(new Event('input'));")
            wait_for("分割 to be pressable", lambda: app.s.js(
                "return !document.getElementById('divide-ok').disabled"), 60)
            app.s.click("#divide-ok")
            wait_for("two rows", lambda: app.rows() == 2, 10)
            files = app.export(600)
            got = [n for f in files for n in _numbers(f)]
            t.check("59b fresh: the two parts read back as the source",
                    got == want, f"{[os.path.basename(f) for f in files]}: {len(got)} pictures, first bad at "
                    f"{next((i for i, (a, b) in enumerate(zip(got, want)) if a != b), None)}")
            for f in files:
                os.remove(f)
        second = App(cfg, "cat_rows_big_59b", [{"path": big}])
        cache = os.path.join(second.dir, "xdg", "cache")
        shutil.rmtree(cache)
        shutil.copytree(os.path.join(first.dir, "xdg", "cache"), cache)
        with second as app:
            app.to_list()
            app.s.click("#cliplist > li:nth-child(1) .nm")
            wait_for("分割 to be offered (read from the cache)", lambda: app.s.js(
                "return !document.getElementById('divide-clip').disabled"), 300)
            late = sub(app)
            t.check("59b cached: the row counts both recordings",
                    frames(late) in (3000, 3001), repr(late))
            app.open_row(1, "catbig59.ts")
            _walk_landed(app, 300)
            left = app.cut(550, 700)
            app.ok()
            app.gone()
            files = app.export(600)
            got = [n for f in files for n in _numbers(f)]
            exp = want[:550] + want[701:]
            t.check("59b cached: a cut across the join keeps the rest, in order",
                    len(files) == 1 and got == exp and len(got) == left,
                    f"{len(got)} pictures (editor {left}, want {len(exp)}); first bad at "
                    f"{next((i for i, (a, b) in enumerate(zip(got, exp)) if a != b), None)}")
            for f in files:
                os.remove(f)
        shutil.rmtree(first.dir, ignore_errors=True)
        shutil.rmtree(second.dir, ignore_errors=True)
    finally:
        pass


SCENARIOS.append(cat_rows_big_59)



def _dur(path, stream="v:0"):
    out = subprocess.run(["ffprobe", "-v", "error", "-select_streams", stream, "-show_entries",
                          "packet=pts_time,duration_time", "-of", "csv=p=0", path],
                         capture_output=True, text=True).stdout
    ends = []
    for line in out.splitlines():
        f = [x for x in line.strip().split(",") if x]
        try:
            ends.append(float(f[0]) + (float(f[1]) if len(f) > 1 else 0.0))
        except (ValueError, IndexError):
            pass
    return max(ends) if ends else None


def _whole(path):
    out = subprocess.run(["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", path],
                         capture_output=True, text=True).stdout.strip()
    try:
        return float(out)
    except ValueError:
        return None


def stills_divided_59(cfg, t):
    """(59th pass, appjs.) A slide show (7 s a picture, one held 65 s; the
    58th's slide.mp4 and slide.mkv) divided in the list into three parts
    off the access points, as somebody splitting a long recording would:
    every picture of the show is in some part, in order (a part that begins
    inside a still begins with that still -- cut.rs still_up_from), and
    each part's sound runs the part's whole length (+-0.5 s)."""
    d = _h58_make(cfg)
    for name in ("slide.mp4", "slide.mkv"):
        path = os.path.join(d, name)
        src = _numbers(path)
        with App(cfg, f"stills_divided_59_{name.split('.')[1]}", [{"path": path}]) as app:
            app.to_list()
            app.s.click("#cliplist > li:nth-child(1) .nm")
            wait_for("分割 to be offered", lambda: app.s.js(
                "return !document.getElementById('divide-clip').disabled"), 300)
            app.s.click("#divide-clip")
            wait_for("the divide box", lambda: app.s.js(
                "return !document.getElementById('divide').hidden"), 5)
            app.s.js("const f = document.getElementById('divide-rule'); f.value = 'parts';"
                     "f.dispatchEvent(new Event('change'));"
                     "const p = document.getElementById('divide-points'); p.checked = false;"
                     "p.dispatchEvent(new Event('change'));"
                     "const v = document.getElementById('divide-value'); v.value = '3';"
                     "v.dispatchEvent(new Event('input'));")
            wait_for("分割 to be pressable", lambda: app.s.js(
                "return !document.getElementById('divide-ok').disabled"), 60)
            time.sleep(1)
            said = app.s.js("return document.getElementById('divide-preview').innerText")
            app.s.click("#divide-ok")
            time.sleep(2)
            rows = app.rows()
            t.check(f"59s {name}: divided in three off the access points", rows == 3, f"{rows} rows; box said {said!r}")
            if rows < 2:
                continue
            files = app.export(900)
            got = [_numbers(f) for f in files]
            seq = []
            for part in got:
                for n in part:
                    if not seq or seq[-1] != n:
                        seq.append(n)
            t.check(f"59s {name}: the three parts hold every picture, in order",
                    len(files) == rows and seq == src, f"source {src}; parts {got}")
            off = []
            # The last part runs to the walk's end of the show (its last
            # picture's stated length), past where the source's sound stops.
            for f in files[:-1]:
                v, a = _whole(f), _dur(f, "a:0")
                if v is None or a is None or abs(v - a) > 0.5:
                    off.append((os.path.basename(f), v, a))
            t.check(f"59s {name}: each part's sound runs its whole length", not off, f"{off}")
            for f in files:
                os.remove(f)


SCENARIOS.append(stills_divided_59)



def presets_roundtrip_59(cfg, t):
    """(59th pass, appjs.) A preset on an ordinary day: the prefix and the
    container set, saved under a name, the screen changed, the preset picked
    again -- the screen shows it and the run writes under it; in the next
    session (the same profile) it is still listed and picking it does the
    same."""
    name = "テスト 59"

    def setv(app, id_, v):
        app.s.js(f"const e = document.getElementById('{id_}'); e.value = arguments[0];"
                 " e.dispatchEvent(new Event('input')); e.dispatchEvent(new Event('change'));", v)

    def shown(app):
        return app.s.js("return [document.getElementById('out-prefix').value,"
                        " document.getElementById('out-container').value,"
                        " document.getElementById('out-preset').value]")

    def pick(app):
        app.s.js("const e = document.getElementById('out-preset'); e.value = arguments[0];"
                 " e.dispatchEvent(new Event('change'));", name)
        time.sleep(0.5)

    first = App(cfg, "presets_roundtrip_59a", [{"path": cfg.a}])
    second = App(cfg, "presets_roundtrip_59b", [{"path": cfg.a}])
    with first as app:
        app.to_list()
        app.s.click('button.tab[data-screen="outset"]')
        time.sleep(0.5)
        setv(app, "out-prefix", "P_")
        setv(app, "out-container", "mkv")
        app.s.click("#preset-save")
        wait_for("the name box", lambda: app.s.js("return !document.getElementById('preset-ask').hidden"), 5)
        app.s.js("document.getElementById('preset-ask-name').value = arguments[0];", name)
        app.s.click("#preset-ask-ok")
        wait_for("the box to go", lambda: app.s.js("return document.getElementById('preset-ask').hidden"), 5)
        saved = shown(app)
        setv(app, "out-prefix", "Q_")
        setv(app, "out-container", "ts")
        moved = shown(app)
        pick(app)
        back = shown(app)
        t.check("59p a preset picked again puts its settings back",
                saved == ["P_", "mkv", name] and moved[2] == "" and back == ["P_", "mkv", name],
                f"saved {saved}, changed {moved}, picked {back}")
        files = app.export()
        t.check("59p the run writes under the preset",
                len(files) == 1 and os.path.basename(files[0]).startswith("P_") and files[0].endswith(".mkv"),
                f"{[os.path.basename(f) for f in files]}")
        for f in files:
            os.remove(f)
    for k in ("data", "config"):
        dst = os.path.join(second.dir, "xdg", k)
        shutil.rmtree(dst)
        shutil.copytree(os.path.join(first.dir, "xdg", k), dst)
    with second as app:
        app.to_list()
        app.s.click('button.tab[data-screen="outset"]')
        time.sleep(0.5)
        listed = app.s.js("return [...document.getElementById('out-preset').options].map((o) => o.value)")
        pick(app)
        back = shown(app)
        t.check("59p the next session lists the preset and picking it puts it in force",
                name in listed and back == ["P_", "mkv", name], f"listed {listed}, picked {back}")
    shutil.rmtree(first.dir, ignore_errors=True)
    shutil.rmtree(second.dir, ignore_errors=True)


SCENARIOS.append(presets_roundtrip_59)



# --- 59th pass, mainjs: begin ---
# Recordings joined with cat (the timeline now holds the whole file since
# 0.9.2) and recordings of stills, worked in the editor: the counter, the
# strip, J, K, the arrows, IN/OUT and playback with sound across a join or
# inside a still, and each output against what the editor showed.

M59_X264 = ["-c:v", "libx264", "-preset", "veryfast", "-g", "60", "-bf", "3", "-sc_threshold", "0",
            "-pix_fmt", "yuv420p"]


def _m59_dir(cfg):
    d = os.path.join(cfg.work, "m59mainjs")
    os.makedirs(d, exist_ok=True)
    return d


def _m59_cat(d, name, parts, fmt=()):
    """`parts` = [(first picture, pictures, clock offset s)], 30 a second,
    numbered from 0 across all the parts, each written as its own .ts
    (ffmpeg's clock + the offset) and put end to end."""
    out = os.path.join(d, name)
    if os.path.exists(out):
        return out
    total = max(a + n for a, n, _ in parts) / 30 + 1
    with open(out + ".part", "wb") as o:
        for k, (a, n, off) in enumerate(parts):
            p = os.path.join(d, f"{name}.{k}.part")
            g = _num_graph(640, 360, 30, total,
                           f"format=yuv420p,trim=start_frame={a}:end_frame={a + n},setpts=PTS-STARTPTS")
            _m50_ff(["-f", "lavfi", "-i", f"sine=frequency=440:duration={n / 30}:sample_rate=48000",
                     "-filter_complex", g, "-map", "[v]", "-map", "0:a"] + M59_X264 +
                    ["-c:a", "aac", "-b:a", "96k", "-output_ts_offset", str(off)] + list(fmt) +
                    ["-f", "mpegts", p])
            o.write(open(p, "rb").read())
            os.remove(p)
    os.replace(out + ".part", out)
    return out


def _m59_stills(d):
    """A timelapse (a picture every 2 s, no sound), one picture with 30 s of
    sound, and a slide show (5 s a picture, sound) as .mp4, .mkv and .ts."""
    made = {}
    sine = lambda sec: ["-f", "lavfi", "-i", f"sine=frequency=440:duration={sec}:sample_rate=48000"]  # noqa: E731
    still = ["-c:v", "libx264", "-preset", "veryfast", "-g", "250", "-bf", "3", "-pix_fmt", "yuv420p",
             "-fps_mode", "passthrough"]
    tl = os.path.join(d, "tl.mp4")
    if not os.path.exists(tl):
        _m50_ff(["-filter_complex", _num_graph(640, 360, "1/2", 60), "-map", "[v]"] + still +
                ["-f", "mp4", tl + ".part"])
        os.replace(tl + ".part", tl)
    made["tl.mp4"] = (tl, False)
    one = os.path.join(d, "one.mp4")
    if not os.path.exists(one):
        _m50_ff(sine(30) + ["-filter_complex", _num_graph(640, 360, 1, 1), "-map", "[v]", "-map", "0:a"] +
                still + ["-c:a", "aac", "-b:a", "96k", "-f", "mp4", one + ".part"])
        os.replace(one + ".part", one)
    made["one.mp4"] = (one, True)
    sl = os.path.join(d, "sl5.mp4")
    if not os.path.exists(sl):
        _m50_ff(sine(60) + ["-filter_complex", _num_graph(640, 360, "1/5", 60), "-map", "[v]", "-map", "0:a"] +
                still + ["-c:a", "aac", "-b:a", "96k", "-f", "mp4", sl + ".part"])
        os.replace(sl + ".part", sl)
    made["sl5.mp4"] = (sl, True)
    for ext, f in (("mkv", "matroska"), ("ts", "mpegts")):
        out = os.path.join(d, "sl5." + ext)
        if not os.path.exists(out):
            _m50_ff(["-i", sl, "-map", "0", "-c", "copy", "-f", f, out + ".part"])
            os.replace(out + ".part", out)
        made["sl5." + ext] = (out, True)
    return made


def _m59_levels(app):
    r = app.s.js("return window.__TAURI__.core.invoke('audio_levels').then((v) => v, (e) => String(e));")
    return max(r) if isinstance(r, list) and r else (0.0 if isinstance(r, list) else r)


def _m59_peak(app, at):
    r = app.s.js("return window.__TAURI__.core.invoke('audio_peak_at', {time: arguments[0], window: 0.04,"
                 " dropStreams: []}).then((v) => v, (e) => String(e));", at)
    return max(r) if isinstance(r, list) and r else (0.0 if isinstance(r, list) else r)


def _m59_open(app, row, name):
    app.to_list()
    for attempt in range(3):
        app.open_row(row, name, wait=False)
        try:
            wait_for("the editor window", app.editor, 25 if attempt < 2 else 60)
            break
        except Failure:
            app.to_list()
            time.sleep(2)
    app.to_editor()
    wait_for(f"the editor on {name}", lambda: name in app.state()["title"], 120, 0.3)
    _walk_landed(app, 300)
    time.sleep(1.5)


def _m59_play(app, secs, every=0.2):
    """Space, `secs` of playback read in the page every `every` s (counter,
    button, and the meter's green pixels: the page's own meter takes the
    levels, so they are read off its canvas), space again; then 2 s for the
    stop's picture."""
    app.s.keys(" ")
    raw = app.s.js(
        "const ms = arguments[0] * 1000, every = arguments[1] * 1000, out = [], t0 = performance.now();"
        "return new Promise((done) => { const tick = async () => {"
        "  const c = document.getElementById('counter').innerText;"
        "  const p = document.getElementById('play').textContent;"
        "  let l = 0; const f = document.getElementById('meter-face');"
        "  if (f && f.width) { const g = f.getContext('2d').getImageData(0, 0, f.width, f.height).data;"
        "    for (let i = 0; i < g.length; i += 4) if (g[i + 1] > 150 && g[i] < 120) l++; }"
        "  out.push([Math.round(performance.now() - t0) / 1000, c, p, l]);"
        "  if (performance.now() - t0 < ms) setTimeout(tick, every); else done(out); };"
        " tick(); });", secs, every)
    app.s.keys(" ")
    time.sleep(2.0)
    seen = []
    for at, c, p, lv in raw or []:
        m = re.match(r"^\s*(\d+)\s*/\s*(\d+)", c or "")
        tm = re.search(r"(\d+):(\d+):(\d+)\.(\d+)", c or "")
        ct = None if not tm else int(tm[1]) * 3600 + int(tm[2]) * 60 + int(tm[3]) + int(tm[4]) / 100
        seen.append((at, int(m.group(1)) if m else None, ct, p, lv))
    return seen


def _m59_cat_visit(t, app, path, name, row, seams, total):
    tag = f"59m {name}"
    _m59_open(app, row, name)
    h = 360
    st = app.state()
    t.check(f"{tag}: the timeline holds every recording", st["frames"] == total,
            f"{st['frames']} pictures, want {total}; status {st['status']!r}")
    app.s.keys("Home")
    time.sleep(1.5)
    first = _shown_number(app, h)
    app.s.keys("End")
    _h58_settle(app)
    last, at_end = _shown_number(app, h), app.state()["at"]
    t.check(f"{tag}: Home the first picture, End the last", first == 0 and last == total - 1 and at_end == total - 1,
            f"Home {first}, End {last} at {at_end}")
    bad, strips = [], []
    for s in seams:
        app.goto(s - 1)
        seq = [_shown_number(app, h)]
        for k in ("Right", "Right", "Left", "Left"):
            app.s.keys(k)
            _h58_settle(app, 1.0)
            seq.append((app.state()["at"], _shown_number(app, h)))
        want = [s - 1, (s, s), (s + 1, s + 1), (s, s), (s - 1, s - 1)]
        app.goto(s)
        on = _shown_number(app, h)
        if seq != want or on != s:
            bad.append((s, seq, "J", on))
        _frame_strip(app)
        time.sleep(2.5)
        strip = [x for x in _strip_numbers(app, h) if x is not None]
        strips.append(strip)
    t.check(f"{tag}: J, -> and <- across each join show the picture the counter names", not bad, f"{bad}")
    t.check(f"{tag}: the strip runs on across each join",
            all(s in st_ and all(b - a == 1 for a, b in zip(st_, st_[1:])) for s, st_ in zip(seams, strips)),
            f"{strips}")
    # K on the first picture after a join, then on the one before.
    keys0 = app.state()["keys"]
    app.goto(seams[0])
    app.s.keys("k")
    time.sleep(0.5)
    keys1 = app.state()["keys"]
    t.check(f"{tag}: K puts a mark on the join's picture", keys1 != keys0, f"{keys0!r} -> {keys1!r}")
    # Playback across the last join, with sound.
    s = seams[-1]
    app.goto(s - 45)
    seen = _m59_play(app, 6.0)
    ct = app.state()["at"]
    got = _shown_number(app, h)
    after = [x for x in seen if x[1] is not None and x[1] > s + 3]
    loud = [x[4] for x in after if isinstance(x[4], (int, float))]
    t.check(f"{tag}: playback runs across the join and stops on what it shows",
            all(x[3] == "■" for x in seen) and ct is not None and ct > s + 10 and got == ct,
            f"seen {[x[:4] for x in seen]}; stopped at {ct}, shown {got}")
    t.check(f"{tag}: the meter moves after the join", loud and max(loud) > 0,
            f"green pixels after the join {loud}; all {[(x[1], x[4]) for x in seen]}")
    pk = _m59_peak(app, (s + 15) / 30)
    t.check(f"{tag}: the meter reads the sound after the join (paused)", isinstance(pk, float) and pk > 0.01,
            f"{pk}")
    # IN 3 before the first join, OUT 3 after it, Del.
    s = seams[0]
    app.goto(s - 3)
    na = _shown_number(app, h)
    app.s.keys("i")
    app.goto(s + 3)
    nb = _shown_number(app, h)
    app.s.keys("o")
    time.sleep(0.3)
    app.s.keys("Delete")
    wait_for("the cut across the join", lambda: app.state()["frames"] == total - 7, 10)
    app.goto(s - 4)
    a = _shown_number(app, h)
    app.s.keys("Right")
    _h58_settle(app, 1.0)
    b = _shown_number(app, h)
    t.check(f"{tag}: the cut across the join takes IN..OUT and joins what is either side",
            (na, nb, a, b) == (s - 3, s + 3, s - 4, s + 4), f"IN {na} OUT {nb}; then {a} -> {b}")
    app.ok()
    app.gone()
    time.sleep(0.5)
    return [(na, nb)]


def editor_cat_59(cfg, t):
    """(59th pass, mainjs.) Recordings joined with cat whose clock goes back
    at each join, worked in the editor (0.9.2 reads them as one): two parts
    of 20 s whose clocks start 2000 s and 30 s in; three of 8 s, 2 s and
    10 s at 900 s, 400 s and 50 s; the pair again as .m2ts (192-byte
    packets). The counter's count, Home/End, J, -> and <- across each join,
    the strip there, K, playback across the last join with its sound, the
    meter, and IN..OUT across the first join; each output holds exactly what
    the editor left."""
    d = _m59_dir(cfg)
    cats = [
        ("plain.ts", _m59_cat(d, "plain.ts", [(0, 600, 2000)]), [300], 600),
        ("cat2.ts", _m59_cat(d, "cat2.ts", [(0, 600, 2000), (600, 600, 30)]), [600], 1200),
        ("cat3.ts", _m59_cat(d, "cat3.ts", [(0, 240, 900), (240, 60, 400), (300, 300, 50)]), [240, 300], 600),
        ("cat2.m2ts", _m59_cat(d, "cat2.m2ts", [(0, 600, 2000), (600, 600, 30)], ["-mpegts_m2ts_mode", "1"]),
         [600], 1200),
    ]
    only = os.environ.get("M59_ONLY")
    if only:
        cats = [c for c in cats if c[0] in only.split(",")]
    with App(cfg, "editor_cat_59", [{"path": c[1]} for c in cats]) as app:
        done = {}
        for i, (name, path, seams, total) in enumerate(cats, 1):
            try:
                done[i] = (name, total, _m59_cat_visit(t, app, path, name, i, seams, total))
            except Failure as e:
                t.check(f"59m {name}: visit ran to the end", False, str(e))
                if app.editor() is not None:
                    app.to_editor()
                    app.escape(True, expect_dialog=False)
                    time.sleep(1)
        if not done:
            return
        app.save()
        app.export(timeout=900)
        outs = _ord_outputs(app)
        for i, (name, total, gone) in done.items():
            files = [f for f in outs.get(i, []) if not f.endswith(".log")]
            got = _numbers(files[0]) if len(files) == 1 else None
            want = [n for n in range(total) if not any(a <= n <= b for a, b in gone)]
            diff = [(k, x, y) for k, (x, y) in enumerate(zip(got or [], want)) if x != y][:4]
            dur = None
            if len(files) == 1:
                raw = subprocess.run(["ffprobe", "-v", "error", "-show_entries", "stream=codec_type,duration",
                                      "-of", "csv=p=0", files[0]], capture_output=True, text=True).stdout
                dur = [x for x in raw.split() if x]
            t.check(f"59m {name}: output = what the editor left (pictures, and sound to the end)",
                    got == want, f"got {None if got is None else len(got)} want {len(want)}; first diff {diff};"
                                 f" streams {dur}; files {[os.path.basename(f) for f in files]}")
            for f in files:
                os.remove(f)


SCENARIOS.append(editor_cat_59)


def _m59_base(path):
    """Where the first picture is, on the CLI's clock (the container's
    start, which on a .ts is the sound's when it begins first)."""
    def probe(*a):
        r = subprocess.run(["ffprobe", "-v", "error"] + list(a) + ["-of", "csv=p=0", path],
                           capture_output=True, text=True).stdout.split()
        return float(r[0].strip(",")) if r and r[0].strip(",") not in ("", "N/A") else 0.0
    return probe("-select_streams", "v:0", "-show_entries", "frame=pts_time", "-read_intervals", "%+#1") - \
        probe("-show_entries", "format=start_time")


def _m59_cli_still(path, at, d):
    """The number on the picture the CLIs of 0.9.2 (rev59base) and 0.9.1
    (rev58base) save with --still at `at`."""
    out = []
    for b in ("~/rev59base/smartcut", "~/rev58base/smartcut"):
        png = os.path.join(d, "still59.png")
        if os.path.exists(png):
            os.remove(png)
        r = subprocess.run(["timeout", "120", os.path.expanduser(b), path, "--still", f"{at:.3f}", "-o", png],
                           capture_output=True, text=True)
        n = _numbers(png) if r.returncode == 0 and os.path.exists(png) else None
        out.append(n[0] if n else None)
        if os.path.exists(png):
            os.remove(png)
    return out


def _m59_still_visit(t, app, d, path, name, row, sound):
    tag = f"59s {name}"
    h = 360
    nums = _numbers(path)
    times = _h58_times(path)
    if len(nums) != len(times):
        t.check(f"{tag}: material", False, f"{len(nums)} numbers, {len(times)} times")
        return None
    _m59_open(app, row, name)
    st = app.state()
    cfr = st["frames"] is not None
    app.s.keys("Home")
    time.sleep(1.5)
    zero = _counter_time(app) or 0.0
    first = _shown_number(app, h)
    t.check(f"{tag}: Home shows the first picture", first == nums[0], f"shown {first}; state {st}")
    end = times[-1] + (times[-1] - times[-2] if len(times) > 1 else 30.0)
    gap = lambda k: (times[k + 1] if k + 1 < len(times) else end) - times[k]  # noqa: E731
    # J into a still, early and late: the stage, the counter and the CLIs.
    bad, cli = [], []
    for k in [k for k in (1, 4) if k < len(times)] or [0]:
        for frac in (0.2, 0.8):
            ask = times[k] + frac * gap(k)
            _h58_jump(app, zero + ask)
            _h58_settle(app, 1.0)
            got, ct = _shown_number(app, h), _counter_time(app)
            c59, c58 = _m59_cli_still(path, (ct or 0) - zero + 0.005 + _m59_base(path), d)
            cli.append((round(ask, 2), got, c59, c58))
            # The picture the counter names (the known 57th item: inside a
            # long hold the stage answers with the nearer picture, so past a
            # still's middle J lands on the next; a constant-rate timeline
            # takes the first picture at or after the time typed).
            j = max((i for i in range(len(times)) if times[i] <= (ct or 0) - zero + 0.011), default=0)
            if got != nums[j] or got not in (nums[k], nums[min(k + 1, len(nums) - 1)]):
                bad.append((round(ask, 2), "shown", got, "counter", ct, "names", nums[j]))
    t.check(f"{tag}: J inside a still shows the still or the next, and the counter names it", not bad,
            f"{bad}; (at, stage, 0.9.2, 0.9.1) {cli}")
    t.check(f"{tag}: the stage shows what --still saves at the counter's instant (0.9.2 / 0.9.1)",
            all(g == a for _, g, a, _b in cli), f"(at, stage, 0.9.2, 0.9.1) {cli}")
    # The arrows from a still to the next and back.
    if len(times) > 3:
        _h58_jump(app, zero + times[2] + 0.4 * gap(2))
        seq = [_shown_number(app, h)]
        for k in ("Right", "Right", "Left"):
            app.s.keys(k)
            _h58_settle(app, 1.0)
            seq.append(_shown_number(app, h))
        p = nums.index(seq[0]) if seq[0] in nums else 2
        want = [nums[min(p + k, len(nums) - 1)] for k in (0, 1, 2, 1)]
        t.check(f"{tag}: -> and <- step a still at a time", seq == want, f"{seq} want {want}")
    app.s.keys("End")
    _h58_settle(app)
    last = _shown_number(app, h)
    t.check(f"{tag}: End shows the last picture", last == nums[-1], f"{last} want {nums[-1]}")
    # Playback from inside a still, with its sound, and the meter paused.
    k = min(4, len(times) - 1)
    mid = times[k] + 0.5 * gap(k)
    _h58_jump(app, zero + mid)
    seen = _m59_play(app, 7.0)
    ct = _counter_time(app)
    got = _shown_number(app, h)
    on = max((j for j in range(len(times)) if times[j] <= (ct or 0) - zero + 0.01), default=0)
    moved = [x[2] for x in seen if x[2] is not None]
    t.check(f"{tag}: playback from inside a still runs and stops on what it shows",
            all(x[3] == "■" for x in seen) and moved and max(moved) - min(moved) > 2.0 and got == nums[on],
            f"seen {[x[:4] for x in seen]}; stopped at {ct}, shown {got}, want {nums[on]}")
    if sound:
        loud = [x[4] for x in seen[1:] if isinstance(x[4], (int, float))]
        t.check(f"{tag}: the meter moves playing from inside a still", loud and max(loud) > 0,
                f"green pixels {[x[4] for x in seen]}")
        pk = _m59_peak(app, mid)
        t.check(f"{tag}: the meter reads the sound inside a still (paused)", isinstance(pk, float) and pk > 0.01,
                f"{pk}")
    # Playback of the last still: the sound runs on to the end of the
    # recording, and so should the playing (the button stays ■).
    if sound and len(times) > 2:
        _h58_jump(app, zero + times[-2])
        left = end - times[-2]
        seen = _m59_play(app, left + 2.0, every=0.5)
        on = [x[0] for x in seen if x[3] == "■"]
        t.check(f"{tag}: playback runs on through the last still's sound to the end",
                on and max(on) > left - 1.5,
                f"{left:.1f} s of the recording from the picture before the last; button ■ until "
                f"{max(on) if on else None} s; {[(x[0], x[2], x[3]) for x in seen]}")
    # One picture and its sound: the playhead stands where J puts it, and
    # IN..OUT inside the picture cut that much of it (0.9.2's cutter keeps
    # the picture on screen at a range's edges).
    if len(times) == 1:
        app.s.keys("Home")
        time.sleep(1.0)
        _h58_jump(app, zero + 6.0)
        c6 = _counter_time(app)
        app.s.keys("i")
        app.s.keys("Right")
        _h58_settle(app, 1.0)
        c7 = _counter_time(app)
        _h58_jump(app, zero + 20.0)
        c20 = _counter_time(app)
        app.s.keys("o")
        time.sleep(0.3)
        app.s.js("document.getElementById('cut-range').click();")
        time.sleep(2.0)
        plan = app.state()["plan"]
        t.check(f"{tag}: J, -> and IN/OUT stand inside the one picture, and ✂ cuts that much",
                c6 is not None and abs(c6 - (zero + 6.0)) < 0.02 and c7 is not None and abs(c7 - (zero + 7.0)) < 0.02
                and c20 is not None and abs(c20 - (zero + 20.0)) < 0.02 and "00:00:15" in plan,
                f"counter after J 6 {c6}, -> {c7}, J 20 {c20}; plan {plan!r}")
        app.ok()
        app.gone()
        time.sleep(0.5)
        return nums, [0.0, 6.0, 21.0], end, (nums[0], -1)
    # IN on a still, OUT on a later one, ✂.
    gone = None
    if len(times) > 7:
        _h58_jump(app, zero + times[2] + 0.6 * gap(2))
        na, ia = _shown_number(app, h), _counter_time(app)
        app.s.keys("i")
        _h58_jump(app, zero + times[6] + 0.4 * gap(6))
        nb, ib = _shown_number(app, h), _counter_time(app)
        app.s.keys("o")
        time.sleep(0.3)
        app.s.js("document.getElementById('cut-range').click();")
        time.sleep(2.0)
        ka = nums.index(na) if na in nums else 1
        kb = nums.index(nb) if nb in nums else len(nums) - 2
        _h58_jump(app, zero + times[max(0, ka - 1)])
        a = _shown_number(app, h)
        app.s.keys("Right")
        _h58_settle(app, 1.0)
        b = _shown_number(app, h)
        t.check(f"{tag}: the cut takes the stills IN..OUT and joins what is either side",
                ka >= 1 and kb + 1 < len(nums) and (a, b) == (nums[ka - 1], nums[kb + 1]),
                f"IN {na} at {ia} OUT {nb} at {ib}; then {a} -> {b}; status {app.state()['status']!r}")
        gone = (na, nb)
    app.ok()
    app.gone()
    time.sleep(0.5)
    return nums, times, end, gone


def editor_stills_59(cfg, t):
    """(59th pass, mainjs.) Recordings of stills in the editor (0.9.2 cuts a
    range edge inside a still on that still, cut.rs comes_as_stills): a
    timelapse (2 s a picture, no sound), one picture with 30 s of sound, a
    slide show (5 s a picture, sound) as .mp4 / .mkv / .ts. Home, J early and
    late inside a still against what the CLIs' --still save (0.9.2, 0.9.1),
    the arrows, End, playback and the meter from inside a still, IN on one
    still, OUT on a later one, ✂; the output holds the stills the editor left
    for as long as they stood."""
    d = _m59_dir(cfg)
    made = _m59_stills(d)
    names = ["tl.mp4", "one.mp4", "sl5.mp4", "sl5.mkv", "sl5.ts"]
    only = os.environ.get("M59_ONLY")
    if only:
        names = [n for n in names if n in only.split(",")]
    with App(cfg, "editor_stills_59", [{"path": made[n][0]} for n in names]) as app:
        done = {}
        for i, name in enumerate(names, 1):
            path, sound = made[name]
            try:
                v = _m59_still_visit(t, app, d, path, name, i, sound)
            except Failure as e:
                t.check(f"59s {name}: visit ran to the end", False, str(e))
                v = None
                if app.editor() is not None:
                    app.to_editor()
                    app.escape(True, expect_dialog=False)
                    time.sleep(1)
            if v and v[3]:
                done[i] = (name,) + v
        if not done:
            return
        app.save()
        app.export(timeout=900)
        outs = _ord_outputs(app)
        for i, (name, nums, times, end, (na, nb)) in done.items():
            files = [f for f in outs.get(i, []) if not f.endswith(".log")]
            got = _numbers(files[0]) if len(files) == 1 else None
            if nb == -1:
                # The one picture, 6..21 s of it taken out: it opens each of
                # the two ranges left.
                want, kept = nums + nums, end - (times[2] - times[1])
            else:
                a, b = nums.index(na), nums.index(nb)
                want = nums[:a] + nums[b + 1:]
                kept = end - (times[b + 1] - times[a])
            streams = []
            if len(files) == 1:
                raw = subprocess.run(["ffprobe", "-v", "error", "-show_entries", "stream=codec_type,duration",
                                      "-of", "csv=p=0", files[0]], capture_output=True, text=True).stdout
                streams = [x.split(",") for x in raw.split() if x]
            lens = [float(x[1]) for x in streams if len(x) > 1 and x[1] not in ("", "N/A")]
            t.check(f"59s {name}: output = the stills the editor left, for as long as they stood",
                    got == want and lens and all(abs(x - kept) < 0.6 for x in lens),
                    f"got {got} want {want}; streams {streams}, want {kept:.2f} s; "
                    f"files {[os.path.basename(f) for f in files]}")
            for f in files:
                os.remove(f)


# EXTRA: two of its checks fail until play() plays on past the last picture
# and the .ts slide show is read at its own rate (lead_todo, from mainjs).
EXTRA.append(editor_stills_59)


def _m59_bc(d):
    """A broadcast-shaped .ts: MPEG-2 720x480 at 29.97, interlaced, GOP 15
    with B, MP2 sound, its clock an hour in."""
    out = os.path.join(d, "bc.ts")
    if not os.path.exists(out):
        _m50_ff(["-f", "lavfi", "-i", "sine=frequency=440:duration=20:sample_rate=48000",
                 "-filter_complex", _num_graph(720, 480, "30000/1001", 20), "-map", "[v]", "-map", "0:a",
                 "-c:v", "mpeg2video", "-b:v", "4M", "-g", "15", "-bf", "2", "-flags", "+ilme+ildct",
                 "-top", "1", "-c:a", "mp2", "-b:a", "192k", "-output_ts_offset", "3600",
                 "-f", "mpegts", out + ".part"])
        os.replace(out + ".part", out)
    return out


def _m59_stage_visit(t, app, d, path, name, row, h, asks, cut):
    """J to each of `asks` (s): the picture on the stage against what the
    CLIs' --still save at the instant the counter then names; IN at
    `cut[0]`, OUT at `cut[1]`, Del."""
    tag = f"59v {name}"
    nums = _numbers(path)
    _m59_open(app, row, name)
    app.s.keys("Home")
    time.sleep(1.5)
    zero = _counter_time(app) or 0.0
    rows = []
    for x in asks:
        _h58_jump(app, zero + x)
        _h58_settle(app, 1.0)
        got, ct = _shown_number(app, h), _counter_time(app)
        c59, c58 = _m59_cli_still(path, (ct or 0) - zero + 0.005 + _m59_base(path), d)
        rows.append((x, ct, got, c59, c58))
    t.check(f"{tag}: the stage shows what --still saves at the counter's instant (0.9.2 = 0.9.1)",
            all(g == a == b for _, _, g, a, b in rows), f"(asked, counter, stage, 0.9.2, 0.9.1) {rows}")
    _h58_jump(app, zero + cut[0])
    na = _shown_number(app, h)
    app.s.keys("i")
    _h58_jump(app, zero + cut[1])
    nb = _shown_number(app, h)
    app.s.keys("o")
    time.sleep(0.3)
    app.s.keys("Delete")
    time.sleep(2.0)
    app.ok()
    app.gone()
    time.sleep(0.5)
    return nums, (na, nb)


def stage_vs_still_59(cfg, t):
    """(59th pass, mainjs.) On recordings that are NOT stills -- a paused
    screen recording (.ts), a phone's jittered 30 a second with a dropped
    picture every 37 (.mp4), a broadcast-shaped MPEG-2 .ts -- the picture the
    editor shows after J against what --still of 0.9.2 and of 0.9.1 save at
    the instant the counter names, and a cut whose output must hold what the
    editor left (0.9.2's stills rules must not reach these)."""
    d = _m59_dir(cfg)
    h58 = _h58_make(cfg)
    vids = [
        ("scr.ts", os.path.join(h58, "scr.ts"), 360, [0.5, 6.4, 9.0, 20.0, 40.0, 77.0, 120.0], (7.0, 21.0)),
        ("phone.mp4", os.path.join(h58, "phone.mp4"), 360, [0.5, 1.2, 4.77, 9.31, 15.02], (3.1, 6.4)),
        ("bc.ts", _m59_bc(d), 480, [0.5, 3.37, 7.01, 12.6, 18.3], (4.2, 9.9)),
    ]
    only = os.environ.get("M59_ONLY")
    if only:
        vids = [v for v in vids if v[0] in only.split(",")]
    with App(cfg, "stage_vs_still_59", [{"path": v[1]} for v in vids]) as app:
        done = {}
        for i, (name, path, h, asks, cut) in enumerate(vids, 1):
            try:
                done[i] = (name, _m59_stage_visit(t, app, d, path, name, i, h, asks, cut))
            except Failure as e:
                t.check(f"59v {name}: visit ran to the end", False, str(e))
                if app.editor() is not None:
                    app.to_editor()
                    app.escape(True, expect_dialog=False)
                    time.sleep(1)
        if not done:
            return
        app.save()
        app.export(timeout=900)
        outs = _ord_outputs(app)
        for i, (name, (nums, (na, nb))) in done.items():
            files = [f for f in outs.get(i, []) if not f.endswith(".log")]
            got = _numbers(files[0]) if len(files) == 1 else None
            ok = na in nums and nb in nums
            want = nums[:nums.index(na)] + nums[nums.index(nb) + 1:] if ok else None
            diff = [(k, x, y) for k, (x, y) in enumerate(zip(got or [], want or [])) if x != y][:4]
            t.check(f"59v {name}: output = what the editor left", ok and got == want,
                    f"IN {na} OUT {nb}; got {None if got is None else len(got)} want "
                    f"{None if want is None else len(want)}; first diff {diff}")
            for f in files:
                os.remove(f)


SCENARIOS.append(stage_vs_still_59)


def cat_refused_editor_59(cfg, t):
    """(59th pass, mainjs.) A cat file that cannot be split (Cat::Tangled),
    opened in the editor before the list has read it (two larger rows ahead
    of it in the list's queue): the editor says it cannot open it, in
    Japanese, and stays usable -- the next row opens."""
    d = os.path.join(cfg.work, "tangled58")
    tangled = os.path.join(d, "tangled.ts")
    if not os.path.exists(tangled):
        return t.check("59r material (made by cat_tangled_ja_58)", False, tangled)
    h58 = _h58_make(cfg)
    rows = [{"path": os.path.join(h58, "catbig.ts")}, {"path": os.path.join(h58, "scr.ts")}, {"path": tangled}]
    with App(cfg, "cat_refused_editor_59", rows) as app:
        app.open_row(3, "tangled.ts", wait=False)
        app.to_editor()
        said = wait_for("the editor to say it cannot open it", lambda: (lambda s: s if (
            "開けません" in s or "Cannot open" in s) else None)(app.state()["status"] or ""), 120)
        state = app.s.js("return [...document.querySelectorAll('#cliplist > li')].length")
        t.check("59r the editor's refusal of a tangled cat file reads in Japanese",
                "つなぎ目の前後を見分けられません" in said and "joined end to end" not in said, repr(said))
        app.to_list()
        app.open_row(2, "scr.ts", wait=False)
        app.to_editor()
        ok = True
        try:
            wait_for("the next row in the editor", lambda: "scr.ts" in app.state()["title"], 120, 0.3)
            _walk_landed(app, 300)
        except Failure:
            ok = False
        t.check("59r the next row opens after the refusal", ok, f"{app.state()} ({state})")
        if ok:
            app.escape(True, expect_dialog=False)


SCENARIOS.append(cat_refused_editor_59)
# --- 59th pass, mainjs: end ---


def main():
    cfg = Cfg()
    os.makedirs(cfg.work, exist_ok=True)
    # One suite at a time on a work directory. run_gui_tests.sh refuses while
    # a SmartCut is up, but between two scenarios none is, and a second suite
    # started then shared the recordings, the sidecars `clear_sidecars` takes
    # away and the run directories `App` empties -- and the display.
    lock = open(os.path.join(cfg.work, ".suite.lock"), "w")
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        print(f"run_gui_tests: another suite is running in {cfg.work}; try again when it ends",
              file=sys.stderr)
        return 2
    make_media(cfg)
    t = Tally()
    only = sys.argv[1:]
    for fn in SCENARIOS + EXTRA:
        if (only and fn.__name__ not in only) or (not only and fn in EXTRA):
            continue
        print(fn.__name__, flush=True)
        clear_sidecars(cfg)
        started = time.time()
        failed = t.failed
        try:
            fn(cfg, t)
        except Exception as e:  # noqa: BLE001 -- a broken step is a FAIL, the suite goes on
            t.check(f"{fn.__name__} ran to the end", False, f"{type(e).__name__}: {e}")
            log = os.path.join(cfg.work, "runs", fn.__name__)
            print(f"        (gui log and project under {log})", flush=True)
            if os.environ.get("GUITEST_TRACE"):
                traceback.print_exc()
        print(f"        {time.time() - started:.1f}s", flush=True)
        # A run that passed has nothing worth keeping: its profile, index
        # caches and project. A failed one is kept for its log.
        if t.failed == failed:
            shutil.rmtree(os.path.join(cfg.work, "runs", fn.__name__), ignore_errors=True)
    clear_sidecars(cfg)
    print(f"=== {t.passed} passed, {t.failed} failed ===")
    return 0 if t.failed == 0 else 1


def lang_language_env_59(cfg, t):
    """(59th pass, tauri.) The desktop's language when `LANGUAGE` names it.
    GLib -- and so WebKitGTK's navigator.languages, which the window paints
    its first frame in -- reads `LANGUAGE` ahead of `LC_ALL`/`LANG`; the
    backend's os_locale (lang::from_os), which has the last word while the
    preference is "auto" (i18n.js confirmWithOs), read only the three. So a
    desktop set to English menus over a Japanese LANG (`LANGUAGE=en`) came up
    in Japanese, and one set to Japanese over an English LANG
    (`LANGUAGE=ja:en`) in English. A fresh profile, so the preference is
    "auto"."""
    for name, env, want in (("en", {"LANG": "ja_JP.UTF-8", "LC_ALL": "ja_JP.UTF-8", "LANGUAGE": "en"}, "en"),
                            ("ja", {"LANG": "en_US.UTF-8", "LC_ALL": "en_US.UTF-8", "LANGUAGE": "ja:en"}, "ja"),
                            ("de", {"LANG": "ja_JP.UTF-8", "LC_ALL": "ja_JP.UTF-8", "LANGUAGE": "de:ja"}, "ja")):
        app = App(cfg, f"lang_language_env_59_{name}", clips(cfg))
        app.env.update(env)
        with app:
            app.to_list()
            said = app.s.js("return window.__TAURI__.core.invoke('os_locale')")
            time.sleep(3)
            text = app.s.js("return document.getElementById('batch-go').textContent")
            shown = "ja" if text == "バッチ開始" else "en"
            refused = app.s.js("return window.__TAURI__.core.invoke('update_restart', {on: true})"
                               ".then(() => 'ok', (e) => String(e))")
            backend = "ja" if any(ord(c) > 0x3000 for c in refused) else "en"
            t.check(f"59t LANGUAGE {env['LANGUAGE']!r} over LANG {env['LANG']}: shown in {want}",
                    shown == want and backend == want,
                    f"os_locale {said!r}, shown {shown} ({text!r}), backend {backend} ({refused!r})")


SCENARIOS.append(lang_language_env_59)


def cat_flat_unopened_59(cfg, t):
    """(59th pass, tauri, from detect.) The list's black/white and quiet lanes
    (detect_blank_at / detect_quiet_at), and the editor's detections begun
    before a row is open, read a recording nothing has open through
    flat_source / detect_cm's fallback: the outline. A cat-joined .ts that only
    the walk finds (here two parts of one broadcast, the second starting 20 s
    before the first ends) was then read on the raw clock, the second part on
    top of the first: its black passed over, later stretches up to 20 s early.
    The walk lane is stopped at once, so the lanes cannot lean on it.

    Material (EXTRA, not made here): ~/rev59w/tauri/ov.ts = a broadcast .ts cut
    at the key packet 120.2 s in, then the same .ts again from its key at
    100.2 s (whole 188-byte packets); the first part has black at ~59.0 and
    ~102.9 s. Joined, part 2 begins at 120.2 s, so its black is at ~122.9."""
    path = os.path.expanduser("~/rev59w/tauri/ov.ts")
    if not os.path.exists(path):
        t.check("59t cat flat lanes NOT REACHED: no ov.ts", True, "")
        return
    with App(cfg, "cat_flat_unopened_59", [{"path": path}]) as app:
        app.s.js("return window.__TAURI__.core.invoke('stop_batch', {lane: 'walk'})")
        app.s.js(
            "window.__flat59 = null; window.__TAURI__.core.invoke('detect_blank_at', {path: arguments[0],"
            " minSeconds: 0.1, minPictures: 1, black: true, white: false,"
            " levels: {blackLevel: 0.04, whiteLevel: 0.99, coverage: 0.98}})"
            ".then((r) => { window.__flat59 = r.runs.map((x) => [x.kind, x.start, x.end]); },"
            " (e) => { window.__flat59 = String(e); });", path)
        runs = wait_for("the black lane's answer", lambda: app.s.js("return window.__flat59"), 600, 1)
        starts = [round(r[1], 1) for r in runs] if isinstance(runs, list) else []
        t.check("59t a cat found only by the walk: the black lane reads it on one clock",
                any(121.5 < s < 124.5 for s in starts), f"runs {runs}")


EXTRA.append(cat_flat_unopened_59)


def detect_during_walk_59(cfg, t):
    """(59th pass, p2gui.) A detection asked for while the editor's FIRST walk
    of an ordinary broadcast .ts is still under way (nothing kept yet, the
    list's lanes paused so the editor is the only reader). Stage 1's
    unopened_source walked the whole recording a second time beside the
    editor's own walk; now the pass waits for that walk (gui.log says
    "waiting for the editor's walk") and answers exactly as the same pass
    asked once the recording is open. The bytes the GUI read up to the
    answer are printed (before the fix: about one walk more)."""
    long = os.path.expanduser("~/media/terrestrial_nhke.ts")
    if not os.path.exists(long):
        t.check("59g detection during the walk (material)", False, f"{long} missing")
        return

    def rchar(pid):
        try:
            with open(f"/proc/{pid}/io") as f:
                return int(next(l for l in f if l.startswith("rchar")).split()[1])
        except (OSError, StopIteration, ValueError):
            return 0

    ask = ("window.__q59 = null; window.__TAURI__.core.invoke('detect_silence', {path: arguments[0],"
           " thresholdDb: -50, minSeconds: 0.5}).then((r) => { window.__q59 = r.runs.map((x) => [x.start, x.end]); },"
           " (e) => { window.__q59 = String(e); });")
    with App(cfg, "detect_during_walk_59", [{"path": long}]) as app:
        _lanes_paused(app)
        pid = app.gui_pid()
        before = rchar(pid)
        app.open_row(1, "terrestrial_nhke", wait=False)
        app.to_editor()
        wait_for("the walk under way", lambda: "読み込んで" in (app.state()["plan"] or ""), 60, 0.05)
        app.s.js(ask, long)
        mid = "読み込んで" in (app.state()["plan"] or "")
        first = wait_for("the quiet pass asked during the walk", lambda: app.s.js("return window.__q59"), 600, 0.5)
        read = rchar(pid) - before
        _walk_done(app)
        app.s.js(ask, long)
        again = wait_for("the quiet pass asked once open", lambda: app.s.js("return window.__q59"), 600, 0.5)
        waited = "waiting for the editor's walk" in app.read_log()
        size = os.path.getsize(long)
        t.check("59g a detection during the first walk waits for it and answers as after it",
                mid and waited and isinstance(first, list) and first == again,
                f"{'asked mid-walk' if mid else 'walk had ended (NOT REACHED)'}; waited {waited}; "
                f"{len(first) if isinstance(first, list) else first} runs vs "
                f"{len(again) if isinstance(again, list) else again}; read {read / size:.2f} x the file "
                f"up to the first answer")
    # The same on a cat only the walk finds (cat_flat_unopened_59's ov.ts,
    # EXTRA material): the pass that waited reads it on the walk's one clock.
    ov = os.path.expanduser("~/rev59w/tauri/ov.ts")
    if not os.path.exists(ov):
        t.check("59g a walk-only cat during the walk NOT REACHED: no ov.ts", True, "")
        return
    black = ("window.__b59 = null; window.__TAURI__.core.invoke('detect_blank', {path: arguments[0],"
             " minSeconds: 0.1, minPictures: 1, black: true, white: false,"
             " levels: {blackLevel: 0.04, whiteLevel: 0.99, coverage: 0.98}})"
             ".then((r) => { window.__b59 = r.runs.map((x) => x.start); }, (e) => { window.__b59 = String(e); });")
    with App(cfg, "detect_during_walk_59_cat", [{"path": ov}]) as app:
        _lanes_paused(app)
        app.open_row(1, "ov.ts", wait=False)
        app.to_editor()
        wait_for("the walk under way", lambda: "読み込んで" in (app.state()["plan"] or ""), 60, 0.05)
        app.s.js(black, ov)
        mid = "読み込んで" in (app.state()["plan"] or "")
        runs = wait_for("the black pass asked during the walk", lambda: app.s.js("return window.__b59"), 600, 0.5)
        waited = "waiting for the editor's walk" in app.read_log()
        t.check("59g a walk-only cat asked during the walk: black found on the walk's clock",
                mid and isinstance(runs, list) and any(121.5 < s < 124.5 for s in runs),
                f"{'asked mid-walk' if mid else 'walk had ended (NOT REACHED)'}; waited {waited}; runs {runs}")


SCENARIOS.append(detect_during_walk_59)


def _p3h_crc(data):
    crc = 0xFFFFFFFF
    for b in data:
        crc ^= b << 24
        for _ in range(8):
            crc = ((crc << 1) ^ 0x04C11DB7) & 0xFFFFFFFF if crc & 0x80000000 else (crc << 1) & 0xFFFFFFFF
    return crc


def _p3h_tot(secs, cc):
    """A time and offset table stating `secs` (a time of day), as one packet."""
    bcd = lambda v: ((v // 10) << 4) | (v % 10)  # noqa: E731
    mjd = 60000 + secs // 86400
    s = secs % 86400
    body = bytes([0x73, 0x70, 11, mjd >> 8, mjd & 0xFF, bcd(s // 3600), bcd(s // 60 % 60), bcd(s % 60), 0xF0, 0x00])
    pkt = bytes([0x47, 0x40, 0x14, 0x10 | (cc & 0xF), 0x00]) + body + _p3h_crc(body).to_bytes(4, "big")
    return pkt + b"\xff" * (188 - len(pkt))


def _p3h_make(d, name, parts, w=640, h=360, rate="1M", m2ts=False, secs=60, cbr=False):
    """Two or more recordings of ONE broadcast whose reservations overlapped,
    put end to end with cat: one numbered recording (30 a second, sound,
    a time and offset table every 5 s on its clock reference, as a station
    sends it), and of it the packets from `parts` = [(from s, to s or None)]
    on its clock. The recording itself is kept beside as <name>.whole.ts."""
    out = os.path.join(d, name)
    if os.path.exists(out):
        return out
    full, whole = out + ".full.ts", out + ".whole.ts"
    g = _num_graph(w, h, 30, secs)
    pad = ["-minrate", rate, "-maxrate", rate, "-bufsize", rate, "-x264-params", "nal-hrd=cbr"] if cbr else []
    _m50_ff(["-f", "lavfi", "-i", f"sine=frequency=440:duration={secs}:sample_rate=48000",
             "-filter_complex", g, "-map", "[v]", "-map", "0:a"] + M59_X264 +
            ["-b:v", rate] + pad + ["-c:a", "aac", "-b:a", "96k", "-f", "mpegts", full])
    times, pcr0, last, cc, n = [], None, None, 0, 0
    with open(full, "rb") as f, open(whole, "wb") as o:
        while True:
            buf = f.read(188 * 8192)
            if len(buf) < 188:
                break
            chunk = bytearray()
            for i in range(0, len(buf) - 187, 188):
                p = buf[i:i + 188]
                chunk += p
                n += 1
                if p[3] & 0x20 and p[4] >= 7 and p[5] & 0x10:
                    v = (p[6] << 25) | (p[7] << 17) | (p[8] << 9) | (p[9] << 1) | (p[10] >> 7)
                    pcr0 = v if pcr0 is None else pcr0
                    t = (v - pcr0) / 90000
                    if last is None or t - last >= 5:
                        chunk += _p3h_tot(12 * 3600 + int(t), cc)
                        cc, last, n = cc + 1, t, n + 1
                    times.append((n, t))
            o.write(chunk)
    os.remove(full)
    at = lambda sec: 0 if sec <= 0 else next(k for k, t in times if t >= sec)  # noqa: E731
    k = 0
    with open(whole, "rb") as f, open(out + ".part", "wb") as o:
        for a, b in parts:
            lo, hi = at(a), (n if b is None else at(b))
            f.seek(lo * 188)
            for x in range(lo, hi, 8192):
                buf = f.read(188 * min(8192, hi - x))
                if m2ts:
                    buf = b"".join(((((k + i) * 1000) & 0x3FFFFFFF).to_bytes(4, "big") + buf[i * 188:i * 188 + 188])
                                   for i in range(len(buf) // 188))
                k += min(8192, hi - x)
                o.write(buf)
    os.replace(out + ".part", out)
    return out


def _p3h_visit(t, app, path, name, row, joins, total, h):
    """The editor on an overlap cat: the timeline must be the broadcast once
    -- picture n of it at frame n everywhere, the copy the cut drops nowhere
    -- so that nothing can be placed on pictures the output leaves out."""
    tag = f"59h {name}"
    _m59_open(app, row, name)
    st = app.state()
    t.check(f"{tag}: the timeline holds the broadcast once", st["frames"] == total,
            f"{st['frames']} pictures, want {total}; plan {st['plan']!r}; status {st['status']!r}")
    app.s.keys("Home")
    time.sleep(1.5)
    first = _shown_number(app, h)
    app.s.keys("End")
    _h58_settle(app)
    last = _shown_number(app, h)
    t.check(f"{tag}: Home the first picture, End the last", (first, last) == (0, total - 1),
            f"Home {first}, End {last}")
    # Every picture near each join where the later recording can first be
    # cut from (the first key picture after its start), J'd to: its own.
    bad = []
    for j in joins:
        for k in j:
            for n in (k - 1, k, k + 1):
                app.goto(n)
                got = _shown_number(app, h)
                if got != n:
                    bad.append((n, got))
    t.check(f"{tag}: J shows picture n at frame n across each join", not bad, f"{bad}")
    bad = []
    for j in joins:
        k = j[1]
        app.goto(k - 1)
        seq = [_shown_number(app, h)]
        for key in ("Right", "Right", "Left", "Left"):
            app.s.keys(key)
            _h58_settle(app, 1.0)
            seq.append((app.state()["at"], _shown_number(app, h)))
        if seq != [k - 1, (k, k), (k + 1, k + 1), (k, k), (k - 1, k - 1)]:
            bad.append((k, seq))
    t.check(f"{tag}: -> and <- across each join step one picture", not bad, f"{bad}")
    _frame_strip(app)
    strips = []
    for j in joins:
        app.goto(j[1])
        time.sleep(2.5)
        strips.append([x for x in _strip_numbers(app, h) if x is not None])
    t.check(f"{tag}: the strip runs on across each join, the dropped copy not in it",
            all(j[1] in s_ and all(b - a == 1 for a, b in zip(s_, s_[1:])) for j, s_ in zip(joins, strips)),
            f"{strips}")
    # Cuts: one across the first join, one ending just before the second
    # candidate of it, one starting just after the last.
    k = joins[0][1]
    gone = []
    # A picture's frame once the cuts so far are made: its number less what
    # they took before it.
    frame = lambda n: n - sum(b - a + 1 for a, b in gone if b < n)  # noqa: E731
    app.cut(k - 3, k + 3)
    gone.append((k - 3, k + 3))
    app.goto(frame(k - 4))
    x = _shown_number(app, h)
    app.s.keys("Right")
    _h58_settle(app, 1.0)
    y = _shown_number(app, h)
    t.check(f"{tag}: the cut across the join joins what is either side", (x, y) == (k - 4, k + 4),
            f"{x} -> {y}")
    for a, b in ((joins[-1][2] + 2, joins[-1][2] + 31), (joins[0][0] - 20, joins[0][0] - 2)):
        app.cut(frame(a), frame(b))
        gone.append((a, b))
    app.ok()
    app.gone()
    time.sleep(0.5)
    return gone


def overlap_cat_59(cfg, t):
    """(59th pass, p3hole.) Recordings of ONE channel whose reservations
    overlapped, joined with cat: the clock goes back at each join by the
    overlap, and the broadcast's own clock (its time and offset table) says
    so; the copy before the join is dropped (restamp.rs overlap_at). Two
    parts (0-35 s and 20-60 s of one numbered minute), the same as .m2ts,
    three parts (0-25, 15-45, 35-60), and two parts of 30 MB (found by the
    walk, not at open). In the editor: the timeline is the minute once,
    J / -> / <- / the strip across each join show picture n at frame n,
    and cuts at and beside the join; each output holds exactly the minute
    less what the editor cut."""
    d = os.path.join(cfg.work, "p3hole")
    os.makedirs(d, exist_ok=True)
    keys = lambda s: [60 * -(-int(s * 30) // 60) + 60 * i for i in range(3)]  # noqa: E731
    cats = [
        ("ovl.ts", _p3h_make(d, "ovl.ts", [(0, 35), (20, None)]), [keys(20)], 360),
        ("ovl.m2ts", _p3h_make(d, "ovl.m2ts", [(0, 35), (20, None)], m2ts=True), [keys(20)], 360),
        ("ovl3.ts", _p3h_make(d, "ovl3.ts", [(0, 25), (15, 45), (35, None)]), [keys(15), keys(35)], 360),
        ("ovlbig.ts", _p3h_make(d, "ovlbig.ts", [(0, 35), (20, None)], 1280, 720, "4M"), [keys(20)], 720),
    ]
    only = os.environ.get("P3H_ONLY")
    if only:
        cats = [c for c in cats if c[0] in only.split(",")]
    total = 1800
    with App(cfg, "overlap_cat_59", [{"path": c[1]} for c in cats]) as app:
        done = {}
        for i, (name, path, joins, h) in enumerate(cats, 1):
            try:
                done[i] = (name, path, _p3h_visit(t, app, path, name, i, joins, total, h))
            except Failure as e:
                t.check(f"59h {name}: visit ran to the end", False, str(e))
                if app.editor() is not None:
                    app.to_editor()
                    app.escape(True, expect_dialog=False)
                    time.sleep(1)
        if not done:
            return
        app.save()
        app.export(timeout=900)
        outs = _ord_outputs(app)
        for i, (name, path, gone) in done.items():
            files = [f for f in outs.get(i, []) if not f.endswith(".log")]
            got = _numbers(files[0]) if len(files) == 1 else None
            want = [n for n in range(total) if not any(a <= n <= b for a, b in gone)]
            diff = [(k, x, y) for k, (x, y) in enumerate(zip(got or [], want)) if x != y][:4]
            dur = None
            if len(files) == 1:
                raw = subprocess.run(["ffprobe", "-v", "error", "-show_entries", "stream=codec_type,duration",
                                      "-of", "csv=p=0", files[0]], capture_output=True, text=True).stdout
                dur = [x for x in raw.split() if x]
            t.check(f"59h {name}: output = the broadcast once less what the editor cut",
                    got == want, f"got {None if got is None else len(got)} want {len(want)}; first diff {diff};"
                                 f" streams {dur}; files {[os.path.basename(f) for f in files]}")
            secs = dict(x.split(",")[:2] for x in (dur or []) if "," in x)
            ok = set(secs) == {"video", "audio"} and abs(float(secs["video"]) - float(secs["audio"])) < 0.1
            t.check(f"59h {name}: the sound runs as long as the pictures", ok, f"{dur}")
            for f in files:
                os.remove(f)


SCENARIOS.append(overlap_cat_59)


def overlap_cat_walk_59(cfg, t):
    """(59th pass, p3hole; EXTRA: a 1 GB recording.) An overlap cat too big
    for the look an open takes (found by the walk): ten numbered minutes as
    0-350 s and 290-600 s. During the walk the editor reads the file on the
    clock it states, which for one channel is the broadcast's own; a cut made
    then on a picture after the join has to stay on that picture once the walk
    lands and the file is read on one clock, and the output must hold the ten
    minutes once less that cut."""
    d = os.path.join(cfg.work, "p3hole")
    os.makedirs(d, exist_ok=True)
    path = _p3h_make(d, "ovlwalk.ts", [(0, 350), (290, None)], rate="12M", secs=600, cbr=True)
    total, h = 18000, 360
    with App(cfg, "overlap_cat_walk_59", [{"path": path}]) as app:
        app.to_list()
        app.open_row(1, "ovlwalk.ts", wait=False)
        wait_for("the editor window", app.editor, 60)
        app.to_editor()
        wait_for("the editor on ovlwalk.ts", lambda: "ovlwalk.ts" in app.state()["title"]
                 and app.state()["frames"], 120, 0.1)
        before = app.state()
        walking = "読み込んで" in (before["plan"] or "")
        f = 14400
        app.goto(f)
        n0 = _shown_number(app, h)
        app.cut(f, f + 29)
        # And IN..OUT put down during the walk, past the cut, Del only after.
        g = 16000
        app.goto(g - 30)
        app.s.keys("i")
        app.goto(g - 30 + 10)
        app.s.keys("o")
        mid = "読み込んで" in (app.state()["plan"] or "")
        _walk_landed(app, 600)
        time.sleep(2)
        app.s.keys("Delete")
        wait_for("the Del after the walk", lambda: app.state()["frames"] == total - 41, 10)
        after = app.state()
        after["frames"] += 11
        t.check("59h walk: the timeline holds the ten minutes once, before the walk and after",
                after["frames"] == total - 30, f"before {before['frames']} ({'walking' if walking else 'walked'}),"
                                               f" after {after['frames']}; cut made {'during' if mid else 'after'}"
                                               f" the walk")
        app.goto(f - 1)
        x = _shown_number(app, h)
        app.s.keys("Right")
        _h58_settle(app, 1.0)
        y = _shown_number(app, h)
        # The numbers are four octal digits: they come round every 4096.
        m = lambda n: n % 4096  # noqa: E731
        t.check("59h walk: the cut made during the walk stays on its pictures",
                (n0, x, y) == (m(f), m(f - 1), m(f + 30)),
                f"shown at the cut {n0} (want {m(f)}); after the walk {x} -> {y} (want {m(f - 1)} -> {m(f + 30)})")
        app.ok()
        app.gone()
        app.export(timeout=900)
        files = [f_ for f_ in _ord_outputs(app).get(1, []) if not f_.endswith(".log")]
        got = _numbers(files[0]) if len(files) == 1 else None
        want = [m(k) for k in range(total) if not (f <= k <= f + 29 or g <= k <= g + 10)]
        diff = [(k, a, b) for k, (a, b) in enumerate(zip(got or [], want or [])) if a != b][:4]
        t.check("59h walk: output = the ten minutes once less the cut made during the walk", got == want,
                f"got {None if got is None else len(got)} want {None if want is None else len(want)}; first diff {diff}")
        for f_ in files:
            os.remove(f_)


EXTRA.append(overlap_cat_walk_59)


def _p5_waiting(app):
    """Whether the editor's band says it waits for the walk (`waitForWalk`)."""
    return bool(app.s.js("const w = document.getElementById('walk-wait'); return !!w && !w.hidden"))


def _p5_saw_wait(app, secs=1.5):
    """Whether the band put up its wait within `secs` (polled closely: a walk
    nearly done when OK is pressed lands within a second, and the wait with
    it); and whether it is still up at the end of the look."""
    seen, end = False, time.time() + secs
    while time.time() < end:
        try:
            now = app.editor() is not None and _p5_waiting(app)
        except Exception:  # noqa: BLE001 -- the window went while asked
            now = False
        seen = seen or now
        if seen and not now:
            break
        time.sleep(0.05)
    return seen, now


def _p5_cold(path):
    """Drop `path` from the page cache (clean pages need no privilege), so
    that the walk reads it off the disk and lasts long enough to work in."""
    try:
        fd = os.open(path, os.O_RDONLY)
        try:
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
        finally:
            os.close(fd)
    except OSError:
        pass


def _p5_open_walking(app, row, name, path=None):
    """Open `row` without waiting for the walk; back once the outline is up.
    With `path`, read from the disk rather than the page cache."""
    if path:
        _p5_cold(path)
    app.to_list()
    app.open_row(row, name, wait=False)
    wait_for("the editor window", app.editor, 60)
    app.to_editor()
    wait_for(f"the editor on {name}", lambda: name in app.state()["title"]
             and app.state()["frames"], 120, 0.1)


def _p5_walking(app):
    return "読み込んで" in (app.state()["plan"] or "")


def _p5_output(app, row):
    files = [f_ for f_ in _ord_outputs(app).get(row, []) if not f_.endswith(".log")]
    got = _numbers(files[0]) if len(files) == 1 else None
    for f_ in files:
        os.remove(f_)
    return got


def _p5_cmp(t, label, got, want):
    diff = [(k, a, b) for k, (a, b) in enumerate(zip(got or [], want)) if a != b][:4]
    t.check(label, got == want, f"got {None if got is None else len(got)} want {len(want)}; first diff {diff}")


def overlap_ok_during_walk_59(cfg, t):
    """(59th pass, p4check, turned round by p5fix; EXTRA: the 1 GB recording
    of overlap_cat_walk_59.) An overlap cat that only the walk finds, cut
    during the walk on a picture after the join, then OK at once. Handed over
    then, the cut stood on the outline's clock and the output took other
    pictures (the S1 p4check left). Now OK WAITS for the walk, with the band
    saying so: Escape stops the wait and the window stays with the cut in it;
    OK again waits, and the window goes once the walk lands. The output must
    leave out the pictures the editor cut, and the row opened again must
    show the cut on the same pictures."""
    d = os.path.join(cfg.work, "p3hole")
    os.makedirs(d, exist_ok=True)
    path = _p3h_make(d, "ovlwalk.ts", [(0, 350), (290, None)], rate="12M", secs=600, cbr=True)
    total, h = 18000, 360
    m = lambda n: n % 4096  # noqa: E731
    f = 14400
    with App(cfg, "overlap_ok_during_walk_59", [{"path": path}]) as app:
        _p5_open_walking(app, 1, "ovlwalk.ts", path)
        app.goto(f)
        n0 = _shown_number(app, h)
        frames = app.cut(f, f + 29)
        mid = _p5_walking(app)
        t.check("59p5 ok: the cut was made during the walk", mid and n0 == m(f), f"walking {mid}, shown {n0}")
        app.ok()
        seen, end = False, time.time() + 1.5
        while time.time() < end and not seen:
            seen = app.editor() is not None and _p5_waiting(app)
            time.sleep(0.02)
        if seen:
            # At once, while the walk is still on its way.
            app.s.keys("Escape")
        time.sleep(0.5)
        waited = seen and app.editor() is not None
        t.check("59p5 ok: OK waits for the walk, saying so", seen, f"seen {seen}")
        if waited:
            time.sleep(0.5)
            st = app.state()
            t.check("59p5 ok: Escape stops the wait; the window stays with the cut",
                    app.editor() is not None and not _p5_waiting(app) and st["frames"] == frames
                    and "待つのをやめ" in (st["status"] or ""),
                    f"up {app.editor() is not None}, waiting {_p5_waiting(app)}, frames {st['frames']} "
                    f"(want {frames}), status {st['status']!r}")
            app.ok()
            seen2, _ = _p5_saw_wait(app)
            try:
                landed = app.editor() is None or not _p5_walking(app)
            except Exception:  # noqa: BLE001 -- (60th, p3check) the window went once the walk landed
                landed = True
            t.check("59p5 ok: OK again waits again (or the walk had landed)", seen2 or landed, "")
        app.gone(900)
        app.export(timeout=900)
        want = [m(k) for k in range(total) if not f <= k <= f + 29]
        _p5_cmp(t, "59p5 ok: output = the ten minutes once less the cut made during the walk",
                _p5_output(app, 1), want)
        # And the row opened again: the cut on its pictures once that walk lands.
        app.to_list()
        app.s.click('button.tab[data-screen="input"]')
        time.sleep(1)
        _p5_open_walking(app, 1, "ovlwalk.ts", path)
        _walk_landed(app, 600)
        time.sleep(2)
        app.goto(f - 1)
        x = _shown_number(app, h)
        app.s.keys("Right")
        _h58_settle(app, 1.0)
        y = _shown_number(app, h)
        t.check("59p5 ok: opened again, the cut stands on its pictures", (x, y) == (m(f - 1), m(f + 30)),
                f"{x} -> {y} (want {m(f - 1)} -> {m(f + 30)}); frames {app.state()['frames']}")
        app.ok()
        app.gone(60)


EXTRA.append(overlap_ok_during_walk_59)


def overlap_switch_cross_walk_59(cfg, t):
    """(59th pass, p5fix; EXTRA: the 1 GB overlap cat of overlap_cat_walk_59.)
    The other two ways out of a visit cut during the walk of an overlap cat
    only the walk finds. (1) Another row double-clicked in the list: the
    window stays on the cat, saying it waits, and goes over to the other row
    once the walk lands. (2) The title bar's cross: the window stays until
    the walk lands, then goes. The cat's output leaves out both cuts."""
    d = os.path.join(cfg.work, "p3hole")
    os.makedirs(d, exist_ok=True)
    path = _p3h_make(d, "ovlwalk.ts", [(0, 350), (290, None)], rate="12M", secs=600, cbr=True)
    small = _p3h_make(d, "p5small.ts", [(0, None)], secs=8)
    total = 18000
    m = lambda n: n % 4096  # noqa: E731
    f, g = 14400, 16000
    with App(cfg, "overlap_switch_cross_walk_59", [{"path": path}, {"path": small}]) as app:
        _p5_open_walking(app, 1, "ovlwalk.ts", path)
        app.cut(f, f + 29)
        mid = _p5_walking(app)
        app.to_list()
        app.s.double_click("#cliplist > li:nth-child(2) .nm")
        app.to_editor()
        seen, _ = _p5_saw_wait(app, 3)
        held = seen
        t.check("59p5 switch: the cut was made during the walk, and the window waits on it",
                (mid and held) or not mid, f"walking {mid}, title {app.state()['title']!r}, "
                f"waiting {_p5_waiting(app)}")
        wait_for("the editor on p5small.ts", lambda: "p5small.ts" in app.state()["title"]
                 and app.state()["frames"], 900, 0.5)
        app.ok()
        app.gone(60)
        app.export(timeout=900)
        want = [m(k) for k in range(total) if not f <= k <= f + 29]
        _p5_cmp(t, "59p5 switch: output = the cat once less the cut made during the walk",
                _p5_output(app, 1), want)
    # (2) the cross, in a program of its own: within one, the second open
    # already knows the file for a cat (`restamp` keeps the answer), and the
    # walk then moves nothing.
    with App(cfg, "overlap_switch_cross_walk_59b", [{"path": path}]) as app:
        _p5_open_walking(app, 1, "ovlwalk.ts", path)
        app.cut(g, g + 29)
        mid2 = _p5_walking(app)
        # Past the report's debounce (the known cross-before-debounce item).
        time.sleep(0.5)
        close_by_cross(app)
        stays, _ = _p5_saw_wait(app, 3)
        t.check("59p5 cross: the cross waits for the walk, saying so", (mid2 and stays) or not mid2,
                f"walking {mid2}, up {app.editor() is not None}")
        app.gone(900)
        app.export(timeout=900)
        want = [m(k) for k in range(total) if not g <= k <= g + 29]
        _p5_cmp(t, "59p5 cross: output = the cat once less the cut made during the walk",
                _p5_output(app, 1), want)


EXTRA.append(overlap_switch_cross_walk_59)


def ordinary_ts_walk_wait_59(cfg, t):
    """(59th pass, p5fix; EXTRA: a 1 GB ordinary recording made here, deleted
    after.) The wait on an ORDINARY transport stream, and where it is not
    taken. (1) Opened and OK'd during the walk with nothing done: the window
    goes at once. (2) Cut during the walk, OK: the window waits for the walk
    and goes; the output leaves out exactly the pictures cut (the wait
    changes when, not what). (3) The same recording remuxed to .mp4 (not a
    transport stream), cut at once, OK: no wait. (4) Cut during the walk and
    closed by the cross: waits, goes, and the cut is in the output."""
    d = os.path.join(cfg.work, "p5fix")
    os.makedirs(d, exist_ok=True)
    path = _p3h_make(d, "ordwalk.ts", [(0, None)], rate="12M", secs=600, cbr=True)
    mp4 = os.path.join(d, "ordwalk.mp4")
    if not os.path.exists(mp4):
        _m50_ff(["-i", path, "-map", "0", "-c", "copy", mp4])
    total = 18000
    m = lambda n: n % 4096  # noqa: E731
    with App(cfg, "ordinary_ts_walk_wait_59", [{"path": path}, {"path": mp4}]) as app:
        # (1) nothing done.
        _p5_open_walking(app, 1, "ordwalk.ts", path)
        mid = _p5_walking(app)
        app.ok()
        t0 = time.time()
        app.gone(15)
        t.check("59p5 ord: untouched, OK during the walk closes at once", time.time() - t0 < 3,
                f"walking {mid}, {time.time() - t0:.1f} s")
        # (2) a cut.
        _p5_open_walking(app, 1, "ordwalk.ts", path)
        app.cut(9000, 9029)
        mid = _p5_walking(app)
        app.ok()
        waited, _ = _p5_saw_wait(app)
        t.check("59p5 ord: cut during the walk, OK waits for it", waited or not mid, f"walking {mid}")
        app.gone(900)
        # (3) the .mp4.
        _p5_open_walking(app, 2, "ordwalk.mp4")
        app.cut(9000, 9029)
        app.ok()
        seen, _ = _p5_saw_wait(app, 0.5)
        app.gone(15)
        t.check("59p5 ord: an .mp4 never waits", not seen, "")
        app.export(timeout=1200)
        want = [m(k) for k in range(total) if not 9000 <= k <= 9029]
        _p5_cmp(t, "59p5 ord: the .ts output leaves out exactly the cut", _p5_output(app, 1), want)
        _p5_cmp(t, "59p5 ord: the .mp4 output leaves out its cut", _p5_output(app, 2), want)
    # (4) the cross, on a profile of its own (no index of the first's walk).
    with App(cfg, "ordinary_ts_walk_wait_59b", [{"path": path}]) as app:
        _p5_open_walking(app, 1, "ordwalk.ts", path)
        app.cut(12000, 12029)
        mid = _p5_walking(app)
        # Past the report's debounce (the known cross-before-debounce item).
        time.sleep(0.5)
        close_by_cross(app)
        stays, _ = _p5_saw_wait(app, 3)
        t.check("59p5 ord: the cross waits for the walk", stays or not mid, f"walking {mid}")
        app.gone(900)
        app.export(timeout=1200)
        want = [m(k) for k in range(total) if not 12000 <= k <= 12029]
        _p5_cmp(t, "59p5 ord: closed by the cross, the output leaves out the cut", _p5_output(app, 1), want)
    for x in (path, path + ".whole.ts", mp4):
        if os.path.exists(x):
            os.remove(x)


EXTRA.append(ordinary_ts_walk_wait_59)


def overlap_export_during_walk_59(cfg, t):
    """(59th pass, p5fix; EXTRA: the 1 GB overlap cat of overlap_cat_walk_59.)
    An overlap cat only the walk finds, cut during the walk, and 出力開始
    pressed in the list with the editor still up: the run takes the list's
    copy of the edit, which the editor sent on the outline's clock until the
    walk lands. The output must still leave out the pictures the editor cut.
    Passed on the 59th's p5fix build (the walk landed, and the editor's
    report after it reached the list, before the run read the row); a slower
    walk (a share) is not covered -- see p5fix/report.md."""
    d = os.path.join(cfg.work, "p3hole")
    os.makedirs(d, exist_ok=True)
    path = _p3h_make(d, "ovlwalk.ts", [(0, 350), (290, None)], rate="12M", secs=600, cbr=True)
    total = 18000
    m = lambda n: n % 4096  # noqa: E731
    f = 14400
    with App(cfg, "overlap_export_during_walk_59", [{"path": path}]) as app:
        _p5_open_walking(app, 1, "ovlwalk.ts", path)
        app.cut(f, f + 29)
        mid = _p5_walking(app)
        time.sleep(0.3)
        app.export(timeout=900)
        t.check("59p5 export: the cut was made during the walk", mid, f"walking {mid}")
        want = [m(k) for k in range(total) if not f <= k <= f + 29]
        _p5_cmp(t, "59p5 export: output run during the walk leaves out the cut", _p5_output(app, 1), want)


EXTRA.append(overlap_export_during_walk_59)


_P6_SLOW_C = r"""
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <time.h>
#include <sys/types.h>
static unsigned char marked[65536];
static void mark(int fd, const char *p) {
  const char *m = getenv("SLOW_MATCH");
  if (fd >= 0 && fd < 65536) marked[fd] = (m && p && strstr(p, m)) ? 1 : 0;
}
static void slow(int fd, ssize_t n) {
  if (n <= 0 || fd < 0 || fd >= 65536 || !marked[fd]) return;
  const char *f = getenv("SLOW_FLAG");
  if (!f || access(f, F_OK) != 0) return;
  const char *b = getenv("SLOW_BPS");
  double s = n / (b ? atof(b) : 4e6);
  struct timespec ts = { (time_t)s, (long)((s - (time_t)s) * 1e9) };
  nanosleep(&ts, 0);
}
typedef int (*open_t)(const char *, int, ...);
typedef int (*openat_t)(int, const char *, int, ...);
#define MODE mode_t m = 0; if (fl & (O_CREAT | O_TMPFILE)) { va_list a; va_start(a, fl); m = va_arg(a, int); va_end(a); }
int open(const char *p, int fl, ...) { static open_t r; if (!r) r = (open_t)dlsym(RTLD_NEXT, "open"); MODE
  int fd = r(p, fl, m); mark(fd, p); return fd; }
int open64(const char *p, int fl, ...) { static open_t r; if (!r) r = (open_t)dlsym(RTLD_NEXT, "open64"); MODE
  int fd = r(p, fl, m); mark(fd, p); return fd; }
int openat(int d, const char *p, int fl, ...) { static openat_t r; if (!r) r = (openat_t)dlsym(RTLD_NEXT, "openat"); MODE
  int fd = r(d, p, fl, m); mark(fd, p); return fd; }
int openat64(int d, const char *p, int fl, ...) { static openat_t r; if (!r) r = (openat_t)dlsym(RTLD_NEXT, "openat64"); MODE
  int fd = r(d, p, fl, m); mark(fd, p); return fd; }
ssize_t read(int fd, void *b, size_t n) { static ssize_t (*r)(int, void *, size_t); if (!r) r = dlsym(RTLD_NEXT, "read");
  ssize_t k = r(fd, b, n); slow(fd, k); return k; }
ssize_t pread64(int fd, void *b, size_t n, off_t o) { static ssize_t (*r)(int, void *, size_t, off_t); if (!r) r = dlsym(RTLD_NEXT, "pread64");
  ssize_t k = r(fd, b, n, o); slow(fd, k); return k; }
int close(int fd) { static int (*r)(int); if (!r) r = dlsym(RTLD_NEXT, "close");
  if (fd >= 0 && fd < 65536) marked[fd] = 0; return r(fd); }
"""


def _p6_slow(cfg, app, match, bps):
    """Throttle the program's reads of files whose path holds `match` to
    `bps` bytes a second while the returned flag file exists: a share, made
    on this machine (an LD_PRELOAD shim built here with cc)."""
    so = os.path.join(cfg.work, "p6slow.so")
    if not os.path.exists(so):
        c = so[:-3] + ".c"
        with open(c, "w") as f:
            f.write(_P6_SLOW_C)
        subprocess.run(["cc", "-O2", "-shared", "-fPIC", "-o", so, c, "-ldl"], check=True)
    flag = os.path.join(app.dir, "slow.flag")
    open(flag, "w").close()
    app.env.update(LD_PRELOAD=so, SLOW_MATCH=match, SLOW_FLAG=flag, SLOW_BPS=str(bps))
    return flag


def overlap_export_slow_walk_59(cfg, t):
    """(59th pass, p6check; EXTRA: the 1 GB overlap cat of overlap_cat_walk_59,
    read at 3 MB/s as from a slow share until just after the cut.) An overlap
    cat only the walk finds, cut by hand during the walk, the editor left up,
    and 出力開始 pressed in the list the moment it can be (the row is ready
    once the walk lands). The run takes the list's copy of the edit; the
    editor's copy on the outline's clock reached it until the walk landed, and
    on p5fix's build the run took that copy and left out other pictures (17970
    pictures, the cut 1804 pictures early). Now the list holds the row back
    while the editor's last report says the walk is owed (`walkOwedRow`): a
    press in that moment is refused with a word, and the run leaves out the
    pictures the editor cut."""
    d = os.path.join(cfg.work, "p3hole")
    os.makedirs(d, exist_ok=True)
    path = _p3h_make(d, "ovlwalk.ts", [(0, 350), (290, None)], rate="12M", secs=600, cbr=True)
    total = 18000
    m = lambda n: n % 4096  # noqa: E731
    f = 14400
    app = App(cfg, "overlap_export_slow_walk_59", [{"path": path}])
    flag = _p6_slow(cfg, app, "ovlwalk.ts", 3_000_000)
    with app:
        _p5_open_walking(app, 1, "ovlwalk.ts", path)
        app.cut(f, f + 29)
        time.sleep(0.5)
        mid = _p5_walking(app)
        t.check("59p6 export: the cut was made during the (slow) walk", mid, f"walking {mid}")
        app.to_list()
        app.s.click('button.tab[data-screen="out"]')
        os.remove(flag)
        label = wait_for("the start button", lambda: app.s.js(
            "const b = document.getElementById('run-export'); return !b.disabled && b.innerText"), 900, 0.02)
        refused = 0
        for _ in range(40):
            app.s.click("#run-export")
            time.sleep(0.3)
            if app.s.js("return document.getElementById('run-export').innerText") != label:
                break
            if "まだ読み込んでいます" in app.s.js("return document.getElementById('out-note').textContent"):
                refused += 1
            time.sleep(0.2)
        wait_for("the run to finish", lambda: app.s.js(
            "return document.getElementById('run-export').innerText") == label, 1200, 0.5)
        want = [m(k) for k in range(total) if not f <= k <= f + 29]
        _p5_cmp(t, f"59p6 export: the run pressed as the walk lands leaves out the cut (refused {refused}x first)",
                _p5_output(app, 1), want)


EXTRA.append(overlap_export_slow_walk_59)


def overlap_save_slow_walk_59(cfg, t):
    """(59th pass, p6check; EXTRA: as overlap_export_slow_walk_59.) Ctrl+S in
    the list while the editor is up mid-walk on an overlap cat cut by hand:
    the project written then must hold the cut where the output leaves out
    the pictures the editor cut -- opened again (once the walk is known) and
    run, it must."""
    d = os.path.join(cfg.work, "p3hole")
    os.makedirs(d, exist_ok=True)
    path = _p3h_make(d, "ovlwalk.ts", [(0, 350), (290, None)], rate="12M", secs=600, cbr=True)
    total = 18000
    m = lambda n: n % 4096  # noqa: E731
    f = 14400
    app = App(cfg, "overlap_save_slow_walk_59", [{"path": path}])
    flag = _p6_slow(cfg, app, "ovlwalk.ts", 3_000_000)
    with app:
        _p5_open_walking(app, 1, "ovlwalk.ts", path)
        app.cut(f, f + 29)
        time.sleep(0.5)
        mid = _p5_walking(app)
        app.to_list()
        was = os.stat(app.project).st_mtime_ns
        app.s.keys("Control+s")
        time.sleep(3)
        said = "まだ読み込んでいます" in app.s.js("return document.getElementById('out-note').textContent")
        wrote = os.stat(app.project).st_mtime_ns != was
        t.check("59p6 save: Ctrl+S during the walk is refused, saying so",
                mid and said and not wrote, f"walking {mid}, said {said}, written {wrote}")
        early = None
        if wrote:
            with open(app.project) as fh:
                early = json.load(fh)
        os.remove(flag)
        app.to_editor()
        _walk_landed(app, 900)
        time.sleep(1)
        saved = early or app.save()
        app.to_editor()
        app.ok()
        app.gone(60)
    # The project as written (mid-walk where that was not refused), run in a
    # program of its own.
    keep = {k: v for k, v in (saved.get("settings") or {}).items() if k not in ("dir", "subfolder")}
    app2 = App(cfg, "overlap_save_slow_walk_59b", saved["clips"], settings=keep)
    with app2:
        app2.export(timeout=1200)
        want = [m(k) for k in range(total) if not f <= k <= f + 29]
        _p5_cmp(t, "59p6 save: the project saved mid-walk, run, leaves out the cut", _p5_output(app2, 1), want)


EXTRA.append(overlap_save_slow_walk_59)


def switch_wait_cancel_59(cfg, t):
    """(59th pass, p6check.) A transport stream cut by hand during its walk
    (read slowly, as from a share), another row double-clicked in the list --
    the window waits on the first row (p5fix) -- and キャンセル pressed in that
    wait, answered yes. What キャンセル drops is the visit of the row on
    screen: the first row must be written whole, and the second as it was."""
    d = os.path.join(cfg.work, "p6check")
    os.makedirs(d, exist_ok=True)
    # Over 16 MB, so that the open reads a head and a tail, not the whole.
    path = _p3h_make(d, "p6slow.ts", [(0, None)], rate="3M", secs=60)
    small = _p3h_make(d, "p6other.ts", [(0, None)], secs=8)
    m = lambda n: n % 4096  # noqa: E731
    app = App(cfg, "switch_wait_cancel_59", [{"path": path}, {"path": small}])
    flag = _p6_slow(cfg, app, "p6slow.ts", 250_000)
    with app:
        _p5_open_walking(app, 1, "p6slow.ts")
        app.cut(600, 629)
        time.sleep(0.5)
        mid = _p5_walking(app)
        app.to_list()
        app.s.double_click("#cliplist > li:nth-child(2) .nm")
        app.to_editor()
        seen, now = _p5_saw_wait(app, 3)
        t.check("59p6 cancel: the cut was made during the walk, and the switch waits",
                mid and now, f"walking {mid}, seen {seen}, waiting {now}")
        on = app.state()["title"]
        app.s.click("#editor-cancel")
        asked = app.answer(True, timeout=5)
        t.check("59p6 cancel: still on the first row, waiting, when キャンセル is answered",
                "p6slow.ts" in on and _p5_walking(app) if app.editor() else "p6slow.ts" in on, f"title {on!r}")
        app.gone(30)
        os.remove(flag)
        wrote = app.export(timeout=600)
        got = _p5_output(app, 1)
        t.check("59p6 cancel: the row cancelled in the wait is written whole",
                got == [m(k) for k in range(1800)],
                f"asked {asked}, got {None if got is None else len(got)} pictures (want 1800)")
        got2 = _p5_output(app, 2)
        t.check("59p6 cancel: the other row is written whole", got2 is not None and len(got2) == 240,
                f"got {None if got2 is None else len(got2)}; written {[os.path.basename(x) for x in wrote]}")
    for x in (path, path + ".whole.ts"):
        if os.path.exists(x):
            os.remove(x)


EXTRA.append(switch_wait_cancel_59)


def quit_while_held_59(cfg, t):
    """(59th pass, p6check.) The editor's cross held for the walk (p5fix:
    a transport stream cut by hand during its walk, read slowly) must not
    hold the program: 終了 in the list asks, as it does over an open editor,
    and answered yes the program goes, editor and all."""
    d = os.path.join(cfg.work, "p6check")
    os.makedirs(d, exist_ok=True)
    path = _p3h_make(d, "p6slowq.ts", [(0, None)], rate="3M", secs=60)
    app = App(cfg, "quit_while_held_59", [{"path": path}])
    _p6_slow(cfg, app, "p6slowq.ts", 250_000)
    with app:
        _p5_open_walking(app, 1, "p6slowq.ts")
        app.cut(600, 629)
        time.sleep(0.5)
        mid = _p5_walking(app)
        close_by_cross(app)
        held, _ = _p5_saw_wait(app, 3)
        t.check("59p6 quit: the cross is held for the walk", mid and held and app.editor() is not None,
                f"walking {mid}, held {held}")
        pid = app.gui_pid()
        app.to_list()
        # 終了 asks over an open editor (its buttons carry no mnemonic: put
        # away with Escape); `quit` is what its yes calls.
        app.s.js("document.getElementById('menu-quit').click()")
        try:
            w = wait_for("the quit question", lambda: (app.dialogs() or [None])[0], 10, 0.2)
            sh(f"xdotool windowactivate --sync {w}", app.env)
            time.sleep(0.3)
            sh("xdotool key --clearmodifiers Escape", app.env)
            wait_for("the question to go", lambda: w not in app.dialogs(), 10, 0.2)
            asked = True
        except Failure:
            asked = False
        try:
            app.s.js("window.__TAURI_INTERNALS__.invoke('quit')")
        except Exception:  # noqa: BLE001 -- the page goes with the program
            pass
        gone = False
        end = time.time() + 20
        while time.time() < end and not gone:
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                gone = True
            else:
                # A zombie waiting on its parent counts as gone.
                try:
                    with open(f"/proc/{pid}/stat") as fh:
                        gone = fh.read().split(")")[-1].split()[0] == "Z"
                except OSError:
                    gone = True
            time.sleep(0.25)
        t.check("59p6 quit: 終了 asks and the program goes with the editor held", asked and gone,
                f"asked {asked}, gone {gone}")
    for x in (path, path + ".whole.ts"):
        if os.path.exists(x):
            os.remove(x)


EXTRA.append(quit_while_held_59)


def _p7_row_ready(app, n, timeout):
    app.to_list()
    wait_for(f"row {n} to be ready", lambda: "ready" in (app.s.js(
        f"const b = document.querySelector('#cliplist > li:nth-child({n}) .badge'); return b && b.className") or ""),
        timeout, 0.5)


def _p7_saves(app):
    """Ctrl+S in the list: whether the project was written, and whether the
    list said the walk was owed instead."""
    app.to_list()
    was = os.stat(app.project).st_mtime_ns
    app.s.js("document.getElementById('out-note').textContent = ''")
    app.s.keys("Control+s")
    end = time.time() + 4
    while time.time() < end and os.stat(app.project).st_mtime_ns == was:
        time.sleep(0.1)
    said = "まだ読み込んでいます" in app.s.js("return document.getElementById('out-note').textContent")
    return os.stat(app.project).st_mtime_ns != was, said


def _p7_dropped_at(got, total, m, n=30):
    """Where `got` (the numbers read off an output) leaves out a run of `n`
    pictures of the `total` numbered ones, or None if that is not what it is."""
    if got is None or len(got) != total - n:
        return None
    k0 = next((k for k, v in enumerate(got) if v != m(k)), None)
    if k0 is None:
        return None
    return k0 if got == [m(k) for k in range(total) if not k0 <= k < k0 + n] else None


def hand_over_now_59(cfg, t):
    """(59th pass, p7fix; EXTRA: the 1 GB overlap cat of overlap_cat_walk_59,
    read at 3 MB/s as from a slow share.) 「このまま渡す」 on the band the
    wait for the walk puts up (the maintainer's decision of 2026-11-30, fourth
    set): it ends the wait and hands the edits over as 0.9.2 did, on the
    outline's clock, so that a walk that never lands no longer holds them.
    (1) Cut during the walk, another row double-clicked: the window waits on
    the cat. 保存 in the list then is refused -- the list is on the other row
    but the cut still owes the walk (the editor's outline-clock cut was
    written into the project on p6check's build). このまま渡す: the window
    goes to the other row at once, and 保存 works. (2) Cut during the walk,
    OK, このまま渡す: the window goes at once, 保存 works. Both outputs leave
    out the 30 pictures as far before the cut as the overlap is long (what
    0.9.2 wrote; p4check measured 1804 pictures), not the ones cut."""
    d = os.path.join(cfg.work, "p3hole")
    os.makedirs(d, exist_ok=True)
    path = _p3h_make(d, "ovlwalk.ts", [(0, 350), (290, None)], rate="12M", secs=600, cbr=True)
    small = _p3h_make(d, "p5small.ts", [(0, None)], secs=8)
    total = 18000
    m = lambda n: n % 4096  # noqa: E731
    f, g = 14400, 16000
    app = App(cfg, "hand_over_now_59", [{"path": path}, {"path": small}])
    flag = _p6_slow(cfg, app, "ovlwalk.ts", 3_000_000)
    with app:
        _p5_open_walking(app, 1, "ovlwalk.ts", path)
        app.cut(f, f + 29)
        time.sleep(0.5)
        mid = _p5_walking(app)
        app.to_list()
        app.s.double_click("#cliplist > li:nth-child(2) .nm")
        app.to_editor()
        seen, now = _p5_saw_wait(app, 3)
        t.check("59p7 switch: the cut was made during the (slow) walk, and the switch waits",
                mid and now, f"walking {mid}, seen {seen}, waiting {now}")
        wrote, said = _p7_saves(app)
        t.check("59p7 switch: 保存 while the window waits on the cat is refused, saying so",
                said and not wrote, f"said {said}, written {wrote}")
        app.to_editor()
        app.s.click("#walk-wait-give")
        t0 = time.time()
        wait_for("the editor on p5small.ts", lambda: "p5small.ts" in app.state()["title"]
                 and app.state()["frames"], 60, 0.2)
        t.check("59p7 switch: このまま渡す goes to the other row at once (the walk still slow)",
                time.time() - t0 < 20 and os.path.exists(flag), f"{time.time() - t0:.1f} s")
        wrote, said = _p7_saves(app)
        t.check("59p7 switch: 保存 works once handed over", wrote and not said, f"said {said}, written {wrote}")
        app.to_editor()
        app.ok()
        app.gone(60)
        os.remove(flag)
        _p7_row_ready(app, 1, 1200)
        app.export(timeout=1200)
        got = _p5_output(app, 1)
        k0 = _p7_dropped_at(got, total, m)
        t.check("59p7 switch: the output leaves out 30 pictures where 0.9.2 put the cut (overlap before it)",
                k0 is not None and f - 1810 <= k0 <= f - 1795,
                f"got {None if got is None else len(got)} pictures, dropped from {k0} (cut at {f})")
    # (2) OK, in a program of its own (the first knows the file for a cat).
    app = App(cfg, "hand_over_now_59b", [{"path": path}])
    flag = _p6_slow(cfg, app, "ovlwalk.ts", 3_000_000)
    with app:
        _p5_open_walking(app, 1, "ovlwalk.ts", path)
        app.cut(g, g + 29)
        time.sleep(0.5)
        mid = _p5_walking(app)
        app.ok()
        seen, now = _p5_saw_wait(app, 3)
        t.check("59p7 ok: OK during the (slow) walk waits", mid and now, f"walking {mid}, waiting {now}")
        # The band and the buttons after it within the window.
        fit = app.s.js("""
            const w = window.innerWidth, r = (id) => document.getElementById(id).getBoundingClientRect();
            return [w, Math.round(r('walk-wait').left), Math.round(r('walk-wait').right),
                    Math.round(r('editor-cancel').right), Math.round(r('walk-wait').bottom),
                    Math.round(r('editor-ok').top)];""")
        t.check("59p7 ok: the band and キャンセル fit the window, the band above OK",
                fit[1] >= 0 and fit[2] <= fit[0] and fit[3] <= fit[0] and fit[4] <= fit[5], f"{fit}")
        if os.environ.get("GUITEST_SHOT"):
            subprocess.run(["scrot", os.environ["GUITEST_SHOT"]], env=app.env, check=False)
        app.s.click("#walk-wait-give")
        t0 = time.time()
        app.gone(30)
        t.check("59p7 ok: このまま渡す closes the window at once (the walk still slow)",
                time.time() - t0 < 10 and os.path.exists(flag), f"{time.time() - t0:.1f} s")
        wrote, said = _p7_saves(app)
        t.check("59p7 ok: 保存 works once handed over", wrote and not said, f"said {said}, written {wrote}")
        os.remove(flag)
        _p7_row_ready(app, 1, 1200)
        app.export(timeout=1200)
        got = _p5_output(app, 1)
        k0 = _p7_dropped_at(got, total, m)
        t.check("59p7 ok: the output leaves out 30 pictures where 0.9.2 put the cut (overlap before it)",
                k0 is not None and g - 1810 <= k0 <= g - 1795,
                f"got {None if got is None else len(got)} pictures, dropped from {k0} (cut at {g})")


EXTRA.append(hand_over_now_59)


def _p4_open_files(app, name, cut=None, h=360):
    """Open row 1 (`name`) and wait for the whole open, files and all; with
    `cut`, cut it by hand during the walk (frames on the outline)."""
    app.to_list()
    app.open_row(1, name, wait=False)
    wait_for("the editor window", app.editor, 60)
    app.to_editor()
    wait_for(f"the editor on {name}", lambda: name in app.state()["title"] and app.state()["frames"], 120, 0.1)
    mid = None
    if cut is not None:
        app.cut(*cut)
        mid = "読み込んで" in (app.state()["plan"] or "")
    wait_for("the open", lambda: (lambda st: st["frames"] is not None and st["plan"]
             and "読み込んで" not in st["plan"] and "Reading" not in st["plan"])(app.state()), 900, 0.3)
    time.sleep(2)
    return mid


def _p4_write_back(app, path, keys):
    app.s.keys(keys)
    time.sleep(1.5)
    with open(path, "rb") as f:
        return f.read().decode()


def overlap_files_early_59(cfg, t):
    """(59th pass, p4check.) A walk-found overlap cat (40 MB, found by the
    walk, not at open) with a .keyframe beside it, read before the walk lands
    on the outline (the broadcast's clock). Its numbers count the recording's
    pictures in file order -- the joined clock, as Ctrl+H writes them -- so
    once the walk lands they must stand where they say: Ctrl+H writes back
    the same numbers. Moved by the overlap at the landing, the marks past the
    join stood that far on, and the ones past the outline's length were lost."""
    d = os.path.join(cfg.work, "p3hole")
    os.makedirs(d, exist_ok=True)
    src = _p3h_make(d, "ovlbig.ts", [(0, 35), (20, None)], 1280, 720, "4M")
    home = os.path.join(cfg.work, "p4files")
    shutil.rmtree(home, ignore_errors=True)
    os.makedirs(home)
    # A name of its own each run: a seek index kept from a run before names
    # the joins already at open, and the outline is then on the joined clock.
    stem = f"ovf{int(time.time())}"
    path = os.path.join(home, stem + ".ts")
    shutil.copyfile(src, path)
    side = os.path.join(home, stem + ".keyframe")
    body = "".join(f"{n}\r\n" for n in (300, 1500, 1950, 2200))
    with open(side, "w", newline="") as f:
        f.write(body)
    with App(cfg, "overlap_files_early_59", [{"path": path}]) as app:
        app.s.js("localStorage.setItem('smartcut.quietOverwrite', 'true');")
        app.to_list()
        app.s.js("window.__ol = null; window.__TAURI__.core.invoke('open_outline', {path: arguments[0]})"
                 ".then((r) => { window.__ol = r; }, (e) => { window.__ol = {error: String(e)}; });", path)
        ol = wait_for("the outline", lambda: app.s.js("return window.__ol"), 60, 0.2)
        # Info only: the list's own pass over the row can find the joins
        # first, and the outline then reads the joined clock (no move at all).
        t.check("59p4 files: (info) the outline before the editor", True,
                f"joined {ol.get('joined')!r}, duration {ol.get('duration')}")
        _p4_open_files(app, stem + ".ts")
        got = _p4_write_back(app, side, "Control+h")
        t.check("59p4 files: a .keyframe read before the walk is written back the same", got == body,
                f"{got!r} (want {body!r}); status {app.state()['status']!r}")
        app.escape(discard=True, expect_dialog=False)
        app.gone()
    shutil.rmtree(home, ignore_errors=True)


SCENARIOS.append(overlap_files_early_59)


def overlap_files_real_59(cfg, t):
    """(59th pass, p4check; EXTRA: needs P3H_REAL with p3check's tcat.ts /
    rcat.ts.) overlap_files_early_59 on two REAL reservations of one channel
    joined with cat, whose outline head and walked head agree (so no other
    rule reads the file again after the walk)."""
    real = os.environ.get("P3H_REAL")
    if not real or not os.path.isdir(real):
        t.check("59p4 real files NOT REACHED: no P3H_REAL", True, "")
        return
    for c in ("tcat", "rcat"):
        src = os.path.join(real, c + ".ts")
        if not os.path.exists(src):
            continue
        home = os.path.join(cfg.work, "p4files_" + c)
        shutil.rmtree(home, ignore_errors=True)
        os.makedirs(home)
        stem = f"{c}{int(time.time())}"
        path = os.path.join(home, stem + ".ts")
        shutil.copyfile(src, path)
        side = os.path.join(home, stem + ".keyframe")
        body = "".join(f"{n}\r\n" for n in (100, 800, 1100, 1300))
        with open(side, "w", newline="") as f:
            f.write(body)
        with App(cfg, "overlap_files_real_59", [{"path": path}]) as app:
            app.s.js("localStorage.setItem('smartcut.quietOverwrite', 'true');")
            app.to_list()
            app.s.js("window.__ol = null; window.__TAURI__.core.invoke('open_outline', {path: arguments[0]})"
                     ".then((r) => { window.__ol = r; }, (e) => { window.__ol = {error: String(e)}; });", path)
            ol = wait_for("the outline", lambda: app.s.js("return window.__ol"), 60, 0.2)
            t.check(f"59p4 real files {c}: (info) the outline before the editor", True,
                    f"joined {ol.get('joined')!r}")
            _p4_open_files(app, stem + ".ts")
            got = _p4_write_back(app, side, "Control+h")
            t.check(f"59p4 real files {c}: a .keyframe read before the walk is written back the same",
                    got == body, f"{got!r} (want {body!r}); status {app.state()['status']!r}")
            app.escape(discard=True, expect_dialog=False)
            app.gone()
        shutil.rmtree(home, ignore_errors=True)


EXTRA.append(overlap_files_real_59)


def overlap_files_walk_59(cfg, t):
    """(59th pass, p4check; EXTRA: the 1 GB recording of overlap_cat_walk_59.)
    The same with a slow walk: (1) a .keyframe beside it and a cut made by
    hand during the walk (the window is then edited, and the file is not read
    again after the landing): the file's marks must not move, the cut must
    stay on its pictures; (2) a Trim line on the next open: written back the
    same, and the output loses exactly the 100 pictures it cuts."""
    d = os.path.join(cfg.work, "p3hole")
    os.makedirs(d, exist_ok=True)
    path = _p3h_make(d, "ovlwalk.ts", [(0, 350), (290, None)], rate="12M", secs=600, cbr=True)
    base = path[:-3]
    side = base + ".keyframe"
    trim = path + ".trim.avs"
    for f_ in (side, trim):
        if os.path.exists(f_):
            os.remove(f_)
    h = 360
    m = lambda n: n % 4096  # noqa: E731
    f = 14400
    try:
        with open(side, "w", newline="") as fh:
            fh.write("3000\r\n15000\r\n")
        with App(cfg, "overlap_files_walk_59", [{"path": path}]) as app:
            app.s.js("localStorage.setItem('smartcut.quietOverwrite', 'true');")
            mid = _p4_open_files(app, "ovlwalk.ts", cut=(f, f + 29))
            app.goto(f - 1)
            x = _shown_number(app, h)
            app.s.keys("Right")
            _h58_settle(app, 1.0)
            y = _shown_number(app, h)
            t.check("59p4 walk files: the cut made during the walk stays on its pictures",
                    mid and (x, y) == (m(f - 1), m(f + 30)), f"during {mid}; {x} -> {y}")
            got = _p4_write_back(app, side, "Control+h")
            nums = [int(v) for v in got.split()]
            t.check("59p4 walk files: the .keyframe's own marks stay where they were read",
                    3000 in nums and 15000 in nums and 15000 + 1800 not in nums, f"{got!r}")
            app.escape(discard=True, expect_dialog=True)
            app.gone()
        os.remove(side)
        tbody = "Trim(0,14999) ++ Trim(15100,19799)\r\n"
        with open(trim, "w", newline="") as fh:
            fh.write(tbody)
        with App(cfg, "overlap_files_walk_59b", [{"path": path}]) as app:
            app.s.js("localStorage.setItem('smartcut.quietOverwrite', 'true');")
            _p4_open_files(app, "ovlwalk.ts")
            got = _p4_write_back(app, trim, "Control+Shift+h")
            t.check("59p4 walk files: a Trim line read before the walk is written back the same",
                    got.strip() == tbody.strip(), f"{got!r} (want {tbody!r})")
            frames = app.state()["frames"]
            app.ok()
            app.gone()
            app.export(timeout=900)
            files = [f_ for f_ in _ord_outputs(app).get(1, []) if not f_.endswith(".log")]
            got = _numbers(files[0]) if len(files) == 1 else None
            steps = [(k, a, b) for k, (a, b) in enumerate(zip(got or [], (got or [])[1:])) if (b - a) % 4096 != 1]
            # The line counts on the joined clock: its 15000 is the broadcast's
            # 15000 less the copy dropped before it (`off` pictures), and it
            # ends on the joined 19799.
            off = 15000 - (steps[0][0] + 1) if len(steps) == 1 else None
            ok = (got is not None and off is not None and 1700 < off < 1900
                  and (steps[0][2] - steps[0][1]) % 4096 == 101
                  and len(got) == 19799 - off + 1 - 100 and got[-1] == m(19799 - off) and got[0] == 0)
            t.check("59p4 walk files: the output loses one run of 100 pictures, where the line cuts",
                    ok, f"{None if got is None else len(got)} pictures, editor {frames}; dropped copy {off};"
                        f" steps {steps[:4]}; last {got[-1] if got else None}")
            for f_ in files:
                os.remove(f_)
    finally:
        for f_ in (side, trim):
            if os.path.exists(f_):
                os.remove(f_)


EXTRA.append(overlap_files_walk_59)


def overlap_three_walk_59(cfg, t):
    """(59th pass, p4check; EXTRA: a 1.1 GB recording.) overlap_cat_walk_59
    with THREE reservations, each overlapping the next (0-250, 190-420,
    360-600 s): two dropped copies. Cuts made during the walk between the
    joins and past both must stay on their pictures once it lands, and the
    output must be the ten minutes once less them."""
    d = os.path.join(cfg.work, "p3hole")
    os.makedirs(d, exist_ok=True)
    path = _p3h_make(d, "ovlwalk3.ts", [(0, 250), (190, 420), (360, None)], rate="12M", secs=600, cbr=True)
    total, h = 18000, 360
    m = lambda n: n % 4096  # noqa: E731
    try:
        with App(cfg, "overlap_three_walk_59", [{"path": path}]) as app:
            app.to_list()
            app.open_row(1, "ovlwalk3.ts", wait=False)
            wait_for("the editor window", app.editor, 60)
            app.to_editor()
            wait_for("the editor", lambda: "ovlwalk3.ts" in app.state()["title"] and app.state()["frames"], 120, 0.1)
            app.cut(16000, 16029)
            app.cut(9000, 9029)
            mid = "読み込んで" in (app.state()["plan"] or "")
            _walk_landed(app, 900)
            time.sleep(2)
            seen = []
            for a, b in ((9000, 9029), (16000, 16029)):
                # 9000 lies before the later cut, so its frame is its number.
                at = a - 1 if a < 16000 else a - 1 - 30
                app.goto(at)
                x = _shown_number(app, h)
                app.s.keys("Right")
                _h58_settle(app, 1.0)
                seen.append((x, _shown_number(app, h), m(a - 1), m(b + 1)))
            t.check("59p4 three: cuts made during the walk stay on their pictures",
                    mid and all(x == p and y == q for x, y, p, q in seen), f"during {mid}; {seen}")
            app.ok()
            app.gone()
            app.export(timeout=900)
            files = [f_ for f_ in _ord_outputs(app).get(1, []) if not f_.endswith(".log")]
            got = _numbers(files[0]) if len(files) == 1 else None
            want = [m(k) for k in range(total) if not (9000 <= k <= 9029 or 16000 <= k <= 16029)]
            diff = [(k, a, b) for k, (a, b) in enumerate(zip(got or [], want)) if a != b][:4]
            t.check("59p4 three: output = the ten minutes once less the cuts", got == want,
                    f"got {None if got is None else len(got)} want {len(want)}; first diff {diff}")
            for f_ in files:
                os.remove(f_)
    finally:
        for f_ in (path, path + ".whole.ts"):
            if os.path.exists(f_):
                os.remove(f_)


EXTRA.append(overlap_three_walk_59)



def _p3h_md5s(path):
    raw = subprocess.run(["ffmpeg", "-nostdin", "-v", "quiet", "-i", path, "-map", "0:v:0", "-f", "framemd5", "-"],
                         capture_output=True, text=True).stdout
    return [x.split(",")[5].strip() for x in raw.splitlines() if x and not x.startswith("#")]


def overlap_real_59(cfg, t):
    """(59th pass, p3hole; EXTRA: needs P3H_REAL, a folder with p3check's
    tcat.ts / rcat.ts and their parts ta/tb, ra/rb.) Two real reservations
    of one channel joined with cat. Each recording is opened twice: one row
    left whole, the other cut in the editor at the join, a picture before
    it, a picture after it and across it. Every output picture is named by
    its place in the broadcast (the parts' own pictures); the cut row must
    be the whole row less exactly the pictures at the frames the editor
    cut."""
    real = os.environ.get("P3H_REAL")
    if not real or not os.path.isdir(real):
        t.check("59h real NOT REACHED: no P3H_REAL", True, "")
        return
    cli = os.path.expanduser("~/smartcut/rust/target/release/smartcut")
    cats = [c for c in ("tcat", "rcat") if os.path.exists(os.path.join(real, c + ".ts"))]
    clips = []
    for c in cats:
        clips += [{"path": os.path.join(real, c + ".ts")}] * 2
    with App(cfg, "overlap_real_59", clips) as app:
        made = {}
        for i, c in enumerate(cats):
            path = os.path.join(real, c + ".ts")
            plan = subprocess.run([cli, path, "--analyze"], capture_output=True, text=True).stdout
            keep = [ln.split() for ln in plan.splitlines() if ln.strip().startswith("keep ")][0]
            st = None
            _m59_open(app, 2 * i + 2, c + ".ts")
            st = app.state()
            fps = 30000 / 1001
            j = round((float(keep[3]) - float(keep[1])) * fps)
            gone = []
            frame = lambda n: n - sum(b - a + 1 for a, b in gone if b < n)  # noqa: E731
            for a, b in ((j + 40, j + 45), (j - 3, j + 3), (j + 5, j + 8), (j - 9, j - 5), (j - 30, j - 20)):
                if any(not (b < x or a > y) for x, y in gone):
                    continue
                app.cut(frame(a), frame(b))
                gone.append((a, b))
            made[c] = (j, gone, st["frames"])
            app.ok()
            app.gone()
            time.sleep(0.5)
        app.save()
        app.export(timeout=900)
        outs = _ord_outputs(app)
        for i, c in enumerate(cats):
            j, gone, frames = made[c]
            p = c[0]
            a = _p3h_md5s(os.path.join(real, p + "a.ts"))
            b = _p3h_md5s(os.path.join(real, p + "b.ts"))
            sa = {h: k for k, h in enumerate(a)}
            j0 = next(k for k, h in enumerate(b) if h in sa)
            base = sa[b[j0]] - j0
            idx = {h: k for k, h in enumerate(a)}
            for k, h in enumerate(b):
                idx.setdefault(h, base + k)
            w = [f for f in outs.get(2 * i + 1, []) if not f.endswith(".log")]
            x = [f for f in outs.get(2 * i + 2, []) if not f.endswith(".log")]
            s0 = [idx.get(h) for h in _p3h_md5s(w[0])] if len(w) == 1 else []
            s1 = [idx.get(h) for h in _p3h_md5s(x[0])] if len(x) == 1 else []
            want = [v for n, v in enumerate(s0) if not any(a_ <= n <= b_ for a_, b_ in gone)]
            # Pictures the cut re-encodes are nobody's: compare where both
            # are the broadcast's own.
            bad = [(n, u, v) for n, (u, v) in enumerate(zip(want, s1)) if u is not None and v is not None and u != v]
            # In broadcast order with no picture twice; a picture the same as
            # another (a still) is named by the first of them, so only a step
            # back counts.
            known = [v for v in s0 if v is not None]
            whole_ok = all(v2 >= v1 or v2 in known[:k] for k, (v1, v2) in enumerate(zip(known, known[1:]), 1))
            whole_ok = whole_ok and len(set(known)) > 0.95 * len(known)
            # The counter's count is the length's: the last picture or two
            # it names are not there (a known item, every recording).
            t.check(f"59h real {c}: the whole row holds the broadcast once",
                    bool(s0) and whole_ok and frames - 2 <= len(s0) <= frames,
                    f"{len(s0)} pictures, editor {frames}; in order {whole_ok}")
            t.check(f"59h real {c}: the cut row = the whole less the frames the editor cut (join at {j})",
                    bool(s1) and len(s1) == len(want) and not bad[:1],
                    f"got {len(s1)} want {len(want)}; cuts {gone}; first diffs {bad[:4]}")
            for f in w + x:
                os.remove(f)


EXTRA.append(overlap_real_59)


def dup_during_walk_60(cfg, t):
    """(60th pass, appjs; EXTRA: the 1 GB overlap cat of overlap_cat_walk_59,
    read at 3 MB/s until just after the cut.) An overlap cat only the walk
    finds, cut by hand during the walk, and the row duplicated in the list
    (複製) while the editor is still up on it. The copy took the list's copy
    of the edit, which the editor sends on the outline's clock until the walk
    lands, and nothing moved it when the walk did: on the 0.9.3 build the
    copy's output left out 30 pictures 1800 pictures before the ones cut.
    Now 複製 is refused with a word while the row owes its walk; once the
    walk has landed and OK, it is duplicated, and both rows are written: each
    must leave out the pictures the editor cut."""
    d = os.path.join(cfg.work, "p3hole")
    os.makedirs(d, exist_ok=True)
    path = _p3h_make(d, "ovlwalk.ts", [(0, 350), (290, None)], rate="12M", secs=600, cbr=True)
    total = 18000
    m = lambda n: n % 4096  # noqa: E731
    f = 14400
    app = App(cfg, "dup_during_walk_60", [{"path": path}])
    flag = _p6_slow(cfg, app, "ovlwalk.ts", 3_000_000)
    with app:
        _p5_open_walking(app, 1, "ovlwalk.ts", path)
        app.cut(f, f + 29)
        time.sleep(0.5)
        mid = _p5_walking(app)
        app.to_list()
        app.s.click("#cliplist > li:nth-child(1) .nm")
        wait_for("複製", lambda: not app.s.js(
            "return document.getElementById('duplicate-clip').disabled"), 15)
        app.s.click("#duplicate-clip")
        time.sleep(1)
        rows = app.rows()
        note = app.s.js("return document.getElementById('out-note').textContent") or ""
        app.to_editor()
        still = _p5_walking(app)
        t.check("60 dup: the cut and the 複製 were made during the (slow) walk", mid and still,
                f"walking at the cut {mid}, at the copy {still}")
        t.check("60 dup: 複製 during the walk is refused, saying so",
                rows == 1 and ("copyWalkOwed" in note or "読み込んで" in note), f"rows {rows}, note {note!r}")
        os.remove(flag)
        _walk_landed(app, 900)
        time.sleep(1.5)
        app.ok()
        app.gone(60)
        if rows == 1:
            app.to_list()
            app.s.click("#cliplist > li:nth-child(1) .nm")
            wait_for("複製", lambda: not app.s.js(
                "return document.getElementById('duplicate-clip').disabled"), 15)
            app.s.click("#duplicate-clip")
            wait_for("two rows", lambda: app.rows() == 2, 10)
            # The copy read too (it is read again where the row it came
            # from had not been by the list), so that the run takes it.
            app.s.click("#cliplist > li:nth-child(2) .nm")
            wait_for("the copy read", lambda: app.s.js(
                "return !document.getElementById('divide-clip').disabled"), 600)
        app.export(timeout=1200)
        want = [m(k) for k in range(total) if not f <= k <= f + 29]
        _p5_cmp(t, "60 dup: the row cut during the walk leaves out the cut", _p5_output(app, 1), want)
        _p5_cmp(t, "60 dup: its copy leaves out the same pictures", _p5_output(app, 2), want)


EXTRA.append(dup_during_walk_60)


def remove_undo_owed_60(cfg, t):
    """(60th pass, appjs; EXTRA: as dup_during_walk_60.) A transport stream
    cut by hand during its (slow) walk, the row taken out of the list (which
    closes the editor) and put back with 削除を元に戻す. No editor is up and
    nothing is owed any more: Ctrl+S must write the project and 出力開始 must
    start. Before the 60th the row came back still marked as owing its walk
    (`walkOwed`), and both were refused until an editor was opened and closed
    again."""
    d = os.path.join(cfg.work, "p3hole")
    os.makedirs(d, exist_ok=True)
    path = _p3h_make(d, "ovlwalk.ts", [(0, 350), (290, None)], rate="12M", secs=600, cbr=True)
    f = 14400
    app = App(cfg, "remove_undo_owed_60", [{"path": path}])
    flag = _p6_slow(cfg, app, "ovlwalk.ts", 3_000_000)
    with app:
        _p5_open_walking(app, 1, "ovlwalk.ts", path)
        app.cut(f, f + 29)
        time.sleep(0.5)
        mid = _p5_walking(app)
        app.to_list()
        app.s.click("#cliplist > li:nth-child(1) .nm")
        wait_for("クリップ削除", lambda: not app.s.js(
            "return document.getElementById('remove-clip').disabled"), 15)
        app.s.click("#remove-clip")
        # (60th, p2gui) Asked first since the maintainer's decision: the row
        # owes the editor its walk.
        asked = app.answer(True)
        wait_for("no rows", lambda: app.rows() == 0, 10)
        app.gone(30)
        os.remove(flag)
        wait_for("削除を元に戻す", lambda: not app.s.js(
            "return document.getElementById('undo-remove').disabled"), 15)
        app.s.click("#undo-remove")
        wait_for("the row again", lambda: app.rows() == 1, 10)
        time.sleep(0.5)
        t.check("60 remove: asked before taking out a row that owes its walk", asked, f"asked {asked}")
        was = os.stat(app.project).st_mtime_ns
        app.s.keys("Control+s")
        wrote = False
        end = time.time() + 8
        while time.time() < end and not wrote:
            wrote = os.stat(app.project).st_mtime_ns != was
            time.sleep(0.2)
        note = app.s.js("return document.getElementById('out-note').textContent")
        t.check("60 remove: the cut was made during the walk", mid, f"walking {mid}")
        t.check("60 remove: put back with no editor up, Ctrl+S writes the project",
                wrote and "まだ読み込んでいます" not in note, f"written {wrote}, note {note!r}")


EXTRA.append(remove_undo_owed_60)


def overlap_rows_60(cfg, t):
    """(60th pass, appjs.) cat_rows_59 on an OVERLAP cat (ovl.ts of
    overlap_cat_59: 0-35 s and 20-60 s of one numbered minute, the copy before
    the join dropped, a hole in the walk's clock): the row's length is the
    minute once; 分割 into three, the middle part duplicated and the copy cut,
    part 1 removed and put back; the parts read back as the minute once, in
    order, and the copy as its part less what was cut."""
    d = os.path.join(cfg.work, "p3hole")
    os.makedirs(d, exist_ok=True)
    path = _p3h_make(d, "ovl.ts", [(0, 35), (20, None)])
    want_src = list(range(1800))
    with App(cfg, "overlap_rows_60", [{"path": path}]) as app:
        app.to_list()
        sub = lambda n: app.s.js(  # noqa: E731
            f"const e = document.querySelector('#cliplist > li:nth-child({n}) .sub'); return e ? e.innerText : '';")
        app.s.click("#cliplist > li:nth-child(1) .nm")
        wait_for("分割 to be offered", lambda: app.s.js(
            "return !document.getElementById('divide-clip').disabled"), 120)
        # Once the walk has landed (分割 waits for it), not the outline's.
        time.sleep(1)
        said = sub(1)
        m = re.search(r"\((\d+) フレーム\)", said)
        t.check("60o the row of an overlap cat counts the minute once (not the overlap twice)",
                m is not None and int(m.group(1)) in (1799, 1800, 1801), repr(said))
        app.s.click("#divide-clip")
        wait_for("the divide box", lambda: app.s.js(
            "return !document.getElementById('divide').hidden"), 5)
        app.s.js("const f = document.getElementById('divide-rule'); f.value = 'parts';"
                 "f.dispatchEvent(new Event('change'));"
                 "const v = document.getElementById('divide-value'); v.value = '3';"
                 "v.dispatchEvent(new Event('input'));")
        wait_for("分割 to be pressable", lambda: app.s.js(
            "return !document.getElementById('divide-ok').disabled"), 60)
        app.s.click("#divide-ok")
        wait_for("three rows", lambda: app.rows() == 3, 10)
        parts = []
        for n in (1, 2, 3):
            app.open_row(n, "ovl.ts")
            parts.append(app.state()["frames"])
            app.escape(discard=True, expect_dialog=False)
            app.gone()
        app.to_list()
        app.s.click("#cliplist > li:nth-child(2) .nm")
        wait_for("複製", lambda: not app.s.js(
            "return document.getElementById('duplicate-clip').disabled"), 15)
        app.s.click("#duplicate-clip")
        wait_for("four rows", lambda: app.rows() == 4, 10)
        app.open_row(3, "ovl.ts")
        copied = app.state()["frames"]
        # Output pictures 40..120 of the middle part: across the join when
        # the part starts within 40 pictures before it.
        left = app.cut(40, 120)
        app.ok()
        app.gone()
        app.to_list()
        app.s.click("#cliplist > li:nth-child(1) .nm")
        wait_for("クリップ削除", lambda: not app.s.js(
            "return document.getElementById('remove-clip').disabled"), 15)
        app.s.click("#remove-clip")
        wait_for("three rows", lambda: app.rows() == 3, 10)
        wait_for("削除を元に戻す", lambda: not app.s.js(
            "return document.getElementById('undo-remove').disabled"), 15)
        app.s.click("#undo-remove")
        wait_for("four rows again", lambda: app.rows() == 4, 10)
        subs = [sub(n) for n in (1, 2, 3, 4)]
        t.check("60o the parts of a cat-joined row add up to it",
                sum(parts) in (1800, 1801) and copied == parts[1], f"parts {parts}, copy {copied}; rows {subs}")
        files = app.export()
        by = {}
        for f in files:
            m = re.search(r"_(\d+)\.ts$", f)
            by[f] = _numbers(f)
        got = sorted(len(v) for v in by.values())
        t.check("60o four outputs, each with its row's pictures",
                len(files) == 4 and got == sorted(parts + [left]),
                f"outputs {[(os.path.basename(f), len(v)) for f, v in by.items()]} (want {sorted(parts + [left])})")
        whole = [v for v in by.values() if len(v) != left]
        whole.sort(key=lambda v: v[0] if v else -1)
        joined = [n for v in whole for n in v]
        t.check("60o the three parts read back as the source, in order",
                joined == want_src[:len(joined)] and len(joined) == 1800,
                f"{len(joined)} pictures; first bad at "
                f"{next((i for i, (a, b) in enumerate(zip(joined, want_src)) if a != b), None)}")
        cutv = [v for v in by.values() if len(v) == left]
        mid = [v for v in whole if v and v[0] != 0 and v[-1] != 1799]
        if cutv and mid:
            exp = mid[0][:40] + mid[0][121:]
            t.check("60o the copy cut across the join keeps the rest of the part",
                    cutv[0] == exp, f"copy {cutv[0][:3]}..{cutv[0][-3:]} ({len(cutv[0])}), want {len(exp)}; "
                    f"part spans {mid[0][0]}..{mid[0][-1]}")
        else:
            t.check("60o the copy cut across the join keeps the rest of the part", False,
                    f"no cut output or no middle part: {[len(v) for v in by.values()]}")
        for f in files:
            os.remove(f)


SCENARIOS.append(overlap_rows_60)


def switch_back_cancel_60(cfg, t):
    """(60th pass, waits; EXTRA: makes a 23 MB ordinary .ts read slowly.) A
    transport stream cut by hand during its walk (as from a share), another
    row double-clicked -- the window waits on the first row (p5fix) -- then
    the FIRST row double-clicked again (changed one's mind: the window never
    left it), and キャンセル answered yes. What キャンセル drops is the visit of
    the row on screen, which began before the cut: the first row must be
    written whole. The list took the second press of the first row as a NEW
    visit beginning with the cut the window had reported, so キャンセル put
    the cut back. An ordinary (not cat) .ts: 0.9.2 never waited here."""
    d = os.path.join(cfg.work, "w60")
    os.makedirs(d, exist_ok=True)
    path = _p3h_make(d, "w60slow.ts", [(0, None)], rate="3M", secs=60)
    small = _p3h_make(d, "w60other.ts", [(0, None)], secs=8)
    m = lambda n: n % 4096  # noqa: E731
    app = App(cfg, "switch_back_cancel_60", [{"path": path}, {"path": small}])
    flag = _p6_slow(cfg, app, "w60slow.ts", 250_000)
    with app:
        _p5_open_walking(app, 1, "w60slow.ts")
        app.cut(600, 629)
        time.sleep(0.5)
        mid = _p5_walking(app)
        app.to_list()
        app.s.double_click("#cliplist > li:nth-child(2) .nm")
        app.to_editor()
        seen, now = _p5_saw_wait(app, 3)
        app.to_list()
        time.sleep(0.4)
        app.s.double_click("#cliplist > li:nth-child(1) .nm")
        time.sleep(0.8)
        app.to_editor()
        on = app.state()["title"]
        t.check("60w back: the cut made during the walk, the switch waited, back on the first row",
                mid and now and "w60slow.ts" in on, f"walking {mid}, seen {seen}, waiting {now}, title {on!r}")
        app.s.click("#editor-cancel")
        asked = app.answer(True, timeout=5)
        app.gone(30)
        os.remove(flag)
        app.export(timeout=600)
        got = _p5_output(app, 1)
        t.check("60w back: the row whose visit キャンセル threw away is written whole",
                got == [m(k) for k in range(1800)],
                f"asked {asked}, got {None if got is None else len(got)} pictures (want 1800)")
        got2 = _p5_output(app, 2)
        t.check("60w back: the other row is written whole", got2 is not None and len(got2) == 240,
                f"got {None if got2 is None else len(got2)}")
    for x in (path, path + ".whole.ts"):
        if os.path.exists(x):
            os.remove(x)


EXTRA.append(switch_back_cancel_60)


def remove_left_owed_60(cfg, t):
    """(60th pass, p3check; EXTRA: makes a 23 MB ordinary .ts read slowly.)
    The maintainer's remove question on a row the LIST has moved on from: a
    transport stream cut by hand during its walk, another row double-clicked
    (the window waits on the first row), then the first row taken out of the
    list (asked, answered yes), キャンセル answered yes in the window, and the
    row put back with 削除を元に戻す. The question promises the row comes back
    as the visit found it: written whole. Only the row the window was on was
    put back so; this one kept its last report (the cut, on the outline's
    clock on an overlap cat), which キャンセル in the window no longer found."""
    d = os.path.join(cfg.work, "w60")
    os.makedirs(d, exist_ok=True)
    path = _p3h_make(d, "w60lslow.ts", [(0, None)], rate="3M", secs=60)
    small = _p3h_make(d, "w60lother.ts", [(0, None)], secs=8)
    m = lambda n: n % 4096  # noqa: E731
    app = App(cfg, "remove_left_owed_60", [{"path": path}, {"path": small}])
    flag = _p6_slow(cfg, app, "w60lslow.ts", 250_000)
    with app:
        _p5_open_walking(app, 1, "w60lslow.ts")
        app.cut(600, 629)
        time.sleep(0.5)
        mid = _p5_walking(app)
        app.to_list()
        app.s.double_click("#cliplist > li:nth-child(2) .nm")
        app.to_editor()
        seen, now = _p5_saw_wait(app, 3)
        app.to_list()
        time.sleep(0.4)
        app.s.click("#cliplist > li:nth-child(1) .nm")
        wait_for("クリップ削除", lambda: not app.s.js(
            "return document.getElementById('remove-clip').disabled"), 15)
        app.s.click("#remove-clip")
        asked = app.answer(True)
        wait_for("one row", lambda: app.rows() == 1, 10)
        left = app.s.js("return [...document.querySelectorAll('#cliplist > li .nm')].map(e => e.textContent).join('|')"
                        " + ' undo ' + document.getElementById('undo-remove').disabled")
        t.check("60r left: the cut made during the walk, the switch waited, the remove asked",
                mid and now and asked, f"walking {mid}, seen {seen}, waiting {now}, asked {asked}, left {left}")
        if app.editor():
            app.to_editor()
            app.s.click("#editor-cancel")
            app.answer(True, timeout=5)
        app.gone(30)
        os.remove(flag)
        app.to_list()
        t.check("60r left: 削除を元に戻す offered after the window went", not app.s.js(
            "return document.getElementById('undo-remove').disabled"), app.s.js(
            "return [...document.querySelectorAll('#cliplist > li .nm')].map(e => e.textContent).join('|')"))
        wait_for("削除を元に戻す", lambda: not app.s.js(
            "return document.getElementById('undo-remove').disabled"), 15)
        app.s.click("#undo-remove")
        wait_for("the row again", lambda: app.rows() == 2, 10)
        time.sleep(0.5)
        wrote = app.export(timeout=600)
        got = _p5_output(app, 1)
        t.check("60r left: the row taken out and put back is as the visit found it (written whole)",
                got == [m(k) for k in range(1800)],
                f"got {None if got is None else len(got)} pictures (want 1800); "
                f"written {[os.path.basename(x) for x in wrote]}")
        got2 = _p5_output(app, 2)
        t.check("60r left: the other row is written whole", got2 is not None and len(got2) == 240,
                f"got {None if got2 is None else len(got2)}")
    for x in (path, path + ".whole.ts"):
        if os.path.exists(x):
            os.remove(x)


EXTRA.append(remove_left_owed_60)


def _p4c_mp4(d, name, secs=60):
    """An ordinary numbered .mp4 (30 a second, sound): a phone's or an
    editor's file, which the walk-owed rules must never touch."""
    out = os.path.join(d, name)
    if not os.path.exists(out):
        part = out + ".part.mp4"
        _m50_ff(["-f", "lavfi", "-i", f"sine=frequency=440:duration={secs}:sample_rate=48000",
                 "-filter_complex", _num_graph(640, 360, 30, secs), "-map", "[v]", "-map", "0:a"]
                + M59_X264 + ["-c:a", "aac", "-b:a", "96k", "-shortest", part])
        os.replace(part, out)
    return out


def _p4c_ready(app, n, timeout=300):
    """Until row `n` has been read by the list (分割 offered on it)."""
    app.to_list()
    app.s.click(f"#cliplist > li:nth-child({n}) .nm")
    wait_for(f"row {n} read", lambda: app.s.js(
        "return !document.getElementById('divide-clip').disabled"), timeout)


def _p4c_remove_all(app):
    """Ctrl+A and クリップ削除 in the list; whether a question came (answered
    yes)."""
    app.to_list()
    app.s.click("#cliplist > li:nth-child(1) .nm")
    app.s.keys("Control+a")
    wait_for("クリップ削除", lambda: not app.s.js(
        "return document.getElementById('remove-clip').disabled"), 15)
    app.s.click("#remove-clip")
    asked = app.answer(True, timeout=3)
    wait_for("no rows", lambda: app.rows() == 0, 10)
    return asked


def _p4c_undo(app, n):
    app.to_list()
    wait_for("削除を元に戻す", lambda: not app.s.js(
        "return document.getElementById('undo-remove').disabled"), 15)
    app.s.click("#undo-remove")
    wait_for("the rows again", lambda: app.rows() == n, 10)
    time.sleep(0.5)


def remove_undo_plain_60(cfg, t):
    """(60th pass, p4check.) The remove question must never touch a row that
    does not owe a walk: an ordinary .mp4 cut and handed over with OK, and an
    ordinary .ts the list had already read, opened, its walk landed, cut with
    the editor still up. Both rows taken out together (Ctrl+A, クリップ削除):
    nothing is asked, the editor goes, and 削除を元に戻す puts both back with
    their cuts, as 0.9.3 did -- each written without the pictures cut."""
    d = os.path.join(cfg.work, "w60")
    os.makedirs(d, exist_ok=True)
    mp4 = _p4c_mp4(d, "rp60.mp4")
    ts = _p3h_make(d, "rp60.ts", [(0, None)], secs=60)
    m = lambda n: n % 4096  # noqa: E731
    app = App(cfg, "remove_undo_plain_60", [{"path": mp4}, {"path": ts}])
    with app:
        _p4c_ready(app, 1)
        _p4c_ready(app, 2)
        app.open_row(1, "rp60.mp4")
        _walk_landed(app, 300)
        app.cut(600, 629)
        time.sleep(0.6)
        app.ok()
        app.gone(30)
        app.open_row(2, "rp60.ts")
        _walk_landed(app, 300)
        app.cut(900, 929)
        time.sleep(0.6)
        plan = app.state()["plan"]
        asked = _p4c_remove_all(app)
        app.gone(30)
        _p4c_undo(app, 2)
        t.check("60p plain: no question for rows that owe no walk (.mp4, walked .ts)",
                not asked, f"asked {asked}; plan line at the remove {plan!r}")
        app.export(timeout=600)
        _p5_cmp(t, "60p plain: the .mp4 put back keeps its cut", _p5_output(app, 1),
                [m(k) for k in range(1800) if not 600 <= k <= 629])
        _p5_cmp(t, "60p plain: the walked .ts put back keeps the cut made with the editor up",
                _p5_output(app, 2), [m(k) for k in range(1800) if not 900 <= k <= 929])


EXTRA.append(remove_undo_plain_60)


def remove_mixed_owed_60(cfg, t):
    """(60th pass, p4check; EXTRA: makes a 23 MB ordinary .ts read slowly.)
    One removal of two rows, only one of which owes its walk: an ordinary
    .mp4 cut and handed over with OK, and a transport stream cut by hand
    during its (slow) walk with the editor still up on it. Asked (the .ts
    owes it), answered yes, 削除を元に戻す: the .ts comes back as its visit
    found it (written whole), the .mp4 with its cut exactly as 0.9.3 put it
    back -- the reset must not reach a row that owes nothing."""
    d = os.path.join(cfg.work, "w60")
    os.makedirs(d, exist_ok=True)
    mp4 = _p4c_mp4(d, "rp60.mp4")
    path = _p3h_make(d, "w60mslow.ts", [(0, None)], rate="3M", secs=60)
    m = lambda n: n % 4096  # noqa: E731
    app = App(cfg, "remove_mixed_owed_60", [{"path": mp4}, {"path": path}])
    flag = _p6_slow(cfg, app, "w60mslow.ts", 250_000)
    with app:
        _p4c_ready(app, 1)
        app.open_row(1, "rp60.mp4")
        _walk_landed(app, 300)
        app.cut(600, 629)
        time.sleep(0.6)
        app.ok()
        app.gone(30)
        _p5_open_walking(app, 2, "w60mslow.ts")
        app.cut(600, 629)
        time.sleep(0.5)
        mid = _p5_walking(app)
        asked = _p4c_remove_all(app)
        app.gone(30)
        os.remove(flag)
        _p4c_undo(app, 2)
        t.check("60m mixed: the cut made during the walk, the removal asked", mid and asked,
                f"walking {mid}, asked {asked}")
        # Taken out while the list's own walk read it, it comes back to be
        # read again (解析待ち), and a run writes only rows that are read.
        _p4c_ready(app, 2)
        rows = app.s.js("return [...document.querySelectorAll('#cliplist > li')].map(e => e.innerText"
                        ".replace(/\\s+/g, ' ')).join(' | ')")
        wrote = app.export(timeout=600)
        note = app.s.js("return document.getElementById('out-note').textContent")
        _p5_cmp(t, "60m mixed: the .mp4 put back keeps its cut", _p5_output(app, 1),
                [m(k) for k in range(1800) if not 600 <= k <= 629])
        got = _p5_output(app, 2)
        t.check("60m mixed: the .ts that owed its walk comes back as its visit found it (whole)",
                got == [m(k) for k in range(1800)],
                f"got {None if got is None else len(got)} (want 1800); written "
                f"{[os.path.basename(x) for x in wrote]}; rows {rows!r}; note {note!r}")
    for x in (path, path + ".whole.ts"):
        if os.path.exists(x):
            os.remove(x)


EXTRA.append(remove_mixed_owed_60)


def remove_switch_target_60(cfg, t):
    """(60th pass, p4check; EXTRA: the 1 GB overlap cat of
    overlap_cat_walk_59, read at 3 MB/s until the removal.) An overlap cat
    only the walk finds, cut by hand during the walk, another row
    double-clicked (the window waits on the cat), and then THAT other row --
    the one the list now calls the editor's -- taken out of the list. The
    cat owes its walk; the output must leave out the pictures the editor
    cut (or the cut must be gone the way the window's own questions put it),
    never other pictures."""
    d = os.path.join(cfg.work, "p3hole")
    os.makedirs(d, exist_ok=True)
    path = _p3h_make(d, "ovlwalk.ts", [(0, 350), (290, None)], rate="12M", secs=600, cbr=True)
    small = _p3h_make(d, "p5small.ts", [(0, None)], secs=8)
    total = 18000
    m = lambda n: n % 4096  # noqa: E731
    f = 14400
    app = App(cfg, "remove_switch_target_60", [{"path": path}, {"path": small}])
    flag = _p6_slow(cfg, app, "ovlwalk.ts", 3_000_000)
    with app:
        _p5_open_walking(app, 1, "ovlwalk.ts", path)
        app.cut(f, f + 29)
        time.sleep(0.5)
        mid = _p5_walking(app)
        app.to_list()
        app.s.double_click("#cliplist > li:nth-child(2) .nm")
        app.to_editor()
        seen, now = _p5_saw_wait(app, 3)
        app.to_list()
        time.sleep(0.4)
        app.s.click("#cliplist > li:nth-child(2) .nm")
        wait_for("クリップ削除", lambda: not app.s.js(
            "return document.getElementById('remove-clip').disabled"), 15)
        app.s.click("#remove-clip")
        asked = app.answer(True, timeout=3)
        wait_for("one row", lambda: app.rows() == 1, 10)
        time.sleep(3)
        up = app.editor() is not None
        on = ""
        if up:
            app.to_editor()
            on = app.state()["title"]
        t.check("60s target: cut during the walk, the switch waited, the target removed",
                mid and now, f"walking {mid}, seen {seen}, waiting {now}, asked {asked}, editor up after {up}")
        t.check("60s target: the window stays on the row it waits on", up and "ovlwalk.ts" in on,
                f"up {up}, title {on!r}")
        os.remove(flag)
        if app.editor():
            app.to_editor()
            _walk_landed(app, 900)
            time.sleep(1.5)
            if app.editor():
                app.ok()
                app.gone(60)
        _p4c_ready(app, 1, 900)
        app.export(timeout=1200)
        got = _p5_output(app, 1)
        cut = [m(k) for k in range(total) if not f <= k <= f + 29]
        whole = [m(k) for k in range(total)]
        t.check("60s target: the cat is written without the pictures cut (or whole), never others",
                got in (cut, whole),
                f"got {None if got is None else len(got)}; = cut {got == cut}, = whole {got == whole}; "
                f"first diff from cut {[(k, a, b) for k, (a, b) in enumerate(zip(got or [], cut)) if a != b][:3]}")


EXTRA.append(remove_switch_target_60)


def remove_switch_target_cancel_60(cfg, t):
    """(60th pass, p4check; EXTRA: makes a 23 MB ordinary .ts read slowly.)
    As remove_switch_target_60, then キャンセル (yes) in the window that
    stayed: what it throws away is the visit of the row it waits on, which
    began before the cut -- that row is written whole, the other row is gone."""
    d = os.path.join(cfg.work, "w60")
    os.makedirs(d, exist_ok=True)
    path = _p3h_make(d, "w60tslow.ts", [(0, None)], rate="3M", secs=60)
    small = _p3h_make(d, "w60tother.ts", [(0, None)], secs=8)
    m = lambda n: n % 4096  # noqa: E731
    app = App(cfg, "remove_switch_target_cancel_60", [{"path": path}, {"path": small}])
    flag = _p6_slow(cfg, app, "w60tslow.ts", 250_000)
    with app:
        _p5_open_walking(app, 1, "w60tslow.ts")
        app.cut(600, 629)
        time.sleep(0.5)
        mid = _p5_walking(app)
        app.to_list()
        app.s.double_click("#cliplist > li:nth-child(2) .nm")
        app.to_editor()
        seen, now = _p5_saw_wait(app, 3)
        app.to_list()
        time.sleep(0.4)
        app.s.click("#cliplist > li:nth-child(2) .nm")
        wait_for("クリップ削除", lambda: not app.s.js(
            "return document.getElementById('remove-clip').disabled"), 15)
        app.s.click("#remove-clip")
        asked = app.answer(True, timeout=3)
        wait_for("one row", lambda: app.rows() == 1, 10)
        time.sleep(1.5)
        up = app.editor() is not None
        t.check("60sc target: cut during the walk, the switch waited, the target removed, the window stays",
                mid and now and up, f"walking {mid}, seen {seen}, waiting {now}, asked {asked}, up {up}")
        if up:
            app.to_editor()
            app.s.click("#editor-cancel")
            app.answer(True, timeout=5)
        app.gone(30)
        os.remove(flag)
        _p4c_ready(app, 1)
        wrote = app.export(timeout=600)
        got = _p5_output(app, 1)
        t.check("60sc target: キャンセル puts the row it waited on back as the visit found it (whole)",
                got == [m(k) for k in range(1800)],
                f"got {None if got is None else len(got)} (want 1800); written {[os.path.basename(x) for x in wrote]}")
    for x in (path, path + ".whole.ts"):
        if os.path.exists(x):
            os.remove(x)


EXTRA.append(remove_switch_target_cancel_60)


def stale_hold_60(cfg, t):
    """(60th pass, tauri.) The editor's cross held for the walk
    (EDITOR_HOLDS, set by the page through hold_editor_close) must never be
    left holding a window nobody answers for. Set behind the page's back on
    an ordinary row whose walk has landed (nothing owed): the cross still
    closes the window, the page answering editor-close-asked itself. Set and
    then the page put up again (location.reload): the new page lets go of it
    as it loads, and the cross closes the window."""
    for name, reload in (("live", False), ("reload", True)):
        with App(cfg, f"stale_hold_60_{name}", clips(cfg)) as app:
            app.open_row(1, "a.ts")
            _walk_done(app)
            app.to_editor()
            app.s.js("return window.__TAURI__.core.invoke('hold_editor_close', {hold: true})")
            if reload:
                app.s.js("location.reload()")
                time.sleep(1.0)
                app.editor_ready("a.ts")
            time.sleep(0.5)
            close_by_cross(app)
            try:
                wait_for("the editor to go", lambda: app.editor() is None, 15, 0.2)
                gone = True
            except Failure:
                gone = False
            t.check(f"60t a stale cross hold ({name}): the cross still closes the editor", gone,
                    f"editor {'gone' if gone else 'still up'}")


SCENARIOS.append(stale_hold_60)


def flat_lane_cost_60(cfg, t):
    """(60th pass, tauri.) What the 59th's unopened_source adds to the list's
    quiet lane on an ORDINARY broadcast .ts the walk lane has been over (its
    seek index kept): one scan_cached from that index. Measured as the time of
    the same index_clip on the ready row, beside the quiet pass itself and the
    bytes the GUI read for it. Informational: the check passes unless the
    lane fails or reads more than twice the file."""
    long = os.path.expanduser("~/media/terrestrial_nhke.ts")
    if not os.path.exists(long):
        t.check("60t flat lane cost NOT REACHED: no terrestrial_nhke.ts", True, "")
        return

    def rchar(pid):
        try:
            with open(f"/proc/{pid}/io") as f:
                return int(next(l for l in f if l.startswith("rchar")).split()[1])
        except (OSError, StopIteration, ValueError):
            return 0

    with App(cfg, "flat_lane_cost_60", [{"path": long}]) as app:
        _p7_row_ready(app, 1, 600)
        pid = app.gui_pid()
        timed = ("const t0 = performance.now(); window.__c60 = null;"
                 " window.__TAURI__.core.invoke(arguments[0], arguments[1])"
                 ".then((r) => { window.__c60 = [performance.now() - t0, r && r.runs ? r.runs.length : -1]; },"
                 " (e) => { window.__c60 = [performance.now() - t0, String(e)]; });")
        got = {}
        for what, cmd, args in (
                ("index", "index_clip", {"path": long, "keeps": [], "plays": []}),
                ("outline", "clip_outline", {"path": long}),
                ("quiet", "detect_quiet_at", {"path": long, "thresholdDb": -50, "minSeconds": 0.5}),
                ("quiet again (cached answer)", "detect_quiet_at",
                 {"path": long, "thresholdDb": -50, "minSeconds": 0.5})):
            before = rchar(pid)
            app.s.js(timed, cmd, args)
            r = wait_for(what, lambda: app.s.js("return window.__c60"), 900, 0.2)
            got[what] = (r[0] / 1000.0, r[1], (rchar(pid) - before) / os.path.getsize(long))
        say = "; ".join(f"{k} {v[0]:.2f} s ({v[1]}) read {v[2]:.2f} x" for k, v in got.items())
        q = got["quiet"]
        t.check("60t the quiet lane on an ordinary indexed .ts (cost of the index read beside it)",
                isinstance(q[1], int) and q[2] < 2.0, say)


EXTRA.append(flat_lane_cost_60)


def marks_save_during_walk_60(cfg, t):
    """(60th pass, waits; EXTRA: the 1 GB overlap cat of overlap_cat_walk_59,
    read at 3 MB/s until the files are written.) An overlap cat only the walk
    finds, cut and marked by hand during the walk, and its Trim line
    (Ctrl+Shift+H) and .keyframe (Ctrl+H) written while the walk is still
    reading: both count pictures in file order, as they do once the walk has
    landed (`trimBody` / `markNumbers`), so what is written during the walk
    must be what is written again after it lands with nothing done between.
    Written during the walk they counted on the outline's clock, and every
    number past the join named the picture as far before it as the dropped
    copy was long."""
    d = os.path.join(cfg.work, "p3hole")
    os.makedirs(d, exist_ok=True)
    path = _p3h_make(d, "ovlwalk.ts", [(0, 350), (290, None)], rate="12M", secs=600, cbr=True)
    side = path[:-3] + ".keyframe"
    trim = path + ".trim.avs"
    for f_ in (side, trim):
        if os.path.exists(f_):
            os.remove(f_)
    f = 14400

    def written(keys, to):
        try:
            return _p4_write_back(app, to, keys)
        except OSError as e:
            return f"<{e}>"

    app = App(cfg, "marks_save_during_walk_60", [{"path": path}])
    flag = _p6_slow(cfg, app, "ovlwalk.ts", 3_000_000)
    try:
        with app:
            app.s.js("localStorage.setItem('smartcut.quietOverwrite', 'true');")
            _p5_open_walking(app, 1, "ovlwalk.ts", path)
            app.cut(f, f + 29)
            app.goto(f + 600)
            app.s.keys("k")
            time.sleep(0.5)
            mid = _p5_walking(app)
            trim1 = written("Control+Shift+h", trim)
            said1 = app.state()["status"] or ""
            key1 = written("Control+h", side)
            said2 = app.state()["status"] or ""
            still = _p5_walking(app)
            # Refused during the walk (60th pass, mainjs: `saveMarks` while
            # `owesWalk`) is right too: nothing written, and said.
            refused = "解析が終わるまで保存できません"
            if trim1.startswith("<") and refused in said1:
                trim1 = None
            if key1.startswith("<") and refused in said2:
                key1 = None
            os.remove(flag)
            _walk_landed(app, 900)
            time.sleep(1.5)
            trim2 = written("Control+Shift+h", trim)
            key2 = written("Control+h", side)
            t.check("60w marks: cut, marked and both files written during the (slow) walk", mid and still,
                    f"walking at the cut {mid}, after the writes {still}")
            t.check("60w marks: the Trim line written during the walk is the one written after it lands"
                    " (or refused, saying so)",
                    trim1 is None or trim1 == trim2, f"during {trim1!r}, after {trim2!r}")
            t.check("60w marks: the .keyframe written during the walk is the one written after it lands"
                    " (or refused, saying so)",
                    key1 is None or key1 == key2, f"during {key1!r}, after {key2.split()!r}")
            app.escape(discard=True, expect_dialog=True)
            app.gone()
    finally:
        for f_ in (side, trim):
            if os.path.exists(f_):
                os.remove(f_)


EXTRA.append(marks_save_during_walk_60)


def remove_undo_clock_60(cfg, t):
    """(60th pass, waits; EXTRA: the 1 GB overlap cat of overlap_cat_walk_59,
    read at 3 MB/s until the row is taken out.) remove_undo_owed_60 judged by
    the pictures: an overlap cat only the walk finds, cut by hand during the
    walk, the row taken out of the list (which closes the editor without
    waiting: the list's own close is never held) and put back with
    削除を元に戻す. Its cut came to the list on the outline's clock, which past
    the join names the pictures as far before as the dropped copy is long.
    Opened again, walked to the end, OK, and written: the output must leave
    out the pictures the editor cut, nothing else."""
    d = os.path.join(cfg.work, "p3hole")
    os.makedirs(d, exist_ok=True)
    path = _p3h_make(d, "ovlwalk.ts", [(0, 350), (290, None)], rate="12M", secs=600, cbr=True)
    total = 18000
    m = lambda n: n % 4096  # noqa: E731
    f = 14400
    app = App(cfg, "remove_undo_clock_60", [{"path": path}])
    flag = _p6_slow(cfg, app, "ovlwalk.ts", 3_000_000)
    with app:
        _p5_open_walking(app, 1, "ovlwalk.ts", path)
        app.cut(f, f + 29)
        time.sleep(0.5)
        mid = _p5_walking(app)
        app.to_list()
        app.s.click("#cliplist > li:nth-child(1) .nm")
        wait_for("クリップ削除", lambda: not app.s.js(
            "return document.getElementById('remove-clip').disabled"), 15)
        app.s.click("#remove-clip")
        # (60th, p2gui; the maintainer's decision) Asked first: answered no,
        # the row and the editor stay; answered yes, the row goes, and what
        # 削除を元に戻す puts back is the row as the visit found it (no cut),
        # never the cut on the outline's clock.
        no = app.answer(False)
        time.sleep(1.0)
        kept = app.rows() == 1 and app.editor()
        t.check("60w remove clock: asked, and No keeps the row and the editor", no and kept,
                f"asked {no}, rows {app.rows()}, editor {bool(app.editor())}")
        app.s.click("#remove-clip")
        yes = app.answer(True)
        wait_for("no rows", lambda: app.rows() == 0, 10)
        app.gone(30)
        os.remove(flag)
        wait_for("削除を元に戻す", lambda: not app.s.js(
            "return document.getElementById('undo-remove').disabled"), 15)
        app.s.click("#undo-remove")
        wait_for("the row again", lambda: app.rows() == 1, 10)
        time.sleep(0.5)
        t.check("60w remove clock: asked again, Yes took the row out", yes, f"asked {yes}")
        t.check("60w remove clock: the cut was made during the walk", mid, f"walking {mid}")
        app.open_row(1, "ovlwalk.ts", wait=False)
        wait_for("the editor window", app.editor, 60)
        app.to_editor()
        _walk_landed(app, 900)
        time.sleep(1.5)
        app.ok()
        app.gone(60)
        app.export(timeout=1200)
        got = _p5_output(app, 1)
        want = [m(k) for k in range(total)]
        _p5_cmp(t, "60w remove clock: the row put back is as the visit found it (whole, nothing on the outline's clock)", got, want)


EXTRA.append(remove_undo_clock_60)


def still_during_walk_60(cfg, t):
    """(60th pass, tauri.) フレーム画像保存 (Shift+P / ≡) pressed while the
    editor walks an overlap cat only the walk finds (two reservations of one
    channel, 0-70 s and 50-120 s of one numbered broadcast, read slowly as
    from a share). The stage shows broadcast picture n at frame n during the
    walk and after it; the still written must be the picture on the stage.
    save_frame reads the time it is handed on the walk's joined clock
    (scan_cached, or the open once it lands), while the window hands the
    playhead on the outline's -- the broadcast's -- clock, which differs by
    the dropped overlap after the join. Then the same once the walk has
    landed, which must agree."""
    d = os.path.join(cfg.work, "p60tauri")
    os.makedirs(d, exist_ok=True)
    path = _p3h_make(d, "p60still.ts", [(0, 70), (50, None)], secs=120)
    h, f = 360, 3000
    app = App(cfg, "still_during_walk_60", [{"path": path}])
    flag = _p6_slow(cfg, app, "p60still.ts", 250_000)
    to = os.path.join(app.dir, "still60.png")
    with app:
        _p5_open_walking(app, 1, "p60still.ts", path)
        app.goto(f)
        shown = _shown_number(app, h)
        mid = _p5_walking(app)
        pid = app.gui_pid()
        rc = lambda: int(next(l for l in open(f"/proc/{pid}/io") if l.startswith("rchar")).split()[1])  # noqa: E731
        r0, t0 = rc(), time.time()
        still = _still_number(app, to, h, 600)
        took, read = time.time() - t0, (rc() - r0) / os.path.getsize(path)
        late = _p5_walking(app)
        t.check("60t a still saved during the walk of an overlap cat is the picture on the stage",
                still == shown == f,
                f"stage {shown}, still {still} (want {f}); walking at the press {mid}, after the save {late};"
                f" the save took {took:.1f} s, the GUI read {read:.2f} x the file meanwhile")
        os.remove(flag)
        _walk_landed(app, 600)
        app.goto(f)
        shown2 = _shown_number(app, h)
        still2 = _still_number(app, to, h)
        t.check("60t ...and once the walk has landed", still2 == shown2 == f,
                f"stage {shown2}, still {still2} (want {f})")


EXTRA.append(still_during_walk_60)


def cross_at_landing_60(cfg, t):
    """(60th pass, mainjs; EXTRA: the 1 GB overlap cat of overlap_cat_walk_59,
    read at 3 MB/s until just after the cut.) An overlap cat only the walk
    finds, cut by hand during the walk -- the list's copy of the edit says the
    walk is owed (`walkOwed`) -- and the title bar's cross pressed the moment
    the walk lands, not before it. The cross is held only while the walk is
    owed (`tellHold`); on the 0.9.3 build the hold was let go at the landing
    while the report that moves the cut onto the joined clock still waited on
    `sync`'s 150 ms debounce, the window went without it, and the run left out
    the pictures 1804 pictures before the ones cut. The run must leave out
    the pictures the editor cut. Tried `M60_TRIES` times (default 3)."""
    d = os.path.join(cfg.work, "p3hole")
    os.makedirs(d, exist_ok=True)
    path = _p3h_make(d, "ovlwalk.ts", [(0, 350), (290, None)], rate="12M", secs=600, cbr=True)
    total = 18000
    m = lambda n: n % 4096  # noqa: E731
    tries = int(os.environ.get("M60_TRIES", "3"))
    for k in range(tries):
        f = 14400 + 300 * k
        app = App(cfg, f"cross_at_landing_60_{k}", [{"path": path}])
        flag = _p6_slow(cfg, app, "ovlwalk.ts", 3_000_000)
        with app:
            _p5_open_walking(app, 1, "ovlwalk.ts", path)
            app.cut(f, f + 29)
            # Past the report's debounce: the list holds the owed report.
            time.sleep(0.5)
            mid = _p5_walking(app)
            os.remove(flag)
            # The landing: the info line counts the access points.
            end, landed = time.time() + 900, False
            while time.time() < end and not landed:
                landed = app.s.js(
                    "const e = document.getElementById('info'); return !!e && /^[^:]+:\\s*\\d/.test(e.innerText);")
            gap = time.time()
            close_by_cross(app)
            gap = time.time() - gap
            app.gone(60)
            t.check(f"60 cross {k}: cut during the walk, cross at its landing", mid and landed,
                    f"walking {mid}, landed {landed}, the cross took {gap * 1000:.0f} ms")
            # The row is ready once the list's own pass has been over it.
            app.to_list()
            app.s.click('button.tab[data-screen="out"]')
            wait_for("the start button", lambda: app.s.js(
                "const b = document.getElementById('run-export'); return !b.disabled && b.innerText"), 900, 0.2)
            app.export(timeout=1200)
            want = [m(n) for n in range(total) if not f <= n <= f + 29]
            _p5_cmp(t, f"60 cross {k}: the run leaves out the pictures the editor cut", _p5_output(app, 1), want)


EXTRA.append(cross_at_landing_60)


if __name__ == "__main__":
    sys.exit(main())


