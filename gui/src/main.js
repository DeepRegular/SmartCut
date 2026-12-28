// The cut editor, arranged after TMPGEnc MPEG Smart Renderer 6's, and, like
// the reference tool's, a window of its own.
//
// It is opened on one clip out of the list window and left again with OK or
// キャンセル. It never chooses the clip and never decides what becomes of the
// cuts: `app.js` does both. All this window knows how to do is show a
// recording and let it be cut, and it hands what it did back over the wire
// (`editor-state`) as the cuts happen rather than only at the end -- so
// closing it by the title bar's cross loses nothing.
//
// Two separate ideas, kept separate on purpose:
//   * キーフレーム -- marks you navigate by. They are not edits.
//   * カット       -- ranges taken out. These are the edits.
//
// Everything on screen is the *edited* timeline. Cutting does not grey a
// stretch out, it removes it: the scrubber shortens, the film strip closes
// over the hole, and the frame counter counts what will be written. Source
// times live only in `cuts`, `keyframes`, `scenes` and the calls into the
// engine; `outToSrc` / `srcToOut` are the only places the two meet.

window.addEventListener("error", (e) => jlog(`error ${e.message}`));
window.addEventListener("unhandledrejection", (e) => jlog(`reject ${e.reason}`));

const T = window.__TAURI__ || {};
const invoke = T.core && T.core.invoke;
const listen = T.event && T.event.listen;
const emit = T.event && T.event.emit;
const dialog = dialogOver(T);
const jlog = (m) => invoke && invoke("log", { msg: String(m) });
jlog("main.js start");

import { fmt, chLabel, cmNote, blankKey, noBrowserMenu, noNativeDrag, notch, dialogOver, unplayedOf, cutsBeyond }
  from "./shared.js";
import { t as tr, applyStatic, setLang, onLangChange, confirmWithOs } from "./i18n.js";
import * as prefs from "./prefs.js";

const el = (id) => document.getElementById(id);
const track = el("track");
const ctx = track.getContext("2d");

let src = null;
/// What the recording is called, when that is not its file name: a
/// recording on a BDAV disc is named by the disc's index, and the file it
/// is in is called `00001.m2ts`.
let shownName = null;
/// Where a mark file for this recording would be, without an extension. What
/// the list window worked out (`side` at `editor-open`): beside the disc for
/// a recording on one, because inside an image there is nothing to be beside.
let sideBase = null;
let playhead = 0; // source time, always on material that still exists
let selA = 0; // selection, in output time
let selB = 0;
/// Whether the selection was taken out by the last ✂ and nothing has been
/// marked since. IN and OUT are still somewhere -- collapsed onto the join --
/// but they no longer select anything, so the picture and the timeline stop
/// showing them and Del has nothing to take. Putting either end down again
/// is a new selection.
let selGone = false;
/// IN and OUT as the open put them back from the row's edit, until the walk
/// lands. A selection the row came back with was set on the timeline its
/// last visit's walk had laid out -- that head, those seams -- and stands on
/// the same output once this one's lands; only one set during this walk is
/// on the outline's and has to be moved onto its pictures. See
/// `pointsArrived`.
let selArrived = null;

/// The cuts and marks the row arrived with, for `rejoinedOnto`: they were
/// saved on the clock the file is read on once walked, where what was cut or
/// marked during the walk was put down on the clock the outline read.
let rawKept = null;
/// Whether the walk of this visit found the recording to be recordings joined
/// end to end where its outline had read one (`rejoinedOnto`). A mark file
/// read before then was clamped to the outline's length, which is the
/// broadcast's and shorter than the joined clock its numbers count on; see
/// `recountEarly`.
let rejoined = false;

/// Put down by `fn` what is on the clock the walk reads, while the outline
/// is up: a mark file's numbers (counted on the walked recording, as
/// `markNumbers` writes them -- and as anything that counts a joined file's
/// pictures in file order does), a `.cm.json`'s seconds, a detection's answer
/// (the backend reads the walked recording). Kept with what the row arrived
/// with (`rawKept`), out of the move `rejoinedOnto` makes when the walk
/// lands: moved, every one past a dropped overlap stood that far on.
function onWalkClock(fn) {
  const kept = rawKept;
  if (kept === null || walked()) return fn();
  const cutsWere = normalise(cuts);
  const keysWere = keyframes.slice();
  const out = fn();
  kept.cuts = normalise(kept.cuts.concat(cutsBeyond(normalise(cuts), cutsWere)));
  kept.keys = kept.keys.concat(keyframes.filter((t) => !keysWere.some((h) => Math.abs(h - t) < 1e-9)));
  return out;
}

/// A recording that can turn out to be several joined end to end: a transport
/// stream, and not a disc's clip.
const mayBeJoined = () => /\.(ts|m2ts|mts)$/i.test(src.path) && !/[\\/]STREAM[\\/][^\\/]*$/i.test(src.path);

/// Whether what this window would hand the list now can still be on a clock
/// the walk has yet to settle. A transport stream's walk can find it to be
/// recordings joined end to end that its outline read as one (`cat` of two
/// reservations of one channel, each overlapping the next), and what a hand
/// put down before that landed is moved onto the joined clock only when it
/// lands in here (`rejoinedOnto`). Handed over before then -- OK, another row,
/// the window's cross -- every cut past the join took the pictures as far
/// before it as the overlap was long, and kept the ones the user had cut.
///
/// Only with something done by hand during the arrival (`editedWhileArriving`:
/// a cut, a mark, a cover): an untouched row has nothing on the outline's
/// clock, and what files and detections put down is on the walk's
/// (`onWalkClock`). Not a disc's clip (`…/STREAM/…`), whose walk is the
/// disc's map and is read in a moment, and never another kind of file.
///
/// Except where a ✂ stands between two pictures until the walk can say which
/// they are (`rawEdges`): any recording, until `edgesLanded` has them. Handed
/// over before then, the cut took a picture too many.
function owesWalk() {
  return (
    !!src &&
    editId !== null &&
    opening === editId &&
    shownId === editId &&
    walkFailed === null &&
    editedWhileArriving &&
    walkWaived !== editId &&
    (rawEdges.length > 0 || (!walked() && mayBeJoined()))
  );
}

/// The wait `owesWalk` asks for, while it lasts: shared by everything that
/// waits (OK, a row double-clicked in the list, the window's cross), so that
/// one ✕ on the band stops all of them. See `waitForWalk`.
let walkWait = null;
/// The row whose edits were handed over without waiting for the walk
/// (「このまま渡す」 on the band): from then on this visit owes nothing, and
/// what it hands the list is on the outline's clock, as 0.9.2 handed it. A
/// walk that hangs -- a share that stopped answering without failing --
/// otherwise held the edits for ever (OK, the cross and another row waited,
/// and 保存 / 出力開始 were refused). Cleared at every new visit.
let walkWaived = null;
/// What the backend was last told about the window's cross (`tellHold`).
let heldClose = false;
/// Whether the last report to the list said the walk was owed.
let walkOwedSaid = false;
let holdTimer = null;

/// Tell the backend whether the window's cross is to wait for the walk
/// (`hold_editor_close`): the window goes at once otherwise, and with it the
/// walk, and the list keeps what the outline's clock made of the cuts. Kept
/// up to date while it is held, so that a walk that lands, fails or is
/// overtaken lets go of the cross with nobody pressing anything.
function tellHold() {
  // And the list, which holds the row back while the last report said the
  // walk was owed (`walkOwed` in `captureEdit`): told once it no longer is,
  // which nothing else need report -- a walk that failed, or landed with
  // nothing to move.
  //
  // Sent now rather than on `sync`'s debounce: the hold is let go below in
  // the same breath, and a cross pressed in the 150 ms after the landing
  // closed the window before the report went -- the list kept the one on the
  // outline's clock, and the run took other pictures past each join.
  // Not while the edges of a ✂ are still going onto their pictures
  // (`edgesLanded`): the list would take the row without that.
  if (walkOwedSaid && !owesWalk() && !leaving && (cutting === null || (src && src.variable))) {
    walkOwedSaid = false;
    syncNow();
  }
  // And a ✂ still asking the stage where OUT's picture ends (`cutting`):
  // the cross closed the page in that wait, and the cut never landed.
  // Nor one not sent yet, behind a message still on its way (`tell`).
  // Nor an edit whose report is still due (`sync`), or on its way with the
  // cross held for it: pressed in those 150 ms the window went without it.
  const want =
    owesWalk() || walkWait !== null || cutting !== null || tellBehind > 0 || syncTimer !== null || (heldClose && telling !== null);
  if (want !== heldClose && invoke) {
    heldClose = want;
    invoke("hold_editor_close", { hold: want }).catch((e) => jlog(`hold_editor_close: ${e}`));
  }
  clearTimeout(holdTimer);
  holdTimer = heldClose ? setTimeout(tellHold, 250) : null;
}

/// What the band says is waited for, and what 「このまま渡す」 costs: the
/// read, and cuts moved past a join of recordings; or, once the read is in,
/// the edges of a cut on their way onto their pictures (`edgesLanded`), and
/// a picture at the end of it -- the cost during the read too, on a file
/// that is not joined end to end.
function saySoWait() {
  if (!src) return;
  const joined = !walked() && mayBeJoined();
  const band = el("walk-wait");
  const put = (node, key, title) => {
    if (node.dataset[title ? "i18nTitle" : "i18n"] === key) return;
    node.dataset[title ? "i18nTitle" : "i18n"] = key;
    if (title) node.title = tr(key);
    else node.textContent = tr(key);
  };
  const cost = "editor.walkWait.edgesWarn";
  put(band.querySelector(".ww-text > span"), walked() ? "editor.walkWait.edges" : "editor.walkWait");
  put(band.querySelector(".ww-warn"), joined ? "editor.walkWait.warn" : cost);
  put(el("walk-wait-give"), joined ? "editor.walkWait.giveTitle" : cost, true);
}

/// Wait for the walk `owesWalk` is about, with the band saying so and a
/// button (and Escape) to stop waiting. True once it has landed (or the open
/// is over); false where the wait was stopped, the walk failed or the visit
/// was thrown away (キャンセル) -- the window then stays where it is, with
/// every edit in it.
function waitForWalk() {
  if (walkWait) return walkWait.done;
  let stop = () => {};
  let give = () => {};
  const done = new Promise((resolve) => {
    let over = false;
    // When the walk was first seen to have landed: the edges it puts onto
    // their pictures (`edgesLanded`) are waited for as well, within the
    // bound `cutsLanded` keeps.
    let landed = null;
    const end = (go, why) => {
      if (over) return;
      over = true;
      clearInterval(timer);
      walkWait = null;
      switchAsked = null;
      el("walk-wait").hidden = true;
      el("editor-ok").disabled = false;
      if (why) el("status").textContent = tr(why);
      tellHold();
      resolve(go);
    };
    stop = () => end(false, "editor.walkWait.stopped");
    give = () => {
      walkWaived = editId;
      jlog("the edit is handed over without waiting for the walk");
      end(true);
    };
    const timer = setInterval(() => {
      if (leaving) end(false);
      else if (walkFailed !== null) end(false, "editor.walkWait.failed");
      else if (!owesWalk()) {
        landed = landed ?? Date.now();
        if (!cutting || Date.now() - landed > 10000) end(true);
      }
      if (!over) saySoWait();
    }, 50);
  });
  walkWait = { done, stop: () => stop(), give: () => give() };
  saySoWait();
  el("walk-wait").hidden = false;
  el("editor-ok").disabled = true;
  jlog("waiting for the walk before the edit is handed over");
  tellHold();
  return done;
}
el("walk-wait-stop").addEventListener("click", () => {
  if (walkWait) walkWait.stop();
});
el("walk-wait-give").addEventListener("click", () => {
  if (walkWait) walkWait.give();
});
/// Counts `editor-open`s, so that a row asked for while the walk is waited
/// for gives way to one asked for after it. See the `editor-open` handler.
let opensAsked = 0;
/// The row the list asked for while the window waits on the walk of the row
/// it is on (the `editor-open` handler): the list is on that row by then, so
/// キャンセル in the wait first sends it back to this one (`cancelEdit`).
let switchAsked = null;
// A page put up again in a window that is already up starts unheld: the
// flag the page before it set would leave the cross doing nothing.
if (invoke) invoke("hold_editor_close", { hold: false }).catch(() => {});
/// The selection as the open put it back, and the head it was measured on
/// where that was not a walked timeline (`selOutline` in the edit): a visit
/// left before its walk landed set IN and OUT on its outline, and taken on
/// the next visit as walked (`selArrived`) they stood the head's difference
/// off -- 15 frames on a recorder's clip whose map starts late -- once that
/// visit's walk landed. Null `outline` is a walked selection. Kept to say
/// the same of it again where this visit is left before its own walk lands.
let selFrom = null;
/// What a row came back with -- IN, OUT, the playhead -- where the outline
/// had no timeline to put it on: a recording whose container states no
/// length comes up 0 s long, and clamped onto that the selection was gone
/// and the playhead at the head, on screen once the walk landed and in what
/// an OK during the walk handed back. Held until the walk lands, and only
/// while nothing has moved them. See `pointsArrived` and `captureEdit`.
let heldSel = null;
/// Whether the marks in the picture's corners are drawn. Read at open, and
/// told again by the list window when 環境設定 changes it. See `paintMarks`.
let marksOn = prefs.get("pictureMarks") !== false;
let dragging = null;
/// Where IN and OUT stood when a tab was taken hold of. See the `mouseup`
/// handler under the scrubber.
let dragFrom = null;
let cuts = []; // source ranges taken out
/// What the cuts keep, as the ranges handed to the engine: `keeps` before
/// a recorder's seams take out what no cut writes. See `rebuildTimeline`.
let keptRanges = [];
let keeps = []; // [{a, b, at}] source ranges that survive, with output offset
let gops = []; // output times where a GOP starts
let seams = []; // output times of the joins in `joinTimes()`
let outDur = 0;
let keyframes = []; // source times
let activeKey = null; // source time of the selected mark, null for none
/// The marks a Del in the left column would take away, as source times.
///
/// The one picked out is where the window is looking and travels with the
/// edit -- the history carries it, and a cut picks out the join it just made.
/// This is a hand choosing cards to be rid of, and nothing else in the window
/// means anything by it: it is never saved and never sent to the list.
/// `activeKey` is the anchor Shift measures a run from, so the two are kept
/// apart rather than folded into one list with a current item.
///
/// Thinned to what is still on the list every time the list is drawn, so a
/// cut that takes a chosen mark away leaves the rest of the run chosen. A
/// step through the history and a recording being opened empty it outright:
/// neither is the list the hand was choosing from.
let pickedKeys = [];
/// Which mark file this recording came up with beside it, if any.
///
/// What it decides is whether a detection the list hands over puts its marks
/// down: a list somebody has kept is an answer about this recording, and a
/// detection is another one, and the two in the same column are neither. A
/// saved detection is the exception -- it *is* a detection, already on the
/// timeline -- so the one the list is holding is the same news arriving
/// twice. See the `editor-open` handler.
let markFileKind = null;
/// The chapter points the recording came with, on the stream's own clock:
/// the disc's index for a recording off a disc, and otherwise the file's own
/// chapter list -- an MP4's or a Matroska file's. Put down when the recording
/// is opened; kept so that the menu can put them down again after a clear.
/// Empty for a file that has none, which is every broadcast `.ts`.
let discChapters = [];
/// Whether those chapters are still to be put down on this visit: from the
/// moment a first visit opens the recording until the walk has finished and
/// they are on the timeline. An OK in between used to hand the list an
/// edit with no marks in it, which the list then took at its word -- and the
/// row lost the chapters it would have kept had nobody opened it at all.
let chaptersDue = false;
let cmBlocks = [];
/// Where the picture goes flat and where the sound goes quiet: one entry per
/// stretch, in source time, `kind` being "black", "white" or "quiet".
///
/// Detected rather than read off the recording: the clip list's lane writes
/// these down, this window asks for them when it opens and runs them again on
/// the two menu lines. What *is* work is the marks they put at each end,
/// which are marks like any other from the moment they land.
///
/// Carried in the edit all the same, so that a project written today draws
/// its bands again next month. The cache both windows read is a cache -- it
/// is pruned, it is thrown away when a pass stops meaning what it did, and it
/// is on the machine the detection was made on rather than in the file
/// somebody saved. A detection is minutes of reading the recording, and a
/// project that holds the cuts but not what they were made against is a
/// project that has to be detected again to be read.
let flatRuns = [];
/// The sentence under the last detection, kept so it can travel back to the
/// list with the rest of the state -- the row there says what was found, and
/// a detection run in here has to reach it.
let cmSummary = "";
/// How the last detection read the recording -- the captions, the logo, or
/// the silence alone. Kept beside the blocks because the sentence above is
/// written in the language that was up when it was made, and a finding saved
/// beside the recording has to be able to say it again in the other one.
///
/// Null where the blocks arrived without it, which is a project file written
/// by a version that did not carry it. The sentence is then all there is.
let cmFinding = null;
/// What this recording has already been detected with, one entry a
/// detection: for the commercials whether the short inserts were looked for,
/// and for the two flat passes the question `prefs.flatAsked` puts. Null
/// where no detection is known. Compared with 環境設定 as it stands whenever a
/// line that asks for one is drawn, so a detection made under settings since
/// changed is simply not the same question, and asking again is offered.
///
/// From the list (`editor-open` says what the row holds), from a detection
/// run in here, from the cache on the way in, and from the row's own edit.
let detectedWith = { cm: null, blank: null, quiet: null };
/// A commercial detection running from here. See `paintDetectCm`.
let cmBusy = false;
let scenes = [];
let warmed = false;
/// Whether there are held pictures to read -- which happens well before
/// `warmed`, because the pass that makes them hands them over as it goes.
/// The film strip, the scroll search and the mark cards want this one; only
/// the scene index has to wait for the pass to end.
let held = false;
/// The step looking for the next picture, while it asks (`stepPicture`); put
/// down by any other move of the playhead. Across a long hold a step asks a
/// dozen times and takes seconds, and End (or Home, or the timeline) pressed
/// meanwhile on the picture it started from was undone by the asks that
/// followed: on the last picture after a 20 s still, ← then End left the
/// playhead on the picture before, and O there selected from the head.
let stepOwner = null;
/// Whether the scrub being asked for is the step's own.
let stepAsking = false;
/// Moves of the playhead other than a step's own asks (`showFrame`,
/// `scrubTo`), counted: a ✂ that waits on the stage (`exactEnd`) tells by it
/// whether a hand moved the playhead meanwhile. End pressed 0.3 s after Del
/// on a phone recording, while the stage was still asked where OUT's
/// picture ends, was undone when the cut landed: the playhead went back to
/// the join, and the O pressed next stood there.
let playheadMoves = 0;
let proxied = false; // whether the pictures now come from a proxy
let interval = 0.5;
let previewToken = 0;
/// The last of those whose picture is up, or whose ask failed. See
/// `stageSettled`.
let stageTold = 0;
/// Source time of the picture on the stage, or -1 for none. What `paintFast`
/// weighs its stand-in against before putting it up.
let shownTime = -1;
let stripToken = 0;
let hoverToken = 0;
let stripShots = [];
let stripCache = null;
/// Mark time -> a promise for that mark's picture. Promises rather than URLs
/// so that a re-render during a decode joins the decode already running.
const cardThumbs = new Map();
/// Mark time -> the guess standing in for it until the walk lands, by the same
/// key. Kept rather than only painted: the walk landing renders the list
/// again, and a card that has something in it must not go back to blank on the
/// way to having the right thing in it.
const cardGuesses = new Map();

const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v));
const frame = () => (src && src.fps > 0 ? 1 / src.fps : 1 / 30);
const frameNo = (t) => Math.round(t * (src ? src.fps : 30));

// --- the edited timeline ------------------------------------------------

function normalise(list) {
  const sorted = list.filter((r) => r.b > r.a).slice().sort((x, y) => x.a - y.a);
  const out = [];
  for (const r of sorted) {
    const last = out[out.length - 1];
    if (last && r.a <= last.b) last.b = Math.max(last.b, r.b);
    else out.push({ a: r.a, b: r.b });
  }
  return out;
}

/// Where the material begins, which is where frame 0 is.
///
/// The first picture that can be decoded rather than the container's zero: a
/// broadcast recording frequently opens most of a second in, and the timeline
/// starts at the picture and not at the clock.
///
/// The walk's list of access points is the exact answer and `head` is the
/// same picture read off the front of the file, which is what there is to go
/// on while the walk is still reading. Before either -- a file whose opening
/// held no picture to find -- the clock's own zero, as before.
const headTime = () => (src ? (src.points.length ? src.points[0] : (src.head ?? 0)) : 0);

/// Where the frame holding the instant `t` begins, on a recording whose
/// fields repeat; the same instant everywhere else. The backend's
/// `weave::on_frame`, for what reaches the editor without passing through it.
///
/// A detection's ends and a silence are instants of their own, and under 2:3
/// pulldown a picture can begin half way through a frame. The stage shows the
/// frame holding such an instant, so a mark kept there was half a frame ahead
/// of the frame it showed: a step to the next mark landed on the same frame
/// and found that mark still ahead, and Insert on it put a second mark down
/// instead of taking the first away.
const onFrame = (t) => {
  if (!src || !src.pulldown || !src.points.length || !isFinite(t)) return t;
  const head = headTime();
  return head + Math.floor((t - head) / frame() + 0.25) * frame();
};

/// Recompute what survives the cuts, and where each surviving piece lands in
/// the output.
function rebuildTimeline() {
  keeps = [];
  keptRanges = [];
  gops = [];
  seams = [];
  outDur = 0;
  if (!src) return;
  // Material begins at the first access point, not at zero: nothing before
  // it can be decoded, and the planner clamps to it anyway. Starting the
  // timeline there is what makes the frame counter agree with the file that
  // actually gets written.
  let pos = headTime();
  const ranges = [];
  for (const c of cuts) {
    // A cut past the end keeps nothing, rather than a range that runs
    // backwards and takes its length off everything after it.
    const a = Math.min(c.a, src.duration);
    if (a > pos + 1e-6) ranges.push({ a: pos, b: a });
    pos = Math.max(pos, c.b);
  }
  if (pos < src.duration - 1e-6) ranges.push({ a: pos, b: src.duration });
  keptRanges = ranges;
  // Less the clock a recorder's seam holds no pictures at, which no cut
  // writes (`unwritten`; see `Source::unwritten` in the engine): counted, it
  // put the output counter, the marks and the chapters after it that much
  // late. A piece that resumes past one is `gap` -- the same range, and no
  // join anybody made.
  const holes = Array.isArray(src.unwritten) ? src.unwritten : [];
  for (const r of ranges) {
    let at = r.a;
    const from = keeps.length;
    for (const [a, b] of holes) {
      if (!(b > at) || !(a < r.b)) continue;
      if (a > at + 1e-6) keeps.push({ a: at, b: a, gap: keeps.length > from });
      at = Math.max(at, b);
    }
    if (at < r.b - 1e-6) keeps.push({ a: at, b: r.b, gap: keeps.length > from });
  }
  for (const k of keeps) {
    k.at = outDur;
    outDur += k.b - k.a;
  }
  // Where a GOP begins, in output time. The film strip is divided on these:
  // they are the picture boundaries the format actually has, and the only
  // places a cut costs nothing. A cut's own join counts too -- the first
  // surviving picture of a segment starts a run whatever it is.
  for (const k of keeps) {
    gops.push(k.at);
    for (const p of src.points) {
      if (p > k.a + 1e-9 && p < k.b - 1e-9) gops.push(k.at + (p - k.a));
    }
  }
  gops.sort((a, b) => a - b);
  // The same joins `joinTimes()` reports, on the output clock. One list, so
  // that "is this a join?" cannot answer differently for the mark in the
  // sidebar and the cell in the strip -- they are asking about one instant,
  // and both have to decode it rather than reach for the nearest key picture.
  seams = joinTimes().map(srcToOut).filter((o) => o !== null);
}

/// Source ranges to hand the engine, kept inside the file whatever rounding
/// the index arrived with.
const outputRanges = () =>
  keptRanges.map((k) => [Math.max(0, k.a), Math.min(src ? src.duration : k.b, k.b)]);
const outFrames = () => Math.round(outDur * (src ? src.fps : 30));

/// Source time to output time; null when the material has been cut away.
///
/// A range is `[a, b)` -- the picture at `b` is the first one the cut took --
/// so a time sitting exactly on a join belongs to what follows it, not to
/// what came before. Getting this wrong leaves the first cut picture on
/// screen and in the strip, still being counted as if it survived.
function srcToOut(s) {
  // A picture stored up to two ticks of a coarse clock before a range's
  // start is that range's first picture: the cutter reads the bound so
  // (plan.rs `on_the_pictures`), and ✂ ends a cut a frame past OUT's stored
  // time, which on a millisecond clock is up to 0.7 ms past the picture
  // after it. Called cut away, that picture made the stage ask a frame
  // earlier and show a removed one at the join (about a third of the cuts
  // on a 59.94 .mkv). Only before a start, where the time was in a cut.
  //
  // On a fine clock the cutter's own slack, a thousandth of a frame
  // (cut.rs `tol`): a 90 kHz clock cannot hold 3753.75 or 1501.5 ticks, so
  // at 23.976 and 59.94 the picture after OUT is stored up to a tick before
  // the end ✂ puts a frame past OUT's (a quarter / half of the cuts). The
  // cut keeps it; called cut away, J to the join showed a removed picture
  // and → stopped at the picture before the join.
  const slack = Math.max(2 * coarseTick(), src && !src.variable ? frame() * 1e-3 : 0);
  for (let i = 0; i < keeps.length; i++) {
    const k = keeps[i];
    if (s < k.a - 1e-9) {
      if (slack > 0 && s >= k.a - slack && (i === 0 || s >= keeps[i - 1].b - 1e-9)) return k.at;
      continue;
    }
    // The end of the recording is the one place `b` is inclusive: there is
    // no picture after it to belong to. A segment that ends because a cut
    // ended it is exclusive like any other -- its `b` is the first picture
    // the cut took, and treating it as still present leaves that frame on
    // screen at the end of the timeline.
    const openEnd =
      i === keeps.length - 1 && src !== null && k.b >= src.duration - 1e-6;
    if (s < k.b - 1e-9 || (openEnd && s <= k.b + 1e-9)) return k.at + (s - k.a);
  }
  return null;
}

/// As above, but a time inside a cut answers with the seam it fell into,
/// which is where the playhead belongs once its material is gone.
function srcToOutSeam(s) {
  const exact = srcToOut(s);
  if (exact !== null) return exact;
  let best = 0;
  for (const k of keeps) if (k.a <= s) best = k.at + (k.b - k.a);
  return best;
}

/// An output time less than half a frame before a join, as the join: the
/// picture nearest it on the edited timeline is the first one after the
/// join -- the picture before is more than half a frame back, and the one
/// the recording has there is the first the cut took. A keep's length is
/// the difference of two stored times, so the joins drift off the frame grid
/// by the clock's rounding (a millisecond a cut on .mkv / .webm, a tick of
/// 90 kHz at 23.976 / 59.94), and J to the frame the counter gives the join
/// landed just before it: the stage showed the picture before the cut, and
/// → from there came back to it every time, so the join could not be
/// stepped over. Only where the pictures keep to a rate.
function ontoJoin(o) {
  if (!src || src.variable) return o;
  const half = frame() / 2;
  for (let i = 1; i < keeps.length; i++) {
    const d = keeps[i].at - o;
    if (d > 1e-9 && d < half) return keeps[i].at;
  }
  return o;
}

function outToSrc(o) {
  if (!keeps.length) return 0;
  o = clamp(o, 0, outDur);
  for (let i = 0; i < keeps.length; i++) {
    const k = keeps[i];
    const len = k.b - k.a;
    const last = i === keeps.length - 1;
    // A time exactly on a join is the first picture *after* the cut.
    if (o < k.at + len - 1e-9 || (last && o <= k.at + len + 1e-9)) return k.a + (o - k.at);
  }
  return keeps[keeps.length - 1].b;
}

/// A stretch of output time, as the source ranges it is made of.
function outRangeToSrc(a, b) {
  const out = [];
  for (const k of keeps) {
    const len = k.b - k.a;
    const s = Math.max(a, k.at);
    const e = Math.min(b, k.at + len);
    if (e > s + 1e-9) out.push({ a: k.a + (s - k.at), b: k.a + (e - k.at) });
  }
  return out;
}

/// A stretch of source time, as the pieces of it that still exist.
function srcRangeToOut(a, b) {
  const out = [];
  for (const k of keeps) {
    const s = Math.max(a, k.a);
    const e = Math.min(b, k.b);
    if (e > s + 1e-9) out.push([k.at + (s - k.a), k.at + (e - k.a)]);
  }
  return out;
}

const playOut = () => srcToOutSeam(playhead);

// --- the history --------------------------------------------------------
//
// 取消 and やり直し step through the *operations*, not through the cuts
// alone. Somebody who cuts, looks at the join and decides the cut was wrong
// wants back what they had when they made it -- and what they had includes
// the selection they cut by, which is the thing they are about to adjust and
// cut again. Taking the cut out and leaving the selection collapsed on the
// join made them mark the range a second time to change it by a frame.
//
// So a step carries the whole of what an edit touches: the cuts, the marks,
// which mark was picked out, the selection and the playhead. Putting one back
// puts all of it back.

/// Where the state was before each edit, oldest first.
let past = [];
/// The states 取消 stepped out of, newest last. Emptied by the next edit:
/// stepping back and then cutting again is a new course, and what was ahead
/// on the old one cannot be reached from here.
let undone = [];

/// Everything an edit can touch.
///
/// `cuts` is copied a range at a time rather than by `slice`: the ranges
/// themselves are edited in place by `normalise`, so a shallow copy of the
/// list would hand the past a range the present goes on to move.
const snapshot = () => ({
  cuts: cuts.map((c) => ({ a: c.a, b: c.b })),
  keyframes: keyframes.slice(),
  activeKey,
  selA,
  selB,
  selGone,
  playhead,
});

/// What a recording arrives with is not something that was done to it.
///
/// The marks beside the file, the chapters off the disc, the blocks a
/// detection the list ran found -- all of them land on the timeline while the
/// recording is being opened, and not one of them is an edit. Counted as one,
/// 取消 sat lit on a window nobody had touched yet, and the first press of it
/// threw away the marks the window had opened with. `remember` says nothing
/// for as long as this is set.
let settling = 0;

/// Whether what is being put down is a detection's answer, which has a step of
/// its own (`putDetected`).
let detecting = false;

/// Put a recording's own marks down without writing them into the history.
async function settle(fn) {
  settling += 1;
  // The open this settle is part of. One that ends after the next row has
  // been sent is no news about what is on screen: the switch has let go of
  // the edits made during this row's arrival (`editedWhileArriving`), and
  // settled then it took them for what the row arrived with -- an Escape
  // while the next row was still coming in threw that row's cuts away
  // without asking.
  const gen = openGen;
  try {
    return await fn();
  } finally {
    settling -= 1;
    if (gen === openGen) settleMark();
  }
}

/// The timeline as one string: the cuts, the marks, and the tracks switched
/// off. Everything somebody can do to a recording in here and nothing they
/// can only look at -- where the playhead is and what is selected are not
/// work, and leaving with them somewhere else is not losing anything.
function editSignature() {
  return JSON.stringify([cuts.map((c) => [c.a, c.b]), keyframes, dropStreams, poster]);
}

/// Which row of the list is being cut. Not the path: the same recording can
/// be in the list twice, cut two different ways, and what comes back out of
/// here has to land on the row it came from.
let editId = null;
/// The row whose recording is up (`src`): set where an open puts its own
/// recording up. Not always `editId`'s row -- an open that fails before its
/// outline leaves the last row's recording on screen, and that is the row
/// the window goes back to (see the `editor-open` handler).
let shownId = null;
/// The row whose open failed last, so that being sent it again is another
/// attempt rather than a window that thinks it is already on that recording
/// (the window can go on as that row: see the `editor-open` handler).
let failedId = null;
/// The row on screen, where its own open was overtaken after its recording
/// came up and never got to the end (its walk cut short, most often): a
/// failed open that leaves the window on it leaves it unwalked, its plan
/// reading for good, and being sent it again is then another attempt too.
let stalledId = null;
/// Which open put the recording on screen up (`shownId`), and which open last
/// ran to its end, by `openGen`. See `stalledId`.
let shownGen = 0;
let wholeGen = 0;
/// Whether the list has named a recording yet. See `announceReady`.
let answered = false;
/// The row being loaded, if one is. See the `editor-open` handler.
let opening = null;
/// A second `editor-open` for the row in `opening`, when it carries a CM
/// finding the first did not: the list sends one when a detection lands on
/// the row being opened. Taken up once the open is done. See `editor-open`.
let lateOpen = null;
/// `flat-found`s for the row in `opening` that landed while the row before it
/// was still in place (`swapping`): put down then, they went onto the old
/// row's timeline and were replaced with it, and a row that came back with
/// stretches of its own kept those over the lane's newer answer. Taken up as
/// soon as the row has replaced it. See `openPath`.
let lateFlat = [];
/// Whether the row coming up has yet to replace the one before it: its cuts,
/// marks and settings. Shorter than `opening`, which lasts through the walk
/// -- and a cut placed during the walk, which is allowed, has to be sent.
/// See `captureEdit`.
let swapping = false;
/// Whether what is on screen is still wholly the row before the one coming
/// up: `swapping`, and that open has not put its own recording up yet
/// (`shownId` is still the other row). An open that hangs -- a share that
/// stopped answering -- leaves the window here for as long as it hangs, and
/// what is done in it then is done to the row on screen: sent under that
/// row (`captureEdit`), kept by OK, and dropped by Escape with the rest of
/// that row's visit (`cancelEdit`).
const showingLeft = () => swapping && src !== null && shownId !== null && shownId !== editId;
/// What that row was owed, while `showingLeft`: the open on its way has
/// already set `discChapters`, `unplayedCuts` and the rest for itself, and
/// keeps the shown row's in `outlineLeft`. Null otherwise.
const shownFacts = () => (showingLeft() && outlineLeft ? outlineLeft : null);
/// Whether the row up is a first visit whose mark files (`.keyframe`, Trim,
/// `.cm.json`) have not been read yet. A recording whose head the outline
/// could not find reads them only after the walk, and a Ctrl+H in that wait
/// wrote the empty timeline over the very file about to be read. Set when an
/// open starts, cleared once `loadMarkFiles` has run for it; left set where
/// the open fails before that, since what is on screen is then not this
/// recording's answer either. See `saveMarks`.
let marksDue = false;
/// Whether the row up has yet to have its mark files read at all: a first
/// visit until `loadMarkFiles` has run for it, and a visit after one left
/// before that (OK during the walk of a recording whose files are read only
/// after it). Sent with the edit, so that the next visit reads them: taken
/// as an ordinary revisit, the row never had its `.keyframe`, Trim line or
/// `.cm.json` read on any visit, and a disc title got its chapters instead.
let filesDue = false;

/// The same string for the timeline as it arrived.
///
/// What it is for is Escape, which throws away the session: the question it
/// asks is whether there is anything to throw away, and the answer is not the
/// undo history. Marks a recording came up with are not an edit -- `settling`
/// says so -- and neither is a detection, and undoing every cut back to the
/// start leaves a window that has nothing in it to lose.
let arrivedAs = "";
/// Set by an edit made while a row was still coming up. See `remember`.
let editedWhileArriving = false;
const settleMark = () => {
  // Nothing counts as "as it arrived" once somebody has worked on it during
  // the arrival: leaving asks, rather than throwing their cut away.
  arrivedAs = editedWhileArriving ? "" : editSignature();
};
const touched = () => !!src && editSignature() !== arrivedAs;
/// After a detection has put its marks down on an open timeline.
///
/// The marks are not an edit, so a window nobody had worked on stays one
/// that closes without asking. One that had been worked on keeps its old
/// mark: moved on to the whole timeline, cuts and all, Escape then threw away
/// every cut made before the detection without a word.
const settleUnlessTouched = (was) => {
  if (!was) settleMark();
};

/// Put a detection's answer down by `fn`, settled the way the one above is.
///
/// While the row is still arriving it lands as part of what the row arrives
/// with. A detection can answer then -- the silence pass takes seconds and the
/// walk over a share most of a minute, and a lane can finish on the row being
/// opened -- and through `remember` its marks counted as somebody's edit made
/// during the arrival: the row was badged 編集済み and Escape asked, over a
/// window nobody had touched.
function putDetected(fn) {
  if (opening !== null) {
    // Still a step 取消 can take back, as it is once the row is in: settled,
    // `remember` says nothing, and a detection run during the walk was the
    // one edit in the window with no way back but deleting its marks one at
    // a time. Only where it changed what is kept or marked, as `addKeyframes`
    // asks.
    const step = snapshot();
    const sig = editSignature();
    settle(() => {
      detecting = true;
      try {
        onWalkClock(fn);
      } finally {
        detecting = false;
      }
      if (editSignature() === sig) return;
      past.push(step);
      if (past.length > HISTORY_DEPTH) past.shift();
      undone = [];
      paintHistory();
    }).catch((e) => jlog(`detection: ${e}`));
    return;
  }
  const was = touched();
  fn();
  settleUnlessTouched(was);
}

/// How far back 取消 reaches.
///
/// A step is the cuts, the marks and where the window was looking -- numbers,
/// not pictures -- so a hundred of them cost less than a single still. Taking
/// the blocks out of an hour's recording is dozens of edits before the first
/// of them has been looked at again, and a history that runs out in the middle
/// of that is one that cannot put anybody back where they started.
const HISTORY_DEPTH = 100;

/// Put down where we are, on the way into an edit.
///
/// `state` is for the one edit that cannot say so on its way in: a tab
/// dragged along the scrubber moves IN or OUT on every pointer event, and a
/// step per event is a history nobody can walk back. The drag hands in where
/// the selection was when the hand closed on it. See the pointer handlers.
/// `hand` is for an edit that reaches here after an await: `window.event` is
/// gone by then, and a ✂ on a variable-rate recording waits on the stage
/// (`exactEnd`) before it cuts. Its handler says whether a hand started it.
function remember(state = snapshot(), hand = null) {
  // A settle spans the reads it waits on -- a mark file or the cache over a
  // share, seconds of them -- and a Del pressed in that wait is somebody's
  // edit, not the recording's own marks: said nothing for, it had no undo
  // step and was counted as what the row arrived with, so Escape threw it
  // away without asking. What a settle puts down itself runs from the answer
  // to a read, never inside an input event.
  const byHand = hand !== null ? hand : !!(window.event && window.event.isTrusted);
  if (settling && !byHand) return false;
  // An edit made while the row is still coming up -- a cut placed during the
  // walk, which is allowed -- is somebody's work, and the arrival that ends
  // after it must not count it as what the row arrived with.
  //
  // Only an edit that changes what is kept: moving IN or OUT goes into the
  // history too, and counted here it left a row that had only been looked at
  // marked as edited and asking before Escape for the rest of the session.
  // The edit follows this call in the same handler, so it is done by the
  // time a microtask runs.
  // Not one made on the row before it while that is still all the screen
  // holds (`showingLeft`): that edit is sent as that row's, and is not the
  // arriving row's.
  if ((opening !== null || settling) && !showingLeft()) {
    const before = editSignature();
    queueMicrotask(() => {
      if (editSignature() !== before) editedWhileArriving = true;
      tellHold();
    });
  }
  past.push(state);
  if (past.length > HISTORY_DEPTH) past.shift();
  undone = [];
  paintHistory();
  return true;
}

function paintHistory() {
  el("undo-cut").disabled = past.length === 0;
  el("redo-cut").disabled = undone.length === 0;
}

/// One step through the history, either way: 取消 goes back through `past`,
/// やり直し forward through `undone`.
///
/// What is on screen goes on the other pile on the way out, and it is taken
/// here rather than when the edit was made: the selection and the playhead go
/// on moving between edits, and 取消 followed by やり直し has to land where
/// it started, not where the cut left things.
function stepHistory(from, to) {
  if (!from.length) return;
  if (playing) stopPlay();
  to.push(snapshot());
  const back = from.pop();
  cuts = back.cuts.map((c) => ({ a: c.a, b: c.b }));
  keyframes = back.keyframes.slice();
  activeKey = back.activeKey;
  // The list this step puts back is not the list the hand was choosing from.
  pickedKeys = [];
  afterCutsChanged(back);
  endsArrived();
  showFrame(playhead);
}

/// Every cut in the window comes through here, and every cut puts playback
/// down on the way.
///
/// A cut moves the playhead: the material under it may be the material that
/// has just gone, and the ends of the edit each ask for a still of where
/// they left things. Playback carrying on through that is two things driving
/// the stage at once, and the still loses -- which reads as a ✂ that did not
/// take. 取消 has always stopped for the same reason; the cut buttons did not
/// because nothing but the keyboard used to reach them while something was
/// playing.
function applyCuts(next, hand = null) {
  if (playing) stopPlay();
  remember(snapshot(), hand);
  cuts = normalise(next);
  afterCutsChanged();
}

/// Source times where the timeline has closed over a cut. Cutting the head of
/// the recording leaves only one segment and so no *internal* join -- but its
/// new beginning is a join like any other, and counts here.
function joinTimes() {
  // Not where a range resumes past a seam: nobody cut there.
  const list = keeps.slice(1).filter((k) => !k.gap).map((k) => k.a);
  const head = headTime();
  if (keeps.length && keeps[0].a > head + endHalf()) list.push(keeps[0].a);
  return list.sort((a, b) => a - b);
}

/// Whether the cut that closes up at the join `t` is wholly one the disc's
/// playlist made (`unplayedCuts`). The list's own rule (`playlistCutBefore`
/// in app.js), on the same cuts.
function playsJoin(t) {
  // The shown row's, while the next row's open hangs: judged against that
  // row's (`shownFacts`), a cut made then put a mark -- a chapter -- on
  // every join the playlist made.
  const played = (shownFacts() || { unplayedCuts }).unplayedCuts;
  if (!played.length) return false;
  const cut = cuts.find((c) => Math.abs(c.b - t) < 1e-6);
  return !!cut && cutsBeyond([cut], played).every((r) => r.b - r.a < 1e-3);
}

/// `back` is the state being put back, when this is a step through the
/// history rather than an edit. It says where to leave the playhead and the
/// selection, and it has already said which mark is picked out.
function afterCutsChanged(back = null) {
  // The list is told about every cut as it happens, not at OK; see `sync`.
  sync();
  const before = playOut();
  const had = joinTimes();
  rebuildTimeline();
  // Every join a cut leaves behind is worth a mark: it is exactly the place
  // you will want to come back to and check.
  const joins = joinTimes();
  // The join this edit just opened is the place to look, so select its mark --
  // whether the join brought the mark with it or landed on one that was
  // already there, as it does when you cut a detected break out. A step
  // through the history picks nothing out here: the state being put back
  // carries the mark that was picked out when it was current.
  if (!back) {
    const fresh = joins.filter((t) => !had.some((o) => Math.abs(o - t) < endHalf()));
    // And only that mark: the cards chosen before the cut were a choice
    // about the list as it was, and left standing beside the new one they
    // were what the next Del took away.
    if (fresh.length) {
      activeKey = fresh[fresh.length - 1];
      pickedKeys = [];
    }
  }
  // Not where the cut before the join is one the disc's playlist made and
  // nobody else: those make no chapter (`playlistCutBefore` in app.js), and a
  // mark put down there by the next cut somebody made anywhere else was one
  // all the same -- every stretch the playlist leaves out came out of the
  // file with a chapter at its end.
  const all = keyframes.concat(joins.filter((t) => !playsJoin(t))).sort((a, b) => a - b);
  keyframes = all.filter((t, i) => i === 0 || t - all[i - 1] > endHalf());
  paintHistory();
  playhead = outToSrc(clamp(back ? srcToOutSeam(back.playhead) : before, 0, outDur));
  selA = clamp(back ? back.selA : selA, 0, outDur);
  selB = clamp(back ? back.selB : selB, selA, outDur);
  if (back) selGone = !!back.selGone;
  stripCache = null;
  renderKeyframes();
  updateReadouts();
  draw();
  scheduleStrip();
  schedulePlan();
}

// --- keyframes ----------------------------------------------------------

/// The selected mark is remembered by time, not by its place in the list:
/// cutting inserts joins and renumbers everything below them.
const isActive = (t) => activeKey !== null && Math.abs(t - activeKey) < endHalf();

/// Is this mark one of the ones chosen for a Del? Compared the way
/// [`isActive`] compares, and for the same reason.
const isPicked = (t) => pickedKeys.some((k) => Math.abs(k - t) < endHalf());

/// Is this output time a join a cut left behind? Cutting the head of the
/// recording leaves no *internal* join, but its new first picture is one all
/// the same -- which is why this reads the list rather than the segments.
const isJoin = (o) => seams.some((s) => Math.abs(s - o) < 1e-9);

/// A decoded picture is the frame at that instant whatever the edit around it
/// looks like, so the time alone identifies it: unlike a held picture, it does
/// not have to be thrown away when a cut turns the mark into a join.
const cardKey = (t) => t.toFixed(3);

/// Fill a card while its decode runs.
///
/// The held pictures are key pictures, so the nearest one to a mark is up to
/// half a GOP away -- seven frames, on broadcast material. Close enough to say
/// "about here" for the moment it is up, and it costs nothing, the picture
/// being already in memory. Not close enough to keep: `paintCards` replaces it.
///
/// A mark on a join gets nothing instead. There the nearest key picture is
/// usually the last one the cut took away -- material that is no longer in the
/// recording at all, which is worse to show than a moment of blank.
async function paintHeld(t, img) {
  if (!held || cardThumbs.has(cardKey(t))) return;
  const o = srcToOut(t);
  if (o !== null && isJoin(o)) return;
  try {
    const shot = await invoke("hover_thumb", { time: t });
    if (shot && !img.dataset.exact) img.src = shot.url;
  } catch {
    /* the decode below is the one that has to arrive */
  }
}

/// A guess at each mark's picture, for while the walk is still running.
///
/// The same seek the strip makes then: the container's own, which lands near
/// the instant rather than on it. One call for all of them, because the walk
/// is reading the same recording and over a share an open apiece is the
/// difference between cards that fill and a walk that stalls.
///
/// Not written into `cardThumbs`. That cache is the frame a card says it is
/// showing, and this is not that frame -- it is what stands there until there
/// is one.
async function paintGuesses(times, imgs) {
  const want = times.map((_, i) => i).filter((i) => !cardThumbs.has(cardKey(times[i])));
  if (!want.length) return;
  const gen = openGen;
  let got;
  try {
    got = await invoke("glimpses", { path: src.path, times: want.map((i) => times[i]), width: 200 });
  } catch (e) {
    jlog(`glimpses for the cards: ${e}`);
    return;
  }
  // Pictures out of the recording before the one now up.
  if (gen !== openGen) return;
  want.forEach((i, k) => {
    const shot = got[k];
    if (!shot) return;
    cardGuesses.set(cardKey(times[i]), shot.url);
    if (!imgs[i].dataset.exact) imgs[i].src = shot.url;
  });
}

/// The frame at each mark's own time, decoded.
///
/// A card captions itself with the mark's time, so the picture beside it has
/// to be the frame at that time rather than a key picture near it. Marks do
/// not sit on key pictures: the flag button takes the playhead where it is,
/// and CM detection reports the frame the break is actually on.
///
/// One call for all of them. `thumbs_at` walks a run of nearby times in a
/// single pass and seeks between the rest, and against a proxy each one is
/// tens of milliseconds. Every mark's picture is cached as the promise for it,
/// so a re-render while the batch is still in flight waits on that batch
/// instead of asking for the same pictures again.
function paintCards(times, imgs) {
  if (!src) return;
  // Until the walk lands there is nothing open on the far side to decode an
  // exact frame from: the ask comes back empty, and the cards sat blank for
  // the whole of it -- a second a gigabyte, and longer over a share. The
  // guide tells you to go ahead and open a recording that is still being
  // read, and the film strip fills itself from the container's own guess
  // while it is; the cards were the one part of the window that did not.
  // They do now, and `pointsArrived` renders again, at which point the frame
  // the card says it is showing replaces the guess.
  if (!walked()) {
    paintGuesses(times, imgs);
    return;
  }
  const want = times.map((_, i) => i).filter((i) => !cardThumbs.has(cardKey(times[i])));
  if (want.length) {
    const batch = invoke("thumbs_at", {
      times: want.map((i) => times[i]),
      width: 200,
      exact: true,
    }).catch((e) => {
      jlog(`thumbs_at: ${e}`);
      return [];
    });
    want.forEach((i, k) => {
      const key = cardKey(times[i]);
      cardThumbs.set(
        key,
        batch.then((shots) => {
          const url = shots[k]?.url ?? null;
          // A decode that failed is not an answer worth keeping: drop it, so
          // the next render asks again rather than leaving the card blank for
          // as long as the file is open.
          if (!url) cardThumbs.delete(key);
          return url;
        })
      );
    });
  }
  times.forEach((t, i) => {
    cardThumbs.get(cardKey(t))?.then((url) => {
      if (!url) return;
      cardGuesses.delete(cardKey(t));
      imgs[i].src = url;
      imgs[i].dataset.exact = "1";
    });
  });
}

/// `more` among the marks in `list`, one to a frame.
function withMarks(list, more) {
  const all = list.concat(more).sort((a, b) => a - b);
  return all.filter((t, i) => i === 0 || t - all[i - 1] > endHalf());
}

/// Marks the recording brought, into the steps of the history. See
/// `addKeyframes`.
function marksToSteps(put) {
  for (const step of past.concat(undone)) step.keyframes = withMarks(step.keyframes, put);
}

/// `focus` is the mark to leave selected. Adding one by hand selects it; a
/// batch (CM detection) selects nothing, there being no one mark it is about.
///
/// `hand` as in `remember`, for one put down after a wait (`markPress`).
function addKeyframes(times, focus = null, hand = null) {
  const put = times.filter((t) => isFinite(t)).map(onFrame);
  const next = withMarks(keyframes, put);
  if (focus !== null) focus = onFrame(focus);
  // A mark is not a cut, but it is still something that was done, and 取消
  // steps back through what was done. A press that puts nothing down -- the
  // same frame marked twice -- is not something that was done.
  //
  // The recording's own marks -- the disc's chapters, a `.keyframe` over a
  // share -- can land after a step made by hand while they were on their way,
  // and that step knows nothing of them: 取消 of an I or a cut made during the
  // walk took every chapter away with it. Given to the steps as well.
  // One the hand has put down already is new to the steps before it.
  const more = next.length !== keyframes.length;
  if (more ? !remember(undefined, hand) && !detecting : settling && !detecting && !(hand ?? byHand())) marksToSteps(put);
  keyframes = next;
  // The new mark alone, for the reason `afterCutsChanged` gives.
  if (focus !== null && isFinite(focus)) {
    activeKey = focus;
    pickedKeys = [];
  }
  renderKeyframes();
  draw();
  scheduleStrip();
}

/// Only the marks whose material is still there.
///
/// A cut takes its keyframes with it, and undoing the cut brings them back.
/// Marks either side of a cut land on the same instant once it closes up --
/// the head of a commercial break and the return to the programme become one
/// join -- so only the later of them is kept: its picture is the one that
/// still exists.
function liveKeyframes() {
  const live = keyframes.filter((t) => srcToOut(t) !== null);
  return live.filter((t, i) => {
    const next = live[i + 1];
    return next === undefined || srcToOut(next) - srcToOut(t) > endHalf();
  });
}

/// Is the column of marks where the keyboard is?
///
/// What Del means depends on it: over that column it is about the cards
/// chosen there, and everywhere else in the window it is the cut. The
/// question is asked of the column rather than of each card because the ✕ on
/// a card is a button and takes the keyboard when it is clicked, and a hand
/// that has just pressed ✕ is still working in the list.
const keysHaveKeyboard = () => {
  const here = document.activeElement;
  return !!here && el("keyframes").contains(here);
};

/// The marks a Del in that column would take away: the ones chosen, or the
/// one card picked out where nothing has been chosen -- a cut picks its join
/// out, and Ctrl with the arrows walks the cards without choosing any.
function chosenKeys() {
  if (pickedKeys.length) return pickedKeys.slice();
  const one = liveKeyframes().find((t) => isActive(t));
  return one === undefined ? [] : [one];
}

/// Take marks away, however many of them there are.
///
/// One step in the history for the whole handful: a Del over a run of chosen
/// cards is one thing somebody did, and 取消 puts all of them back at once.
/// The ✕ on a card comes through here as well, as a handful of one.
function dropKeyframes(times, scroll = true, follow = false, hand = null) {
  const doomed = new Set(times);
  const next = keyframes.filter((t) => !doomed.has(t));
  // Nothing was on the list: not something that was done, and not a step.
  if (next.length === keyframes.length) return;
  remember(undefined, hand);
  // Where the cursor goes, the way the reference tool moves it: onto the card
  // that moves up into the place of the first one taken, or the last card
  // where nothing is left below. So a Del held over the column takes the
  // cards one after another, and the one the cursor was on is never left
  // standing for a mark that has gone. Only for a Del or a ✕ in the column,
  // and only where the cursor was on one of the marks taken: a ✕ on some
  // other card leaves it where it is, and Insert on the timeline is not
  // about the column at all.
  const was = liveKeyframes();
  const hit = was.findIndex((t) => doomed.has(t));
  const lostCursor = follow && times.some((t) => isActive(t) || isPicked(t));
  keyframes = next;
  pickedKeys = pickedKeys.filter((t) => !doomed.has(t));
  // A ✕ on one card of a handful gathered with Ctrl leaves the rest of the
  // handful chosen, for the Del that takes them next.
  if (lostCursor && !pickedKeys.length) {
    const live = liveKeyframes();
    activeKey = live.length && hit >= 0 ? live[Math.min(hit, live.length - 1)] : null;
    pickedKeys = [];
  } else if (times.some((t) => isActive(t))) {
    activeKey = null;
  }
  // Not scrolled to the card the cursor moved onto: the column stays where
  // it was, which is the point. After a run taken with Shift, that card can
  // be above the fold, and scrolling to it moved the column after all.
  renderKeyframes(scroll);
  draw();
  scheduleStrip();
}

/// Which marks the cards on screen stand for, and the pictures in them.
///
/// Kept so that a render which changes nothing about *which* marks there are
/// -- a click that picks a card out, a Ctrl that gathers another one -- can
/// dress the cards that are already there instead of making them again. See
/// the note on `renderKeyframes`.
let cardsShown = [];
let cardImgs = [];
/// Width over height of the pictures on the cards, once one has come in.
let cardAspect = 0;
const sameCards = (live) =>
  live.length === cardsShown.length && live.every((t, i) => t === cardsShown[i]);

/// Where a mark came from, as the row of tags under its time.
///
/// `null` where no detection is standing on it, which is most marks. See the
/// note in `renderKeyframes`: a card carries no such thing in it, so this is
/// read off the stretches that are on screen.
///
/// Each kind is followed by which end of its stretch the mark stands on --
/// `{` the start and `}` the end -- because a list of a dozen marks off one
/// detection is otherwise a dozen cards saying 黒 with nothing to tell the
/// head of a fade from its foot. Both, on a stretch one picture long.
function cardTags(t) {
  const from = flatAt(t).filter((f) => f.open || f.close);
  if (!from.length) return null;
  const tags = document.createElement("div");
  tags.className = "from";
  for (const { kind, open, close } of from) {
    // One box, the kind and which end of it: `黒{` rather than `黒` and `{`
    // side by side, which the narrow column wrapped between.
    const tag = document.createElement("span");
    tag.className = kind;
    tag.textContent = flatTag(kind, open, close);
    tag.title = tr(
      open && close
        ? `editor.keyframes.edgeBoth.${kind}`
        : open
          ? `editor.keyframes.edgeOpen.${kind}`
          : `editor.keyframes.edgeClose.${kind}`
    );
    tags.append(tag);
  }
  return tags;
}

/// A detection's tag, with which end of its stretch this is: `黒{` where the
/// stretch begins and `}黒` where it ends, the brace on the side the stretch
/// lies -- read along the timeline, the two ends of one stretch enclose it.
/// A stretch one picture long is the whole of it at once, `{黒}`.
function flatTag(kind, open, close) {
  const name = tr(`editor.keyframes.from.${kind}`);
  if (open && close) return `{${name}}`;
  if (open) return `${name}{`;
  if (close) return `}${name}`;
  return name;
}

/// Everything about a card that a render can change while the card itself
/// stays: whether it is picked out, where in the output its mark now falls,
/// and which detection is standing on it.
///
/// The number is not in here. It is the mark's place in the list, and a list
/// whose marks are the same marks in the same order has the same numbers.
function dressCard(li, t) {
  const marks = [];
  if (isActive(t)) marks.push("active");
  if (isPicked(t)) marks.push("picked");
  li.className = marks.join(" ");
  const box = li.querySelector(".at").parentElement;
  box.querySelector(".at").textContent = fmt(srcToOut(t));
  const was = box.querySelector(".from");
  const tags = cardTags(t);
  if (was && tags) was.replaceWith(tags);
  else if (was) was.remove();
  else if (tags) box.append(tags);
}

/// `scroll` is whether the card picked out is worth scrolling to. It is,
/// wherever the list is drawn because the playhead moved or a cut landed --
/// and it is not when the hand is in the list itself, where scrolling under
/// the pointer moves the next card somebody meant to click.
///
/// **A click in the column does not rebuild it.** The cards used to be thrown
/// away and made again on every render, selection changes included, and a
/// column scrolled a long way down came back at the top: a webview has
/// nowhere to keep a scroll position for an element whose children have all
/// gone. So a render that finds the same marks in the same order dresses the
/// cards where they stand, which is both why the column stays put and why a
/// click no longer blinks the pictures out and back.
function renderKeyframes(scroll = true) {
  // Runs whenever the marks change, and on a bare selection change too --
  // which `sync` coalesces away.
  sync();
  // A mark put down or taken off the frame on screen changes its corner.
  paintMarks();
  const list = el("keyframes");
  const live = liveKeyframes();
  // A cut can take a chosen card away with it, and what is left of the run
  // is still chosen.
  if (pickedKeys.length) {
    pickedKeys = pickedKeys.filter((t) => live.some((x) => Math.abs(x - t) < endHalf()));
  }
  el("key-count").textContent = live.length ? tr("editor.keyCount", { n: live.length }) : "";
  // The same marks as last time: dress the cards and leave them where they
  // are, scroll position and all.
  if (live.length && sameCards(live) && list.children.length === live.length) {
    live.forEach((t, i) => dressCard(list.children[i], t));
    scrollToCard(list, live, scroll);
    paintCards(live, cardImgs);
    return;
  }
  // The cards are thrown away and made again below, and one of them can be
  // where the keyboard is: the ✕ on a card is a button, and pressing it is
  // what brings us here. A webview hands the keyboard back to the page when
  // the element holding it goes, so the next Del would have been the cut
  // rather than another mark off the list. The column takes it back.
  const had = keysHaveKeyboard();
  // ...and it has nowhere to keep a scroll position either, so the one it
  // has is taken and put back. Best effort, this one: the list about to be
  // built is a different list, and where the same offset lands in it is only
  // the same place while the cards are the same height. It beats the top of
  // the column, which is where it landed before.
  const wasAt = list.scrollTop;
  list.innerHTML = "";
  if (!live.length) {
    const p = document.createElement("div");
    p.className = "clips-empty";
    // What fills this column, said as it stands: a detection puts its marks
    // down unless 環境設定 says it should not, and then the menu is where
    // they come from.
    p.textContent = tr(
      prefs.get("cmKeyframes") === false ? "editor.keyframes.emptyManual" : "editor.keyframes.empty"
    );
    list.append(p);
    cardsShown = [];
    cardImgs = [];
    if (had && !keysHaveKeyboard()) list.focus({ preventScroll: true });
    return;
  }
  const imgs = [];
  live.forEach((t, i) => {
    const li = document.createElement("li");
    const img = document.createElement("img");
    img.alt = "";
    // As tall as the pictures already are before this one arrives. A card
    // whose picture has not landed was two pixels tall, a column built again
    // after a Del was a fraction of its height, and the scroll position put
    // back below was cut to fit it: the column came back at the top.
    if (cardAspect) img.style.aspectRatio = `auto ${cardAspect}`;
    img.addEventListener("load", () => {
      if (img.naturalWidth && img.naturalHeight) cardAspect = img.naturalWidth / img.naturalHeight;
    });
    // Whatever was already standing in for this mark, before anything is
    // asked for: a render that finds a different set of marks builds its
    // cards from nothing, and the walk landing is one of those.
    const guess = cardGuesses.get(cardKey(t));
    if (guess) img.src = guess;
    imgs.push(img);
    paintHeld(t, img);
    const box = document.createElement("div");
    const no = document.createElement("div");
    no.className = "no";
    no.textContent = `#${String(i + 1).padStart(2, "0")}`;
    const at = document.createElement("div");
    at.className = "at";
    box.append(no, at);
    const kill = document.createElement("button");
    kill.className = "kill";
    kill.textContent = "✕";
    kill.title = tr("editor.keyframes.kill");
    kill.addEventListener("click", (ev) => {
      ev.stopPropagation();
      inTurn((hand) => dropKeyframes([t], false, true, hand));
    });
    li.append(img, box, kill);
    // The time under the number, and the tags under that: everything about a
    // card that a later render can change without the card itself changing.
    dressCard(li, t);
    // A click picks the card out and goes to it, which is what this column is
    // for. With Ctrl or Shift it does neither: those two are somebody
    // gathering cards to be rid of -- the file manager's chord, and the same
    // one the clip list answers -- and going to each card on the way would
    // decode a picture per click for a run nobody is looking at.
    li.addEventListener("click", (ev) => {
      // The column takes the keyboard, so that the Del pressed next is about
      // the cards in it. Said here rather than left to the webview: a click
      // on a card lands on the picture or the caption inside it, and which
      // ancestor of those a webview hands the keyboard to is its own
      // business.
      list.focus({ preventScroll: true });
      if (ev.shiftKey) {
        // A run, measured from the card already picked out -- or from this
        // one where nothing is, so Shift on a fresh list chooses the card it
        // was pressed on.
        const anchor = live.findIndex((x) => isActive(x));
        const from = anchor < 0 ? i : anchor;
        pickedKeys = live.slice(Math.min(from, i), Math.max(from, i) + 1);
        renderKeyframes(false);
        return;
      }
      if (ev.ctrlKey || ev.metaKey) {
        pickedKeys = isPicked(t)
          ? pickedKeys.filter((k) => Math.abs(k - t) >= endHalf())
          : pickedKeys.concat([t]);
        // The anchor follows the last card touched, so a Shift after a Ctrl
        // measures its run from there.
        activeKey = t;
        renderKeyframes(false);
        return;
      }
      pickedKeys = [t];
      activeKey = t;
      renderKeyframes(false);
      showFrame(t);
    });
    list.append(li);
  });
  cardsShown = live.slice();
  cardImgs = imgs;
  list.scrollTop = wasAt;
  scrollToCard(list, live, scroll);
  if (had && !keysHaveKeyboard()) list.focus({ preventScroll: true });
  paintCards(live, imgs);
}

/// Bring the card picked out into view, where this render is one the hand is
/// not making: the list scrolls, and a mark a cut just made is often below
/// the fold. See `renderKeyframes`.
function scrollToCard(list, live, scroll) {
  if (!scroll) return;
  const n = live.findIndex((t) => isActive(t));
  if (n < 0) return;
  const card = list.children[n];
  if (card) requestAnimationFrame(() => card.scrollIntoView({ block: "nearest" }));
}

/// A click on the column past the cards lets the handful go.
///
/// The way out of a selection, and the one somebody reaches for: the cards
/// are a handful chosen for a Del, and clicking the empty space below them is
/// how every list says "none of these". Bound to the column rather than to
/// each card, so a click anywhere in it that a card did not catch arrives
/// here -- including the line that stands in for an empty list.
///
/// The playhead stays where it is: this is about which cards are chosen and
/// nothing else, and moving the picture would be a decode nobody asked for.
el("keyframes").addEventListener("click", (ev) => {
  if (ev.target.closest("li")) return;
  if (!pickedKeys.length && activeKey === null) return;
  pickedKeys = [];
  activeKey = null;
  renderKeyframes(false);
});

/// Walk the marks, in the direction given.
///
/// The column down the left is the list of the places this evening is about:
/// what a detection found, what a cut left behind, what the hand flagged. The
/// left and right keys step a frame at a time, which is the step you want
/// while looking *at* a seam; with Ctrl they jump between the marks, which is
/// the step you want while looking for the next one.
///
/// The mark landed on is picked out in the list as well as gone to, so the
/// card for it is the one highlighted and scrolled to.
///
/// Marks whose material a cut has taken away are not stops: `liveKeyframes`
/// has dropped them already, and two marks a cut has closed up onto one
/// instant are one stop rather than two.
function toKeyframe(dir) {
  if (!src) return;
  const stops = liveKeyframes()
    .map((t) => ({ t, o: srcToOut(t) }))
    .filter((k) => k.o !== null);
  const here = playOut();
  const next =
    dir > 0
      ? stops.find((k) => k.o > here + endHalf())
      : [...stops].reverse().find((k) => k.o < here - endHalf());
  if (!next) return;
  activeKey = next.t;
  renderKeyframes();
  scrubTo(next.o);
}

/// Insert puts a mark on this frame, or takes away the one already on it.
///
/// One key for both because the hand that has just put a mark down in the
/// wrong place reaches for the key it pressed. ⚑ on its own cannot do the
/// second half: `addKeyframes` drops a mark on a frame that already carries
/// one, so a key that only ever added would look broken there.
function toggleKeyframe() {
  if (!src) return;
  markPress((on, spot, hand) => {
    if (on === undefined) addKeyframes([spot], spot, hand);
    else dropKeyframes([on], true, false, hand);
  });
}

/// The ⚑ button: a mark on the playhead.
const putMark = () => markPress((on, spot, hand) => addKeyframes([spot], spot, hand));

/// A press about the mark on the playhead: `go` gets the mark already on its
/// picture (`markOnPlayhead`), where a new one goes (`markSpot`), `hand` for
/// `remember`, and the place the press was made at.
///
/// Behind a ✂ that has yet to land, on the picture the playhead is on now, as
/// I and O are (`putEnd`). Done at once, it went into the history ahead of the
/// cut: Del, K further on and 取消 took the cut back and left the mark; and a
/// 全消去 waiting there took a mark put down after it.
function markPress(go) {
  if (!cutAsking()) {
    go(markOnPlayhead(), markSpot(), null, playhead);
    return;
  }
  const hand = byHand();
  const at = playhead;
  const up = shownTime === at;
  behindCut(() => {
    const spot = srcToOut(at) === null ? outToSrc(Math.min(srcToOutSeam(at), lastStop())) : at;
    go(markOnPlayhead(spot, up || spot !== at), spot, hand, spot);
  });
}

/// Where a mark put on the playhead goes: on the frame the counter names, as
/// IN and OUT do (`onCounted`). Pressed straight after a press on the
/// timeline, or under ▶▶, the playhead stands between two pictures, and so
/// did the mark and the chapter made of it.
function markSpot() {
  const o = playOut();
  const c = onCounted(o);
  // On its picture already, which where the recording's last pictures are cut
  // away can stand past `lastStop`: that is a frame of the average short.
  return Math.abs(c - o) < 1e-9 ? playhead : outToSrc(Math.min(c, lastStop()));
}

/// The mark on the picture the playhead stands on, or undefined: one within
/// half a picture of it (`endHalf`), or, on a variable recording whose
/// picture is on the stage, one inside that picture's own span.
///
/// **A mark need not be on a picture's start.** A quiet stretch's edge is an
/// instant of the sound, and on a variable recording half a picture is half
/// the closest the pictures come, not half the average: K on the picture
/// such a mark falls in put down a second mark a few milliseconds from it,
/// and Insert there added one rather than taking it away. The picture on the
/// stage starts at the playhead (`showFrame` puts the playhead on it) and
/// lasts at least the closest gap the pictures were measured to come at, so
/// a mark less than that after the playhead is in it.
///
/// `at` and `up`, for a press taken after a wait (`markPress`): the picture it
/// was about, and whether that is known to start there.
function markOnPlayhead(at = playhead, up = shownTime === at) {
  const near = keyframes.find((t) => Math.abs(t - at) < endHalf());
  if (near !== undefined) return near;
  if (!src || !src.variable || src.pulldown || !walked() || !up) return undefined;
  const gap = src.closest > 0 ? Math.min(src.closest, frame()) : 0;
  if (!(gap > 0)) return undefined;
  return keyframes.find((t) => t > at && t - at < gap - 1e-4);
}

// --- access points and scenes -------------------------------------------

/// Nearest access point, i.e. the nearest place a cut is free.
function nearestPoint(t, dir = 0) {
  if (!src || !src.points.length) return t;
  if (dir > 0) return src.points.find((p) => p > t + 1e-6) ?? t;
  if (dir < 0) return [...src.points].reverse().find((p) => p < t - 1e-6) ?? t;
  let best = src.points[0];
  for (const p of src.points) if (Math.abs(p - t) < Math.abs(best - t)) best = p;
  return best;
}

/// The next lossless point from the playhead in `dir` that is somewhere else
/// on the output's timeline.
///
/// Not simply the next one in the recording: a point inside a cut lands on
/// the seam, which is where the playhead already is once it is standing just
/// past one, so stepping back stayed on the seam however often it was asked.
function stepPoint(dir) {
  if (!src || !src.points.length) return playhead;
  const here = srcToOutSeam(playhead);
  const pts = dir > 0 ? src.points : [...src.points].reverse();
  for (const p of pts) {
    if (dir > 0 ? p <= playhead + 1e-6 : p >= playhead - 1e-6) continue;
    if (Math.abs(srcToOutSeam(p) - here) < frame() / 2) continue;
    return p;
  }
  return playhead;
}

const atPoint = (t) => src && src.points.some((p) => Math.abs(p - t) < frame() / 2);
/// Whether a scene change is within `w` of source time `t` -- one that is
/// still in the output. A change a cut took out is not on the timeline being
/// shown: the last cell before a cut to the end reached across into the
/// removed stretch and marked the commercial's first picture with ✂.
///
/// Asked of the picture rather than the instant: a change is timed by its
/// picture's own clock, which lands a hair either side of the frame grid the
/// cuts are placed on -- measured, 60.0599997 against a cut at 60.06 -- so
/// the picture a cut begins with read as the last one it kept.
const nearScene = (t, w) =>
  scenes.some((s) => Math.abs(s - t) <= w && srcToOut(s + frame() / 2) !== null);

// --- flat pictures and quiet sound --------------------------------------
//
// Two detections, one shape. Where the picture is flat black or flat white,
// and where the sound is under a level: neither says a commercial is there --
// a programme fades to black too -- so nothing is ranked or grouped, and what
// comes back is put on screen for somebody to look at.

/// What the two are to judge by, out of 環境設定.
///
/// Each length is a number and the unit it was typed in, as the page keys'
/// steps are. Pictures are what the picture pass counts -- a stretch of two
/// is two pictures whatever their spacing turned out to be -- so a length in
/// pictures goes as a picture count and leaves the seconds at zero. The sound
/// has no pictures to count, so a length typed in them is converted.
function flatAsk() {
  const pics = prefs.get("blankRunUnit") === "frame";
  const run = Math.max(0, Number(prefs.get("blankRun")) || 0);
  const quiet = Math.max(0, Number(prefs.get("quietRun")) || 0);
  const shades = prefs.get("blankShades") || "both";
  return {
    minSeconds: pics ? 0 : run,
    minPictures: pics ? Math.max(1, Math.round(run)) : 1,
    // Which shades the pictures pass is to look for. Sent to the pass rather
    // than filtered out of its answer, so that what is written down is the
    // question that was asked -- a detection made for black alone does not
    // stand in for one that was asked about white.
    black: shades !== "white",
    white: shades !== "black",
    // ...and what it is to call black, white and enough of the picture. See
    // `blankLevels`: 環境設定 asks in percent and the engine holds fractions.
    levels: prefs.blankLevels(),
    quietSeconds: prefs.get("quietRunUnit") === "frame" ? quiet * frame() : quiet,
    // Not `|| -50`: 0 dB is a level the field takes, and it is falsy.
    thresholdDb: Number.isFinite(Number(prefs.get("quietLevel")))
      ? Number(prefs.get("quietLevel"))
      : -50,
  };
}

/// Whether a detection is to put its marks down, out of 環境設定. One answer
/// each, as the commercial detection has its own: somebody who wants every
/// fade to black marked may want the silences left as a band to read.
const flatMarks = (which) =>
  prefs.get(which === "quiet" ? "quietKeyframes" : "blankKeyframes") !== false;

/// Put a detection's stretches up, and a mark at each end of each.
///
/// **Both ends.** They answer different questions -- where what came before
/// stops being worth keeping, and where what comes after starts -- and a mark
/// in the middle answers neither. On a fade they are not even equally exact:
/// the end a fade approaches moves with the threshold, while the instant the
/// picture returns is the same picture whatever the threshold is.
///
/// `kinds` is what this detection speaks for, so that running one pass again
/// replaces its own stretches and leaves the other's alone. The two are asked
/// for apart -- a button and a key each -- and neither answer is ever thrown
/// away by the other being read.
function applyFlatRuns(kinds, runs, marks = true) {
  flatRuns = flatRuns.filter((r) => !kinds.includes(r.kind)).concat(runs);
  flatRuns.sort((a, b) => a.start - b.start);
  if (marks && runs.length) addKeyframes(runs.flatMap((r) => [r.start, flatEnd(r)]));
  // The cards say which detection each mark stands on, so a detection that
  // put nothing down still changes what the list reads. Not scrolled to: no
  // card was chosen, and nothing moved.
  else renderKeyframes(false);
  draw();
}

/// Where the mark at the end of a stretch goes.
///
/// Two answers, and 環境設定 picks. `end` is the first picture that is no
/// longer flat: cut there and the stretch is gone exactly, which is what the
/// two marks are for. `last` is the final picture of the stretch itself,
/// which is the frame the reference tool names and the reason a reading held
/// up against one was a frame out every time.
///
/// A silence has no picture between the two -- the sound comes back on a
/// sample, and both are that instant -- so the answer only moves the
/// pictures' stretches. A detection written before this was asked carries no
/// `last`, and the answer it was made with is `end`.
const flatEnd = (r) =>
  prefs.get("flatMarkAt") === "last" && r.last ? r.last : r.end;

/// What each detection says about the frame at `t`: whether one of its
/// stretches begins here (`open`), ends here (`close`, at the end the marks
/// are put on -- see `flatEnd`), or runs through here (`inside`). Only the
/// kinds that say something, in the order the lanes are drawn in.
///
/// Every kind that does, where more than one does: a junction is frequently
/// a fade to black *and* a silence, and the two passes finding the same
/// instant is the strongest thing either of them says about it. Compared to
/// half a frame, as everything that asks "is the mark on this picture" is.
///
/// Read off the stretches themselves and not off the marks: a detection
/// whose marks were turned off in 環境設定, or one end of which was deleted
/// from the list, still found the stretch, and the picture says so.
function flatAt(t) {
  const half = endHalf();
  const at = onFrame(t);
  const out = [];
  for (const kind of ["black", "white", "quiet"]) {
    let open = false;
    let close = false;
    let inside = false;
    for (const r of flatRuns) {
      if (r.kind !== kind) continue;
      const a = onFrame(r.start);
      const b = onFrame(flatEnd(r));
      if (Math.abs(a - at) < half) open = true;
      if (Math.abs(b - at) < half) close = true;
      if (at > a - half && at < onFrame(r.end) - half) inside = true;
    }
    if (open || close || inside) out.push({ kind, open, close, inside });
  }
  return out;
}

/// Every end of every stretch of these kinds that is still in the recording,
/// in order.
const flatEdges = (kinds) =>
  flatRuns
    .filter((r) => kinds.includes(r.kind))
    .flatMap((r) => [r.start, flatEnd(r)].map(onFrame))
    .filter((t) => srcToOut(t) !== null)
    .sort((a, b) => a - b);

/// The next end one of the detections found, or the one before: Alt with the
/// arrows for the pictures, Alt+Shift for the sound.
///
/// One detection at a time, never both at once. They are two questions -- a
/// fade to black and a silence are not the same event and frequently are not
/// in the same place -- and a walk that stopped at every end of both would
/// stop twice as often as either answer has places worth looking at.
///
/// Half a frame of slack at the near end, so that a playhead standing on one
/// end of a two-picture stretch moves to the other rather than to itself.
function toFlatEdge(dir, kinds, from = playhead) {
  const edges = flatEdges(kinds);
  const next =
    dir > 0
      ? edges.find((t) => t > from + endHalf())
      : edges.reverse().find((t) => t < from - endHalf());
  if (next === undefined) return;
  showFrame(next);
}

/// What has already been detected about this recording, from the clip list's
/// lane or from an earlier visit to this window.
///
/// Costs a file read, so it is asked for on the way in whether or not
/// anything is there. `marks` is off on a revisit: the marks came back with
/// the row's own edit, and putting them down again would undo a Del.
async function loadFlatCached(marks) {
  if (!src) return;
  const ask = flatAsk();
  const questions = { blank: prefs.flatAsked("blank"), quiet: prefs.flatAsked("quiet") };
  const gen = openGen;
  let got;
  try {
    got = await invoke("flat_cached", {
      path: src.path,
      minSeconds: ask.minSeconds,
      minPictures: ask.minPictures,
      black: ask.black,
      white: ask.white,
      levels: ask.levels,
      thresholdDb: ask.thresholdDb,
      quietSeconds: ask.quietSeconds,
    });
  } catch (e) {
    jlog(`flat_cached: ${e}`);
    return;
  }
  // Stretches found in the recording before the one now up.
  if (gen !== openGen) return;
  // Not onto a list the recording came up with, for the reason the commercial
  // detection gives in the `editor-open` handler: a `.keyframe` beside a
  // recording is somebody's own answer about where its breaks are, and marks
  // from two hands in one column cannot be told apart afterwards -- with no
  // undo to reach for, neither of them having been an edit. The stretches are
  // still drawn under the timeline, and the two lines in the ≡ menu put the
  // marks down for anyone who wants them after all.
  const fileWon = !!markFileKind;
  const put = marks && !fileWon;
  // Not over what the row arrived with. A row that has been in here before
  // brings its own stretches back -- they are in the edit, and the project
  // file holds them -- and those are the answer this timeline was cut
  // against. The cache may have been written by a later pass asked a
  // different question, and half a band from each would be neither.
  const have = new Set(flatRuns.map((r) => r.kind));
  const blank = have.has("black") || have.has("white") ? null : got && got.blank;
  const quiet = have.has("quiet") ? null : got && got.quiet;
  // An answer in the cache is a detection already made under these settings
  // -- where it is the one put up. Stretches the row brought back answer the
  // question they were made under, and greying the line over them left the
  // cache's answer to the question in force out of reach of this window.
  if (blank) detectedWith.blank = questions.blank;
  if (quiet) detectedWith.quiet = questions.quiet;
  // And a half nothing here answers -- no stretches on the timeline, none in
  // the cache -- is not one this window can show, whatever the list said:
  // its answer lives in the cache, which 環境設定 can have emptied since, and
  // greyed over an empty band the line and its key were out of reach.
  for (const which of ["blank", "quiet"]) {
    const own = flatKinds(which).some((k) => have.has(k));
    if (!own && !(got && got[which])) detectedWith[which] = null;
  }
  if (blank) applyFlatRuns(["black", "white"], blank, put && flatMarks("blank"));
  if (quiet) applyFlatRuns(["quiet"], quiet, put && flatMarks("quiet"));
  // Everything the band now holds, whichever of the two it came from: the
  // sentence is about what is on screen, and a row that brought its own
  // stretches back has them on screen just as much as one the cache
  // answered for.
  const found = flatRuns.length;
  if (!found) return;
  // Only the file is worth saying out loud, and only where it held something
  // back: marks turned off in 環境設定 are an answer somebody has already
  // given, and the band arriving without them is that answer being kept.
  const held = marks && fileWon && (flatMarks("blank") || flatMarks("quiet"));
  el("status").textContent = tr(held ? "flat.cachedBeside" : "flat.cached", { n: found });
}

// --- scrubber -----------------------------------------------------------

const TOP = 14;
/// The trough. 22 rather than the 32 it was: the ◎ is 14 across and fits,
/// and the ten pixels went to the picture -- this row is read for where
/// things are along it, not for how tall it is.
const HGT = 22;
const MID = TOP + HGT / 2;
/// Tall enough for the two rows under the scene changes: the picture's flat
/// stretches, and the sound's quiet ones -- and, where the sound's outline is
/// drawn, for that under them. See `trackH`.
const TRACK_BASE_H = 80;
/// Where those two rows sit, and where the scene changes sit above them:
/// under the IN and OUT handles, which hang ten pixels below the trough.
const SCENE_Y = 50;
const BLANK_Y = 57;
const QUIET_Y = 64;

/// Which row each kind of stretch is drawn in, and in what colour.
///
/// Told apart by colour rather than by shape: they are the same thing on the
/// timeline -- a stretch with two ends -- and the eye reads three colours in
/// two rows faster than it reads three shapes in one. None of the three is
/// the orange of the scene changes above them, the cyan of the selection or
/// the red of a seam.
const FLAT_LANES = {
  black: { colour: "#8fa3c4", y: BLANK_Y },
  white: { colour: "#e8e8e8", y: BLANK_Y },
  quiet: { colour: "#6fbf9b", y: QUIET_Y },
};

// --- the sound's outline ------------------------------------------------
//
// Under the trough, the whole of the sound along the edited timeline: what a break's silences look like before anything has been
// detected, which is what it is wanted for. Read once per recording and kept
// by the backend (`read_wave`); asked for once the walk is in, so that on a
// share it is not a second read of the file competing with the first.

/// Where the band sits, and how tall it is: right under the IN and OUT tabs,
/// against the trough it is read along. Below the three rows of stretches it
/// stood a row of empty lanes away from the trough on most recordings, and
/// what it is for is lining a silence up against the timeline. The rows move
/// down under it instead; see `laneShift`.
const WAVE_Y = TOP + HGT + 12;
const WAVE_H = 28;

/// Whether the band is wanted at all. 表示 in the editor answers it.
const waveWanted = () => prefs.get("waveform") === true;

/// The outline of the recording on screen, once it has been read:
/// `{ path, step, floor, peak, rms }`, the two levels a byte per bucket.
let wave = null;
/// How far the read has got, while it is going: `{ path, done }`.
let waveReading = null;
/// Bumped whenever what is held is let go, so that an answer to an earlier
/// question is not taken.
let waveGen = 0;
/// Whether the pictures pass for the recording on screen is over, which is
/// when the waveform is asked for. See `prepare`.
let prepared = false;
/// The columns as last worked out, and what they were worked out for. The
/// track is redrawn on every pointer move and every frame of playback, and
/// the band is the one thing on it that costs more than a few rectangles.
let waveCols = null;

/// Whether this recording gets the band: wanted, and something to draw.
const waveShown = () => waveWanted() && !!src && !!src.has_audio;

/// How tall the track is. Grown by the band where there is one, and from the
/// moment the recording opens rather than when its outline arrives, so that
/// nothing jumps when it does.
const trackH = () => (waveShown() ? TRACK_BASE_H + WAVE_H + 3 : TRACK_BASE_H);

/// How far the scene changes and the two detections' rows are pushed down to
/// make room for the band above them.
const laneShift = () => (waveShown() ? WAVE_H + 3 : 0);

function forgetWave() {
  prepared = false;
  wave = null;
  waveReading = null;
  waveCols = null;
  waveGen++;
}

/// Read the outline of the recording on screen, if it is wanted and not held.
async function askWave() {
  if (!waveShown() || (wave && wave.path === src.path)) return;
  if (waveReading && waveReading.path === src.path) return;
  const gen = ++waveGen;
  const path = src.path;
  waveReading = { path, done: 0 };
  draw();
  try {
    const got = await invoke("read_wave", { path });
    if (gen !== waveGen) return;
    const bytes = (b64) => Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
    wave = { path, step: got.step, floor: got.floor_db, peak: bytes(got.peak), rms: bytes(got.rms) };
    waveCols = null;
  } catch (e) {
    // Stopped because the window moved on, or a recording that cannot be
    // read for its sound: either way there is nothing to draw, and the
    // reason is not worth a line of the status bar.
    if (gen === waveGen) jlog(`wave: ${e}`);
  } finally {
    if (gen === waveGen) {
      waveReading = null;
      draw();
    }
  }
}

/// A byte of the outline as a height, 0..1. Drawn over the top 60 dB rather
/// than the 80 a byte can say: broadcast sound sits in the top twenty, and
/// spread over eighty it all reads as one flat band.
const waveHeight = (b) => clamp((b / 255) * wave.floor - wave.floor + 60, 0, 60) / 60;

/// What each column of the band holds: the loudest peak, the loudest RMS,
/// and whether any bucket in it was quiet. Worked out along the edited
/// timeline, so a cut closes the band over its hole the way it closes the
/// trough.
function waveColumns(w) {
  const key = `${w}|${outDur}|${keeps.map((k) => `${k.a},${k.b},${k.at}`).join(";")}|${waveGen}|${prefs.get("quietLevel")}`;
  if (waveCols && waveCols.key === key) return waveCols;
  const n = Math.max(0, Math.ceil(w));
  const peak = new Float32Array(n);
  const rms = new Float32Array(n);
  const quiet = new Uint8Array(n);
  const level = Number(prefs.get("quietLevel"));
  const db = Number.isFinite(level) ? level : -50;
  // The quiet detection's own level, as a byte: a column holding a bucket
  // under it holds a stretch the detection would call quiet.
  const under = ((db + wave.floor) / wave.floor) * 255;
  const last = wave.peak.length - 1;
  for (const k of keeps) {
    const x0 = Math.max(0, Math.floor(timeToX(k.at, w)));
    const x1 = Math.min(n, Math.ceil(timeToX(k.at + (k.b - k.a), w)));
    for (let x = x0; x < x1; x++) {
      const a = k.a + Math.max(0, xToTime(x, w) - k.at);
      const b = k.a + Math.min(k.b - k.a, xToTime(x + 1, w) - k.at);
      if (b <= a) continue;
      const i0 = Math.floor(a / wave.step);
      const i1 = Math.min(last, Math.max(i0, Math.ceil(b / wave.step) - 1));
      let p = peak[x];
      let r = rms[x];
      let q = quiet[x];
      for (let i = i0; i <= i1; i++) {
        const pv = wave.peak[i];
        if (pv > p) p = pv;
        if (wave.rms[i] > r) r = wave.rms[i];
        if (pv < under) q = 1;
      }
      peak[x] = p;
      rms[x] = r;
      quiet[x] = q;
    }
  }
  waveCols = { key, peak, rms, quiet };
  return waveCols;
}

/// The band's two colours, out of the stylesheet's palette (`--wave-peak` and
/// `--wave`) rather than written in here, so the band changes with it. Read
/// once: nothing changes the palette while the window is up.
let waveInk = null;
function waveColours() {
  if (!waveInk) {
    const css = getComputedStyle(document.documentElement);
    const pick = (name, or) => css.getPropertyValue(name).trim() || or;
    waveInk = { peak: pick("--wave-peak", "#0f5966"), rms: pick("--wave", "#14b8d4") };
  }
  return waveInk;
}

/// The band: peaks behind, RMS in front, mirrored about the middle, and a
/// mark along its foot wherever the sound went quiet.
function drawWave(w) {
  const mid = WAVE_Y + WAVE_H / 2;
  const half = WAVE_H / 2;
  ctx.fillStyle = "rgba(255,255,255,.04)";
  ctx.fillRect(0, WAVE_Y, w, WAVE_H);
  if (!wave || wave.path !== src.path) {
    const reading = waveReading && waveReading.path === src.path;
    if (reading || !prepared) {
      ctx.fillStyle = "#8a8a8a";
      ctx.font = "10px system-ui";
      const say = reading
        ? tr("editor.waveReading", { pct: Math.round(waveReading.done * 100) })
        : tr("editor.waveWaiting");
      ctx.fillText(say, 4, mid + 3);
    }
    return;
  }
  const cols = waveColumns(w);
  const ink = waveColours();
  ctx.fillStyle = ink.peak;
  for (let x = 0; x < cols.peak.length; x++) {
    const h = Math.round(waveHeight(cols.peak[x]) * half);
    if (h > 0) ctx.fillRect(x, mid - h, 1, 2 * h);
  }
  ctx.fillStyle = ink.rms;
  for (let x = 0; x < cols.rms.length; x++) {
    const h = Math.round(waveHeight(cols.rms[x]) * half);
    if (h > 0) ctx.fillRect(x, mid - h, 1, 2 * h);
  }
  // Two hours across a thousand pixels is seven seconds a column, and the
  // loudest of seven seconds hides the half second of quiet a junction is.
  // So a column that holds one says so on its own, in the quiet row's
  // colour, along the foot of the band.
  ctx.fillStyle = FLAT_LANES.quiet.colour;
  for (let x = 0; x < cols.quiet.length; x++) {
    if (cols.quiet[x]) ctx.fillRect(x, WAVE_Y + WAVE_H - 3, 1, 3);
  }
}

function layout() {
  const ratio = window.devicePixelRatio || 1;
  const w = track.clientWidth;
  track.width = w * ratio;
  track.height = trackH() * ratio;
  ctx.setTransform(ratio, 0, 0, ratio, 0, 0);
  return w;
}

const timeToX = (t, w) => (outDur > 0 ? (t / outDur) * w : 0);
const xToTime = (x, w) => (outDur > 0 ? clamp((x / w) * outDur, 0, outDur) : 0);

function arrowDown(x, y, size) {
  ctx.beginPath();
  ctx.moveTo(x, y + size);
  ctx.lineTo(x - size * 0.55, y);
  ctx.lineTo(x + size * 0.55, y);
  ctx.closePath();
  ctx.fill();
  ctx.fillRect(Math.round(x) - 0.5, y - size * 0.7, 1, size * 0.7);
}

function draw() {
  const w = layout();
  const height = trackH();
  ctx.clearRect(0, 0, w, height);
  if (!src || outDur <= 0) return;
  if (waveShown()) drawWave(w);
  const shift = laneShift();

  // Scene changes first, as a fine row under everything: useful to have, but
  // there are hundreds of them and they must not shout over the selection.
  ctx.fillStyle = "rgba(240,160,32,.45)";
  let lastX = -9;
  for (const s of scenes) {
    const o = srcToOut(s);
    if (o === null) continue;
    const x = Math.round(timeToX(o, w));
    if (x === lastX) continue;
    lastX = x;
    ctx.fillRect(x, SCENE_Y + shift, 1, 5);
  }

  // What the two detections found, a row each. Bands rather than ticks,
  // because a stretch has a length and it is the length that says whether it
  // is a fade or a single dark picture. The marks at their ends are the
  // marks row above; these are what those marks are about.
  for (const r of flatRuns) {
    const lane = FLAT_LANES[r.kind];
    if (!lane) continue;
    ctx.fillStyle = lane.colour;
    for (const [a, e] of srcRangeToOut(r.start, flatEnd(r))) {
      const x = timeToX(a, w);
      ctx.fillRect(x, lane.y + shift, Math.max(1, timeToX(e, w) - x), 5);
    }
  }

  // the whole trough is what will be written; nothing else is left
  ctx.fillStyle = "#2f7d5a";
  ctx.fillRect(0, TOP, w, HGT);

  ctx.fillStyle = "rgba(200,120,60,.9)";
  for (const b of cmBlocks) {
    for (const [a, e] of srcRangeToOut(b.start, b.end)) {
      const x = timeToX(a, w);
      ctx.fillRect(x, TOP + HGT - 6, Math.max(1, timeToX(e, w) - x), 5);
    }
  }

  const x1 = timeToX(selA, w);
  const x2 = timeToX(selB, w);
  if (!selGone) {
    ctx.fillStyle = "rgba(20,184,212,.42)";
    ctx.fillRect(x1, TOP + 1, Math.max(2, x2 - x1), HGT - 2);
    ctx.fillStyle = "#14b8d4";
    ctx.fillRect(x1, TOP + 1, Math.max(2, x2 - x1), 3);
  }

  // seams: where a cut closed up. The material is gone, so all that is left
  // to show is the join.
  ctx.fillStyle = "#d05a5a";
  for (const k of keeps.slice(1)) if (!k.gap) ctx.fillRect(Math.round(timeToX(k.at, w)) - 1, TOP, 2, HGT);

  ctx.strokeStyle = "#4a4a4a";
  ctx.strokeRect(0.5, TOP + 0.5, w - 1, HGT - 1);

  ctx.fillStyle = "#c9c9c9";
  for (const t of liveKeyframes()) arrowDown(Math.round(timeToX(srcToOut(t), w)), 2, 8);

  const tab = (x, left) => {
    ctx.fillStyle = "#d8d8d8";
    ctx.beginPath();
    const d = left ? 1 : -1;
    ctx.moveTo(x, TOP + HGT + 1);
    ctx.lineTo(x - 10 * d, TOP + HGT + 10);
    ctx.lineTo(x, TOP + HGT + 10);
    ctx.closePath();
    ctx.fill();
    ctx.fillRect(Math.round(x) - (left ? 0 : 2), TOP + HGT + 1, 2, 10);
  };
  if (!selGone) {
    tab(x1, true);
    tab(x2, false);
  }

  const px = timeToX(playOut(), w);
  ctx.beginPath();
  ctx.arc(px, MID, 7, 0, Math.PI * 2);
  ctx.fillStyle = "#fff";
  ctx.fill();
  ctx.beginPath();
  ctx.arc(px, MID, 3, 0, Math.PI * 2);
  ctx.fillStyle = "#1b1b1b";
  ctx.fill();
  // ...and the same instant down the whole of the track, the ◎ included.
  //
  // The ◎ says where the playhead is in the trough, which is where it is
  // dragged. It does not say where it is against anything drawn outside the
  // trough -- the marks above it, the scene changes and the two detections'
  // stretches below -- and lining those up by eye across thirty pixels of
  // background is exactly the question this row is read for: is the mark on
  // the fade, is the break on the silence. The line answers it.
  //
  // Over the ◎ rather than under it, so that a hand looking for the playhead
  // finds one thing rather than a circle and a line that might be two.
  // Stopping short of the two times written along the bottom, which are the
  // ends of the recording and not part of the scale.
  ctx.fillStyle = "#ff4646";
  ctx.fillRect(Math.round(px), 0, 1, height - 11);

  ctx.fillStyle = "#8a8a8a";
  ctx.font = "10px system-ui";
  ctx.fillText(fmt(0), 2, height - 2);
  const end = fmt(outDur);
  ctx.fillText(end, w - ctx.measureText(end).width - 2, height - 2);
}

// --- picture ------------------------------------------------------------

/// How many pixels wide the picture on the stage actually is.
///
/// Asking for a fixed 960 was asking for the wrong thing twice: on a stage
/// wider than that the picture was blown up by the browser and looked soft
/// however good the proxy was, and on a narrow one it was decoded and
/// encoded at a size nothing would ever show. The stage is laid out with
/// `object-fit: contain`, so its own width is the ceiling; device pixels
/// rather than CSS ones, because that is what the screen has.
///
/// Rounded down to a step so that dragging a window edge does not ask for a
/// different size on every frame it passes through.
const STAGE_STEP = 64;
function stageWidth(cap = 1920) {
  const box = el("preview").clientWidth || 960;
  const want = box * (window.devicePixelRatio || 1);
  return clamp(Math.round(want / STAGE_STEP) * STAGE_STEP, 320, cap);
}

/// Whether the walk has been over this recording, so the access points are
/// known and everything that needs them can be exact.
const walked = () => !!src && src.points.length > 0;

/// A picture for the stage.
///
/// `preview` is the exact one and needs the access points: it seeks to the
/// entry point before the instant and decodes forward to it. Before the walk
/// there are no entry points, so the container is asked for its own guess
/// instead -- one open, one GOP, and a landing that can be a second or two
/// out on a transport stream. The picture answers with its own instant, and
/// the frame counter follows that rather than the pointer, so what is on
/// screen and what is written under it always agree.
const stagePicture = (at) =>
  walked()
    ? invoke("preview", { time: at, width: stageWidth() })
    : invoke("glimpse", { path: src.path, time: at, width: stageWidth() });

async function showFrame(t, keepStep = false) {
  if (!src) return;
  // A move by hand stops a step still looking for the next picture
  // (`stepPicture`); a scrub's own ask, and the asks again for the playhead
  // where it stands (the walk or the pass landing, a language change), do not.
  // And a scrub still waiting for the one before it to be answered
  // (`scrubPending`), which is where the hand was sent before this: run after
  // it, a J went back over the Home pressed since.
  // And a running 早送り, as `scrubTo` does: Home, a press on the timeline or
  // a ✂ was carried off by it from the place it had just gone to.
  if (!keepStep) {
    stepOwner = null;
    playheadMoves++;
    scrubPending = null;
    if (seekRate) endScroll(false);
  }
  if (playing && t !== playhead) stopPlay();
  // A frame short of the end until the last picture is known, which is then
  // the end: a picture that repeats a field can stand in the last frame of
  // all, and a frame short of the container's length left it out of reach.
  // A last picture the edit has taken away leaves the end of what is kept
  // as the end, and that is a frame short of the timeline's length as ever.
  const asked = clamp(srcToOutSeam(t), 0, lastStop());
  const join = ontoJoin(asked);
  playhead = outToSrc(join);
  updateReadouts();
  draw();

  const token = ++previewToken;
  try {
    // A segment ends *between* two pictures, and the nearest picture to a
    // time in that gap is the first one the cut took -- so the last moments
    // of a segment would show a frame that no longer exists. Ask again a
    // frame earlier until the picture is one that survived.
    let shot = null;
    // Less than half a frame before a join (`ontoJoin`) the join's picture
    // is the nearer -- unless a cut begins part-way into a picture, which the
    // cut then keeps: a Trim line counted on frames the pictures do not sit
    // on (a .ts whose pictures resume a fraction of a frame off after a
    // gap), or I pressed before the stage answered. That picture stands less
    // than a frame before the join on the timeline, and taken onto the join
    // it could not be reached at all, while the output has it. So the
    // instant is asked about first, and the join only where what the
    // recording has there is cut away, nearer the join, or within the
    // cutter's slack of it (`srcToOut`).
    if (join !== asked) {
      shot = await stagePicture(outToSrc(asked));
      if (token !== previewToken) return;
      const at = srcToOut(shot.time);
      const slack = Math.max(2 * coarseTick(), frame() * 1e-3);
      if (at !== null && join - at > slack && join - at < 0.9 * frame() && Math.abs(at - asked) < join - asked) {
        if (scrubPending === null && dragging !== "seek" && !search) playhead = outToSrc(asked);
      } else {
        shot = null;
      }
    }
    //
    // Where a range ends in a stretch with no pictures (✂ from the first
    // picture after a dropout), a frame back is still in it and the answer the
    // same cut picture: asked further back each time, twice as far. Not where
    // one opens in it: what the cutter puts there is the cut picture
    // (`lookForHole`).
    let gone = null;
    let back = src.variable ? Math.min(frame(), PICTURE_ASK, src.least_gap > 0 ? src.least_gap / 2 : PICTURE_ASK) : frame();
    for (let ask = playhead, i = shot === null ? 0 : 3, more = 0; i < 3; i++) {
      shot = await stagePicture(ask);
      if (token !== previewToken) return;
      if (srcToOut(shot.time) !== null) break;
      // Asked for an instant that is kept and answered with a cut picture
      // that begins before it: the cut ends part-way into that picture (a
      // Trim line counted on frames the pictures do not sit on), and the
      // kept one is the picture after it, not one further into the cut --
      // three frames back, the stage showed a picture the cut had taken.
      const into = walked() && shot.time < ask - 1e-9 && srcToOut(ask) !== null;
      const same = shot.time === gone;
      gone = shot.time;
      let next = shot.time + frame();
      if (!into) {
        if (same && walked() && shot.time > ask && ask > headTime() && more < 12) {
          back *= 2;
          more++;
          i--;
        }
        next = ask - (walked() ? back : frame());
      }
      // Before the walk a glimpse answers with the entry picture at or
      // before the instant where one is near (`glance_now`), and asked for
      // the first frame after a cut that one is in the stretch the cut took:
      // a frame earlier only goes further into it. The entry picture after
      // the instant is the kept one, and on a transport stream `glimpses`
      // (the strip's, which does not look back: its byte seek lands where it
      // lands, mostly past the instant) answers with that. A container with
      // an index (.mp4, .mkv) seeks to the entry point at or before the
      // instant there too and gives the same picture again, which the test
      // below passes over; the walk's exact picture puts it right.
      if (!walked() && shot.time < ask && srcToOut(ask) !== null) {
        const [after] = await invoke("glimpses", { path: src.path, times: [ask], width: stageWidth() });
        if (token !== previewToken) return;
        if (after && srcToOut(after.time) !== null) {
          shot = after;
          break;
        }
      }
      ask = next;
    }
    // Snap to the picture that actually came back, so the frame counter and
    // the picture never disagree. They would under 2:3 pulldown, where the
    // pictures do not sit on the 29.97 fps grid the playhead moves along.
    //
    // **Only where the picture is the frame that was asked for**, which is to
    // say only once the walk has found the access points. Before that the
    // stage is filled by `glimpse`, and a glimpse lands on an entry point
    // near the instant rather than on it: measured a hundred seconds into
    // four recordings, five to fifteen frames past the frame asked for on
    // broadcast material and thirty-nine on the one with the longest GOPs.
    //
    // Snapping the pointer onto that is what stepping a frame at a time ran
    // into during the walk. Forward, the press asked for one frame on, got
    // the entry point a GOP further on and moved the pointer *there*, so a
    // press was fifteen frames and the press after it another fifteen. Back
    // was worse: the entry point nearest the frame behind is the same one
    // ahead, so the button that means "one frame back" went forwards.
    //
    // So during the walk the pointer keeps the frame it was moved to and the
    // stage carries the nearest picture there is, which the overlay says in
    // as many words. `pointsArrived` asks again for the frame the pointer is
    // really on, and from there the two agree exactly.
    const exact = walked();
    // Nor where the playhead has been put somewhere else since and that ask
    // waits for the one before it (`scrubPending`): this picture is of the
    // place it left. Taken back there until the waiting ask was made, the
    // counter read the old place, and an O pressed there after a J marked it
    // -- the pictures pass landing (`prepare` asks again for the playhead)
    // while a jump's own read was slow.
    // Nor under a drag along the timeline or a scroll, which move the
    // playhead without an ask of their own: the picture of the press, coming
    // while the hand held still somewhere else, took it back there and letting
    // go left it there. Both ask again for where they end.
    const here = scrubPending === null && dragging !== "seek" && !search;
    // Asked for a frame in the last few and answered with one further back:
    // that one is the last picture there is. See `tailSrc`. Where fields
    // repeat the frame holding an instant can begin up to three quarters of a
    // frame before it (`onFrame`), which is not a frame further back.
    const behind = frame() * (src.pulldown ? 0.8 : 0.5);
    if (exact && here && tailSrc === null && !stillsOnGrid() && playhead - shot.time > behind &&
        src.duration - playhead < 3 * frame()) {
      tailSrc = shot.time;
      // The frame reel cached before this has cells past the last picture
      // (`frameCellLive`), and it is reused while the playhead stays in it.
      stripCache = null;
    }
    // Not back onto a still that began a frame or more before the instant
    // (`stillsOnGrid`): the frame asked for is that still, held.
    const stillHeld = stillsOnGrid() && playhead - shot.time >= frame() * 0.99;
    if (exact && here && !stillHeld && srcToOut(shot.time) !== null) playhead = shot.time;
    updateReadouts();
    draw();
    el("preview").src = shot.url;
    shownTime = shot.time;
    stageTold = token;
    // The two readouts that are about the frame rather than about the edit,
    // and the two that cost a read of the recording. Both wait for the
    // playhead to settle; see `scheduleMeterAt`.
    scheduleMeterAt();
    scheduleZoom();
    const onPoint = exact && atPoint(shot.time);
    el("ovl-kind").textContent = tr(
      onPoint
        ? "editor.frameKindPoint"
        : exact
          ? "editor.frameKind"
          : "editor.frameKindNear",
      { kind: shot.kind }
    );
    el("ovl-kind").className = onPoint ? "key" : "";
    showSubs(shot.time);
  } catch (e) {
    if (token === previewToken) {
      stageTold = token;
      el("status").textContent = tr("editor.previewFailed", { e });
    }
  }
  scheduleStrip();
}

// --- subtitles over the picture -------------------------------------------
//
// Off unless it is asked for. A cutting screen is for the picture: what a
// caption tells you is where a line begins and ends, which matters at the
// two or three instants a cut is being placed near one and is in the way
// everywhere else.
//
// The backend answers "what is on screen at this instant" and holds a
// stretch of the subtitles decoded around wherever it was last asked, so
// this can ask on every frame -- while scrubbing and while playing -- and
// pay for a read only when the playhead leaves that stretch. See
// `subs.rs`.

/// The track being drawn, by the number the recording names it with, or
/// null for 表示しない.
let subsId = null;
/// What the backend last said is on screen, kept so that a resized window
/// can be redrawn without asking again.
let subsShown = null;
let subsToken = 0;
/// One question in flight at a time, and the last instant asked for always
/// answered. A drag asks on every pointer move; most are a lookup in the
/// stretch already read, but the one that leaves it costs a seek and a read
/// -- and without this the asks behind it queue up and land one after
/// another once the hand has stopped, each drawing a caption for a place the
/// playhead has left. See `subs.rs`.
let subsBusy = false;
let subsWanted = null;

/// Fill the picker from what the recording carries, and put it away where
/// it carries nothing.
///
/// The picker is the lower half of the 表示 menu: a line for 表示しない and
/// one for each track, with the tick on whichever is up.
function paintSubsPicker() {
  const pick = el("subs-pick");
  const list = el("subs-track");
  if (!pick || !list) return;
  const tracks = (src && src.subtitles) || [];
  pick.hidden = tracks.length === 0;
  if (!tracks.length) {
    subsId = null;
    list.innerHTML = "";
    clearSubs();
    return;
  }
  // Rebuilt rather than patched: this is drawn once per recording, and the
  // answer it is holding belongs to the recording before it.
  list.innerHTML = "";
  const line = (id, label) => {
    const b = document.createElement("button");
    b.type = "button";
    b.className = "menu-item sub";
    b.dataset.track = id === null ? "" : String(id);
    const name = document.createElement("span");
    name.textContent = label;
    const key = document.createElement("span");
    key.className = "menu-key";
    const tick = document.createElement("span");
    tick.className = "tick";
    tick.textContent = "✓";
    key.appendChild(tick);
    b.append(name, key);
    b.addEventListener("click", () => pickSubs(id));
    list.appendChild(b);
  };
  line(null, tr("subs.off"));
  for (const t of tracks) line(t.id, subsLabel(t, tracks));
  // Kept across a reopen of the same recording, and only then: the editor is
  // opened on one clip at a time and remembering the language between two of
  // them would be remembering a track number that means something else.
  const still = tracks.some((t) => t.id === subsId);
  subsId = still ? subsId : null;
  if (!still) clearSubs();
  // Unless 環境設定 says to start with them up, in which case the first track
  // is the one put up: which of several a recording carries is a question
  // only the person cutting can answer, and the first is the one the
  // recording itself leads with. Nothing is drawn from here -- the next
  // frame the stage shows draws it, which is a frame away.
  if (!still && tracks.length && prefs.get("subsOn")) subsId = tracks[0].id;
  tickSubs();
}

/// Write the picker's lines again in the language now in force.
///
/// Only the words: `paintSubsPicker` would also decide again which track is
/// up, and with 環境設定 saying to start with them up it put the first track
/// back over a 表示しない the person had just chosen.
function relabelSubs() {
  const tracks = (src && src.subtitles) || [];
  for (const b of el("subs-track").children) {
    const id = b.dataset.track;
    const track = tracks.find((t) => String(t.id) === id);
    const label = id === "" ? tr("subs.off") : track ? subsLabel(track, tracks) : null;
    if (label !== null && b.firstElementChild) b.firstElementChild.textContent = label;
  }
}

/// Put the tick on the line for the track that is up.
function tickSubs() {
  const want = subsId === null ? "" : String(subsId);
  for (const b of el("subs-track").children) b.classList.toggle("on", b.dataset.track === want);
}

/// A line of the picker chosen.
function pickSubs(id) {
  subsId = id;
  tickSubs();
  // And anything still on its way for the track that was on: landing after
  // this, it drew that track's subtitle back over a picker that says none
  // or names another one.
  subsToken += 1;
  if (subsId === null) {
    clearSubs();
  } else {
    showSubs(shownTime >= 0 ? shownTime : playhead);
  }
}

/// What to call one track in the list.
///
/// Its number in the list, then the language where the recording gives one,
/// then what kind of subtitle it is. The number goes in front, the way a
/// row's number does in the clip list: it is the track's place in the list
/// and not a count of anything about the track, and read after the name it
/// looked like one -- `字幕 1` beside `文字スーパー 2` reads as a first
/// subtitle and a second crawl.
///
/// Only where there is more than one to choose between. A recording carrying
/// one is a recording with nothing to tell apart, and a lone `1` in front of
/// it is a column heading for a column of one.
function subsLabel(track, all) {
  const kind = tr(`subs.kind.${track.kind}`);
  const lang = track.language ? lang3(track.language) : null;
  const number = all.length > 1 ? `${all.indexOf(track) + 1} ` : "";
  return lang ? `${number}${lang} (${kind})` : `${number}${kind}`;
}

/// A three letter language code as something to read, where it is one of the
/// handful a recording here actually carries. Anything else is shown as it
/// arrived -- a code nobody translated is still a name, and a made-up one
/// would not be.
function lang3(code) {
  const known = tr(`lang.${code.toLowerCase()}`);
  return known.startsWith("lang.") ? code : known;
}

/// The size of the last picture the stage finished loading.
///
/// While the next one loads WebKitGTK says the image has no size at all, and
/// every frame of playback is a new one -- so the answer for the caption,
/// which comes back in a millisecond or two, landed in that gap,
/// found nothing to measure against and put the layer away until the
/// picture's `load` put it back. Once a frame: the caption flickered. A
/// recording's frames are all one shape, and one that changes shape is
/// placed again on its own `load`.
let pictureSize = null;

/// Where the picture actually is inside the stage.
///
/// `object-fit: contain` centres the picture and leaves black at two of the
/// edges; everything a subtitle is placed against is measured on the
/// picture, so the layer has to be put exactly there.
function pictureBox() {
  const img = el("preview");
  const w = img.clientWidth;
  const h = img.clientHeight;
  if (img.naturalWidth && img.naturalHeight) {
    pictureSize = { width: img.naturalWidth, height: img.naturalHeight };
  }
  const nw = pictureSize ? pictureSize.width : 0;
  const nh = pictureSize ? pictureSize.height : 0;
  if (!w || !h || !nw || !nh) return null;
  const scale = Math.min(w / nw, h / nh);
  const pw = nw * scale;
  const ph = nh * scale;
  return { left: img.offsetLeft + (w - pw) / 2, top: img.offsetTop + (h - ph) / 2, width: pw, height: ph };
}

function clearSubs() {
  subsShown = null;
  const layer = el("subs-layer");
  if (layer) layer.hidden = true;
}

/// Ask what is on screen at `t` and draw it.
async function showSubs(t) {
  if (subsId === null || !src) {
    clearSubs();
    return;
  }
  // The reader is built out of what the far side has open, which until the
  // walk lands is the last recording (the same track number put its captions
  // over this one's picture) or nothing at all (the first open of a session,
  // where the error below turned the track off). `pointsArrived` shows the
  // frame again once there is something to read.
  if (!walked()) {
    clearSubs();
    return;
  }
  if (subsBusy) {
    subsWanted = t;
    return;
  }
  subsBusy = true;
  const token = ++subsToken;
  try {
    const shown = await invoke("subtitle_at", { id: subsId, time: t });
    if (token !== subsToken) return;
    subsShown = shown;
    drawSubs();
  } catch (e) {
    if (token !== subsToken) return;
    // Said once, and the picker goes back to 表示しない: a recording whose
    // subtitles cannot be read is not one to say so about on every frame.
    el("status").textContent = tr("subs.failed", { e });
    subsId = null;
    subsWanted = null;
    tickSubs();
    clearSubs();
  } finally {
    subsBusy = false;
    const next = subsWanted;
    subsWanted = null;
    if (next !== null && subsId !== null) showSubs(next);
  }
}

/// Where a Japanese font's baseline sits in the square its characters fill,
/// as a fraction of the character's height.
///
/// The square is what a caption's character field is, and what the box behind
/// a line is drawn around -- so the characters have to be placed by it. Not
/// by `textBaseline: "top"`, which was the first answer here and put the
/// *font's ascent* on that line instead: an ascent stands well above the
/// square on a Japanese font, and every line hung below its own box by a
/// third of a character. A number rather than a metric, because it is the
/// same number in every font this asks for -- 0.88 above the baseline and
/// 0.12 below is how a Japanese font divides its em -- and because the two
/// webviews the app runs on need not agree about anything to draw the same
/// picture.
const BASELINE = 0.88;

/// Draw the dots of a character the broadcaster sent the picture of.
///
/// ARIB calls them DRCS: the arrow that carries a sentence into the next
/// line and the brackets a speaker's name sits in are sent as dots rather
/// than as codes, because no character stands for them -- so there is no
/// font to ask, and what a receiver draws is the picture itself. It arrives
/// as one bit a dot and is drawn in the character cell, at whatever size
/// the stage is.
///
/// On its own little canvas first, then scaled into place: that is one
/// `drawImage`, which the browser smooths, rather than a rectangle per dot
/// at a size where a dot is less than a pixel.
function drawGlyph(ctx, glyph, colour, x, y, width, height) {
  // A cell declared 0 dots across or down has nothing to draw, and
  // `createImageData` throws on it -- which took the whole caption, and the
  // corners and the meter redrawn after it on a resize, down with it.
  if (!glyph.width || !glyph.height) return;
  const bits = atob(glyph.ink);
  const stride = Math.ceil(glyph.width / 8);
  const off = document.createElement("canvas");
  off.width = glyph.width;
  off.height = glyph.height;
  const octx = off.getContext("2d");
  const image = octx.createImageData(glyph.width, glyph.height);
  const r = parseInt(colour.slice(1, 3), 16);
  const g = parseInt(colour.slice(3, 5), 16);
  const b = parseInt(colour.slice(5, 7), 16);
  for (let row = 0; row < glyph.height; row++) {
    for (let col = 0; col < glyph.width; col++) {
      const byte = bits.charCodeAt(row * stride + (col >> 3)) || 0;
      if (!((byte >> (7 - (col & 7))) & 1)) continue;
      const at = (row * glyph.width + col) * 4;
      image.data[at] = r;
      image.data[at + 1] = g;
      image.data[at + 2] = b;
      image.data[at + 3] = 255;
    }
  }
  octx.putImageData(image, 0, 0);
  ctx.drawImage(off, x, y, width, height);
}

/// Put what was last read on screen, at whatever size the stage is now.
function drawSubs() {
  const layer = el("subs-layer");
  const pic = el("subs-pic");
  const canvas = el("subs-text");
  if (!layer) return;
  const box = pictureBox();
  if (!subsShown || !box) {
    layer.hidden = true;
    return;
  }
  layer.hidden = false;
  layer.style.left = `${box.left}px`;
  layer.style.top = `${box.top}px`;
  layer.style.width = `${box.width}px`;
  layer.style.height = `${box.height}px`;
  const sx = box.width / subsShown.width;
  const sy = box.height / subsShown.height;

  // A disc's subtitle is a picture of its own rectangle of the screen.
  if (subsShown.picture) {
    const p = subsShown.picture;
    // Only when it is another picture. The same line comes back on every
    // frame it stays up, and an `<img>` given its own data URL again decodes
    // it again -- blank until it has, which was a flicker a frame.
    if (pic.getAttribute("src") !== p.url) pic.src = p.url;
    pic.style.left = `${p.x * sx}px`;
    pic.style.top = `${p.y * sy}px`;
    pic.style.width = `${p.width * sx}px`;
    pic.style.height = `${p.height * sy}px`;
    pic.hidden = false;
  } else {
    pic.hidden = true;
    pic.removeAttribute("src");
  }

  // And a broadcast's is characters, drawn here. On a canvas rather than in
  // elements because what a caption needs is a glyph in a given box: the
  // characters are placed one at a time, at the spacing the broadcaster
  // asked for, so nothing depends on a font's own metrics -- and the outline
  // that keeps white text readable over a white shirt is one call.
  const dpr = window.devicePixelRatio || 1;
  canvas.width = Math.round(box.width * dpr);
  canvas.height = Math.round(box.height * dpr);
  const ctx = canvas.getContext("2d");
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, box.width, box.height);
  const laid = (subsShown.runs || []).map((run) => ({
    run,
    size: run.height * sy,
    advance: run.advance * sx,
    x: run.x * sx,
    y: run.y * sy,
  }));

  // The box behind the line, which is what a receiver draws and what makes
  // white characters readable over a bright picture. The broadcaster names a
  // colour for it as well; this is not that colour, and says so in
  // `subs.rs`.
  //
  // Every box first and every character afterwards. A run ends wherever the
  // colour or the width changes -- which on a caption naming a speaker is
  // after the first bracket -- and a box drawn run by run went over the
  // characters beside it.
  const boxes = [];
  for (const { run, size, advance, x, y } of laid) {
    const rect = {
      x: x - advance * 0.08,
      y: y - size * 0.12,
      width: run.width * sx + advance * 0.16,
      height: size * 1.24,
    };
    // One box to a line rather than one to a run, so that the overlap
    // between two of them is not a darker stripe down the middle of a word.
    const last = boxes[boxes.length - 1];
    const joins =
      last &&
      Math.abs(last.y - rect.y) < 0.5 &&
      Math.abs(last.height - rect.height) < 0.5 &&
      rect.x <= last.x + last.width + 0.5;
    if (joins) last.width = Math.max(last.width, rect.x + rect.width - last.x);
    else boxes.push(rect);
  }
  ctx.fillStyle = "rgba(0,0,0,.55)";
  for (const b of boxes) ctx.fillRect(b.x, b.y, b.width, b.height);

  ctx.textBaseline = "alphabetic";
  ctx.lineJoin = "round";
  ctx.strokeStyle = "rgba(0,0,0,.9)";
  for (const { run, size, advance, x, y } of laid) {
    ctx.font = `${size}px "Noto Sans CJK JP", "Noto Sans JP", "Yu Gothic", "Hiragino Sans", "MS Gothic", sans-serif`;
    ctx.lineWidth = Math.max(1, size / 10);
    ctx.fillStyle = run.colour;
    // The character inside the field: what a format leaves around a
    // character is left around it, which is a tenth of the field on the
    // broadcasts measured here, and half of that on either side.
    const cell = advance * 0.9;
    const inset = (advance - cell) / 2;
    let at = x + inset;
    // A character the broadcaster drew rather than named. It fills the cell
    // the same way a glyph from a font does, and the box behind the line is
    // what keeps it readable, so it needs no outline of its own.
    if (run.glyph) {
      drawGlyph(ctx, run.glyph, run.colour, at, y, cell, size);
      continue;
    }
    for (const ch of Array.from(run.text)) {
      // Squeezed into that cell where the font draws it wider. The half
      // width sizes -- MSZ, and the alphanumeric set a caption switches into
      // -- put a glyph in half a field, and a font that has never heard of
      // ARIB draws a full width character at its own width whatever field it
      // was asked for: the bracket a speaker's name opens with was drawn
      // over the name beside it and lost. Narrowed only, never stretched.
      const drawn = ctx.measureText(ch).width;
      const squeeze = drawn > cell ? cell / drawn : 1;
      ctx.save();
      ctx.translate(at, y);
      ctx.scale(squeeze, 1);
      ctx.strokeText(ch, 0, BASELINE * size);
      ctx.fillText(ch, 0, BASELINE * size);
      ctx.restore();
      at += advance;
    }
  }
}

// The picture is what the layer is measured against, and a picture that
// has not arrived yet has no size: the first frame of a recording, and any
// frame whose shape differs from the one before it, are placed when the
// browser has the image rather than when it was asked for.
el("preview").addEventListener("load", () => {
  drawSubs();
  // The first picture of a recording, or one of another shape, moves the
  // corners the marks stand in.
  paintMarks();
});

const seekOut = (o) => showFrame(outToSrc(clamp(o, 0, outDur)));

// --- the plan's segments, folded or open --------------------------------
//
// The summary line says what the cut costs; the segments under it are for
// whoever wants the detail, and three lines of them were three lines taken
// off the picture on a 1080p screen. Folded out of the box, and the answer
// is kept: somebody who opens them wants them open on the next clip too.

function showPlanOpen(open) {
  const box = el("segments").parentElement;
  const button = el("plan-fold");
  box.hidden = !open;
  button.textContent = tr(open ? "plan.fold.open" : "plan.fold.closed");
  button.setAttribute("aria-expanded", open ? "true" : "false");
}

const planFold = el("plan-fold");
if (planFold) {
  showPlanOpen(!!prefs.get("planOpen"));
  planFold.addEventListener("click", () => {
    const open = el("segments").parentElement.hidden;
    prefs.set("planOpen", open);
    showPlanOpen(open);
    // The shadow that says there is more is measured against a box that
    // was not there while it was folded.
    const list = el("segments");
    list.parentElement.classList.toggle("more", list.scrollHeight > list.clientHeight + 1);
  });
  onLangChange(() => showPlanOpen(!el("segments").parentElement.hidden));
}

// --- going to a frame by number ---------------------------------------------
//
// The counter under the buttons turns into a box: a press on it, J, or Ctrl+J,
// which is the key the reference tools use. The number is the counter's own,
// counted on the edited timeline, so the number read off the counter is the
// number that goes back in. A time does as well, written the way the counter
// writes one -- and it is the only thing that does on a variable-rate
// recording, where the counter shows no frame number; see `updateReadouts`.

/// What was typed, as an instant on the edited timeline; null for anything
/// that is neither a frame number nor a time.
function parseJump(text) {
  // Typed with the input method on: full-width digits, and the 。 it puts
  // in for a full stop.
  const s = text
    .trim()
    .replace(/[０-９：．]/g, (c) => String.fromCharCode(c.charCodeAt(0) - 0xfee0))
    .replace(/[。｡]/g, ".");
  if (/^\d+$/.test(s)) {
    if (src && src.variable) return null;
    return Number(s) * frame();
  }
  const m = /^(?:(?:(\d+):)?(\d+):)?(\d+(?:\.\d*)?)$/.exec(s);
  if (!m || !/[:.]/.test(s)) return null;
  const t = Number(m[1] || 0) * 3600 + Number(m[2] || 0) * 60 + Number(m[3]);
  if (src && src.variable) return t;
  // The first picture at or after it. The counter prints a picture's time cut
  // down to the hundredth, so the time read off it is up to a hundredth
  // early -- more than half a picture at 59.94 -- and taken as it stands it
  // went back to the picture before the one it was read off.
  return Math.ceil(t * src.fps - 1e-6) / src.fps;
}

/// Where the keyboard was before the box took it, to be handed back: over
/// the column of marks, the Del after a jump is about the marks.
let jumpFrom = null;

function openJump() {
  const box = el("counter-jump");
  if (!src || !box || !box.hidden) return;
  jumpFrom = document.activeElement;
  if (playing) stopPlay();
  const o = playOut();
  box.value = src.variable ? fmt(o) : String(frameNo(o));
  box.classList.remove("bad");
  el("counter").hidden = true;
  box.hidden = false;
  box.focus();
  box.select();
}

function closeJump() {
  const box = el("counter-jump");
  if (!box || box.hidden) return;
  box.hidden = true;
  el("counter").hidden = false;
  // Back to wherever the keyboard was, or to the window.
  const back = jumpFrom;
  jumpFrom = null;
  if (document.activeElement === box) {
    if (back && back !== box && back !== document.body && back.isConnected) {
      back.focus({ preventScroll: true });
    } else {
      box.blur();
    }
  }
}

const jumpBox = el("counter-jump");
if (jumpBox) {
  el("counter").addEventListener("click", openJump);
  jumpBox.addEventListener("keydown", (ev) => {
    // The input method's own keys: Enter settles what is being converted
    // and Esc throws it away, and neither is about the box.
    if (ev.isComposing || ev.keyCode === 229) {
      ev.stopPropagation();
      return;
    }
    // J held down opens the box once, and the rest of the repeat is not typing.
    if (ev.repeat && (ev.key === "j" || ev.key === "J")) {
      ev.preventDefault();
    } else if (ev.key === "Escape") {
      ev.preventDefault();
      closeJump();
    } else if (ev.key === "Enter") {
      ev.preventDefault();
      const o = parseJump(jumpBox.value);
      if (o === null || !src) {
        jumpBox.classList.add("bad");
        return;
      }
      closeJump();
      // Past the end is the last picture, the way End is.
      scrubTo(Math.min(o, lastStop()));
    }
    // The window's own keys stay out of a box being typed in.
    ev.stopPropagation();
  });
  jumpBox.addEventListener("input", () => jumpBox.classList.remove("bad"));
  jumpBox.addEventListener("blur", closeJump);
}

function updateReadouts() {
  const o = playOut();
  // **A frame number is a coordinate only where the frames are evenly
  // spaced.** It is counted as the time divided by the rate, and on a
  // recording whose pictures do not keep to that rate the answer is neither
  // the picture on screen nor a number that can be typed back in: measured
  // on a screen-capture-shaped WebM of 2525 pictures, the counter offered
  // 3597 of them. So where the recording is variable the readouts are the
  // time alone, which is exact either way. See `variable_rate` in the engine.
  const counted = !src || !src.variable;
  el("ovl-frame").textContent = counted ? String(frameNo(o)) : "";
  el("ovl-time").textContent = fmt(o);
  el("counter").textContent = counted
    ? tr("editor.counter", { at: frameNo(o), all: outFrames(), t: fmt(o) })
    : fmt(o);
  // OUT is part of the selection, so its own picture counts towards the length
  const sel = selGone
    ? tr("editor.selectionNone")
    : counted
    ? tr("editor.selection", {
        a: frameNo(selA),
        // At the end OUT is snapped to the length, which is where the last
        // frame ends rather than a frame: the last one is one before it.
        b: frameNo(selLast()),
        len: fmt(selEnd() - selA),
      })
    : tr("editor.selectionTime", { a: fmt(selA), b: fmt(selB), len: fmt(selEnd() - selA) });
  el("selection").textContent = sel;
  // Cut short on a narrow window; see `.readout-stack`.
  el("selection").title = sel;
  el("ovl-sel").textContent = sel;
  paintMarks();
}

/// The picture OUT stands on. At the end OUT is snapped to the length, which
/// is where the last frame ends rather than a frame: the last one is one
/// before it.
const selLast = () =>
  selB >= outDur - 1e-9 ? Math.max(0, Math.min(outDur - frame(), lastOut())) : selB;

// --- the marks on the picture ---------------------------------------------
//
// Whether the frame on screen is where the selection begins or ends, whether
// a keyframe stands on it, and what the black, white and quiet detections
// say about it -- on the picture's top corners, the way the reference tools
// show them. Stepping a frame at a time towards IN, or along a fade, the
// answer is in the one place the eye already is, rather than in a counter
// at the foot of the window and a card somewhere down the column.
//
// On or off with a button of their own beside the counter's, which writes
// the answer 環境設定 holds. Their own rather than the counter's: the counter
// is turned off to see the foot of the picture, where a subtitle is, and
// these are up in its corners.

/// Is the frame on screen this output instant? Compared by picture, as the
/// counter counts them -- and by the time itself where the counter does not
/// count (a variable-rate recording), whose pictures come closer together
/// than the rate says: two neighbours there are one frame number, and the
/// bracket stood on both.
const onPicture = (o, at) =>
  !src || !src.variable ? frameNo(o) === frameNo(at) : Math.abs(o - at) < 0.001;

function paintMarks() {
  const layer = el("marks-layer");
  if (!layer) return;
  const box = pictureBox();
  if (!src || !box || !marksOn) {
    layer.hidden = true;
    return;
  }
  const o = playOut();
  const half = endHalf();
  const left = [];
  const right = [];
  const put = (list, cls, text) => {
    const s = document.createElement("span");
    s.className = cls;
    s.textContent = text;
    list.push(s);
  };
  if (!selGone && onPicture(o, selA)) put(left, "sel", "[");
  if (liveKeyframes().some((k) => Math.abs(srcToOut(k) - o) < half)) put(left, "key", "⚑");
  // The end of a stretch goes on the right with OUT, the way its brace
  // faces: `}黒 ]` mirrors `[ 黒{`. A stretch one picture long begins here
  // as well, and stays on the left with the other beginnings.
  for (const { kind, open, close } of flatAt(playhead)) {
    put(close && !open ? right : left, kind, flatTag(kind, open, close));
  }
  // OUT at the end is the last picture there is. `selLast` answers a frame
  // short of the length, which is that picture's frame number but not its
  // instant: on a variable-rate recording whose last picture is shorter than
  // the rate says, the bracket was never drawn on it.
  const outPic = src.variable && selB >= outDur - 1e-9 ? lastStop() : selLast();
  if (!selGone && onPicture(o, outPic)) put(right, "sel", "]");
  el("marks-l").replaceChildren(...left);
  el("marks-r").replaceChildren(...right);
  layer.hidden = !left.length && !right.length;
  if (layer.hidden) return;
  placeMarks(el("marks-l"), el("marks-r"), box);
}

/// Put the two corners where they cover the least.
///
/// In the black either side of the picture where there is room for them --
/// a 4:3 recording, or a 16:9 one in a window wider than it -- level with
/// its top and against its edge, so they are as near the picture as they
/// were and cover none of it. Where there is no room either side but there
/// is black above -- a 16:9 recording in a window narrower than it, which is
/// the editor at half a 1080p screen -- in that, just over the picture's
/// corners. The sides come first because they keep the marks level with the
/// top of the picture, where the eye already is.
///
/// Over the picture's own corners where there is neither, which on a
/// broadcast puts the right-hand one over the station logo; the box is
/// see-through for that reason. Each side is decided alone: the right one
/// holds `}黒 ]` and can be too wide where the left is not.
///
/// Measured after the marks are in, because what fits depends on how many
/// there are on this frame.
function placeMarks(l, r, box) {
  const img = el("preview");
  const GAP = 8;
  const barL = box.left - img.offsetLeft;
  const barR = img.offsetLeft + img.clientWidth - (box.left + box.width);
  const barT = box.top - img.offsetTop;
  const place = (node, bar, beside, above, inside) => {
    const w = node.offsetWidth;
    const h = node.offsetHeight;
    let left = inside(w);
    let top = box.top + GAP;
    if (w + 2 * GAP <= bar) left = beside(w);
    else if (h + 2 * GAP <= barT) {
      left = above(w);
      top = box.top - GAP - h;
    }
    node.style.left = `${left}px`;
    node.style.top = `${top}px`;
  };
  place(
    l,
    barL,
    (w) => box.left - GAP - w,
    () => box.left,
    () => box.left + GAP,
  );
  place(
    r,
    barR,
    () => box.left + box.width + GAP,
    (w) => box.left + box.width - w,
    (w) => box.left + box.width - GAP - w,
  );
}

// --- the readouts on the picture ------------------------------------------
//
// Drawn unless they are turned off, from the info bar. They stand at the foot
// of the picture, which is where a subtitle stands too, and a stage has no
// third place to put either of them: the readouts are drawn over the
// subtitles so that neither can go missing, and which of the two may be in
// the way is a question for the person cutting rather than for this window.
//
// The line under the film strip says the same thing and is not touched --
// what this hides is the box on the picture, which is the one that is in the
// way of anything.

/// Kept with the rest of 環境設定, which is where it can also be answered from
/// -- the editor window is built afresh for every clip, and an answer given
/// once about what the picture carries should not have to be given again.
/// The button on the info bar and the box in the panel write the same thing.
const counterWanted = () => !!prefs.get("counter");

/// Put them up or take them down, and leave the button showing which it is.
/// `remember` is false for the window doing as it was already told, and true
/// for the person telling it.
function showCounter(on, remember = true) {
  el("overlay").hidden = !on;
  const button = el("counter-show");
  if (button) {
    button.classList.toggle("on", on);
    button.setAttribute("aria-pressed", on ? "true" : "false");
  }
  if (!remember) return;
  prefs.set("counter", on);
}

const counterButton = el("counter-show");
if (counterButton) {
  showCounter(counterWanted(), false);
  // Read back off the picture rather than off a flag of its own: the one on
  // the stage is what the button is about, and two of them would be one too
  // many things to keep in step.
  counterButton.addEventListener("click", () => showCounter(el("overlay").hidden));
}

/// The corners' own button, the way `showCounter` is the counter's.
function showMarks(on, remember = true) {
  marksOn = on;
  paintMarks();
  const button = el("marks-show");
  if (button) {
    button.classList.toggle("on", on);
    button.setAttribute("aria-pressed", on ? "true" : "false");
  }
  if (!remember) return;
  prefs.set("pictureMarks", on);
}

const marksButton = el("marks-show");
if (marksButton) {
  showMarks(marksOn, false);
  marksButton.addEventListener("click", () => showMarks(!marksOn));
}

/// The sound's outline under the timeline, the way `showMarks` is the
/// corners'. Turned on, it is read if it has not been; turned off, a read
/// already going is left to finish and be kept.
function showWave(on, remember = true) {
  const button = el("wave-show");
  if (button) {
    button.classList.toggle("on", on);
    button.setAttribute("aria-pressed", on ? "true" : "false");
  }
  if (remember) {
    prefs.set("waveform", on);
    // The backend outlines the sound in the pictures pass only while this
    // is on. See `wave_wanted`.
    prefs.tellBackend(invoke);
  }
  draw();
  if (on && prepared) askWave();
}

const waveButton = el("wave-show");
if (waveButton) {
  showWave(waveWanted(), false);
  waveButton.addEventListener("click", () => showWave(!waveWanted()));
}

// --- the rows under the timeline ------------------------------------------
//
// The edits (外側をカット to ≡) stand at the end of the row of ways of moving
// where the window is wide enough for both, and on a row of their own under
// it, centred, where it is not. See `.edit-row`.

/// Whether everything is on the one row, as last arranged.
let oneRow = null;

/// Put the edits where this width has room for them.
///
/// Measured from the groups' own widths, which are the same wherever they
/// stand, so the answer does not change by being acted on, and a row of its
/// own is a whole line rather than whatever the wrapping left.
function arrangeRows() {
  const row = document.querySelector(".transport");
  const groups = [...row.querySelectorAll(":scope > .tgroup, #edit-row > .tgroup")];
  const gap = parseFloat(getComputedStyle(row).columnGap) || 0;
  const need = groups.reduce((n, g) => n + g.getBoundingClientRect().width, 0) + gap * (groups.length - 1);
  const one = Math.ceil(need) <= row.clientWidth;
  if (one === oneRow) return;
  oneRow = one;
  document.querySelector(".editor").classList.toggle("one-row", one);
}

if (typeof ResizeObserver === "function") {
  // The row for the width there is, and each group for a label that changed
  // its width -- the language, or a font that arrived late.
  const watch = new ResizeObserver(() => arrangeRows());
  const row = document.querySelector(".transport");
  watch.observe(row);
  for (const g of row.querySelectorAll(":scope > .tgroup, #edit-row > .tgroup")) watch.observe(g);
}
arrangeRows();

// The status line shares its bar with the recording's details and is cut
// short with an ellipsis when the two do not fit -- a read's error message
// most of all. The whole of it is under the pointer. Watched rather than set
// where it is written: forty places write it.
new MutationObserver(() => {
  el("status").title = el("status").textContent;
}).observe(el("status"), { childList: true, characterData: true, subtree: true });

// --- 音声レベル ----------------------------------------------------------
//
// The meter beside the picture, and the two places it gets its numbers from.
//
// While something is playing it is the sound card's own: `audio_levels` hands
// back the loudest sample each channel was fed since it was last asked, which
// is the sound coming out of the machine rather than the sound being decoded
// a second ahead of it.
//
// While nothing is playing it is the frame under the playhead: `audio_peak_at`
// reads that moment out of the recording. That half is what the meter is for
// -- the quiet between a programme and a commercial break is how a junction
// sounds, and stepping a frame at a time past one with a meter stuck at zero
// says nothing at all -- and it is also the expensive half, a seek and a
// short decode, so it waits for the playhead to settle.

/// The bottom of the scale. Broadcast material sits between -30 and -6 dBFS
/// and a junction drops to the floor; below this there is nothing to see.
const METER_FLOOR = -60;
/// How fast a bar falls when the sound does, in dB a second. Slow enough to
/// read at a glance, fast enough that a junction looks like one.
const METER_FALL = 90;
/// How long a peak mark stays where it was put, and how fast it comes down
/// afterwards.
const METER_HOLD = 1.2;
const METER_HOLD_FALL = 24;
/// How wide one bar may grow, for a recording that carries this many.
///
/// A mono recording has the whole column to itself and does not want it, and
/// neither does a stereo one -- which is nearly everything on broadcast. The
/// pair had 15px each and read as two blocks of colour standing beside the
/// picture rather than as a level; they are held to 8 now, centred in the
/// room the column has.
///
/// Above two this never binds -- six channels sharing the same room are down
/// to 4px each on their own -- and it is left where it was.
const barMax = (bars) => (bars <= 2 ? 8 : 16);
/// How often the meter asks while something is playing.
const METER_TICK = 50;
/// How long after the playhead settles before the frame under it is read.
/// The same shape the plan panel's wait has, and for the same reason: a held
/// arrow key must not become one read of the recording per frame.
const METER_WAIT = 140;

const dbOf = (v) => (v > 0 ? Math.max(METER_FLOOR, 20 * Math.log10(v)) : METER_FLOOR);

let meterOn = prefs.get("meter") !== false;
/// The bars and the peak marks, in dB, one per channel.
let meterBars = [];
let meterHeld = [];
let meterHeldAt = [];
/// The poll while playing, and the wait while not.
let meterTimer = null;
let meterAsk = null;
let meterToken = 0;
let meterLast = 0;

function meterFace() {
  return el("meter-face");
}

/// Draw the meter as it stands. Everything is on the one canvas: the bars,
/// the peak marks and the scale beside them.
function paintMeter() {
  const face = meterFace();
  if (!face || !meterOn) return;
  const box = face.parentElement.getBoundingClientRect();
  const dpr = window.devicePixelRatio || 1;
  const w = Math.max(1, Math.round(box.width * dpr));
  const h = Math.max(1, Math.round(box.height * dpr));
  if (face.width !== w || face.height !== h) {
    face.width = w;
    face.height = h;
  }
  const g = face.getContext("2d");
  g.clearRect(0, 0, w, h);
  const pad = Math.round(4 * dpr);
  const scaleW = Math.round(22 * dpr);
  const top = pad;
  const bottom = h - pad;
  const span = Math.max(1, bottom - top);
  const at = (db) => bottom - (span * (db - METER_FLOOR)) / -METER_FLOOR;

  // The scale down the outer edge and the bars against the picture: the
  // column stands to the left of the stage, and what is read at a glance is
  // how high the bars are, not what the numbers say. Drawn whether or not
  // anything is playing -- a meter with no numbers on it is a moving
  // picture, not a measurement.
  g.fillStyle = "#6b7378";
  g.font = `${Math.round(8.5 * dpr)}px system-ui, sans-serif`;
  g.textAlign = "right";
  g.textBaseline = "middle";
  const ticks = pad + scaleW;
  for (const db of [0, -6, -12, -18, -24, -30, -40, -50, -60]) {
    const y = at(db);
    g.fillRect(
      ticks - Math.round(3 * dpr),
      Math.round(y),
      Math.round(3 * dpr),
      Math.max(1, Math.round(dpr))
    );
    g.fillText(db === 0 ? "0" : String(db), ticks - Math.round(5 * dpr), y);
  }

  // A bar per channel the recording carries: one for mono, six for 5.1,
  // eight for 7.1, and two for a column with nothing in it yet. They share
  // the width of the column, so the gap closes up as the count rises -- at
  // eight bars a 3px gap leaves less bar than gap, and the last of them off
  // the end of the column. A bar is also not allowed to grow past `barMax`:
  // one channel across the whole column reads as a block of colour rather
  // than as a level, so a narrow group is centred instead.
  const bars = Math.max(1, meterBars.length || 2);
  const room = w - scaleW - pad * 2;
  const gap = Math.round((bars > 6 ? 1 : bars > 4 ? 2 : 3) * dpr);
  const bw = clamp(
    Math.floor((room - gap * (bars - 1)) / bars),
    2,
    Math.round(barMax(bars) * dpr)
  );
  const from = ticks + Math.round(Math.max(0, room - (bw * bars + gap * (bars - 1))) / 2);
  for (let i = 0; i < bars; i++) {
    const x = from + i * (bw + gap);
    g.fillStyle = "#1b1b1b";
    g.fillRect(x, top, bw, span);
    const db = meterBars[i];
    if (db !== undefined && db > METER_FLOOR) {
      // Three bands, and the bar is drawn in whichever of them it reaches
      // into: green up to -18, amber to -6, red above it. The colours are
      // the ones a broadcast meter uses, so a level that looks safe here is
      // one that was safe on the desk the programme came off.
      for (const [from, to, colour] of [
        [METER_FLOOR, -18, "#3fbf6f"],
        [-18, -6, "#e0c04a"],
        [-6, 0, "#e05a4a"],
      ]) {
        const lo = Math.min(db, to);
        if (lo <= from) continue;
        g.fillStyle = colour;
        g.fillRect(x, Math.round(at(lo)), bw, Math.round(at(from) - at(lo)));
      }
    }
    const held = meterHeld[i];
    if (held !== undefined && held > METER_FLOOR) {
      g.fillStyle = held > -6 ? "#ff8f7f" : "#cfd8dc";
      g.fillRect(x, Math.round(at(held)) - 1, bw, Math.max(1, Math.round(1.5 * dpr)));
    }
  }
}

/// Take a reading: the bars follow it down at their own pace, and the peak
/// marks stay where they were put for a moment. `fall` is false for a
/// reading that is a single instant rather than a moment of playback -- the
/// frame under a playhead that is not moving does not decay towards silence.
function meterTake(values, fall) {
  const now = performance.now();
  const dt = Math.min(0.25, Math.max(0, (now - meterLast) / 1000));
  meterLast = now;
  const n = values.length;
  if (meterBars.length !== n) {
    meterBars = new Array(n).fill(METER_FLOOR);
    meterHeld = new Array(n).fill(METER_FLOOR);
    meterHeldAt = new Array(n).fill(0);
  }
  for (let i = 0; i < n; i++) {
    const db = dbOf(values[i]);
    meterBars[i] = fall ? Math.max(db, meterBars[i] - METER_FALL * dt) : db;
    if (db >= meterHeld[i] || !fall) {
      meterHeld[i] = db;
      meterHeldAt[i] = now;
    } else if (now - meterHeldAt[i] > METER_HOLD * 1000) {
      meterHeld[i] = Math.max(meterBars[i], meterHeld[i] - METER_HOLD_FALL * dt);
    }
  }
  paintMeter();
}

/// Nothing to show: no recording, no sound, or the meter switched off.
function meterSilent() {
  meterBars = [];
  meterHeld = [];
  meterHeldAt = [];
  paintMeter();
}

/// Ask for the level under the playhead, once it has stopped moving.
///
/// One frame's worth of sound, so what the bars say is about the picture on
/// the stage. Dropped where the window has moved on since -- the answer to a
/// frame nobody is looking at any more would land after the answer to the
/// frame they are.
function scheduleMeterAt() {
  clearTimeout(meterAsk);
  if (!meterOn || !src || playing) return;
  // Read out of what the far side has open: before the walk lands, the last
  // recording. See `showSubs`.
  if (!src.has_audio || !walked()) {
    meterSilent();
    return;
  }
  meterAsk = setTimeout(async () => {
    const token = ++meterToken;
    try {
      const peaks = await invoke("audio_peak_at", { time: playhead, window: frame(), dropStreams });
      if (token !== meterToken || playing) return;
      meterTake(peaks || [], false);
    } catch (e) {
      // A recording being read by something else, a track that will not
      // decode: the meter simply has nothing to say. Not worth a line on a
      // status bar that is about the cut.
      jlog(`audio_peak_at: ${e}`);
    }
  }, METER_WAIT);
}

/// Follow the sound while it plays.
function meterRun(on) {
  clearInterval(meterTimer);
  meterTimer = null;
  if (!on || !meterOn) return;
  meterLast = performance.now();
  meterTimer = setInterval(async () => {
    if (!playing) return;
    try {
      const levels = await invoke("audio_levels");
      if (!playing) return;
      meterTake(levels || [], true);
    } catch (e) {
      jlog(`audio_levels: ${e}`);
    }
  }, METER_TICK);
}

/// The look of it: the column and an empty scale drawn on the canvas. Kept
/// apart from `showMeter` because this much can be settled as the page
/// loads and the rest cannot -- what a meter being switched on should do
/// next depends on whether anything is playing, and the playback state is
/// declared further down this file.
function meterLook(on) {
  meterOn = on;
  el("meter").hidden = !on;
  paintMeter();
}

/// Switched from 環境設定, which is the only place it is answered: on or off
/// is a thing that holds for every recording, not a thing to press while
/// looking at one. The store has been written by the time this arrives, so
/// there is nothing to remember here.
function showMeter(on) {
  meterLook(on);
  if (on) {
    if (playing) meterRun(true);
    else scheduleMeterAt();
  } else {
    meterRun(false);
    clearTimeout(meterAsk);
  }
}

meterLook(meterOn);

// --- film strip ---------------------------------------------------------
//
// A row of pictures taken at the GOP boundaries and centred on the playhead
// -- which is how the reference tool draws it, and the right unit twice
// over: those boundaries are the only places a cut is free, and the pictures
// at them are exactly the ones already held in memory, so a cell costs
// nothing to fill.
//
// **A cell is as wide as the stretch of time it covers**, and the picture
// sits at its left edge, where the cell begins. So a cell longer than one
// picture leaves ground to the right of it, and a shorter one shows as much
// of the picture as it has room for. What the menu picks is how much of the
// recording the window holds, and that is now exactly what it holds.
//
// Cells of one width apiece were tried first, and what they cost is the
// thing the strip is for: a cell stood for anything between half a picture's
// worth of time and three, so the reel slid at whatever rate the material
// happened to be cut at -- measured on one recording off the web, 247 px/s
// across a divided GOP and 78 px/s across a whole one a moment later, which
// reads as the strip stalling. The rate is the same everywhere now, whatever
// the recording does with its entry points.
//
// The cells hang on a reel drawn wider than the window shows, and following
// the playhead is a transform on that reel rather than a redraw. That is what
// playback needs: pictures arrive fifteen times a second and a redraw costs a
// round trip, so a strip that redrew to follow would step, however often it
// stepped. Sliding it instead is free, and a fresh reel is only built once the
// playhead nears the edge of the drawn one -- around the same pictures, in the
// same places, so the swap does not show.

/// A moment of quiet and the strip redraws, so that a burst of small moves
/// costs one round trip rather than one each -- but with a ceiling on how
/// long that can be put off. A run of moves closer together than the delay
/// -- a held step button, a spun wheel -- kept pushing the redraw back for
/// as long as the run lasted, and the strip sat still until the hand came
/// off. Once a redraw has been deferred this long it is left alone to
/// happen, and the run picks up a fresh delay from there.
const STRIP_WAIT = 140;
const STRIP_FLOOR = 240;

let stripTimer = null;
let stripSince = 0;

function scheduleStrip() {
  const now = Date.now();
  if (!stripTimer) stripSince = now;
  else if (now - stripSince >= STRIP_FLOOR) return;
  clearTimeout(stripTimer);
  stripTimer = setTimeout(() => {
    stripTimer = null;
    askStrip();
  }, STRIP_WAIT);
}

/// One redraw at a time, and the latest place asked for wins.
///
/// A redraw is a round trip, and until the proxy is built it is a decode per
/// cell behind that. Firing one off per pointer notch -- which the scroll
/// search does, fourteen times a second -- queues work far faster than it can
/// finish, and the strip ends up chasing a position the playhead left long
/// ago. This is the treatment the wheel's own decodes already get.
let stripBusy = false;
let stripNext = null;

function askStrip(at) {
  if (stripBusy) {
    stripNext = { at };
    return;
  }
  stripBusy = true;
  runStrip(at);
}

async function runStrip(at) {
  try {
    await refreshStrip(at);
  } catch (e) {
    jlog(`strip: ${e}`);
  }
  if (stripNext) {
    const next = stripNext;
    stripNext = null;
    runStrip(next.at);
  } else {
    stripBusy = false;
  }
}

/// How much of the recording the window shows, which is what the menu picks
/// and what the cells are drawn to scale against. A null span means frame
/// mode, where a cell is one picture and the window is however much of the
/// recording that comes to.
function stripView() {
  const v = el("strip-step").value;
  if (v === "frame") return { span: null };
  if (v === "auto") return { span: autoSpan() };
  return { span: parseFloat(v.slice(4)) };
}

/// `自動`: the window that makes one GOP about one picture wide, which is how
/// the reference tool scales its strip. Measured off its screenshots, it
/// shows about 10 s of material with 1 s GOPs and about 5.5 s of material
/// with 0.5 s GOPs, and in both the pictures sit edge to edge. A fixed 6 s
/// matches it only on the half-second GOPs; with GOPs twice that long each
/// cell is twice as wide as its picture, and half the strip is empty ground.
///
/// The typical GOP is the median spacing of the access points, so that the
/// odd short GOP at a scene change or a splice does not pull the scale in.
/// Before the walk there are no points and the window is the old default.
/// Rounded to a tenth of a second because `ways` is keyed on the span.
const AUTO_SPAN = { min: 2, max: 60, fallback: 6 };
let gopTypical = { pts: null, n: -1, v: 0 };

function autoSpan() {
  const pts = walked() ? src.points : [];
  if (gopTypical.pts !== pts || gopTypical.n !== pts.length) {
    const gaps = [];
    for (let i = 1; i < pts.length; i++) {
      const g = pts[i] - pts[i - 1];
      if (g > 1e-6) gaps.push(g);
    }
    gaps.sort((a, b) => a - b);
    gopTypical = { pts, n: pts.length, v: gaps.length ? gaps[gaps.length >> 1] : 0 };
  }
  const w = el("strip").clientWidth;
  if (!(gopTypical.v > 0) || w <= 0) return AUTO_SPAN.fallback;
  const span = (w / cellPx()) * gopTypical.v;
  return Math.round(clamp(span, AUTO_SPAN.min, AUTO_SPAN.max) * 10) / 10;
}

/// The height the pictures are drawn at -- `.strip img` in the stylesheet has
/// the other copy of this number -- and, with the recording's own shape, how
/// wide one picture comes out. A cell that width is a cell holding as much
/// time as the menu asks a picture to stand for; the rest are drawn to scale
/// either side of it.
///
/// The shape is read off a picture that is already on screen rather than off
/// the coded size, because the coded size is not it: broadcast material is
/// anamorphic, and the engine has already undone that in everything it hands
/// over. 16:9 until there is a picture to ask. Between two pictures there is
/// none for a moment (each one playback sends is loaded anew), and the shape
/// is then the last one's: taken for 16:9 there, a 4:3 or an upright
/// recording's strip changed its scale and back as it played.
const CELL_H = 70;
let cellShape = 16 / 9;

function cellPx() {
  const p = el("preview");
  if (p.naturalWidth > 0) cellShape = p.naturalWidth / p.naturalHeight;
  return clamp(Math.round(CELL_H * cellShape), 48, 320);
}

/// Ceiling on how many pictures one reel is worth asking for, and the
/// narrowest a cell is worth drawing.
///
/// A reel covers a fixed stretch of the recording rather than a fixed number
/// of cells, and every access point in that stretch begins one, so what a
/// reel holds is the material's business: broadcast material at `6 秒` comes
/// to 24 cells and a disc's dense points to ten times that. These two are
/// what stops it running away -- see `min` in `refreshStrip`, which turns
/// them into the least time a cell may cover. Neither is reached on the
/// material either is meant for.
const MAX_CELLS = 200;
/// The narrowest cell worth drawing, in pixels. Below this a cell is the line
/// that divides it from its neighbour and nothing else: at this width it
/// still carries a sliver of its own picture and the mark that says what it
/// is. The reference tool's own narrowest came to 19 px, measured off a
/// screenshot of it -- an access point 0.61 s after the one before it, drawn
/// with its picture clipped to that and no room left for a timecode.
const MIN_CELL_PX = 12;
/// The narrowest cell that still carries its timecode. A timecode is 64 px
/// at this size, and the marks that go in front of it -- `▲` for an access
/// point, `⚑` for a keyframe -- want the rest.
const CAPTION_PX = 80;

const reel = el("reel");

/// What the drawn reel holds: its cells, each with the stretch of output time
/// it stands for and where it sits on the reel in pixels; `px`, how wide the
/// whole reel is; and `rest`, the place it was drawn for.
///
/// Pixels rather than shares of a span: the cells past either end of the
/// recording stand for no time at all and are still drawn, and a reel is
/// placed by where its pictures are.
let reelWin = null;

/// How many windows wide to draw the reel. The margin is what the reel slides
/// across, and every move now slides it -- playback, a held step button, a
/// spun wheel. One window wide there is nothing to slide across: `placeReel`
/// reaches its clamp within a step or two of being drawn, so the strip stands
/// still while the playhead goes on, and then lurches when the next redraw
/// re-centres it.
///
/// Until the pass has pictures in memory each cell of the margin is a decode
/// of its own, which costs more than the sliding is worth -- a strip that dear
/// to draw is better drawn small. Playback keeps its margin either way, having
/// nothing else it can do.
const overscan = () => (playing || held ? 2 : 1);

/// Where output time `o` falls on the reel, in pixels from its left edge.
///
/// A cell stands for the whole stretch of time it covers, so the place inside
/// it is read off proportionally: that is what keeps the playhead creeping
/// across a cell rather than jumping from one to the next.
function reelX(o) {
  const cells = reelWin.cells;
  let i = 0;
  while (i + 1 < cells.length && cells[i + 1].a <= o) i++;
  const c = cells[i];
  const f = c.b > c.a ? (o - c.a) / (c.b - c.a) : 0;
  return c.x + f * c.px;
}

/// Slide the reel so that output time `o` falls under the marker. Clamped to
/// what was drawn: if a redraw is late, the strip holding still for a moment
/// reads far better than a gap opening at its edge.
function placeReel(o) {
  if (!reelWin) return;
  const w = el("strip").clientWidth;
  if (w <= 0) return;
  const x = clamp(w / 2 - reelX(o), Math.min(0, w - reelWin.px), 0);
  reel.style.transform = `translateX(${x.toFixed(2)}px)`;
  markHere(o);
}

/// Where the reel belongs right now: under the playhead, wherever that has
/// got to. Placing a fresh reel at `rest` -- the place it was *drawn* for --
/// was near enough while nothing moved during the round trip, but a held step
/// button moves on while it runs, and the reel arriving a frame behind reads
/// as the strip twitching backwards.
const holdReel = () => reelWin && placeReel(playing ? playPos() : playOut());

/// Outline the cell the playhead stands in. It changes as the reel slides, so
/// it is set here rather than baked in when the cells are built.
///
/// A GOP-divided reel wants the last cell that has begun, while frame cells
/// are centred on their picture and want the nearest.
function markHere(o) {
  const cells = reelWin.cells;
  let i = -1;
  for (let k = 0; k < cells.length; k++) {
    if (reelWin.byNearest) {
      if (i < 0 || Math.abs(cells[k].at - o) < Math.abs(cells[i].at - o)) i = k;
    } else if (o >= cells[k].a - 1e-9) i = k;
  }
  if (i === reelWin.here) return;
  if (cells[reelWin.here]) cells[reelWin.here].fig.classList.remove("here");
  if (cells[i] && cells[i].live) cells[i].fig.classList.add("here");
  reelWin.here = i;
}

/// How the strip says where the playhead is: on a reel of frames, a box
/// round the cell the playhead is on; on every other reel, the line down the
/// middle.
///
/// A box only where a cell is one picture: there the line stands on the
/// middle of the cell and says nothing its edges would not say better. On a
/// reel divided on GOPs a cell stands for a stretch, and the line says how
/// far into it the playhead has got -- which a box cannot.
///
/// `frames` is whether the reel on screen is divided into frames, which the
/// reel knows and the menu may not yet: the menu changes the moment it is
/// picked, and the reel under it is the old one until the redraw lands.
function paintStripMarker(frames) {
  el("strip").classList.toggle("boxed", frames);
  el("playline").hidden = frames;
}

/// The last GOP boundary at or before output time `t`, as an index into
/// `gops`, or -1 before the first. `back` asks for the last one strictly
/// before it, which is what stepping backwards off a boundary wants: the GOP
/// that ends there, not the one that begins there.
function gopUnder(t, back) {
  let lo = 0;
  let hi = gops.length;
  while (lo < hi) {
    const m = (lo + hi) >> 1;
    if (back ? gops[m] < t - 1e-9 : gops[m] <= t + 1e-9) lo = m + 1;
    else hi = m;
  }
  return lo - 1;
}

/// The cells a GOP-divided reel is made of: as many as it takes to cover
/// `reach` of the recording either side of the playhead, each beginning on an
/// access point and running to the next. `at` is the picture to show and the
/// time to caption; `a` and `b` are the stretch the cell speaks for, which is
/// what its width is drawn from and what the playhead is placed against;
/// `cut` says the cell begins on an access point, which is to say on a place
/// a cut is free.
///
/// `d` is what one picture's width stands for. It is no longer what a cell is
/// aimed at -- every access point begins one -- but it is still what a long
/// GOP is divided into, and the width the reel is carried on at past either
/// end of the recording.
///
/// **One cell per access point, `min` apart at the least.** A cell is as wide
/// as the time it covers, so a run of points half a second apart draws a run
/// of cells half a second wide, and the window still holds what the menu
/// says: the unevenness that equal widths had is in the *widths* rather than
/// in the ruler. What a cell says by existing is "a cut is free here", and
/// the reference tool draws them the same way, down to cells too narrow to
/// hold their own timecode -- one measured 19 px, on an access point 0.61 s
/// after the one before it.
///
/// Cells aimed at `d` and rounded to the nearest boundary were tried first,
/// and what they lose is those points: on that same material a point 0.61 s
/// after the last one was swallowed by the cell it fell in, and the strip
/// said a cut there would re-encode when it would not.
///
/// **A cell covers at most a third of the window.** A recording off the web
/// puts its entry points four seconds apart and one from a streaming service
/// thirty-three, and a cell that long is a picture with five windows of empty
/// ground after it. Past a third of the window -- three cells, which is
/// already the whole of what was asked for -- the GOP is divided by time
/// instead: into as many equal cells as fit, so that the boundary is still a
/// cell of its own and the cells between it and the next are the length the
/// menu named. What those cells cost is a decode; see `refreshStrip`.
///
/// **Which boundaries get a cell is the timeline's business and the menu's
/// (`cellStarts`), never the playhead's.** Thinned outward from the cell the
/// playhead stood in, two boundaries closer than `min` were one or the other
/// by where the playhead was, and a join is usually near an access point: as
/// it went by, the cell at the join took another start, picture and width.
///
/// Cells that fall outside the recording are kept, as blanks. They are what
/// lets the reel slide far enough to hold the playhead at the middle when it
/// is near either end; without them the reel would run out and the marker
/// would drift off the picture it is meant to be standing on.
function gopCells(o, span, d, reach, min) {
  // A recording with nothing in it to divide on. The reel is cut on an even
  // grid instead -- the same cells at the same widths, standing for stretches
  // of time rather than for runs of GOPs. See `refreshStrip`, which sends
  // every unwalked recording the same way.
  if (!gops.length) return evenCells(o, d, reach);
  const all = cellStarts(span, d, min);
  // Where the k-th cell begins, the blanks past either end included: there
  // the reel is carried on at a picture a cell.
  const n = all.length;
  const at = (k) => (k < 0 ? all[0] + k * d : k < n ? all[k] : outDur + (k - n) * d);
  let first = 0;
  for (let lo = 0, hi = n; lo < hi; ) {
    const m = (lo + hi) >> 1;
    if (all[m] <= o + 1e-9) first = lo = m + 1;
    else hi = m;
  }
  first -= 1;
  // Out from the cell the playhead stands in until the reel covers `reach`
  // either side. By time rather than by a count of cells, because a count is
  // not what the reel has to reach: the cells are as wide as the stretches
  // they stand for, so how many of them fill a window is the material's
  // business and not this one's.
  //
  // Half the ceiling to a side, so that material dense enough to reach it
  // runs out of cells at both edges of the reel rather than at one: a reel
  // that stopped at the playhead would have nothing under the left half of
  // the window and nowhere to slide.
  const cap = MAX_CELLS >> 1;
  let to = first;
  while (at(to) < o + reach && to - first < cap) to++;
  let from = first;
  while (at(from) > o - reach && first - from < cap) from--;

  const cells = [];
  for (let k = from; k <= to; k++) {
    const a = at(k);
    const j = gopUnder(a);
    cells.push({
      at: a,
      a,
      // A cell runs to where the next one begins, so that the reel tiles the
      // recording without a gap or an overlap.
      b: Math.max(at(k + 1), a + 1e-3),
      cut: j >= 0 && Math.abs(gops[j] - a) < 1e-6,
      live: a >= -1e-9 && a < outDur - 1e-9,
    });
  }
  return cells;
}

/// Where the cells of the whole timeline begin, for [`gopCells`]. Kept until
/// the cuts or the scale change: a redraw reads a window's worth of it.
///
/// **A join always opens a cell**, and only another join closer than `min`
/// after it is taken into that cell. The access points between two joins are
/// thinned from the first of them on, `min` apart at the least, and one too
/// near the second gives way to it. What is then longer than a third of the
/// window is divided evenly.
let startsKept = null;
function cellStarts(span, d, min) {
  const c = startsKept;
  if (c && c.gops === gops && c.seams === seams && c.span === span && c.d === d && c.min === min) return c.starts;
  // The start of the timeline opens the first cell, however near a join is.
  const fixed = [gops[0]];
  let last = -Infinity;
  for (const j of seams) {
    if (j < last + min - 1e-9) continue;
    last = j;
    if (j > gops[0] + 1e-9) fixed.push(j);
  }
  const starts = [];
  let g = 0;
  fixed.forEach((a, i) => {
    const end = i + 1 < fixed.length ? fixed[i + 1] : outDur;
    const room = i + 1 < fixed.length ? end - min + 1e-9 : end - 1e-9;
    const own = [a];
    for (; g < gops.length && gops[g] < end - 1e-9; g++) {
      if (gops[g] >= own[own.length - 1] + min - 1e-9 && gops[g] <= room) own.push(gops[g]);
    }
    own.forEach((t, m) => {
      const len = (m + 1 < own.length ? own[m + 1] : end) - t;
      const k = len > span / 3 ? Math.max(2, Math.round(len / d)) : 1;
      for (let x = 0; x < k; x++) starts.push(t + (x * len) / k);
    });
  });
  startsKept = { gops, seams, span, d, min, starts };
  return starts;
}

/// The reel cut on an even grid, for a recording whose GOP boundaries are not
/// known yet. Same shape of answer as [`gopCells`]: cells of `step` each,
/// covering `reach` either side of the playhead, blanks past either end.
function evenCells(o, step, reach) {
  const from = Math.floor((o - reach) / step);
  const to = Math.ceil((o + reach) / step);
  const cells = [];
  for (let k = from; k <= to && cells.length < MAX_CELLS; k++) {
    const a = k * step;
    const b = a + step;
    // Past either end of the material: kept as blanks so the reel can still
    // slide far enough to hold the playhead in the middle.
    cells.push(a < -1e-9 || a >= outDur ? { a, b, live: false } : { at: a, a, b, live: true });
  }
  return cells;
}

/// Pictures found before the walk, keyed by their own instant in milliseconds.
///
/// By the picture's instant rather than by the instant asked for, because the
/// two are not the same and because two ways of asking share this: a seek per
/// cell (`glimpses`) and a read through the whole reel (`glimpse_sweep`). What
/// a cell wants to know is "is there a picture from inside me", and that is a
/// question about where the pictures are.
const glances = new Map();
/// What has already been asked for, so that a strip redrawn where it stood
/// does not pay for it twice: `a<ms>` for a cell's own seek, `s<ms>-<ms>` for
/// a stretch read through. The grid the cells are cut on before the walk
/// stands on the recording's own clock rather than on the playhead, so
/// scrubbing back over a stretch asks for the very same things again.
const asked = new Set();
/// Which spans have been found to want the reel read through rather than
/// sought cell by cell -- `read` -- and which have been found not to, `no
/// read`. A span nothing is known about yet is missing from this, and gets the
/// seeks first and the reading after if they left gaps.
///
/// Per span because it is the *cell's* width against the recording's own
/// spacing that decides it, and the menu is what sets the cell width.
const ways = new Map();
/// Pictures the reel has already been given, by the instant they were asked
/// for in the recording's own seconds.
///
/// **For the cells a long GOP is divided into**, which are the only ones that
/// cost anything: a cell standing on an access point is answered out of the
/// held pictures for nothing, and one standing inside a GOP is a decode. The
/// marks a GOP is divided on are its own -- the grid is laid from the
/// boundary, not from the playhead -- so a reel redrawn a little further
/// along asks for most of the same instants again, and a drag across a
/// recording would otherwise decode the same pictures over and over. Held
/// here, the second ask is free, and the cells fill in behind a hand that is
/// still moving instead of staying blank until it stops.
const reelShots = new Map();

/// How many pictures to keep. They are 200px JPEGs, so a few hundred is a
/// megabyte or two, and the walk is over long before that fills.
const GLANCE_KEEP = 400;
/// The most of the recording worth reading through to fill one reel. Beyond
/// this the read costs more than the gaps are worth: measured on broadcast
/// material, a reel covering 6s reads through in a third of a second and one
/// covering 30s in a second and a half. See `examples/glancecost.rs`.
const SWEEP_MAX = 8;

/// Is the playhead being moved right now?
///
/// A search on the strip, a drag on the scrubber, a run of wheel notches or a
/// held step button, or playback. **While it is, the strip is filled the cheap
/// way only.** Reading a reel through takes a third of a second on broadcast
/// material and two on a disc, which is an age when the strip is meant to be
/// following the hand -- and the reel it was read for is gone by the time it
/// arrives. The seeks are a tenth of that and they keep up.
///
/// Every one of these ends by asking for the picture it stopped on, and that
/// asks for the strip again (`showFrame` -> `scheduleStrip`), so the reading
/// happens as soon as the hand comes off.
const moving = () => !!search || !!dragging || scrubBusy || playing;

function forgetGlances() {
  glances.clear();
  asked.clear();
  ways.clear();
  reelShots.clear();
}

/// Draw the reel, and fill it with what can be found without the walk.
///
/// Two ways of finding a picture. Both are approximate in the same way -- with
/// no access points to seek by, the container's own seek lands on the entry
/// point at or before the instant asked for, a GOP out -- so **a picture goes
/// under the cell it fell in, not under the cell that asked for it**, and the
/// caption and the click follow the picture rather than the instant. The cell
/// keeps its place and its width: the strip is a ruler, and a ruler with
/// uneven marks is worse than a blank one.
///
/// **A seek per cell** (`glimpses`) is the cheap way and is all a wide reel
/// needs. What it cannot do is answer a cell narrower than the recording's
/// GOP, or two cells lying between the same pair of entry points: one ask, one
/// picture, and the other cell stays black. That is where the gaps in a
/// stage-one strip come from, and it is a question of the cell's width against
/// the recording's own spacing -- half a second between entry points on most
/// broadcast material, a whole second on some stations, against cells 0.55s
/// wide at the default setting and 0.27s at the closest.
///
/// **A read through the reel** (`glimpse_sweep`) decodes the stretch and keeps
/// the first picture in each cell, entry point or not, so every cell of it is
/// answered. It costs in proportion to the stretch rather than to the number
/// of cells, so it is only worth it on a short reel, and it is never done
/// while the hand is on the playhead. See [`moving`].
///
/// Which way a span gets is settled by trying them: the seeks first, and the
/// reading after if they left gaps. A span the reading fills better than the
/// seeks did goes straight to the reading from then on; one it does not is
/// left to the seeks for good.
async function fillByGlance(shots, cells, unit, win, span) {
  if (!src) {
    renderStrip(shots, unit, win);
    return;
  }
  const way = ways.get(span);
  const idx = cells.map((c, i) => (c.live ? i : -1)).filter((i) => i >= 0);
  const key = (t) => Math.round(t * 1000);
  const keep = (g) => g && glances.set(key(g.time), { url: g.url, time: g.time });

  /// Put the pictures now in hand onto the reel, and say how many cells that
  /// filled. Run after every answer, and once before the first, so that a
  /// redraw blanks only the cells it has never had a picture for.
  ///
  /// Earliest first, so that a cell holding two of them shows the one its
  /// stretch begins with -- which is what the strip shows once the walk has
  /// landed, and keeps the two from disagreeing.
  const place = () => {
    let filled = 0;
    const taken = new Array(cells.length).fill(false);
    const held = [...glances.values()].sort((a, b) => a.time - b.time);
    for (const g of held) {
      const at = srcToOut(g.time);
      // A picture out of material the cuts took away belongs to nobody, and
      // one from outside the drawn reel has no cell to go in.
      if (at === null) continue;
      const j = cells.findIndex((c) => c.live && at >= c.a - 1e-9 && at < c.b);
      if (j < 0 || taken[j]) continue;
      taken[j] = true;
      shots[j].url = g.url;
      shots[j].time = g.time;
      shots[j].at = at;
      filled++;
    }
    return filled;
  };

  const room = () => {
    // Whatever is held is worth more than what is about to be asked for --
    // the reel on screen is drawn from it -- but a session that scrubbed a
    // recording end to end would fill memory with pictures it will never show
    // again. Emptied wholesale rather than by age: the asks go with them, and
    // pairing the two up is more bookkeeping than a rebuild costs.
    if (glances.size <= GLANCE_KEEP) return;
    glances.clear();
    asked.clear();
  };

  let filled = place();
  renderStrip(shots, unit, win);

  const quiet = !moving();
  // The cheap way. Skipped only where the reel has already been found to want
  // the reading *and* there is time to do it: with a hand on the playhead the
  // reading is off, and then these are the only pictures there are.
  if (way !== "read" || !quiet) {
    // The middle of each cell rather than its edge. A landing lands at or
    // before its ask, so asking on the edges would put half of them in the
    // cell before the reel begins.
    const times = idx.map((i) => outToSrc((cells[i].a + cells[i].b) / 2));
    const want = times.filter((t) => !asked.has(`a${key(t)}`));
    if (want.length) {
      const token = ++stripToken;
      let got;
      try {
        got = await invoke("glimpses", { path: src.path, times: want, width: 200 });
      } catch (e) {
        jlog(`glimpses: ${e}`);
        return;
      }
      if (token !== stripToken || walked()) return;
      room();
      want.forEach((t, i) => {
        asked.add(`a${key(t)}`);
        keep(got[i]);
      });
      filled = place();
      renderStrip(shots, unit, win);
    }
  }

  // The thorough way, on a reel short enough to read through and only while
  // nothing is moving. The stretch is the reel's own, in source time: a reel
  // that walks over a cut covers two pieces of the recording and everything
  // between them, which is why the length is measured here rather than taken
  // from the menu.
  const from = outToSrc(cells[idx[0]].a);
  const to = outToSrc(cells[idx[idx.length - 1]].b);
  const roomy = to - from > 0 && to - from <= SWEEP_MAX;
  // Nothing to gain where every cell already has a picture, whichever way
  // this span is usually filled.
  if (way === "no read" || !roomy || !quiet || filled >= idx.length) return;
  const k = `s${key(from)}-${key(to)}`;
  if (asked.has(k)) return;
  const token = ++stripToken;
  let got;
  try {
    got = await invoke("glimpse_sweep", {
      path: src.path,
      from,
      to,
      width: 200,
      // How the reel is divided, so that a stretch carrying entry points ten
      // to the cell is not encoded ten times over. Nothing to divide on where
      // a cut falls inside the reel: the cells tile the *edited* timeline, and
      // this stretch is a run of the recording.
      cell: outRangeToSrc(cells[idx[0]].a, cells[idx[idx.length - 1]].b).length > 1 ? 0 : unit,
      // Room well above one per cell: the thinning above is what keeps the
      // count down, and this is only a ceiling.
      most: idx.length * 3,
    });
  } catch (e) {
    jlog(`glimpse_sweep: ${e}`);
    return;
  }
  // A walk that landed while this was in flight has rebased the output clock --
  // the timeline begins at the first access point now -- so these instants no
  // longer fall in the cells they were asked for. The reel is about to be drawn
  // from the access points themselves; leave it to that.
  if (token !== stripToken || walked()) return;
  room();
  asked.add(k);
  for (const g of got) keep(g);
  // Drawn again whatever the count says. A cell can only gain a picture here,
  // and the count is of the cells *this* pass filled: where two pictures fall
  // in one cell only one of them counts, so it can come back lower than the
  // reel is actually showing.
  place();
  renderStrip(shots, unit, win);
  // Whether this span wants the reading from now on -- which is to say whether
  // the seeks can be skipped, the reading finding everything they do and more.
  //
  // **Not "did it fill more cells than the seeks did".** That was tried, and it
  // locks the wrong spans out. The reel drawn as the editor opens sits at the
  // head of the recording, where the cells before the first entry point cannot
  // be filled by anything at all, so on a recording whose seeks already answer
  // nine cells in ten the reading has nothing to add on that one reel -- and
  // two of five broadcast recordings settled "no read" there and spent the rest
  // of the walk with a gap in every reel, which is the whole of what this is
  // here to close. What says the reading is not worth repeating is the reading
  // coming back with nothing at all.
  if (way === undefined) ways.set(span, got.length ? "read" : "no read");
}

/// Draw a reel centred on `at`, or on the playhead when it is not given.
async function refreshStrip(at) {
  if (!src || outDur <= 0) return;
  const view = stripView();
  const o = at === undefined ? playOut() : clamp(at, 0, outDur);
  if (view.span === null && walked()) {
    await refreshFrameStrip(o);
    return;
  }
  stripCache = null;

  const pic = cellPx();
  const w = el("strip").clientWidth;
  if (w <= 0) return;
  // Frames before the walk: cells a frame long, filled as every other reel is
  // then. The engine still has the last recording open (`stagePicture`), and
  // asked for frames it drew that one's pictures under this one's times.
  if (view.span === null) view.span = (w / pic) * frame();
  // Pixels to a second. The window covers what the menu says, so this one
  // number draws the whole reel: a cell's width is the stretch it stands for
  // taken through it.
  const scale = w / view.span;
  // What one picture's width stands for, which is the length the cells are
  // aimed at.
  const d = Math.max(pic / scale, 1e-3);
  // Half the reel: the window, the margin it slides across while playback
  // runs, and a cell over so that there is always something to slide.
  const reach = (view.span * overscan()) / 2 + d;
  // The narrowest a cell may be drawn, as a stretch of the recording.
  //
  // Two limits, whichever is the wider. **A cell has to be visible**: below
  // [`MIN_CELL_PX`] a cell is the line that divides it from its neighbour and
  // nothing else, and the access points it stands for are better said by one
  // cell than by a fence. **And a reel has to be affordable**: every cell is
  // a picture asked for, carried over and drawn, so a window that holds a
  // thousand of them is a redraw nobody waits through. At `3 分` on broadcast
  // material the points are a twentieth of a pixel apart -- the second limit
  // is what answers that -- and at `6 秒` they are 110 px apart, where
  // neither bites and every point gets its own cell.
  //
  // For the reel at its widest (`overscan`), playing or not: two answers were
  // two sets of cells, and starting and stopping swapped them.
  const min = Math.max(MIN_CELL_PX / scale, (2 * (view.span + d)) / MAX_CELLS);
  // Before the walk there are no access points to divide the reel on, so it
  // is cut on an even grid instead. Asked here rather than inside `gopCells`,
  // which cannot tell the difference: `gops` carries the start of every
  // surviving segment whether the walk has been over the recording or not, so
  // an unwalked recording arrives there looking like one with a single
  // boundary at zero -- and a reel cut on that is one cell wide.
  const cells = walked() ? gopCells(o, view.span, d, reach, min) : evenCells(o, d, reach);
  const live = cells.filter((c) => c.live);
  if (!live.length) return;
  // A cell is as wide as the time it covers. The floor is for the pictures
  // rather than for the arithmetic: a cell narrower than this is a sliver
  // nobody can read, and the reel it sits on has to be drawn all the same.
  const wide = (c) => Math.max(Math.round((c.b - c.a) * scale), 2);

  // Before the walk there are no held pictures and no opened recording to
  // decode an exact one out of. What there is is the container's own seek,
  // which is what the stage has been drawing with all along -- so the reel is
  // drawn as it stands, and filled with what that seek can reach. See
  // `fillByGlance`.
  if (!walked()) {
    const shots = cells.map((c) => ({
      url: null,
      time: null,
      at: c.live ? c.at : c.a,
      a: c.a,
      b: c.b,
      px: wide(c),
    }));
    const win = { rest: o, byNearest: false };
    await fillByGlance(shots, cells, d, win, view.span);
    return;
  }
  // **A cell that does not begin on an access point is a decode**, and a
  // reel of them is one pass over the stretch it covers: 0.4 s to 1.8 s on
  // the long-GOP material measured for `gopCells`, against nothing at all for
  // a cell whose picture is already held. A reel costing that much cannot be
  // asked for per pointer notch -- the one it was read for is gone by the
  // time it arrives, and the strip ends up chasing a position the playhead
  // left long ago, which is the treatment [`moving`] describes.
  //
  // So while the hand is on the playhead those cells are not decoded: they
  // show what has been decoded for them already ([`reelShots`]) or a
  // stand-in, and the reel goes on sliding at the rate the menu says, which
  // is the whole point of dividing it this way. Every way of moving the
  // playhead ends by asking for the strip again (`showFrame` ->
  // `scheduleStrip`), and that ask decodes them.
  //
  // Nothing changes for material whose GOPs are short enough to be drawn
  // whole: every cell of that reel begins on an access point, so every cell
  // is answered out of the held pictures whatever the hand is doing.
  const key = (t) => Math.round(t * 1000);
  const when = live.map((c) => outToSrc(c.at));
  const held = when.map((t) => reelShots.get(key(t)) ?? null);
  // What to ask for, and whether the answer has to be the picture at that
  // very instant. A cell on an access point is answered out of the held
  // pictures; one inside a GOP is a decode and has to say `exact`, the
  // nearest held picture being a different picture from a different place. A
  // cut's join is the same case.
  //
  // `lean` is the stand-in a moving hand gets: the picture from the entry
  // point the cell stands after, which is the only one the material has
  // anywhere near that instant and costs nothing to fetch. The caption stays
  // the cell's own time and the mark stays on the cells that really are entry
  // points, so what it says is "this is what was on screen at the last free
  // point", which is what the stage itself shows during a search
  // (`paintFast`). It is replaced by the real picture the moment the hand
  // comes off.
  const ask = [];
  live.forEach((c, i) => {
    if (held[i]) return;
    if (c.cut || !moving()) {
      ask.push({ i, time: when[i], exact: isJoin(c.at) || !c.cut });
      return;
    }
    const j = gopUnder(c.a);
    const t = j < 0 ? null : outToSrc(gops[j]);
    if (t !== null) ask.push({ i, time: t, exact: false, lean: true });
  });
  const plain = ask.filter((a) => !a.exact);
  const exact = ask.filter((a) => a.exact);
  const token = ++stripToken;
  try {
    const [kept, decoded] = await Promise.all([
      plain.length
        ? invoke("thumbs_at", { times: plain.map((a) => a.time), width: 200 })
        : Promise.resolve([]),
      exact.length
        ? invoke("thumbs_at", { times: exact.map((a) => a.time), width: 200, exact: true })
        : Promise.resolve([]),
    ]);
    if (token !== stripToken) return;
    plain.forEach((a, k) => {
      if (kept[k]) held[a.i] = kept[k].url;
    });
    // Whatever was decoded for a cell inside a GOP is worth keeping; the ones
    // that came out of the held pictures are already held, and a stand-in is
    // not this cell's picture at all. Emptied wholesale rather than by age,
    // for the reason `fillByGlance`'s `room` gives.
    exact.forEach((a, k) => {
      // A cell divided out of a GOP that a cut ends can be answered with the
      // picture after it, as a frame cell can; see `pictureKept`.
      if (!decoded[k] || !pictureKept(decoded[k].time)) return;
      held[a.i] = decoded[k].url;
      if (reelShots.size > GLANCE_KEEP) reelShots.clear();
      reelShots.set(key(a.time), decoded[k].url);
    });
  } catch (e) {
    jlog(`thumbs_at: ${e}`);
    return;
  }

  let k = 0;
  const shots = cells.map((c) => {
    const px = wide(c);
    if (!c.live) return { url: null, time: null, at: c.a, a: c.a, b: c.b, px, cut: !!c.cut };
    const i = k++;
    return { url: held[i], time: when[i], at: c.at, a: c.a, b: c.b, px, cut: !!c.cut };
  });
  renderStrip(shots, d, { rest: o, byNearest: false });
}

/// How far ahead of the window a frame-divided reel is drawn while something
/// is playing, in seconds of playback.
///
/// The margin every other reel takes from [`overscan`] is measured in
/// windows, and a window of frames is a third of a second: playback crosses
/// it three times over while a wider one lasts a minute. So this reel's
/// margin is measured in playback instead -- a second of it, which is
/// [`REEL_REFILL`] twice over and leaves the reel redrawn about twice a
/// second.
const FRAME_LEAD = 1.0;

/// Frame mode: one cell per picture, with a wide window cached so that
/// stepping does not pay for a seek and a GOP every time.
///
/// **While the playhead is moving the cells are stand-ins.** A cell here is
/// one frame, and a frame that is not an entry point is a decode: a reel of
/// them is fifty-odd, which measured 250 to 350 ms on broadcast material --
/// against a reel that playback slides all the way across in a third of a
/// second. The strip stood still for a fifth of every half second and then
/// lurched, and a scroll search was the same thing under the hand. So a
/// moving playhead gets here what it already gets on a GOP-divided reel (see
/// [`refreshStrip`]): the picture from the entry point each cell stands
/// after, which is in memory and costs nothing. The caption stays the cell's
/// own frame, and the real pictures are decoded the moment the hand comes
/// off.
/// Whether a frame cell at output time `t` stands for a picture that is in
/// the output.
///
/// A picture is the stretch from its instant to the next, so the last one
/// begins a frame before the end and the end itself is no picture at all.
/// Letting a cell stand there asked `outToSrc` for the end of the last kept
/// range -- which, where a cut runs to the end of the recording, is the first
/// picture the cut took, and the strip showed it after the last frame. Where
/// the recording's own last pictures are missing (`lastOut`), the cells stop
/// at the last one there is, as the counter does.
function frameCellLive(t) {
  const half = frame() / 2;
  return t > -half && t < outDur - half && t <= lastOut() + half;
}

/// Whether a picture the engine answered a cell with is one the output has.
///
/// `frameCellLive` asks about the cell's instant, and that is not enough
/// where the pictures are not evenly spaced. A picture carrying a repeated
/// field is held for a frame and a half, and when it is the last one before a
/// cut the cell after it lands half a frame short of the cut -- inside the
/// output by a tick or outside it by a tick, since the 90 kHz clock cannot
/// hold half of 3003. Inside, the picture nearest that instant is the first
/// one the cut took, and the strip showed it after the last frame. So the
/// picture that came back is judged too, a quarter of a frame into it for the
/// reason `nearScene` gives.
function pictureKept(t) {
  if (tailSrc !== null && t > tailSrc + frame() / 4) return false;
  return srcToOut(t + frame() / 4) !== null;
}

async function refreshFrameStrip(o) {
  const sp = frame();
  // One picture wide here too, so that changing the menu changes how much of
  // the recording is on screen and nothing else about how it looks.
  const px = cellPx();
  const vis = Math.max(3, Math.ceil(el("strip").clientWidth / px));
  // cells either side of the middle one: the window holds `vis` of them, the
  // reel that many again for the margin, and playback a second of its own on
  // the side it is heading for
  const half = Math.ceil((vis * overscan()) / 2);
  const lead = playing ? Math.ceil(FRAME_LEAD / sp) : 0;
  // `early`: how far in front of a join a cell already shows what comes after
  // it. See `renderStrip`.
  const put = (shots, i, early = sp / 4) =>
    renderStrip(
      shots
        .slice(i - half, i + half + lead + 1)
        .map((s) => ({ ...s, a: s.at - sp / 2, b: s.at + sp / 2, px })),
      sp,
      { rest: shots[i].at, byNearest: true, early }
    );
  if (stripCache) {
    // by nearest picture rather than by index arithmetic: the playhead sits
    // on real picture times, which are not a whole number of frames from
    // wherever the cached window happened to start
    let i = -1;
    for (let j = 0; j < stripCache.shots.length; j++) {
      const t = stripCache.shots[j].time;
      if (t === null) continue;
      if (i < 0 || Math.abs(t - playhead) < Math.abs(stripCache.shots[i].time - playhead)) i = j;
    }
    if (i >= half && i + half + lead < stripCache.shots.length) {
      put(stripCache.shots, i);
      return;
    }
  }
  // The stand-ins. Asked for once each: a reel of frames stands on a handful
  // of entry points, so one picture answers fifteen cells of it, and asking
  // per cell would carry the same JPEG across fifteen times.
  //
  // The held pictures are what these come out of, so there have to be some:
  // before the walk there is nothing to stand on and the decode below is all
  // there is. It is also the only reel there is to draw at that point, and a
  // recording still being read is not one anybody is playing yet.
  if (moving() && walked()) {
    const n = half + lead + half + 1;
    const times = Array.from({ length: n }, (_, i) => o + (i - half) * sp);
    const stand = times.map((t) => {
      if (!frameCellLive(t)) return null;
      const j = gopUnder(t);
      return j < 0 ? null : outToSrc(gops[j]);
    });
    const uniq = [...new Set(stand.filter((t) => t !== null))];
    const token = ++stripToken;
    let lent;
    try {
      lent = uniq.length ? await invoke("thumbs_at", { times: uniq, width: 200 }) : [];
    } catch (e) {
      jlog(`thumbs_at: ${e}`);
      return;
    }
    if (token !== stripToken) return;
    const by = new Map(uniq.map((t, i) => [t, lent[i] ? lent[i].url : null]));
    // The cells keep their own times: what the caption says, what the marks
    // below are drawn against and where a click lands are all the frame's,
    // and only the picture is borrowed.
    put(
      times.map((t, i) => ({
        url: stand[i] === null ? null : by.get(stand[i]),
        time: stand[i] === null ? null : outToSrc(t),
        at: t,
      })),
      half,
      2e-9
    );
    // `stripCache` is left alone: it holds real pictures, and the reel it was
    // built for is the one to go back to when the playhead stops.
    return;
  }
  // wide enough that stepping through it finds a reel's worth of pictures
  // either side of the playhead before it has to be built again
  const n = Math.max(41, 4 * half + 1) + 2 * lead;
  const first = o - (n >> 1) * sp;
  const times = Array.from({ length: n }, (_, i) => first + i * sp);
  const live = times.map((t) => (frameCellLive(t) ? outToSrc(t) : null));
  const ask = live.filter((t) => t !== null);
  const token = ++stripToken;
  let got;
  try {
    got = await invoke("thumbs_at", { times: ask, width: 200 });
  } catch (e) {
    jlog(`thumbs_at: ${e}`);
    return;
  }
  if (token !== stripToken) return;
  let k = 0;
  const shots = live.map((t, i) => {
    if (t === null) return { url: null, time: null, at: times[i] };
    const g = got[k++];
    return { url: g && pictureKept(g.time) ? g.url : null, time: t, at: times[i] };
  });
  stripCache = { first, shots };
  put(shots, n >> 1);
}

/// Lay the cells out on the reel. Each is drawn at its own `px` -- as wide as
/// the stretch of time it stands for -- and `win` carries what `placeReel`
/// needs to slide the result. `unit` is what one picture's width stands for,
/// which is what tells a frame-divided reel from a GOP-divided one.
function renderStrip(shots, unit, win) {
  stripShots = shots;
  reel.innerHTML = "";
  const cells = [];
  let x = 0;

  // Every cell shows the picture its GOP begins with, the one the playhead is
  // standing in included. Swapping that one for the picture under the playhead
  // was tried and is worse: crossing a scene change makes a single cell jump
  // to a different shot while its neighbours hold still, which reads as a
  // glitch. The strip is a ruler; the marker says where you are.
  // Where a long GOP has been divided, some cells stand on a place a cut is
  // free and some do not, and which is which is worth saying: it is the
  // difference between a cut that copies and one that re-encodes. Said only
  // on a reel that holds both -- on every other reel every cell is an access
  // point, and a mark on all of them says nothing.
  const mixed =
    shots.some((s) => s.time !== null && s.cut) &&
    shots.some((s) => s.time !== null && !s.cut);

  // Where the marks and the scene changes fall on the output, for the cells
  // below; a change by its picture, as `nearScene` asks it. A quarter of a
  // frame in front of a cell's start is its first picture, stored a tick off.
  const onOut = (list, into) =>
    win.byNearest
      ? []
      : list.map((t) => srcToOut(t + into)).filter((x) => x !== null).map((x) => x - into);
  const markAt = onOut(keyframes, 0);
  const sceneAt = onOut(scenes, frame() / 2);
  const slack = frame() / 4;

  shots.forEach((s, i) => {
    const fig = document.createElement("figure");
    fig.style.width = `${s.px.toFixed(2)}px`;
    cells.push({ fig, at: s.at, a: s.a, b: s.b, x, px: s.px, live: !!s.url });
    x += s.px;
    // A join the cuts closed up falls in this cell: it opens on one, or, on
    // the grids that take no notice of joins, holds one. On a reel of frames
    // it is the first cell that shows what comes after the join: the picture
    // nearest its instant, a tick in front of the join or not, or, on the
    // reel of a moving playhead, whose cells stand between two pictures, the
    // one its instant is after (`early`). By the first rule there, the line
    // stood a cell ahead of the pictures for some of a playback. Asked of the
    // joins, not of how far the clock jumps from the cell before, which by
    // that cell's width drew the line of a short cut or did not. The head of
    // the timeline has no cell before it to be cut from.
    const [ja, jb] = win.byNearest ? [s.at + win.early - unit, s.at + win.early] : [s.a, s.b];
    const seam = seams.some((j) => j > 1e-9 && j > ja - 1e-9 && j < jb - 1e-9);
    if (seam) {
      fig.classList.add("seam");
      fig.append(Object.assign(document.createElement("i"), { className: "cutline" }));
    }
    if (!s.url) {
      fig.classList.add("blank");
      reel.append(fig);
      return;
    }
    const classes = [];
    // IN on the first picture after a join can be stored a tick after the
    // join its cell opens on (59.94, a millisecond clock): the same picture.
    if (!selGone && s.at >= selA - endHalf() / 2 && s.at < selB) classes.push("inside");
    // Worth flagging only in frame mode, or on a reel whose cells are not
    // all access points: every cell of a GOP-divided strip is one, so marking
    // them all says nothing.
    if (mixed ? s.cut : unit < 0.1 && atPoint(s.time)) classes.push("kf");
    // Whether the scene or the mark falls inside *this* cell: on a reel of
    // frames, whether it is this cell's picture; on every other, in the
    // stretch the cell stands for. Asked there too by how near it was to the
    // cell's start, half the cell's length either way, one in the second half
    // of a cell was said by the next cell, or -- the next shorter, or past a
    // join -- by none.
    const len = s.b - s.a;
    const holds = (at) => at.some((x) => x >= s.a - slack && x < s.b - slack);
    if (win.byNearest ? nearScene(s.time, len / 2) : holds(sceneAt)) classes.push("scene");
    if (win.byNearest ? keyframes.some((t) => Math.abs(t - s.time) < len / 2) : holds(markAt)) classes.push("mark");
    fig.classList.add(...classes);
    const img = document.createElement("img");
    img.src = s.url;
    const cap = document.createElement("figcaption");
    // A cell too narrow for its own timecode keeps the bar and loses the
    // text. Half a timecode is worse than none -- the digits that fit are
    // the hours, which every cell on the reel shares -- and the bar is what
    // makes a row of narrow cells read as cells. The reference tool leaves
    // the same ones blank.
    cap.textContent = s.px >= CAPTION_PX ? fmt(s.at) : "";
    fig.append(img, cap);
    fig.addEventListener("click", () => seekOut(s.at));
    // Where this cell sits in the recording, for the middle click below. On
    // the element because that click is answered by the strip as a whole.
    fig.dataset.src = String(s.time);
    reel.append(fig);
  });
  reel.style.width = `${x.toFixed(2)}px`;
  paintStripMarker(!!win.byNearest);
  reelWin = { ...win, cells, px: x, here: null };
  holdReel();
}

// --- scroll search ------------------------------------------------------

let search = null;
let lastSharp = 0;

/// How far behind the stage has to be before a stand-in is worth putting on
/// it. A quarter of a second: less than that and the picture up is close
/// enough that covering it costs more than the wait it saves.
const STANDIN_STALE = 0.25;

/// A held key picture on the stage, as a stand-in until a real one arrives.
///
/// The held pictures are 192px wide and sit on key pictures -- 0.6s apart on
/// the broadcast material this is for -- so a stand-in is both soft and up to
/// nine frames from the time asked for. What it buys is arriving now instead
/// of after a decode, and that is worth having while a drag or a search
/// crosses ground faster than anything can be decoded. Stepping a frame at a
/// time it is worth nothing: the picture already up is one frame from the
/// answer and the real one is milliseconds behind it. Laying a soft key
/// picture over that and taking it back is what made stepping flicker, on the
/// frames where the key picture was far enough away to look like a different
/// shot.
///
/// So the stage has to be behind before a stand-in is fetched at all, and the
/// stand-in has to be nearer the mark than the picture it would cover. Both
/// are measured against what is actually on the stage rather than against
/// `interval`, which is only the floor under the spacing -- the pass keeps
/// every key picture it is offered, so the pictures land where the recording
/// puts them and the floor can sit an order of magnitude below that.
async function paintFast(t) {
  // The caption belongs to the instant rather than to the picture, so it is
  // asked for here as well as in `showFrame` -- this is the path a drag, a
  // wheel and the right-click search move the playhead along, and without it
  // the line on the stage was the one from wherever the drag started.
  showSubs(t);
  // Nor for a step's asks (`stepPicture`): across a hold they go seconds out,
  // and the held picture nearest one is a picture the step never lands on --
  // stepping from the picture before a 12 s still to the one after it showed
  // the next key picture, 2 s further on, for as long as the ask took.
  if (!held || stepAsking) return;
  if (shownTime >= 0 && Math.abs(t - shownTime) < STANDIN_STALE) return;
  const token = ++hoverToken;
  const shot = await invoke("hover_thumb", { time: t });
  if (token !== hoverToken || !shot) return;
  if (shownTime >= 0 && Math.abs(t - shot.time) >= Math.abs(t - shownTime)) return;
  shownTime = shot.time;
  el("preview").src = shot.url;
  el("ovl-kind").textContent = tr("editor.searchKind");
  el("ovl-kind").className = "";
}

/// A properly decoded picture, dropped in behind the held one without moving
/// the playhead. Only worth asking for while the scroll is slow: a decode is
/// a few hundred milliseconds, and at speed the held pictures arrive faster
/// than the eye can use them anyway.
async function paintSharp(t) {
  const token = ++previewToken;
  try {
    // `stagePicture` rather than `preview`: before the walk lands the far side
    // still has the last recording open, and a scroll then put its pictures
    // on this one's stage.
    const shot = await stagePicture(t);
    if (token !== previewToken) return;
    el("preview").src = shot.url;
    shownTime = shot.time;
    stageTold = token;
  } catch {
    /* the next tick will try again */
    if (token === previewToken) stageTold = token;
  }
}

/// How often a scroll moves the playhead, in milliseconds. Fourteen times a
/// second: fast enough to look like movement, slow enough that the held
/// pictures behind it keep up.
const SCROLL_TICK = 70;

/// The fastest this program scrolls: sixty times the recording's own speed,
/// which crosses a half-hour programme in half a minute. The strip's right
/// drag reaches it at the far edge, and a page key whose unit is a percent
/// asks for a share of it.
///
/// A share of *this* rather than a share of the timeline. A share of the
/// timeline sounds like the same kind of answer and is not: a quarter of an
/// hour's recording a second is nine hundred times speed, so every number
/// somebody could type would be too fast to read, and the same number would
/// mean something else on the next recording. A multiple of the recording's
/// own speed is a speed somebody can picture and keep.
const SCROLL_MAX_RATE = 60;

/// Run a scroll until `endScroll` stops it.
///
/// Two things start one. The strip's right drag, whose speed is where the
/// pointer is, and a held page key whose speed is a preference. The loop is
/// the same either way, so the speed is not a number but something asked at
/// every tick: the pointer moves under the drag, and under the key both the
/// preference and the modifiers held with it can change while the key is
/// down.
function startScroll(rateAt, extra) {
  if (!src) return;
  // One at a time. A drag begun over a running 早送り would otherwise leave
  // that one's timer going with nothing holding its handle, and two of them
  // move the playhead twice per tick.
  if (search) clearInterval(search.timer);
  search = { rateAt, ...extra };
  el("searching").hidden = false;
  const tick = () => {
    const rate = search.rateAt();
    if (!rate) return;
    // Held at the last picture, as a step is: run past it, the counter read
    // frames that are not there and jumped back when the key came up.
    playhead = outToSrc(clamp(playOut() + rate * (SCROLL_TICK / 1000), 0, lastStop()));
    updateReadouts();
    draw();
    paintFast(playhead);
    askStrip();
    if (Math.abs(rate) < 2.5 && Date.now() - lastSharp > 320) {
      lastSharp = Date.now();
      paintSharp(playhead);
    }
  };
  search.timer = setInterval(tick, SCROLL_TICK);
  // The first step now rather than a tick from now, or a page key tapped
  // rather than held would move nothing at all.
  tick();
}

function startSearch(ev) {
  if (!src) return;
  // A drag begun over a running 早送り takes the scroll over, so that button
  // is no longer running anything and must stop saying it is. `endScroll`
  // is what puts it down; without a picture, because the drag is about to
  // ask for one of its own.
  if (seekRate) endScroll(false);
  // As every other move by hand does: each picture of a playback left running
  // took the playhead back from the drag.
  if (playing) stopPlay(false);
  const rect = el("strip").getBoundingClientRect();
  const half = rect.width / 2;
  // cubed, so the middle of the strip is a fine crawl and the far edges
  // cross a half-hour recording in half a minute
  const rate = () => {
    const dx = clamp((search.x - (rect.left + half)) / half, -1, 1);
    return Math.sign(dx) * Math.abs(dx) ** 3 * SCROLL_MAX_RATE;
  };
  startScroll(rate, { x: ev.clientX });
}

/// The scroll a held PageUp or PageDown does, where that key's preference is
/// a speed rather than an amount.
///
/// `dir` is which way, and the speed comes out of `pageStep` at every tick
/// rather than once here. That is what lets Ctrl pressed halfway through a
/// hold change how fast the recording is going past, and a number typed in
/// the other window take effect under the held key: the keyboard repeats the
/// key while it is down, and each repeat is a fresh answer from the same
/// preferences.
function startPageScroll(dir, ev) {
  if (search && search.page) {
    search.dir = dir;
    search.press = ev;
    return;
  }
  endScroll();
  startScroll(() => pageStep(search.press).rate * search.dir, {
    page: true,
    dir,
    press: ev,
  });
}

/// Stop whatever is scrolling: the strip's right drag, a held page key, or
/// the 早送り / 巻き戻し buttons. `repaint` is false where a picture of where
/// it stopped is about to be overtaken anyway -- 再生 starting from here.
function endScroll(repaint = true) {
  // The buttons have to stop showing a speed whichever of the several ends
  // it was, this one included: a drag started over a running 早送り takes
  // the scroll over, and the mouse going up ends it here.
  if (seekRate) {
    seekRate = 0;
    paintSeek();
  }
  if (!search) return;
  clearInterval(search.timer);
  search = null;
  el("searching").hidden = true;
  if (repaint) showFrame(playhead);
}

el("strip").addEventListener("mousedown", (ev) => {
  if (ev.button !== 2) return;
  ev.preventDefault();
  startSearch(ev);
});

/// 中クリック -- the next scene change, or the one before.
///
/// Which of the two is decided by the half of the strip the click landed in,
/// the same way the right drag decides which way it searches: right of the
/// middle goes forwards, left of it goes back. The playhead is held at the
/// middle of the reel, so the half a click lands in is the side of *now* it
/// is on, and the direction is the one the hand already meant by going there.
/// The reference tool answers the middle button this way and the habit comes
/// with the hand.
///
/// Searched from the cell that was clicked rather than from the playhead, so
/// that a click far down the reel finds the break near what is under the
/// pointer instead of the one after the picture on the stage. A frame either
/// side of it, because `scene_search` looks strictly past where it starts and
/// a cell standing on a scene change is the cell somebody means.
///
/// Answered by the strip rather than by each cell: the gaps between cells,
/// the blanks on a reel still being filled, and the empty ground past the end
/// of the recording are all part of the strip somebody clicked in.
el("strip").addEventListener("auxclick", (ev) => {
  if (ev.button !== 1 || !src) return;
  ev.preventDefault();
  const box = el("strip").getBoundingClientRect();
  const dir = ev.clientX >= box.left + box.width / 2 ? 1 : -1;
  const cell = ev.target.closest ? ev.target.closest("figure[data-src]") : null;
  const from = cell ? Number(cell.dataset.src) : playhead;
  toScene(dir, from - dir * frame());
});
window.addEventListener("mousemove", (ev) => {
  if (search) search.x = ev.clientX;
});
window.addEventListener("mouseup", (ev) => {
  if (ev.button === 2) endScroll();
});
// A key that comes up stops the scroll it started. Either page key does:
// which of the pair is released first is not worth telling apart, and a
// window that loses the keyboard never hears the release at all.
window.addEventListener("keyup", (ev) => {
  if (ev.key === "PageUp" || ev.key === "PageDown") {
    if (search && search.page) endScroll();
  }
});
window.addEventListener("blur", () => {
  if (search && search.page) endScroll();
});

// A wheel notch or a held arrow key can arrive faster than a decode:
// `preview` seeks and re-encodes a JPEG, tens of milliseconds at best.
// Firing one off per notch queues up decodes far faster than they can
// finish, and the app visibly falls behind -- exactly what the scrubber's
// drag and the right-click search already avoid, by following the pointer
// with a cheap held picture and only asking for a real decode once. This
// gives the wheel and the arrow keys the same treatment: the position and
// the film strip follow every notch, but the expensive decode is at most
// one in flight, always for the latest place asked for. A single notch
// finds nothing in flight and decodes at once, same as before.
let scrubBusy = false;
let scrubPending = null;
let scrubIdle = [];

/// Resolves once nothing is in flight -- that is, once the picture for the
/// last place asked for is on the stage. What a held step button waits on
/// before asking for the next frame, so that the run goes at the speed the
/// decoder can actually draw at instead of running the counter and the strip
/// away from the picture.
const scrubSettled = () =>
  scrubBusy ? new Promise((r) => scrubIdle.push(r)) : Promise.resolve();

/// `scrubSettled`, and the picture up is the one last asked for. The walk
/// landing asks again for the playhead where it stands, and a step on its way
/// just then went unanswered: the picture still up read as a hole, and ← took
/// three pictures.
///
/// Not past the row it was asked on: a step left waiting there kept the
/// arrows on the next row from doing anything until that one's stage answered.
async function stageSettled() {
  const was = src;
  await scrubSettled();
  const until = Date.now() + 5000;
  while (stageTold !== previewToken && !playing && src === was && Date.now() < until) await after(20);
}

/// A frame on or back: what the arrow keys, a notch of the wheel and ◀ ▶ do.
///
/// A step of `frame()` is a picture only where the pictures keep to the
/// rate. On a variable-rate recording that is the average, and the stage
/// answers an instant with the *nearer* picture and the playhead is snapped
/// onto it: a screen recording that holds one picture for seconds took every
/// press back to that picture, so neither key ever got past a hold, and
/// where it moves at its own 30 or 60 a second a step of the average (9 a
/// second on such a recording) went over two pictures out of three. So
/// there, once the walk has made the stage exact, the step looks for the
/// next picture: a hundredth of a second first, which is under half the
/// gap of anything up to 120 a second and so cannot pass a picture, then
/// twice as far each time the same picture comes back. An ask that returns
/// another picture never passes one, since the ask before it, half as far,
/// was nearer the one it started on.
let pictureStepping = false;
const PICTURE_ASK = 0.01;
function stepFrame(dir, from = playOut()) {
  // One at a time where a step looks for its picture: a held key or a run of
  // notches is the next step, asked for once this one has found it.
  if (!src || pictureStepping) return;
  if (!src.variable || !walked()) {
    // A picture of a recording that keeps to a rate (`rateStep`): where ✂
    // ends cuts at the gap the pictures come at and the average is longer
    // (a spliced remux at 24.967 of 25 a second), a frame of the average
    // back from the second picture after a join stopped short of the first
    // and ← showed the picture before the cut instead.
    // Only from a picture that is up: → and ← pressed before the stage had
    // answered for the → came back to the picture up all along, which was
    // read as a hole, and ← went on to the second picture before it.
    const pic = Math.abs(shownTime - playhead) < 1e-6 ? shownTime : null;
    const at = playhead;
    scrubTo(from + dir * (src.variable ? frame() : rateStep()));
    // Held at either end of the timeline: no hole, and a → pressed while one
    // was looked for past the first picture did nothing.
    if (pic !== null && Math.abs(playhead - at) > 1e-6 && walked() && !src.pulldown && !stillsOnGrid()) stepOverHole(dir, pic);
    return;
  }
  pictureStepping = true;
  stepPicture(dir).finally(() => {
    pictureStepping = false;
  });
}

/// A step on a constant rate that came back with the picture it began on
/// (`pic`): there is a hole there, a broadcast's dropout or a picture held.
/// The stage answers an instant with the nearer picture, so in a hole of two
/// frames or more → stayed on the picture before it for good, and ← on the
/// one after. Looked for from there as on a variable rate, unless a hand has
/// moved the playhead since.
async function stepOverHole(dir, pic) {
  const was = src;
  const moves = playheadMoves;
  await stageSettled();
  if (src !== was || playing || pictureStepping || playheadMoves !== moves) return;
  if (Math.abs(shownTime - pic) > 1e-6) return;
  pictureStepping = true;
  try {
    await stepPicture(dir, 2 * rateStep());
  } finally {
    pictureStepping = false;
  }
}

/// A step pressed and waiting for the stage (`stageSettled`), or null: `at` is
/// what `playheadMoves` stood at when it was pressed, `moves` what it stands at
/// while nothing pressed after it has moved the playhead. See `movedTo` and
/// `landed`.
let stepDue = null;
async function stepPicture(dir, least = 0) {
  const was = src;
  // A move by hand like any other, once, and from the press on: its asks
  // below are not counted (`stepAsking`), and a step pressed while a ✂ waited
  // on the stage was undone when the cut landed -- on the one kind of
  // recording that waits.
  const due = { at: ++playheadMoves, moves: playheadMoves };
  stepDue = due;
  try {
    await stageSettled();
  } finally {
    stepDue = null;
  }
  if (src !== was || playing) return;
  // Moved by something pressed since: End pressed after a ← still waiting is
  // where the playhead is wanted, not the picture before it, and so is where
  // a ✂ or a 取消 leaves it. One pressed before the step and landing under it
  // moves the playhead too, and the step is taken from there (`landed`).
  if (playheadMoves !== due.moves) return;
  const from = playOut();
  const pic = shownTime;
  // Under half the closest two pictures can come, where that is finer still
  // (a 240-a-second capture): see `least_gap`.
  const first = least || Math.min(frame(), PICTURE_ASK, src.least_gap > 0 ? src.least_gap / 2 : PICTURE_ASK);
  // Nothing on that side: asked all the same, the stage's answer held up a →
  // pressed after a ← on the first picture, which did nothing.
  if (dir < 0 ? from < first - 1e-9 : from > lastStop() - 1e-9) return;
  // Not past a join in one ask: the picture after it is the next one, however
  // far the hole before it had taken the step. Nor back past one, where the
  // range after it opens in a hole: the picture just before it.
  const join = dir > 0 ? seams.find((o) => o > from + 1e-6) ?? Infinity : Infinity;
  const before = dir < 0 ? seams.reduce((m, o) => (o < from - 1e-6 && o > m ? o : m), -Infinity) : -Infinity;
  const short = before - (src.variable ? first : 0.75 * rateStep());
  const me = {};
  stepOwner = me;
  for (let s = first, i = 0; i < 16; s *= 2, i++) {
    const want = Math.max(Math.min(clamp(from + dir * s, 0, lastStop()), join), short);
    stepAsking = true;
    try {
      scrubTo(want);
    } finally {
      stepAsking = false;
    }
    await stageSettled();
    // Another recording, playback, or a hand that moved the playhead
    // meanwhile (its picture is the one up now, or it is the same one: End on
    // the picture the step began on): this step is over.
    if (src !== was || playing || stepOwner !== me || Math.abs(shownTime - pic) > 1e-6) return;
    if (want <= 0 || want >= lastStop() || want === join || want === short) return;
  }
}

/// The last picture the recording really has, in its own seconds, once it is
/// known; null until then.
///
/// The timeline runs to the container's length, and on a transport stream
/// that is the sound's: a frame or two past the last picture. A step from the
/// last picture went on to a frame that is not there -- the strip slid across
/// to an empty cell, the decode came back with the picture it had started
/// from, and the playhead jumped back to it. Learnt from the stage the first
/// time it is asked past the end, and asked for outright once the walk is
/// done; see `learnTail`.
let tailSrc = null;

/// A recording of stills on a constant rate: no two pictures closer than half
/// a second (the cutter's `comes_as_stills`) and a declared rate the frames
/// of the timeline keep to. There a frame with no picture of its own is the
/// still before it, held -- and the cutter, since 0.9.2, opens and ends a
/// range there on that still and its sound. The playhead was put back onto
/// the still's first frame, and the last picture was taken for the end of
/// what can be stood on: a recording of one picture and 30 s of sound had
/// its whole timeline held at 0 -- J, the arrows, the timeline and IN/OUT all
/// came back to the head, and only the whole file could be cut. A frame's
/// slack below a whole frame: a .ts whose declared rate is twice its
/// pictures' answered a step half way into a picture with that picture, and
/// the arrows stuck on it.
const stillsOnGrid = () => !!src && !src.variable && src.least_gap > 0.5 && walked();

/// How far a step may go on the edited timeline: its end, or the last
/// picture if that comes first.
function lastOut() {
  if (tailSrc === null) return outDur;
  const o = srcToOut(tailSrc);
  return o === null ? outDur : Math.min(outDur, o);
}

/// The last place the playhead may stand, on the edited timeline: a frame
/// short of the end until the last picture is known, and that picture after.
/// See `showFrame`, which says why the two differ.
const lastStop = () =>
  Math.max(0, tailSrc === null || srcToOut(tailSrc) === null ? outDur - frame() : lastOut());

/// Ask for the picture at the very end of the recording, to learn where the
/// last one is before anybody steps into the gap after it.
///
/// This answer is the exact one and replaces whatever the stage learnt first:
/// that one is inferred from a step that came back short, and a picture held
/// longer than a frame near the end answers a step the same way.
async function learnTail(path) {
  if (!src || src.path !== path || stillsOnGrid()) return;
  try {
    const shot = await invoke("preview", { time: src.duration, width: 320 });
    if (src && src.path === path && tailSrc !== shot.time) {
      tailSrc = shot.time;
      // Where the cells stop has moved; see `showFrame`.
      stripCache = null;
      scheduleStrip();
    }
  } catch (e) {
    jlog(`learnTail: ${e}`);
  }
}

function scrubTo(o) {
  // A hand on anything that moves the playhead puts a running 早送り down:
  // two things moving it at once is neither of them.
  if (seekRate) endScroll();
  if (!stepAsking) {
    stepOwner = null;
    playheadMoves++;
  }
  // The same end `showFrame` stops at. `lastOut` is the length of the
  // timeline wherever a cut has taken the recording's last picture away, and
  // a step there slid the strip a frame on before the picture pulled it back.
  o = clamp(o, 0, lastStop());
  playhead = outToSrc(o);
  updateReadouts();
  draw();
  paintFast(playhead);
  // Slide what has already been drawn under the playhead now, rather than
  // waiting on the redraw: it is a transform, and it keeps the marked cell
  // on the cell the playhead is really in.
  placeReel(o);
  scheduleStrip();
  if (scrubBusy) {
    scrubPending = o;
    return;
  }
  scrubBusy = true;
  runScrub(o);
}

async function runScrub(o) {
  await showFrame(outToSrc(o), true);
  if (scrubPending !== null) {
    const next = scrubPending;
    scrubPending = null;
    runScrub(next);
  } else {
    scrubBusy = false;
    const waiting = scrubIdle;
    scrubIdle = [];
    for (const r of waiting) r();
  }
}

/// Whether a wheel over this element belongs to something that scrolls.
///
/// The marks down the left and the plan's segment list are boxes with more in
/// them than fits, and a notch over one of those is meant for it. Everywhere
/// else the wheel moves the playhead -- which used to be true of the film
/// strip alone, and is now true of the window, the way the reference tool
/// has it. Somebody reaching for the wheel over the picture is reaching for
/// the same thing they reach for over the strip.
function scrolls(node) {
  for (let n = node; n && n !== document.body; n = n.parentElement) {
    if (n.scrollHeight - n.clientHeight > 1) {
      const how = getComputedStyle(n).overflowY;
      if (how === "auto" || how === "scroll") return true;
    }
  }
  return false;
}

window.addEventListener(
  "wheel",
  (ev) => {
    // The wheel over the volume is the volume. A pointer standing on a
    // control is asking about that control, and everywhere else in this
    // window the wheel moves the playhead -- which, with the pointer down
    // here, is nowhere the eye is.
    if (ev.target.closest?.(".vol")) {
      ev.preventDefault();
      if (!el("volume").disabled) {
        takeVolume(Number(el("volume").value) - Math.sign(ev.deltaY) * 5);
      }
      return;
    }
    if (!src) return;
    // A panel over the timeline is the program not listening to the timeline;
    // the same reason the keys stop at one. See the keydown handler.
    if (!el("tracks-modal").hidden) return;
    if (scrolls(ev.target)) return;
    ev.preventDefault();
    wheelStep(Math.sign(notch(ev)), ev.shiftKey);
  },
  { passive: false }
);

/// One notch of the wheel: a frame, or with Shift a whole GOP.
///
/// A notch is a frame so that the GOP boundaries creep across the window
/// rather than jumping; Shift hops whole GOPs for covering ground. Also what
/// a notch over 拡大表示 does, which hands its wheel over here: somebody
/// following an edge at eight times its size steps through the frames with
/// the hand already on that window.
function wheelStep(dir, shift) {
  if (!src || !dir) return;
  // Stopped first, as the arrow keys stop it: `scrubTo` moves the playhead
  // before the picture is asked for, so the picture found nothing to stop
  // and the playback carried on from where it had been.
  const from = playOut();
  if (playing) stopPlay(false);
  if (shift) scrubTo(srcToOutSeam(stepPoint(dir)));
  else stepFrame(dir, from);
}

// --- playback -----------------------------------------------------------
//
// Video only, and at whatever resolution the decoder can keep up with. It is
// there to check a cut, not to watch the programme: the useful question is
// "does the join look right", and for that the pictures are enough.

let playing = false;

// Where playback has got to, as the last picture's place and the moment it
// arrived. The engine paces itself against a wall clock at 1x on the edited
// timeline, so the position between two pictures is arithmetic rather than a
// guess -- and it has to be: pictures come fifteen a second, and a strip that
// moved only when one arrived would step in fifteenths however smoothly it
// were drawn.
let playAnchor = null;
let reelRaf = 0;

const playPos = () =>
  playing && playAnchor
    ? clamp(playAnchor.out + (performance.now() - playAnchor.wall) / 1000, 0, outDur)
    : playOut();

/// Take the arriving picture as the truth about where playback is, but ease
/// onto it rather than snap: a decode running a few tens of milliseconds late
/// would otherwise show as the strip twitching backwards. A real break in the
/// clock -- a stall, a seek -- is far bigger than that jitter and is taken whole.
function anchorPlay(o) {
  const wall = performance.now();
  if (!playAnchor) {
    playAnchor = { out: o, wall };
    return;
  }
  const pred = playAnchor.out + (wall - playAnchor.wall) / 1000;
  playAnchor =
    Math.abs(o - pred) > 0.3 ? { out: o, wall } : { out: pred + (o - pred) * 0.15, wall };
}

/// How long before the reel runs out of slide a fresh one is asked for, in
/// seconds of playback. The round trip is a held picture per cell while
/// something is playing -- tens of milliseconds -- so half a second is slack
/// rather than a measurement.
const REEL_REFILL = 0.5;

/// Where the reel stops sliding: the output time at which its right edge
/// reaches the window's, which is where [`placeReel`] runs into its clamp and
/// the strip stands still while the playhead goes on.
///
/// Read off the drawn cells rather than worked out from the menu, because the
/// two are not the same thing. A cell is one picture wide whatever stretch of
/// time it stands for, so a reel of short GOPs is used up in half the time a
/// reel of long ones is -- and the reel this asks about carries both. The
/// rule this replaced counted the *time* the playhead had moved since the
/// reel was drawn, against a window measured from one cell in the middle: on
/// a recording whose entry points are four seconds apart with scene changes
/// between them, that window came out three times what the reel could
/// actually slide, so the strip stood still for a fifth of a second before
/// every redraw and then jumped.
function reelEnd() {
  const w = el("strip").clientWidth;
  // A reel no wider than the window never slides at all, and a fresh one
  // would be no wider: nothing to ask for.
  if (w <= 0 || reelWin.px <= w) return Infinity;
  const edge = reelWin.px - w / 2;
  const cells = reelWin.cells;
  let i = cells.length - 1;
  while (i > 0 && cells[i].x > edge) i--;
  const c = cells[i];
  return c.a + ((edge - c.x) / c.px) * (c.b - c.a);
}

/// Slide the reel once per repaint, and build a fresh one before the playhead
/// reaches the edge of what was drawn -- that margin is what the round trip
/// for the new pictures runs inside.
function reelTick() {
  reelRaf = 0;
  if (!playing) return;
  const o = playPos();
  placeReel(o);
  if (!stripBusy && reelWin && reelEnd() - o < REEL_REFILL) askStrip(o);
  reelRaf = requestAnimationFrame(reelTick);
}

/// Which run of playback this is, counting from the window's own side.
///
/// A stop and the next start can land inside one turn of this loop -- ループ
/// turned over while something is playing is exactly that -- and the engine
/// cannot tell the two apart by a flag alone: see `Playing` on the other
/// side. Each 再生 is named here, the name goes with the request, and the end
/// of a run comes back carrying it.
let playRun = 0;

/// The picture on the stage while playback runs, as a URL that has to be
/// handed back. A blob URL holds its bytes until it is revoked, and thirty a
/// second is a leak with a shape.
let playUrl = null;
/// The instant of the last picture actually shown, so a picture that arrives
/// after a newer one can be dropped instead of stepping the stage backwards.
let playAt = -Infinity;

/// Give back the blob the stage is holding, if it is holding one.
function dropPlayUrl() {
  if (!playUrl) return;
  URL.revokeObjectURL(playUrl);
  playUrl = null;
}

/// One picture off the playback channel: eight bytes of instant, then the
/// JPEG. See the `play` command for why the two travel as one message.
///
/// `run` is the playback it came from. A run that has been left behind -- a
/// ループ stopped it and asked for another over the selection -- has pictures
/// already on their way, and they arrive after the new run has begun. Since
/// they are further along they would set `playAt` past everything the new
/// run is about to send, and every picture of it would then be dropped as
/// too old: the round looked like playback simply stopping where it was.
function showPlayFrame(run, buf) {
  if (run !== playRun || !playing || !buf || buf.byteLength <= 8) return;
  const t = new DataView(buf).getFloat64(0, true);
  // The large payloads are fetched by this window rather than handed to it,
  // and two fetches can finish in the other order. A picture older than the
  // one on the stage is one nobody wants back.
  if (t < playAt) return;
  playAt = t;
  const was = playUrl;
  playUrl = URL.createObjectURL(new Blob([new Uint8Array(buf, 8)], { type: "image/jpeg" }));
  playhead = t;
  el("preview").src = playUrl;
  shownTime = t;
  if (was) URL.revokeObjectURL(was);
  updateReadouts();
  draw();
  showSubs(t);
  // The strip is not redrawn here -- it is already sliding, and this is
  // what it slides against.
  anchorPlay(srcToOutSeam(t));
}

/// The play button's mark and its tooltip, which change places with 停止's
/// while something plays. Marks and not words: see `#playback`.
function paintPlay() {
  el("play").textContent = playing ? "■" : "▶";
  el("play").title = tr(playing ? "t.stop.title" : "t.play.title");
}

function setPlaying(on) {
  playing = on;
  paintPlay();
  el("play").classList.toggle("on", on);
  // The meter follows the sound card while a run lasts, and goes back to
  // reading the frame under the playhead when it ends -- which is where the
  // window stopped, and what somebody who stopped there is looking at.
  meterRun(on);
  if (!on) {
    meterSilent();
    scheduleMeterAt();
    // And the magnifier, which holds still through a run: what it shows is
    // decoded at the recording's own size, one picture at a time, and a
    // window doing that thirty times a second would be the playback it is
    // watching. It catches up here.
    scheduleZoom();
  }
  if (!on) {
    playAnchor = null;
    if (reelRaf) cancelAnimationFrame(reelRaf);
    reelRaf = 0;
    // The stage is about to be given a picture of its own; the blob behind
    // the last played one is nobody's after that.
    dropPlayUrl();
  }
}

/// Whether 再生 repeats. A mode, not an action: what it changes is what the
/// next 再生 plays and what happens when that playback runs out.
let looping = false;
/// Where a looping playback goes back to, in output time, or null when
/// nothing is looping.
let loopAt = null;

/// A round is at least this long, in seconds.
///
/// A round shorter than the seek that starts it is not a loop, it is a
/// stutter -- and a selection two pictures long is what ✂ leaves standing on
/// the join it has just made. Short ones are stretched rather than refused:
/// a 再生 that quietly did nothing would be the worse answer of the two, and
/// half a second either side of what was marked is still the join that was
/// marked.
const MIN_LOOP = 0.5;

/// The stretch ループ plays, in output time, or null when there is nothing
/// to play at all.
///
/// The selection, which with nothing marked is the whole timeline -- the
/// same thing ✂ would take, listened to instead of removed. Entered at the
/// playhead when it already stands inside it, so that standing on a join and
/// pressing 再生 plays that join over and over rather than starting again
/// from the top of the recording.
function loopRange() {
  const a = selA;
  const at = playOut();
  let from = at > a + 1e-9 && at < selEnd() - frame() ? at : a;
  let b = Math.min(outDur, selEnd());
  // Grown *around* what is marked rather than forwards out of it. What is
  // marked this short is a seam, and half of what there is to listen to at a
  // seam is the run-up: a round that began on the join itself would play
  // only the side of it that was kept. Backwards as far as there is room,
  // and whatever is left over goes on the far end.
  if (b - from < MIN_LOOP) {
    const want = MIN_LOOP - (b - from);
    const back = Math.min(want / 2, from);
    from -= back;
    b = Math.min(outDur, b + (want - back));
  }
  return b - from > 0.1 ? { from, b } : null;
}

function startPlay() {
  if (!src || playing || outDur <= 0) return;
  // Not while the walk is reading. Playback plays whatever the far side has
  // open, and until `open_source` lands that is the recording this window
  // was last on -- its pictures and its sound under this one's name.
  // Said on the status line, so a press here is not simply lost.
  // Nor while another row is on its way in: until its outline lands `src`
  // is still the row being left, walked and all. `swapping` and not
  // `opening`, which lasts past the walk through the mark files and the
  // cache -- a press just after the walk had landed was turned away.
  if (!walked() || swapping) {
    el("status").textContent = tr("editor.playAfterRead");
    return;
  }
  // 再生 out of a 早送り: the search stops where it got to, and this starts
  // from there. No picture of that instant is asked for -- the first one
  // playback sends is along in a third of a second and is the same picture.
  if (seekRate) endScroll(false);
  // With ループ on it is the selection that plays, and the engine is given
  // that stretch alone: playback ends when the ranges run out, and this is
  // what makes it run out at OUT instead of at the end of the recording.
  const round = looping ? loopRange() : null;
  if (looping && !round) return;
  loopAt = round ? round.from : null;
  const ranges = round
    ? outRangeToSrc(round.from, round.b).map((r) => [r.a, r.b])
    : outputRanges();
  const from = round ? outToSrc(round.from) : playhead;
  // A still on its way, and the step waiting behind it, are for a place this
  // has left: the one took the playhead back when it came, the other is a
  // hand on the playhead to `showFrame` and stopped the run. The stop asks
  // for a picture of its own.
  // Settled as far as `stageSettled` goes: nothing asked for is on its way.
  // Left owing, a notch of the wheel over a playing phone clip, which stops
  // the run without a picture, did nothing for the 5 s waited there.
  stageTold = ++previewToken;
  scrubPending = null;
  setPlaying(true);
  // Redraw before the first picture arrives: the reel standing there was
  // drawn without a margin, and there is nowhere for it to slide.
  clearTimeout(stripTimer);
  stripTimer = null;
  askStrip();
  reelRaf = requestAnimationFrame(reelTick);
  // The recording's own rate, so that playback moves the way the recording
  // does. Asking for less was the safe thing while nothing dropped a picture
  // that had already come due -- a machine that could not keep up ran the
  // whole preview slow, and slow against sound that plays at the card's own
  // speed is out of step. Now the pacing lets a late picture go by (see
  // `play` in the Rust side), so asking for every one of them costs nothing
  // on a machine that cannot show them all: what it cannot do it skips, and
  // what it can it shows at the right moment.
  const fps = src.fps > 0 ? src.fps : 30;
  // Capped at 1280 whatever the stage asks for. Each picture costs a scale,
  // a JPEG and a trip through the channel, so this is the one place where
  // dropping below the stage's full request buys back frame rate -- and
  // where there is a proxy, 1280 is also its own width, past which the extra
  // pixels are invented.
  const width = Math.min(stageWidth(), 1280);
  // A channel of its own for the pictures. An event would carry each one as
  // JSON, which means base64, which at this width is 4 MB/s of text a second
  // for the window to parse; a channel carries the bytes. See `play` on the
  // Rust side.
  const run = ++playRun;
  const frames = new T.core.Channel();
  frames.onmessage = (buf) => showPlayFrame(run, buf);
  playAt = -Infinity;
  // The edit goes over with the stretches to play: ループ asks for one window
  // of the timeline, and the engine has to plan the whole edit to know where
  // that window's joins really fall. See `to_play` on the Rust side.
  //
  // not awaited: it resolves when playback ends, and `play-ended` says so
  invoke("play", { ranges, keeps: outputRanges(), from, width, fps, run, dropStreams, frames }).catch((e) => {
    // A run already left behind -- ループ coming round stops one and starts
    // the next -- failing late is not the playback now running failing.
    if (run !== playRun) return;
    el("status").textContent = tr("editor.playFailed", { e });
    setPlaying(false);
    // The still put down above, which nothing has replaced.
    showFrame(playhead, true);
  });
}

/// Stop, and put a picture of where it stopped on the stage.
///
/// `repaint` is false for the stops that are about to be followed by another
/// 再生 -- see [`movePlayhead`], which is the other half of that.
function stopPlay(repaint = true) {
  if (!playing) return;
  invoke("stop_play");
  setPlaying(false);
  if (repaint) showFrame(playhead);
}

/// Put the playhead at `o` -- an output time -- without asking for a picture
/// of it.
///
/// For the moves that are about to be followed by playback, which is to say
/// a loop coming round again. A still asked for at one of those
/// lands *after* the new playback has started, and `showFrame` reads a
/// picture arriving from anywhere else as the playhead having been moved by
/// hand -- so the still that was only there to fill a third of a second
/// stops the playback it was filling for. Playback's own pictures fill the
/// stage instead, and the counter and the scrubber are moved here so that
/// they do not sit on the old place while the first one is decoded.
function movePlayhead(o) {
  playhead = outToSrc(clamp(o, 0, outDur));
  updateReadouts();
  draw();
}

el("play").addEventListener("click", () => (playing ? stopPlay() : startPlay()));

// --- 早送りと巻き戻し -----------------------------------------------------
//
// The search this window already runs -- the strip's right drag and a page
// key whose unit is a percent are the same loop -- at a speed the button
// says rather than one the pointer is deciding. See `startScroll`.
//
// Not playback at a multiple of the rate. Backwards there is no such thing:
// a decoder plays one way, and going the other means decoding each GOP from
// its start to show its pictures in reverse, which at any useful speed is
// more decoding than the machine has. Forwards it would mean asking for
// pictures at four times the rate and showing one in four. What the eye
// wants out of 早送り is the recording going past, and that is what a search
// already is. Silent, for the same reason: there is nothing to hear at four
// times speed, and the sound card plays at its own rate whatever the picture
// is doing.

/// The ladder the two buttons climb, in multiples of the recording's own
/// speed. Four rungs, the top one a third of what the drag reaches at the
/// edge of the strip -- past that the pictures go by faster than they can be
/// read, and covering ground is what the drag and the page keys are for.
const SEEK_SPEEDS = [2, 4, 8, 16];

/// The speed one of these two buttons is running at, signed, or 0 for none.
let seekRate = 0;

/// Put the speed on the button that is running, and take it off the other.
function paintSeek() {
  for (const [id, dir, glyph] of [
    ["rewind", -1, "◀◀"],
    ["fast-fwd", 1, "▶▶"],
  ]) {
    const on = seekRate !== 0 && Math.sign(seekRate) === dir;
    el(id).classList.toggle("on", on);
    el(id).textContent = glyph;
    // Over the button's corner rather than beside the mark, so the button
    // does not grow as it is stepped up; see `.export .flat > .seek`.
    if (on) el(id).dataset.speed = `${Math.abs(seekRate)}×`;
    else delete el(id).dataset.speed;
  }
}

/// Start one, or step the one already running.
///
/// The same button again doubles the speed; the other one starts over the
/// other way. Past the top rung it stops, so the button that started it is
/// also the way out of it: this row has no 停止 of its own, and a button
/// that cycles for ever is one that cannot be put down.
function fastPlay(dir) {
  if (playing) stopPlay(false);
  const rung = Math.sign(seekRate) === dir ? SEEK_SPEEDS.indexOf(Math.abs(seekRate)) + 1 : 0;
  if (rung >= SEEK_SPEEDS.length) {
    endScroll();
    return;
  }
  seekRate = dir * SEEK_SPEEDS[rung];
  paintSeek();
  // Read at every tick rather than handed over once, so that stepping the
  // speed does not have to stop the scroll and start another.
  startScroll(() => seekRate, { seek: true });
}

el("rewind").addEventListener("click", () => fastPlay(-1));
el("fast-fwd").addEventListener("click", () => fastPlay(1));

el("loop").addEventListener("click", () => {
  looping = !looping;
  el("loop").classList.toggle("on", looping);
  el("loop").setAttribute("aria-pressed", looping ? "true" : "false");
  // Turned over while something is playing, it takes effect on what is
  // playing. Waiting for the end would mean waiting for the end of the
  // recording, which is the thing the answer has just changed.
  if (playing) {
    // Without a picture of where it stopped: the 再生 on the next line is
    // about to fill the stage, and a still asked for here arrives after it
    // has -- which `showFrame` reads as a hand on the playhead and stops the
    // playback it was filling for. Same reason as a loop coming round.
    stopPlay(false);
    startPlay();
  }
});

// --- volume -------------------------------------------------------------
//
// How loud the preview is, which is nothing to do with what gets written:
// the output carries the recording's own sound whatever this says. It is a
// checking level -- a join is listened to at whatever is comfortable in the
// room the cutting is being done in, and a broadcast's own level is
// frequently not that.
//
// Kept with the rest of 環境設定, like the counter beside it and for the same
// reason: this window is built afresh for every clip, and somebody who works
// at a third of the way up should not have to say so at each one.

/// What the slider's position comes to as a multiplier on the samples.
///
/// The square of it rather than the position itself. Loudness is not linear
/// in amplitude -- half the amplitude is nothing like half as loud -- so a
/// slider handed straight through spends its top half doing almost nothing
/// and then drops away all at once near the bottom. Squaring puts the useful
/// part of the range under the middle of the travel, which is where the hand
/// is.
const gain = (at) => (at / 100) ** 2;

/// Whether the sound is silenced. The ♪ button is the state; a flag of its
/// own would be one more thing to keep in step, the same reason the counter
/// is read back off the picture.
const muted = () => el("mute").classList.contains("muted");

/// Settle the level, tell the engine, and leave the two controls showing it.
/// `remember` is false for the window doing as it was already told, and true
/// for the person telling it.
function showVolume(at, silent, remember = true) {
  at = clamp(Math.round(Number(at)), 0, 100);
  el("volume").value = String(at);
  // How far along the bar is filled. The stylesheet draws it; this is the
  // one number it needs, and a slider cannot say it for itself.
  el("volume").style.setProperty("--at", `${at}%`);
  // The number, which the bar has no room to carry beside it.
  el("volume").title = `${tr("t.volume")} (${at}%)`;
  el("mute").classList.toggle("muted", silent);
  el("mute").setAttribute("aria-pressed", silent ? "true" : "false");
  // Not awaited and nothing to report: the level is a convenience, and an
  // engine that did not take it plays at the one it already had.
  if (invoke) invoke("set_volume", { level: silent ? 0 : gain(at) }).catch(() => {});
  if (!remember) return;
  prefs.set("volume", at);
  prefs.set("muted", silent);
}

/// Move the level, as a hand does. It comes off ミュート on the way past --
/// somebody turning it up is asking to hear something -- except at the
/// bottom of the travel, where the two answers say the same thing and there
/// is nothing to come off for.
const takeVolume = (at) => showVolume(at, muted() && Math.round(Number(at)) <= 0);

el("volume").addEventListener("input", () => takeVolume(el("volume").value));

el("mute").addEventListener("click", () => showVolume(el("volume").value, !muted()));

showVolume(prefs.get("volume"), !!prefs.get("muted"), false);

// --- scene search -------------------------------------------------------

async function toScene(dir, from = playhead) {
  if (!warmed) return;
  // The recording the scenes were asked of: another row opened at the same
  // playhead -- both at the head -- was sent to this one's scene change.
  const gen = openGen;
  try {
    // A scene inside a cut no longer exists; step past it to the next one.
    const moves = playheadMoves;
    for (let i = 0; i < 6; i++) {
      const asked = playhead;
      const t = await invoke("scene_search", { from, dir });
      if (t === null || t === undefined || gen !== openGen) return;
      // Moved somewhere else while the search ran: that is where the
      // playhead is wanted now, not where the search was asked from. Not
      // moved by a running 早送り, which every move by hand puts down
      // (`showFrame`): under it this did nothing at all.
      if (seekRate ? playheadMoves !== moves : playhead !== asked) return;
      if (srcToOut(t) !== null) {
        showFrame(t);
        return;
      }
      from = t;
    }
  } catch (e) {
    // Another row sent while the search ran: its open takes the scene index
    // down, and "not built yet" is no news about that row.
    if (gen === openGen) el("status").textContent = tr("editor.sceneFailed", { e });
  }
}

/// What the pass over the recording made, under the film strip. Cut short the
/// same way and for the same reason -- see `.strip-foot #warm`.
function showWarm(text) {
  const e = el("warm");
  e.textContent = text;
  e.title = text;
}

/// Build the seek index -- and the proxy, where one was asked for -- once, in
/// the background.
///
/// Until this finishes the recording answers for its own pictures with
/// nothing held, which is slow but works, so nothing here blocks editing.
/// When an index from an earlier session is found there is nothing to do at
/// all and this returns at once.
async function prepare() {
  prepared = false;
  warmed = false;
  held = false;
  // Until this says otherwise the recording is answering for its own
  // pictures -- including when the file just opened is the second one and
  // the first one had a proxy.
  proxied = false;
  scenes = [];
  cardThumbs.clear();
  cardGuesses.clear();
  // And the cards themselves, which are otherwise kept wherever the marks
  // are the same times -- another recording's pictures on them.
  cardsShown = [];
  el("prev-scene").disabled = true;
  el("next-scene").disabled = true;
  showWarm(tr("warm.start"));
  // The recording this pass is for. One that finishes after another row has
  // been sent is the last recording's, and turning the scene search and the
  // held pictures on from it answered the new one out of the old one's.
  const gen = openGen;
  try {
    const r = await invoke("prepare");
    if (gen !== openGen) return;
    const tk = r.track;
    scenes = tk.scenes;
    interval = tk.interval;
    warmed = true;
    held = true;
    proxied = !!r.proxy;
    el("prev-scene").disabled = false;
    el("next-scene").disabled = false;
    const made = [];
    if (r.proxy) {
      made.push(
        tr("warm.proxy", {
          w: r.proxy.width,
          h: r.proxy.height,
          mb: (r.proxy.bytes / 1e6).toFixed(0),
          how: tr(r.proxy.cached ? "warm.proxyReused" : "warm.proxyBuilt"),
          s: r.proxy.seconds.toFixed(0),
        })
      );
    }
    // A recording with no proxy is the ordinary case, so it is not worth
    // saying. A proxy that was asked for and failed is.
    if (r.note) made.push(tr("warm.noProxy", { note: r.note }));
    if (r.index) {
      // The seconds are the thumbnail pass's, which is the whole of what the
      // index cost only when there is no proxy -- with one, the same number
      // is already reported above and saying it twice reads as twice the wait.
      const how = r.index.cached
        ? tr("warm.indexReused")
        : r.proxy
          ? ""
          : tr("warm.indexBuilt", { s: tk.seconds.toFixed(0) });
      made.push(tr("warm.index", { mb: (r.index.bytes / 1e6).toFixed(0), how }));
    } else {
      made.push(tr("warm.noIndex"));
    }
    // No gap to state between fewer than two: a clip of one GOP read
    // "1 thumbnail every 0.00s".
    made.push(tk.thumbs < 2
      ? tr("warm.thumbsFew", { n: tk.thumbs })
      : tr("warm.thumbs", { n: tk.thumbs, gap: tk.interval.toFixed(2) }));
    made.push(tr("warm.scenes", { n: tk.scenes.length }));
    showWarm(made.join(" / "));
    draw();
    stripCache = null;
    askStrip();
    renderKeyframes();
    // The picture on screen came from the recording, decoded before any of
    // this existed. Ask again so that what is shown is what the timeline will
    // keep showing from here on. Not under a playback, which may have been
    // started while this pass was still running: a still put up in the
    // middle of it stepped the stage and the playhead back, and in the last
    // frames of a recording the playhead having moved on read as a step
    // that came back short and set `tailSrc` early. The stop asks for the
    // picture anyway.
    if (!playing) showFrame(playhead, true);
  } catch (e) {
    // Opening another file supersedes this one; that is not a failure worth
    // showing, because the second file's own pass is already running.
    if (String(e).includes("cancelled") || gen !== openGen) return;
    showWarm(tr("warm.failed", { e }));
  } finally {
    if (gen === openGen) prepared = true;
  }
}

// --- hover preview on the scrubber --------------------------------------

let hoverTimer = null;

function hideHover() {
  clearTimeout(hoverTimer);
  hoverToken++;
  el("hover").hidden = true;
}

track.addEventListener("mousemove", (ev) => {
  track.classList.toggle("idle", !onScrubber(ev));
  if (!src || dragging || outDur <= 0) return;
  if (!onScrubber(ev)) {
    hideHover();
    return;
  }
  const w = track.clientWidth;
  const o = xToTime(ev.offsetX, w);
  const box = el("hover");
  box.hidden = false;
  const bw = box.offsetWidth || 198;
  box.style.left = `${clamp(ev.offsetX + 6 - bw / 2, 0, Math.max(0, w - bw))}px`;
  el("hover-time").textContent = fmt(o);
  el("hover-kind").textContent = held ? "" : tr("editor.hoverWarming");
  if (!held) return;
  clearTimeout(hoverTimer);
  const token = ++hoverToken;
  hoverTimer = setTimeout(async () => {
    const shot = await invoke("hover_thumb", { time: outToSrc(o) });
    if (token !== hoverToken || !shot) return;
    el("hover-img").src = shot.url;
    el("hover-kind").textContent = nearScene(shot.time, 1.2) ? tr("editor.hoverScene") : "";
  }, 20);
});
track.addEventListener("mouseleave", hideHover);

// --- plan ---------------------------------------------------------------

let planTimer = null;
function schedulePlan() {
  clearTimeout(planTimer);
  planTimer = setTimeout(refreshPlan, 120);
}

/// Never round a percentage up to something it has not reached: "100%" when
/// two frames are being re-encoded is the one number a smart renderer must
/// not print. The frame count is what decides, not the arithmetic -- seconds
/// carry float dust, and none re-encoded really is a hundred percent.
function pctText(pct, redone) {
  if (redone === 0 || pct >= 100) return "100%";
  return pct > 99.9 ? "99.9%" : `${pct.toFixed(1)}%`;
}

/// Which recompute is the current one, and the wait before the panel admits
/// that it is out of date.
///
/// An answer that arrives after a newer question was asked is thrown away:
/// two cuts in quick succession would otherwise leave the first one's numbers
/// standing under the second one's timeline. The fade waits a moment before
/// it starts, so a plan that comes straight back -- which is most of them --
/// does not blink.
let planRun = 0;
let planFade = null;
/// What the last plan came to, for the ? beside it. Null while there is none.
let lastPlan = null;

/// What the percentage means, put up over the panel by the ? beside it.
///
/// The number is the one this window is judged by, and two things about it
/// are not what they look like: it is the video alone, and it is never
/// rounded up to 100%. Both were in the README and nowhere a person cutting
/// would see them. Written out afresh on every opening, with a last line
/// about the plan on screen, so the explanation is about this cut rather
/// than about cuts in general.
function showPlanHelp(on) {
  const box = el("plan-help");
  const button = el("plan-help-btn");
  if (!box || !button) return;
  box.hidden = !on;
  button.setAttribute("aria-expanded", String(!!on));
  if (!on) return;
  if (!prefs.get("planHelpSeen")) {
    prefs.set("planHelpSeen", true);
    button.classList.remove("fresh");
  }
  box.textContent = "";
  const head = document.createElement("h3");
  head.textContent = tr("plan.help.head");
  box.append(head);
  for (const line of tr("plan.help.body").split("\n\n")) {
    const para = document.createElement("p");
    para.textContent = line;
    box.append(para);
  }
  if (lastPlan) {
    const now = document.createElement("p");
    now.className = "now";
    now.textContent =
      lastPlan.redone === 0
        ? tr("plan.help.nowLossless", { total: fmt(lastPlan.total) })
        : tr(lastPlan.counted ? "plan.help.now" : "plan.help.nowTime", {
            total: fmt(lastPlan.total),
            copied: lastPlan.copied.toFixed(2),
            pct: lastPlan.pct,
            places: lastPlan.places,
            n: lastPlan.redone,
            t: lastPlan.reencoded.toFixed(2),
          });
    box.append(now);
  }
}

{
  const button = el("plan-help-btn");
  if (button) {
    button.classList.toggle("fresh", !prefs.get("planHelpSeen"));
    button.addEventListener("click", (ev) => {
      ev.stopPropagation();
      showPlanHelp(el("plan-help").hidden);
    });
    // Read, and selected to be copied: a press inside it is not a press
    // anywhere else.
    el("plan-help").addEventListener("click", (ev) => ev.stopPropagation());
  }
}

function planSettled() {
  clearTimeout(planFade);
  planFade = null;
  el("plan-panel").classList.remove("stale");
}

/// A recording is on its way in and `src` is not it yet: from the top of
/// `openPath` to the outline landing (or failing). The first open of a window
/// has no `opening` -- that is the list switching rows -- and anything that
/// asked for a plan meanwhile (the marks read from beside the recording) was
/// answered 「ファイルを開いてください」 over a window reading a file.
let inbound = false;
/// Why the walk of the recording that is up failed, while it is the one up.
/// A plan asked for after that -- an undo, clear-all, the language changing --
/// finds the recording unwalked, and without this put 「読み込み中」 back over
/// the failure for good.
let walkFailed = null;

/// The band while a recording is being read: no plan yet, and saying so.
function paintPlanReading() {
  el("plan-text").textContent = tr("plan.reading");
  el("segments").innerHTML = "";
  paintPlanBar(null);
  el("smart-badge").textContent = "—";
}

/// The bar over the plan: where along the output the re-encoded stretches
/// fall, on the scale the scrubber above it is drawn to. `segments` are the
/// plan's, in source time; null is no plan, which is grey.
///
/// Each stretch is placed where its first picture lands in the output and is
/// as long as it is: a re-encode never runs across a seam, it is the head or
/// the tail of one range. Its tooltip is the line the unfolded list has for
/// it.
function paintPlanBar(segments) {
  const bar = el("plan-bar");
  bar.textContent = "";
  bar.classList.toggle("unknown", !segments);
  if (!segments || outDur <= 0) return;
  const counted = !src || !src.variable;
  for (const s of segments) {
    if (s.kind === "copy") continue;
    const at = srcToOutSeam(s.start);
    const len = Math.max(0, s.end - s.start);
    const span = document.createElement("span");
    span.className = "redo";
    span.style.left = `${(100 * at) / outDur}%`;
    span.style.width = `${(100 * len) / outDur}%`;
    span.title =
      `${tr("plan.segEncode").trim()} ${fmt(s.start)} → ${fmt(s.end)}` +
      (counted ? `  (${tr("out.ovlNote", { n: s.frames })})` : "");
    bar.append(span);
  }
}

async function refreshPlan() {
  // Whichever question this call asks, it is now the only one whose answer
  // this panel will take.
  const run = ++planRun;
  lastPlan = null;
  // What a plan says is which stretches copy and which are re-encoded, and
  // that is a question about where the access points are. Until the walk has
  // found them there is no answer to give, and asking for one would only get
  // "no file open" back.
  //
  // `opening` is that same wait one step earlier: the window is up and a
  // recording is on its way into it, but `open_outline` has not answered yet,
  // so `src` is either still null or -- on a reopen -- still the last
  // recording's. Either way the band read 「ファイルを開いてください」 over a
  // window that was reading a file. Only the genuinely empty editor asks for
  // one.
  if (walkFailed && src && !walked() && !opening && !inbound) {
    planSettled();
    el("plan-text").textContent = tr("plan.failed", { e: walkFailed });
    return;
  }
  if (opening || inbound || (src && !walked())) {
    planSettled();
    paintPlanReading();
    return;
  }
  const ranges = outputRanges();
  if (!src || !ranges.length) {
    planSettled();
    el("plan-text").textContent = tr(src ? "plan.allCut" : "plan.openFile");
    el("segments").innerHTML = "";
    paintPlanBar(null);
    el("smart-badge").textContent = "—";
    return;
  }
  planFade = setTimeout(() => {
    if (run === planRun) el("plan-panel").classList.add("stale");
  }, 200);
  try {
    const p = await invoke("make_plan", { ranges });
    // A cut made while this was out asked its own question, and that one's
    // answer is the one this panel is waiting for.
    if (run !== planRun) return;
    const pct = p.total > 0 ? (100 * p.copied) / p.total : 0;
    paintPlanBar(p.segments);
    const redone = p.segments
      .filter((g) => g.kind !== "copy")
      .reduce((n, g) => n + g.frames, 0);
    lastPlan = {
      total: p.total,
      copied: p.copied,
      pct: pctText(pct, redone),
      redone,
      reencoded: p.reencoded,
      places: p.segments.filter((g) => g.kind !== "copy").length,
      counted: !src || !src.variable,
    };
    el("plan-text").textContent = tr("plan.text", {
      total: fmt(p.total),
      ranges: ranges.length,
      cuts: cuts.length,
      copied: p.copied.toFixed(2),
      pct: pctText(pct, redone),
      reencoded: p.reencoded.toFixed(2),
    });
    // The picture count a segment carries is the planner's arithmetic on the
    // container's rate, and on a variable-rate recording that is a guess --
    // it cannot be anything else, since only a read of the pictures could
    // say. So there it is left out rather than printed wrongly, and what is
    // re-encoded is said in seconds; the times are exact either way.
    const counted = !src || !src.variable;
    el("segments").innerHTML = p.segments
      .map(
        (s) =>
          `<li class="${s.kind}">${tr(s.kind === "copy" ? "plan.segCopy" : "plan.segEncode")} ` +
          `${fmt(s.start)} → ${fmt(s.end)}` +
          (counted ? `  (${tr("out.ovlNote", { n: s.frames })})` : "") +
          `</li>`
      )
      .join("");
    // "Completely lossless" has to mean not one re-encoded picture, not a
    // percentage that rounds to a hundred: a cut off an access point always
    // re-encodes a frame or two, and 2 frames out of 40000 rounds to 100.0%.
    el("smart-badge").textContent =
      redone === 0
        ? tr("plan.lossless")
        : counted
          ? tr("plan.reencoded", { n: redone })
          : tr("plan.reencodedTime", { t: p.reencoded.toFixed(2) });
    // Whether the box holds all of it. Three lines is what an ordinary cut
    // costs and what the box was sized for, but two cuts costs five -- a
    // copy, then a re-encode and a copy at each seam -- and two cuts is what
    // taking the breaks out of a recording comes to. The desktop's own
    // scrollbar is an overlay that is invisible until it is used, so without
    // this the first three of five lines look like the whole plan.
    const box = el("segments");
    box.parentElement.classList.toggle("more", box.scrollHeight > box.clientHeight + 1);
  } catch (e) {
    if (run !== planRun) return;
    el("plan-text").textContent = tr("plan.failed", { e });
    // The last plan's stretches are not this edit's -- nor its list, nor its
    // badge, which went on saying 完全ロスレス under the failure.
    paintPlanBar(null);
    el("segments").innerHTML = "";
    el("smart-badge").textContent = "—";
  } finally {
    if (run === planRun) planSettled();
  }
}

// --- edit ---------------------------------------------------------------

// IN..OUT is half-open, so the picture at OUT survives. That is right in the
// middle of a recording and wrong at its ends: there is no position past the
// last picture to put OUT at, so "cut to the end" would always leave that one
// picture behind -- a stray frame at the end of the output. The two ends
// therefore snap to the bounds of the timeline.
const atFirstPicture = (o) => outToSrc(o) <= headTime() + endHalf();
// Where the last picture is known and stands further back than that, OUT on
// it is at the end all the same: past it there is only sound. See `tailSrc`.
// On a recording whose pictures come closer than half its average, the same
// rule before the last picture is known (`lastOut` is the end then): the
// picture and a half of the average there reached back over the picture
// before the last, and O on it pressed in the moment between the walk
// landing and `learnTail`'s answer was taken for the end -- ✂ took the last
// picture too. Not snapped then, OUT is asked about again by ✂, by which
// time the last picture is known (`cutSelection`).
const atLastPicture = (o) =>
  endHalf() < frame() / 2
    ? o >= lastOut() - endHalf()
    : o >= Math.min(outDur - frame() * 1.5, lastOut() - frame() / 2);

/// How near an end a mark is on the first or last picture: half a frame, or
/// on a variable recording half the closest its pictures come, where that is
/// known (`pictureFloor`). Half the average is not one picture there: a
/// screen recording averaging 1.2 a second whose first nine come 33 ms apart
/// had IN on any of them taken for the head, and ✂ took the pictures before
/// IN as well, which the editor showed as kept; OUT on the picture before
/// the last, 33 ms before it on a recording averaging 10.9, went to the end.
///
/// And every other "is this mark on that picture" test: two marks put down
/// on two pictures 33 ms apart, on a recording averaging 92 ms, were one
/// mark (`addKeyframes`, `toggleKeyframe` and the rest of the family read
/// it as the same picture). Half a frame wherever the pictures are even.
function endHalf() {
  if (!src || !src.variable || src.pulldown || !walked()) return frame() / 2;
  const floor = pictureFloor();
  return floor > 0 ? Math.min(frame(), floor) / 2 : frame() / 2;
}

/// How far IN and OUT put down on one picture can stand apart: one on the
/// place counted for it and the other on its own stamp, a tick or half a
/// repeated field from that, where a key came before the stage's answer to
/// one of them. Taken for ends that had crossed, I and O on one picture
/// selected everything up to it, and Del took that.
///
/// `put` is where the key was pressed, `o` the place counted for it, `other`
/// the end already there. Both have to be near: past a repeated field the
/// count for the next picture stands half a frame off this one too, and O, →
/// and I at once selected OUT's picture instead of all from the next. And an
/// instant half-way between two pictures, where J puts the playhead there, is
/// the later one's on the stage: not this end's, where that is the earlier
/// (`moving`: pressed before the stage had answered).
function sameEnd(put, o, other, moving) {
  const near = !src.variable ? frame() * 0.6 : pictureFloor() > 0 ? pictureFloor() / 2 : 0.002;
  return Math.abs(o - other) < near && other - put < near && put - other < near * (moving ? 0.75 : 1);
}

/// Whether an end put down at `x` is where it stands already, `y`: to within
/// the cutter's slack for a key (`mark`), as the place counted for a picture
/// and its own stamp are a tick apart -- on a variable rate, the time typed
/// for it and its stamp. O pressed twice on one picture was otherwise a step
/// 取消 took back to the same timeline.
function sameSpot(x, y, mark) {
  if (x === y || !mark) return x === y;
  const slack = src.variable ? Math.min(0.002, pictureFloor() / 4 || 0.002) : Math.max(2 * coarseTick(), frame() * 1e-3);
  return Math.abs(x - y) <= slack;
}

// Marking one end leaves the other where it was: IN..OUT is a range you build
// up by putting down one end and then the other, and moving one of them is no
// reason to lose the other. Only when the two cross does the end just set
// win, and the other runs out to the edge of the timeline -- "from here
// onwards" and "up to here" being the honest reading until it is narrowed.
/// `mark` is whether this is a step in the history. It is for a key, a button
/// and the end of a drag; it is not for the hundred pointer events in the
/// middle of that drag, which are one thing somebody did. See `remember`.
///
/// Putting IN and OUT down *is* an edit, whatever the selection itself is.
/// The pair decides what ✂ takes out, and finding the head of a break by
/// putting IN on it, stepping about and putting it somewhere better is the
/// work this window is for -- with 取消 saying nothing about any of it, the
/// only way back to the mark you had was to remember the frame number.
function setIn(o, mark = true, hand = null) {
  const moving = mark && onRawPlayhead(o);
  const put = o;
  o = onCounted(o);
  let a = atFirstPicture(o) ? 0 : clamp(o, 0, outDur);
  // The one the stage has answered for is the picture's own place.
  const same = mark && !selGone && a > selB && sameEnd(put, a, selB, moving);
  if (same && moving) a = selB;
  const raw = moving && a > 0;
  // Both ends on one frame is a selection of that frame, not a crossing:
  // counted as one, I then O on the same frame selected from the start, and
  // the next Del took everything up to it.
  // With nothing selected -- the last ✂ took it -- the other end is the
  // edge of the timeline, not the join the old one collapsed onto.
  const b = same ? a : selGone || selB < a ? outDur : selB;
  if (sameSpot(a, selA, mark) && sameSpot(b, selB, mark) && !selGone) return;
  if (mark) remember(undefined, hand);
  selGone = false;
  selA = a;
  selB = b;
  updateReadouts();
  draw();
  scheduleStrip();
  if (same && !moving) lookForHole();
  if (raw) ontoPicture("a", a, playhead);
  else if (mark && Math.abs(shownTime - playhead) < 1e-6 && Math.abs(a - playOut()) < 1e-9) endFound("a", shownTime);
}

/// An end put at `o`, on the picture the counter names there, where the
/// pictures keep to a rate.
///
/// A tab dragged along the timeline goes where the pointer is, a scroll
/// (▶▶, a page key, the strip's right drag) leaves the playhead where the
/// clock is, and I or O straight after a press on the timeline comes before
/// the stage has put it on a picture: all of them between two pictures. The
/// readouts say the nearer one, and the cutter starts and stops at the first
/// picture at or after the instant: IN read 100 and Del left 100 standing,
/// OUT read 200 and Del took 201 as well. Counted from the nearest entry
/// point, which is a picture; before the walk, where a typed number goes
/// (`parseJump`). On the picture the stage shows, it is there already.
function onCounted(o) {
  if (!src || src.variable || outDur <= 0) return o;
  if (Math.abs(shownTime - playhead) < 1e-6 && Math.abs(o - playOut()) < 1e-9) return o;
  o = clamp(o, 0, outDur);
  const points = src.points;
  if (!walked() || !points.length) return ontoJoin(Math.round(o / frame()) * frame());
  const t = outToSrc(o);
  // The frame the counter names, which is the nearer one: `onFrame` is for
  // times that stand on a field, and took an end 0.4 of a frame short of 120
  // for 119. Half a frame is its case all the same, and goes down as there.
  if (src.pulldown) {
    const head = headTime();
    return srcToOutSeam(head + Math.floor((t - head) / frame() + 0.49) * frame());
  }
  let lo = 0;
  let hi = points.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (points[mid] <= t) lo = mid + 1;
    else hi = mid;
  }
  const before = points[Math.max(0, lo - 1)];
  const after = points[Math.min(points.length - 1, lo)];
  const p = t - before <= after - t ? before : after;
  const step = rateStep();
  return srcToOutSeam(p + Math.round((t - p) / step) * step);
}

/// Whether an end put at `o` is on the playhead while the stage is still
/// deciding which picture the playhead is on: a J jump, a press on the
/// timeline or a step, with I or O straight after it.
///
/// On a variable-rate recording the playhead is first put where it was
/// asked for and then onto the picture that comes back (`showFrame`). An IN
/// put down in between stood on the instant, a hair after its picture
/// began, with `[` drawn on that picture (`onPicture`), and ✂ began just
/// past it and kept it: J 00:00:02.961 then I on a phone recording whose
/// picture begins at 2.960633 kept 180 pictures where 179 were left. Such
/// an end goes onto its picture once the stage says which (`ontoPicture`).
/// A constant-rate end is on its picture by counting (`onCounted`), and is
/// asked about behind that all the same: where a field is repeated between
/// the picture and the entry point counted from, the count is half a frame
/// off the pictures. Nothing waits for that answer.
function onRawPlayhead(o) {
  if (!askable()) return false;
  return Math.abs(shownTime - playhead) >= 1e-6 && Math.abs(o - playOut()) < 1e-9;
}

/// Whether the stage's answer says which picture an end is on. Not on a
/// woven timeline, whose frames are counted (`onFrame`), nor on stills on a
/// grid, where a frame of a still is a place of its own (`stillsOnGrid`).
const askable = () => !!src && !src.pulldown && walked() && !stillsOnGrid();

/// The ends a row came back with, or was given while it was still being
/// read, onto their pictures where the count says they are off them: up to
/// 0.9.19 a dragged tab was left, and saved, between two pictures. On a
/// variable-rate recording ✂ sees to it (`endsLanded`). A woven timeline has
/// nothing to ask: its frames are counted, and the end goes onto its frame.
/// And after 取消 / やり直し, whose steps can be from before the read was in.
function endsArrived() {
  if (!src || src.variable || selGone || !walked() || stillsOnGrid()) return;
  const slack = Math.max(2 * coarseTick(), frame() * 1e-3);
  const off = (o) => o > 1e-9 && o < outDur - 1e-9 && Math.abs(onCounted(o) - o) > slack;
  if (src.pulldown) {
    if (!off(selA) && !off(selB)) return;
    if (off(selA)) selA = onCounted(selA);
    if (off(selB)) selB = Math.max(selA, onCounted(selB));
    updateReadouts();
    draw();
    return;
  }
  for (const [which, o] of [["a", selA], ["b", selB]]) {
    if (!off(o)) continue;
    ontoPicture(which, o, outToSrc(o));
  }
  // An OUT put down during the walk, saved, or brought back has not been
  // asked about.
  lookForHole();
}

/// The edges ✂ cut at an end the row came back with that stands between two
/// pictures, during the walk or before the stage has answered `endsArrived`
/// for it, each `{ at, t, beyond, end }` in the recording's seconds: the edge,
/// the end it was cut at, `beyond` where the edge is the end of the picture
/// there and not its start, and `end` where it ends a cut and not begins one.
/// Until the walk lands nothing says for certain which picture that is -- the
/// outline's grid is half a frame off the pictures after a repeated field, and
/// anything off them in recordings joined end to end -- so the cut lands as it
/// stands, and its edges go onto their pictures once it can be asked
/// (`edgesLanded`).
///
/// And the edges of every cut after it until then: a frame counted on a
/// timeline that such an edge has made 0.4 of a frame longer stands that far
/// off its picture in the recording, and the second cut took one picture too
/// many as the first would have. `after` is the edges before it on the
/// timeline it was made on, and `by` how far each turned out to move what
/// follows it.
let rawEdges = [];
/// The edges `edgesLanded` is asking about, on which recording, and the last
/// run of it, which the next one goes behind.
let edgesOut = { src: null, edges: [], run: null };
function noteRawEdges(...ends) {
  if (!src || src.variable || src.pulldown || stillsOnGrid()) return;
  const slack = Math.max(2 * coarseTick(), frame() * 1e-3);
  const asking = edgesOut.src === src ? edgesOut.edges : [];
  const known = asking.concat(rawEdges);
  const off = (k, o) => {
    // The end it came back with, until `endsArrived` has asked about it: the
    // stage's first picture after the walk is waited for before that.
    if ((!walked() || opening !== null) && !!selArrived && !selArrived.selGone && selArrived[k] === o &&
        Math.abs(onCounted(o) - o) > slack) return true;
    if (walked()) {
      const due = endDue[k === "selA" ? "a" : "b"];
      return ((!!due && due.src === src && due.o === o) || asking.length > 0) && Math.abs(onCounted(o) - o) > slack;
    }
    if (!known.length) return false;
    const n = (outToSrc(o) - headTime()) / frame();
    return Math.abs(n - Math.round(n)) * frame() > slack;
  };
  for (const [k, o, beyond, end] of ends) {
    if (o <= 1e-9 || o >= outDur - 1e-9 || !off(k, o)) continue;
    const t = outToSrc(o);
    const after = known.filter(
      (e) => e.at <= t + 1e-9 && cuts.some((c) => Math.abs((e.end ? c.b : c.a) - e.at) < 1e-6),
    );
    rawEdges.push({ at: t + (beyond ? onePicture(o) : 0), t, beyond, end, after, by: 0 });
  }
}

/// The edges noted by `noteRawEdges`, onto their pictures, in the cuts and
/// in the history. An edge the walk has moved (recordings joined end to end)
/// or a later cut has taken is no longer one of theirs, and is left.
function edgesLanded() {
  const was = src;
  if (edgesOut.src !== was) edgesOut = { src: was, edges: [], run: null };
  const mine = edgesOut;
  const p = Promise.resolve(mine.run).then(async () => {
    if (src !== was) return;
    mine.edges = rawEdges;
    rawEdges = [];
    try {
      await edgesOnto(mine.edges);
    } finally {
      mine.edges = [];
    }
  });
  mine.run = p.catch(() => {});
  return p;
}

async function edgesOnto(edges) {
  if (!edges.length || !src || !walked() || stillsOnGrid()) return;
  const was = src;
  const ends = { a: selA, b: selB };
  const to = [];
  for (const edge of edges) {
    const { at, beyond, end } = edge;
    // A later cut was counted on the timeline the edges before it made, and
    // goes where the frame it names is on the one they make now.
    const t = edge.t + edge.after.reduce((n, e) => n + e.by, 0);
    const found = (x) => {
      to.push([at, x]);
      edge.by = end ? x - at : at - x;
    };
    // A woven timeline's frames are counted, as in `onCounted`.
    if (src.pulldown) {
      const f = headTime() + Math.floor((t - headTime()) / frame() + 0.49) * frame();
      found(beyond ? f + frame() : f);
      continue;
    }
    let pic;
    let next = null;
    try {
      pic = (await invoke("preview", { time: t, width: 64 })).time;
      if (src === was && src.variable && beyond) next = await pictureAfter(pic);
    } catch (err) {
      jlog(`edgesLanded: ${err}`);
      continue;
    }
    if (src !== was || (engineOn !== null && engineOn !== was.path)) return;
    if (!src.variable && Math.abs(pic - t) > frame()) continue;
    found(!beyond ? pic : src.variable ? (next ?? src.duration) : pic + rateStep());
  }
  const onto = (t) => {
    const hit = t === null ? undefined : to.find(([at]) => Math.abs(at - t) < 1e-6);
    return hit ? hit[1] : t;
  };
  const ontoCuts = (list) => normalise(list.map((c) => ({ a: onto(c.a), b: onto(c.b) })));
  // A mark put down by hand past such an edge was counted on the timeline the
  // edge made, as a later cut was, and goes with it: only one that stands off
  // the frames as it is and on one once moved, which no other mark does.
  const offFrame = (t) => {
    const n = (t - headTime()) / frame();
    return Math.abs(n - Math.round(n)) * frame() > Math.max(2 * coarseTick(), frame() * 1e-3);
  };
  const markOnto = (list) => (t) => {
    const to = onto(t);
    if (t === null || to !== t || src.pulldown || src.variable || !offFrame(t)) return to;
    const by = edges
      .filter((e) => e.at <= t + 1e-9 && list.some((c) => Math.abs((e.end ? c.b : c.a) - e.at) < 1e-6))
      .reduce((n, e) => n + e.by, 0);
    return by !== 0 && !offFrame(t + by) ? t + by : t;
  };
  for (const step of past.concat(undone)) {
    const mark = markOnto(step.cuts);
    step.cuts = ontoCuts(step.cuts);
    step.keyframes = step.keyframes.map(mark);
    step.activeKey = mark(step.activeKey);
  }
  const next = ontoCuts(cuts);
  if (JSON.stringify(next) === JSON.stringify(normalise(cuts))) return;
  // The timeline closes up or opens by the part of a frame the edges move.
  // The playhead stays on its picture, and so does an end put down since
  // this began to ask; one from before it was counted on the outline, and is
  // that frame of the timeline as it is now.
  const stay = playhead;
  const kept = (o, before) => (o === before ? null : o >= outDur - 1e-9 ? Infinity : outToSrc(o));
  const a = selGone ? null : kept(selA, ends.a);
  const b = selGone ? null : selB >= outDur - 1e-9 ? Infinity : kept(selB, ends.b);
  const mark = markOnto(cuts);
  cuts = next;
  keyframes = keyframes.map(mark);
  activeKey = mark(activeKey);
  afterCutsChanged();
  playhead = outToSrc(clamp(srcToOutSeam(stay), 0, lastStop()));
  if (a !== null) selA = Math.min(srcToOutSeam(a), outDur);
  if (b !== null) selB = b === Infinity ? outDur : srcToOutSeam(b);
  selB = Math.max(selA, selB);
  updateReadouts();
  draw();
  if (!playing) showFrame(playhead, true);
}

/// Put the end `which` ("a" or "b"), set at `o` on the playhead standing at
/// `at` (the recording's seconds), onto the picture the stage shows there.
/// Asked for on its own rather than taken from the stage's answer: that one
/// is dropped when the playhead moves on before it comes back. Not where
/// the end, the recording or the selection has moved meanwhile, nor under a
/// ✂ that is asking about the selection as it stands (`exactEnd`).
///
/// Answers with where that end is then (`o` where it was left), and is kept
/// until it has (`endDue`): a ✂ waits for it, see `endsLanded`.
function ontoPicture(which, o, at) {
  const due = { src, o, p: null };
  due.p = ontoPictureNow(which, o, at).finally(() => {
    if (endDue[which] === due) endDue[which] = null;
  });
  endDue[which] = due;
  return due.p;
}
const endDue = { a: null, b: null };
/// The last picture each end was found to stand on, in the seconds of the
/// recording `src`.
let endOn = { src: null, a: null, b: null };
function endFound(which, t) {
  if (endOn.src !== src) endOn = { src, a: null, b: null };
  endOn[which] = t;
}

async function ontoPictureNow(which, o, at) {
  const was = src;
  // I and O on one instant: OUT cannot go back onto the picture before IN
  // has gone there.
  const first = which === "b" ? endDue.a : null;
  if (first && first.src === was) await first.p;
  let pic;
  try {
    pic = (await invoke("preview", { time: at, width: 64 })).time;
  } catch (e) {
    jlog(`ontoPicture: ${e}`);
    return o;
  }
  if (src !== was || selGone || endAsking === src) return o;
  // Not off another recording's pictures: the next row's walk can be back
  // while this one is still on screen (`engineOn`, as in `selEndExact`).
  if (engineOn !== null && engineOn !== was.path) return o;
  // A constant rate with a hole there: no picture of its own to go to.
  if (!was.variable && Math.abs(pic - at) > frame()) {
    if (which === "b") lookForHole();
    return o;
  }
  const p = srcToOut(pic);
  if (p === null) return o;
  // O and then I on one instant: IN, asked about second, is still in the way.
  const second = which === "b" && p < selA ? endDue.a : null;
  if (second && second.src === was) {
    await second.p;
    if (src !== was || selGone || endAsking === src) return o;
  }
  if (p === o) {
    // On its picture already.
  } else if (which === "a" && selA === o && p <= selB) selA = p;
  else if (which === "b" && selB === o && p >= selA) {
    // And I and then O: IN could not go past OUT. (A varying rate's ✂ has IN
    // as it answered, and begins on this picture from there: `endsLanded`.)
    if (!was.variable && selA === o && !endDue.a) {
      selA = p;
      endFound("a", pic);
    }
    selB = p;
  }
  else return o;
  endFound(which, pic);
  updateReadouts();
  draw();
  if (which === "b") {
    const end = exactOut();
    if (end !== null) pictureAfter(end).catch(() => {});
    lookForHole();
  }
  return p;
}

/// Before ✂ or 範囲外を削除 reads IN and OUT: both on the pictures they name,
/// where only the stage knows the pictures. False where the recording, the
/// cuts or the selection moved in the wait, by any other hand.
///
/// Del pressed before the stage had answered for an IN just put down
/// (`ontoPicture`) began the cut that hair past IN's picture, and the picture
/// IN names was kept. And one nothing has asked about -- brought back by
/// 取消, やり直し or a project, from before its answer came -- is asked about
/// here. Nothing to wait for on an end put down on the picture on the stage,
/// and never on a recording that keeps to a rate (`onCounted`).
async function endsLanded(inner) {
  if (!src || !src.variable || src.pulldown || !walked()) return true;
  const was = src;
  const had = cuts;
  const landed = (which, o, plain) => {
    const due = endDue[which];
    if (due && due.src === was && due.o === o) return due.p;
    const t = outToSrc(o);
    const known = [endOn.src === was ? endOn[which] : null, shownTime];
    if (plain || known.some((k) => k !== null && Math.abs(k - t) < 1e-6)) return o;
    // An entry point is a picture, and a join is where one is taken from.
    if (was.points.some((p) => Math.abs(p - t) < 1e-6) || keeps.some((k) => Math.abs(k.at - o) < 1e-9)) return o;
    return ontoPicture(which, o, t);
  };
  // OUT's picture is asked about by `exactEnd` as it is; the cut of the
  // inside only (`inner`) has no such ask, and takes OUT as the start of the
  // picture that stays.
  const a = landed("a", selA, atFirstPicture(selA));
  const b = landed("b", selB, !inner || atLastPicture(selB));
  const [na, nb] = [await a, await b];
  return src === was && cuts === had && !selGone && selA === na && selB === nb;
}

/// The instant just past the selection: IN..OUT is inclusive of OUT, so
/// removing it means removing everything up to the start of the next picture.
const selEnd = () => (selB >= outDur - 1e-9 ? outDur : Math.min(selB + onePicture(selB), outDur));

/// `selEnd` for what ✂ and 範囲外を削除 write: on a variable-rate recording,
/// the start of the picture after OUT's, found by asking the stage.
///
/// `onePicture` does not know that picture and ends OUT a fraction of the
/// shortest gap past it. Where OUT's picture is held -- up for two of the
/// declared rate's frames or more -- the range after a ✂ then opens inside
/// that hold, and the cutter puts what is on screen there back: a phone
/// recording's held picture, IN i49 OUT i55, came out with 176 pictures where
/// 175 were left. No picture after OUT's is the end of the timeline; a cut
/// after it in the recording, the join. undefined where the recording
/// changed meanwhile.
async function selEndExact() {
  const plain = selEnd();
  const at = exactOut();
  if (at === null) return plain;
  const was = src;
  // Not of another recording's pictures: see `engineOn`.
  const others = () => engineOn !== null && engineOn !== was.path;
  if (others()) return plain;
  const k = keeps.find((r) => at >= r.a - 1e-9 && at <= r.b + 1e-9);
  if (!k) return plain;
  let next;
  try {
    next = await pictureAfter(at);
  } catch (e) {
    jlog(`selEndExact: ${e}`);
    return src === was ? plain : undefined;
  }
  if (src !== was) return undefined;
  if (others()) return plain;
  const end = k.at + (next === null || next >= k.b ? k.b : next) - k.a;
  return Math.min(Math.max(end, selB), outDur);
}

/// OUT in the recording's seconds where `selEndExact` has to ask for the
/// picture after it; null where `selEnd` already knows it.
function exactOut() {
  if (!src || !src.variable || src.pulldown || !walked() || selB >= outDur - 1e-9) return null;
  const at = outToSrc(selB);
  return pointNext(selB, at, pictureFloor()) === null ? at : null;
}

/// When the picture after the one at `at` (the recording's seconds) begins,
/// or null where none does. The search is `stepPicture`'s, off the stage
/// rather than the playhead: no ask past the closest two pictures can come
/// passes one. Each ask decodes from an entry point, so it is begun when OUT
/// is put down (`setOut`) and the ✂ that follows waits on the same one.
let afterAsked = null;
function pictureAfter(at) {
  if (afterAsked && afterAsked.src === src && afterAsked.at === at) return afterAsked.p;
  const was = src;
  const p = (async () => {
    const pic = Math.abs(shownTime - at) < 1e-6 ? shownTime : (await invoke("preview", { time: at, width: 64 })).time;
    let s = Math.min(frame(), was.least_gap > 0 ? was.least_gap : PICTURE_ASK);
    if (was.closest > 0) s = Math.min(s, was.closest);
    for (let i = 0; i < 24 && src === was; i++, s *= 2) {
      const ask = Math.min(pic + s, was.duration);
      const t = (await invoke("preview", { time: ask, width: 64 })).time;
      if (t > pic + 1e-6) return t;
      if (ask >= was.duration) return null;
    }
    throw new Error(`no picture after ${at}`);
  })();
  afterAsked = { src, at, p };
  // Asked again, not remembered, after a failure.
  p.catch(() => {
    if (afterAsked && afterAsked.p === p) afterAsked = null;
  });
  return p;
}

/// How far past the start of the picture at `o` (output seconds) a bound
/// goes to take that picture and nothing after it: a frame, where the
/// pictures keep to the rate.
///
/// On a variable-rate recording `frame()` is the average, which on a screen
/// recording that holds still pictures is three times the gap where it
/// moves: ✂ took OUT's picture and the two after it, which nobody had
/// selected, and キープ kept two more. The next picture is not known here,
/// so the bound is put where the cutter reads it as OUT's, which is past
/// half of the shortest gap its pictures can have (the cutter takes a bound
/// within that of an entry point for the entry point) and short of a whole
/// one. Put 4 ms past OUT on such a recording, an OUT on an entry point was
/// the entry point itself: キープ ended at it and lost OUT's picture, ✂
/// resumed on it and kept the picture it had taken out, and a keep up to
/// the picture before the next entry point re-encoded its last GOP rather
/// than copying it.
///
/// Where that gap is not known finer than the average -- a clock that
/// states no rate (an Android capture's 90 kHz, a Matroska file's) -- the
/// average is no measure of it, and 4 ms past OUT is under the gap of
/// anything up to 120 a second, on a millisecond clock too; only on an
/// entry point does the bound have to clear the cutter's half frame.
///
/// Except where OUT's picture is the last before an entry point: an entry
/// point nearer than two of the closest gaps has no picture between it and
/// OUT, so the next picture is that point, and the bound goes on it -- where
/// a keep copies up to. Short of it by either margin above, the cutter took
/// it for a bound inside the GOP before and re-encoded the whole GOP that a
/// keep from one entry point to the picture before the next (無劣化's shape)
/// could copy: a phone recording's every second, a screen recording's
/// seconds-long GOPs.
const PICTURE_END = 0.004;
function onePicture(o) {
  if (!src || !src.variable) return rateStep();
  const gap = src.least_gap > 0 ? Math.min(src.least_gap, frame()) : frame();
  const at = o === undefined ? null : outToSrc(o);
  const toPoint = at === null ? null : pointNext(o, at, pictureFloor());
  if (toPoint !== null) return toPoint;
  if (gap < frame() * 0.99) return gap * 0.75;
  const onPoint = at !== null && src.points.some((p) => Math.abs(p - at) < 1e-3);
  return Math.min(frame(), onPoint ? frame() / 2 + PICTURE_END : PICTURE_END);
}

/// One picture of a recording that keeps to a rate: a frame of its average,
/// or the gap its pictures were measured to come at (`closest`) where the
/// average is longer than that by more than half the cutter's slack on a fine
/// clock (a thousandth of a frame, plan.rs `on_the_pictures`). Two encodes
/// spliced with a gap and remuxed into an MP4 keep 25 a second but average
/// 24.967: a frame of that past OUT's picture was 0.05 ms past the picture
/// after it, and ✂ took that one too while the editor showed it kept (one
/// picture lost at every cut). A millisecond clock's 33/34 ms steps are
/// within the cutter's two ticks either way. Not under pulldown.
///
/// **Nor where the gap measured is under the average by 0.8 % or more.** The
/// step is taken at every cut, and what it falls short of the picture after
/// OUT the next range opens early by: the editor's timeline lengthens by that
/// at each join, and the frame grid J, the counter and IN / OUT stand on
/// drifts off the pictures. A millisecond clock's 16 ms between two pictures
/// at 59.94 is 4 % short of the frame: after 13 cuts of a 59.94 .mkv, J to
/// the first picture after the last join showed the picture before the cut,
/// and the counter said one picture more than the output had. The same with
/// one gap of 37 ms in a 25p .mp4 (a picture stamped 3 ms early): 7.5 % at
/// every cut. A millisecond clock rounds 1 % or more off a frame at every rate
/// from 15 to 120 a second; where the average is over the pictures' gap
/// because of a gap elsewhere (the splice above: 0.13 %), it is by that gap
/// spread over the whole recording.
///
/// Nor on a coarse clock (`coarseTick`), where the gap measured is the
/// rounding of the ticks and not the pictures', and the cutter's two ticks
/// already take a bound a frame of the average past OUT's picture as the
/// picture after it. Unless the entry points say the pictures come closer
/// than the average stated (`src.step`, plan.rs `picture_step`: a Matroska
/// remuxed from an .mp4 with a gap in it): a frame of that average was past
/// the picture after OUT's, and ✂ took it too.
///
/// **Except where the entry points say the gap is the pictures' own.** Two
/// encodes spliced with a long gap in a short recording average more than
/// 0.8 % below their pictures' rate, and a frame of that average past OUT's
/// picture was past the picture after it: ✂ took that one too. What tells it
/// from a gap that is one picture stamped early is where the entry points
/// stand: a whole number of the gap measured apart, and not of the average,
/// they are pictures that come at that gap (`pointsOnGap`).
function rateStep() {
  const f = frame();
  const c = src ? src.closest : 0;
  if (!src || src.pulldown) return f;
  // Said on a coarse clock only, and where a remux put the times of one into
  // a container with a finer (`coarseTick` sees the container's).
  if (src.step > 0 && src.step < f) return src.step;
  if (coarseTick() > 0) return f;
  if (c > f * 0.992 && c < f * (1 - 5e-4)) return c;
  return c > f * 0.9 && c <= f * 0.992 && pointsOnGap(c, f) ? c : f;
}

/// Whether the gaps between the entry points are, two in three or more,
/// whole numbers of `c` to within a two-hundredth of it, and fewer of them
/// whole numbers of `f`. A fine clock puts pictures that come at one gap on
/// its multiples exactly; a picture stamped early leaves the entry points on
/// the average's. Too few points to tell is no.
let gapGrid = { points: null, n: -1, c: 0, f: 0, on: false };
function pointsOnGap(c, f) {
  const pts = src.points;
  if (gapGrid.points === pts && gapGrid.n === pts.length && gapGrid.c === c && gapGrid.f === f) return gapGrid.on;
  let n = 0;
  let onC = 0;
  let onF = 0;
  const off = (g, step) => Math.abs(g / step - Math.round(g / step));
  for (let i = 1; i < pts.length; i++) {
    const g = pts[i] - pts[i - 1];
    if (!(g > c / 2)) continue;
    n++;
    if (off(g, c) < 0.005) onC++;
    if (off(g, f) < 0.005) onF++;
  }
  const on = n >= 2 && onC * 3 >= n * 2 && onF < onC;
  gapGrid = { points: pts, n: pts.length, c, f, on };
  return on;
}

/// The video clock's tick where it is coarse against a frame, as the cutter
/// judges it (plan.rs `coarse_tick`): capped at a twelfth of a frame, and 0
/// on a fine clock (a hundredth of a frame or finer: a transport stream's,
/// a disc's, a 90 kHz MP4's) and on a recording whose pictures vary.
function coarseTick() {
  if (!src || src.variable || !(src.time_base > 0)) return 0;
  const f = frame();
  const tick = Math.min(src.time_base, f / 12);
  return tick > f * 0.01 ? tick : 0;
}

/// No two pictures of a variable recording come closer than this, as far as
/// is known; 0 where nothing is. The closest gap measured, or `least_gap`
/// where that is finer than the average -- a declared rate the pictures sit
/// on -- whichever is the larger: a 2:3 pulldown declared as its fields has
/// no picture shorter than two of them. A frame of the average is no floor
/// for a clock that states no rate.
function pictureFloor() {
  const gap = src.least_gap > 0 ? Math.min(src.least_gap, frame()) : frame();
  const measured = src.closest > 0 ? Math.min(src.closest, frame()) : 0;
  return gap < frame() * 0.99 ? Math.max(gap, measured) : measured;
}

/// How far the entry point just after the picture at `o` (output seconds;
/// `at` in the recording's) is, where nothing can lie between them; null
/// where something can, or where the point is not next on the timeline.
function pointNext(o, at, floor) {
  if (!(floor > 0)) return null;
  const k = src.points.find((p) => p > at + 1e-6);
  if (k === undefined || k - at >= 2 * floor * 0.999) return null;
  const ko = srcToOut(k);
  if (ko === null || Math.abs(ko - o - (k - at)) > 1e-6) return null;
  return k - at;
}

function setOut(o, mark = true, hand = null) {
  const moving = mark && onRawPlayhead(o);
  const put = o;
  o = onCounted(o);
  let b = atLastPicture(o) ? outDur : clamp(o, 0, outDur);
  const same = mark && !selGone && b < selA && sameEnd(put, b, selA, moving);
  if (same && moving) b = selA;
  const raw = moving && b < outDur;
  const a = same ? b : selGone || b < selA ? 0 : selA;
  if (sameSpot(a, selA, mark) && sameSpot(b, selB, mark) && !selGone) return;
  if (mark) remember(undefined, hand);
  selGone = false;
  selA = a;
  selB = b;
  updateReadouts();
  draw();
  scheduleStrip();
  if (raw) {
    ontoPicture("b", b, playhead);
    return;
  }
  if (mark && Math.abs(shownTime - playhead) < 1e-6 && Math.abs(b - playOut()) < 1e-9) endFound("b", shownTime);
  // Not for each step of a drag: only where it is put down.
  const at = mark ? exactOut() : null;
  if (at !== null) pictureAfter(at).catch(() => {});
  if (mark) lookForHole();
}

/// Where OUT's picture is the last before a dropout on a recording that keeps
/// to a rate, and the picture after it: `{ src, at, next }`, in the
/// recording's seconds. A dropout is no pictures for 0.2 s or less, or for
/// longer with the sound gone as well; a still with its sound whole is none,
/// and a cut in one ends where OUT is, sound and all.
///
/// ✂ ended a frame past OUT there, inside the stretch, and the cutter puts
/// what is on screen where a range opens: OUT's picture, just cut away, stood
/// for as long as the stretch lasts. Such a cut ends on the next picture, as
/// on a variable rate (`selEndExact`). Asked as OUT is put down, and never
/// waited for: a ✂ quicker than the answer ends a frame past OUT. An OUT
/// dragged into the stretch and left there (`ontoPictureNow`) is the same,
/// unless IN is in it too: then no picture is cut away.
let holeAfter = null;
async function lookForHole() {
  if (!askable() || src.variable || selGone || selB >= outDur - 1e-9) return;
  if (engineOn !== null && engineOn !== src.path) return;
  const was = src;
  const at = outToSrc(selB);
  const from = outToSrc(selA);
  const step = rateStep();
  try {
    // The engine's own rule, the one a run and the command line go by
    // (`cuts_over_holes` in plan.rs): it hears whether the sound stopped too.
    // Half a frame ahead of IN, which on a counted grid can be past its picture.
    const [[, next]] = await invoke("cuts_over_holes", {
      path: was.path,
      cuts: [[from - step / 2, at + step]],
      opened: true,
    });
    // Not off another recording's pictures: the next row's walk can be back
    // in the wait (`engineOn`).
    if (src !== was || (engineOn !== null && engineOn !== was.path)) return;
    if (next > at + step + 1e-9 && Math.abs(outToSrc(selB) - at) < 1e-6) holeAfter = { src: was, at, next };
  } catch (e) {
    jlog(`lookForHole: ${e}`);
  }
}

/// `selEnd`, past the stretch `lookForHole` found after OUT.
function selEndOver() {
  const end = selEnd();
  const at = outToSrc(selB);
  if (!holeAfter || holeAfter.src !== src || Math.abs(holeAfter.at - at) > 1e-6) return end;
  const k = keeps.find((r) => at >= r.a - 1e-9 && at < r.b);
  return k ? Math.max(end, k.at + Math.min(holeAfter.next, k.b) - k.a) : end;
}

/// Pick up the marks saved beside a recording, if any are.
///
/// The export writes `<name>.keyframe` next to the video; opening that video
/// again -- or the cut it produced -- should not start from an empty list
/// when the work is sitting right there. Nothing is selected: this is a batch
/// like CM detection, with no one mark it is about.
///
/// The numbers count from the first picture, the way the export writes them,
/// which is not where the recording's clock starts: broadcast material often
/// opens most of a second in. So the number is an output time and has to be
/// put back through the timeline to become a source time -- nothing is cut
/// yet, so that is the start offset, but going through `outToSrc` keeps it
/// right whatever the timeline turns out to be.
///
/// Marks past the end are dropped -- a list written for a different cut of
/// the same recording is the likely reason, and `outToSrc` would otherwise
/// clamp them all onto the last picture.
/// How many marks it put down, so that the caller knows whether there was a
/// list beside the recording at all: a disc's chapters are the answer when
/// there was not, and would be noise on top of a list somebody has kept.
async function loadSidecarKeyframes() {
  return (await readKeyframeFile(markPath("keyframe"))) || 0;
}

/// A keyframe list, wherever it is, onto the marks.
///
/// How many it put down; `null` where the file could not be read, which it
/// has already said in the status line. Not the same answer as a file that
/// was read and held nothing -- only the caller that went looking for a file
/// nobody asked for can treat the two alike.
async function readKeyframeFile(path) {
  const gen = openGen;
  let frames;
  try {
    frames = await invoke("read_keyframes", { path });
  } catch (e) {
    if (gen !== openGen) return null;
    el("status").textContent = tr("keyframes.readFailed", { e });
    return null;
  }
  // Another row came up while the file was being read: these are marks for
  // the recording before it. See `openGen`.
  if (gen !== openGen) return null;
  if (!frames) return 0;
  // Pictures counted from the recording's first, as `markNumbers` writes
  // them -- not positions on the cut. Read as those, a list saved after a
  // cut came back late by everything cut before each mark.
  // A mark written on the first picture after a cut comes back up to half a
  // frame either side of where the cut ends -- the file counts frames from
  // the first picture, and a cut the row came with (what a disc's playlist
  // leaves out, past a recorder's seam) need not end on that count. Half a
  // frame early it was inside the cut, and dropped. Only a mark that was on
  // what is kept is written (`markNumbers`), so it goes back there. Only
  // onto the end of a cut the row came with: a cut made here ends on a
  // picture the editor stepped to, and a mark half a frame ahead of it is
  // one the file put inside that cut.
  const came = partCuts.concat(unplayedCuts);
  const times = frames
    .map((n) => headTime() + n / src.fps)
    .filter((t) => t <= src.duration + 1e-6)
    .map((t) => {
      const c = cuts.find(
        (r) =>
          t >= r.a && t < r.b && r.b - t < frame() / 2 && came.some((o) => Math.abs(o.b - r.b) < 1e-6)
      );
      return c ? c.b : t;
    });
  if (!times.length) return 0;
  onWalkClock(() => addKeyframes(times));
  el("status").textContent = tr("keyframes.read", {
    n: liveKeyframes().length,
    file: leaf(path),
  });
  return times.length;
}

/// A CUE sheet's track starts, onto the marks.
///
/// The places another tool divided the recording at -- LosslessCut writes its
/// segments as one, and so does a ripper beside the image of a disc. Marks
/// and not cuts: a sheet says where the tracks begin, not which of them are
/// wanted, so it is read the way a keyframe list is and the timeline stays
/// whole. Seconds from the start of the file, which is the first picture --
/// the same clock a keyframe list counts on.
///
/// How many it put down, or `null` where the file could not be read.
async function readCueFile(path) {
  const gen = openGen;
  let starts;
  try {
    starts = await invoke("read_cue", { path });
  } catch (e) {
    if (gen !== openGen) return null;
    el("status").textContent = tr("cue.readFailed", { e });
    return null;
  }
  // For the recording before the one now up; see `openGen`.
  if (gen !== openGen) return null;
  const times = (starts || [])
    .map((t) => headTime() + t)
    .filter((t) => t <= src.duration + 1e-6);
  if (!times.length) return 0;
  // On the walk's clock, as a keyframe list is: put down on the outline's of
  // recordings joined end to end, they were moved with what a hand put there.
  onWalkClock(() => addKeyframes(times));
  el("status").textContent = tr("cue.read", { n: times.length, file: leaf(path) });
  return times.length;
}

// --- mark files ---------------------------------------------------------
//
// What was found in a recording, written down beside it: the places worth
// coming back to, or the cut itself. Two shapes, because two other programs
// read them -- a `.keyframe` is a list of frame numbers and nothing else,
// which is what the reference tool writes; an AviSynth `Trim` line is the
// ranges that survive, which is what a script wants.
//
// Both count frames from the recording's first picture, and both are read
// back the same way. A number in a mark file counts pictures in the file it
// is lying next to: these lie next to the recording, and the list the export
// writes lies next to the output and counts that.

/// Where a mark file for this recording goes.
///
/// Two conventions, and they are not ours to reconcile. The keyframe list
/// drops the recording's extension, the way the reference tool writes one:
/// `録画.ts` becomes `録画.keyframe`. The Trim line keeps it --
/// `録画.ts.trim.avs` -- because that is the name the AviSynth side of the
/// world puts beside a recording and looks for again.
///
/// The detection's finding is ours alone, so it follows the keyframe list
/// rather than inventing a third convention: `録画.cm.json`.
function markPath(kind) {
  const base = sideBase || (src ? src.path.replace(/\.[^./\\]*$/, "") : "");
  if (kind === "keyframe") return `${base}.keyframe`;
  if (kind === "cm") return `${base}.cm.json`;
  // Read and never written, and named the way a ripper names one: the
  // recording's name with its extension swapped.
  if (kind === "cue") return `${base}.cue`;
  const ext = src ? (src.path.match(/\.[^./\\]*$/) || [""])[0] : "";
  return `${base}${ext}.trim.avs`;
}

/// The marks on screen, as frame numbers against the recording.
const markNumbers = () =>
  liveKeyframes()
    .map((t) => Math.round((t - headTime()) * src.fps))
    .filter((n) => n >= 0);

/// What survives the cuts, as an AviSynth line.
///
/// `Trim(a,b) ++ Trim(a,b)`, both ends inclusive, which is what Trim means by
/// them. One line and nothing else: whatever reads this next has to find the
/// ranges in it, and a header with this program's name in it is one more
/// thing for it to trip over.
function trimBody() {
  const head = headTime();
  const no = (t) => Math.round((t - head) * src.fps);
  const parts = [];
  // Not past the last picture there is: a recording whose sound runs on
  // after its pictures has a container end a frame or two beyond it.
  const end = tailSrc === null ? Infinity : tailSrc + frame();
  for (const k of keptRanges) {
    const a = Math.max(0, no(k.a));
    const b = no(Math.min(k.b, end)) - 1;
    // An end of 0 is AviSynth's "to the end of the clip", so a single frame
    // kept at the head is written by its length instead.
    if (b >= a) parts.push(b === 0 ? `Trim(${a},-1)` : `Trim(${a},${b})`);
  }
  return `${parts.join(" ++ ")}\r\n`;
}

/// The detection's finding, beside the recording, if one was left there.
async function loadSidecarCm() {
  return (await readCmFile(markPath("cm"))) || 0;
}

/// The `.cm.json` format's own number, written as `smartcut_cm`. It goes up
/// only when a field comes to mean something else; a field added is not a new
/// format. See docs/technical/compatibility.md.
const CM_FILE_VERSION = 1;

/// A saved finding, wherever it is, onto the timeline.
///
/// How many blocks it put down; `null` where the file could not be read or
/// held nothing this program wrote. Read exactly as a detection that has just
/// run is read -- it *is* one -- so the band under the timeline, the marks
/// and the sentence all land the way they would have minutes ago.
async function readCmFile(path) {
  const gen = openGen;
  let body;
  try {
    body = await invoke("read_sidecar", { path });
  } catch (e) {
    if (gen !== openGen) return null;
    el("status").textContent = tr("cm.readFailed", { e });
    return null;
  }
  if (gen !== openGen) return null;
  if (body === null || body === undefined) return 0;
  let said;
  try {
    said = JSON.parse(body);
  } catch (e) {
    el("status").textContent = tr("cm.readFailed", { e });
    return null;
  }
  // A format number past this one's is a file from a later version, which may
  // mean something else by the fields read below. Read as this version reads
  // them, its blocks would land in the wrong places without a word; see
  // docs/technical/compatibility.md. No number at all is a file written by
  // hand or by something else, and is read as it always was.
  if (said && typeof said.smartcut_cm === "number" && said.smartcut_cm > CM_FILE_VERSION) {
    el("status").textContent = tr("cm.wrongFormat", { file: leaf(path) });
    return null;
  }
  // Numbers where numbers are meant, and nothing else: a file written by
  // hand or by something else with an object for the list, a null in it or
  // a time in quotes threw rather than saying it could not be used.
  const num = (v) => typeof v === "number" && Number.isFinite(v);
  const blocks = said && Array.isArray(said.blocks) ? said.blocks : [];
  const good = blocks
    .filter((b) => b && typeof b === "object" && num(b.start) && num(b.end) && b.end > b.start)
    .map((b) => ({
      start: b.start,
      end: b.end,
      junctions: num(b.junctions) ? b.junctions : 0,
      score: num(b.score) ? b.score : 0,
    }));
  if (!good.length) return 0;
  onWalkClock(() => applyCmBlocks(good));
  // The sentence again in the language that is up, where the file says how
  // the recording was read; the one it was saved with otherwise.
  cmFinding =
    typeof said.resets === "number" ? { logo_found: !!said.logo_found, resets: said.resets } : null;
  cmSummary = cmFinding
    ? cmNote({ ...cmFinding, blocks: good })
    : typeof said.note === "string"
      ? said.note
      : "";
  showCmNote(cmSummary);
  el("status").textContent = tr("cm.read", { n: good.length, file: leaf(path) });
  sync();
  return good.length;
}

/// The finding as the file it is written to.
///
/// Its own shape, because neither of the other two can hold it: a `.keyframe`
/// is a list of places and a Trim line is a cut, while a finding is a set of
/// ranges that have not been cut and carries how it was arrived at. Nobody
/// else reads it, so it is JSON and says in its first field what wrote it.
///
/// The times are the recording's own seconds, as the detection gave them --
/// not pictures counted from the first one, which is how the other two write
/// their numbers because other programs read those. This one is read back
/// here, where a second of the recording's clock is what every block already
/// speaks in.
function cmBody() {
  const said = { smartcut_cm: CM_FILE_VERSION, blocks: cmBlocks, note: cmSummary };
  if (cmFinding) {
    said.logo_found = cmFinding.logo_found;
    said.resets = cmFinding.resets;
  }
  return `${JSON.stringify(said, null, 1)}\n`;
}

/// Which shape a name asks for. The extension, which is what somebody typing
/// one by hand means by typing it.
const kindOf = (path) =>
  /\.avs$/i.test(path)
    ? "trim"
    : /\.json$/i.test(path)
      ? "cm"
      : /\.cue$/i.test(path)
        ? "cue"
        : "keyframe";

/// What the picker calls a shape, and the extension it writes it with.
const markFilter = (kind) => ({
  name: tr(`marks.kind.${kind}`),
  extensions: { keyframe: ["keyframe"], cm: ["json"], cue: ["cue"] }[kind] || ["avs"],
});

/// Whether the timeline cannot hold the row yet: a recording whose container
/// states no length has an outline of 0 s until its walk lands. See
/// `heldSel`, and `early` in `openPath`.
///
/// Nor one whose first picture the outline could not find (`head` null):
/// until the walk lands its frame 0 is the clock's own zero (`headTime`),
/// which on a broadcast recording is most of a second before the first
/// picture. A `.keyframe` written then counted every mark that much late, and
/// one read then -- or a Trim line, which cuts -- landed that much early, and
/// nothing reads it again once the walk has found the head (`recountEarly` is
/// for the files read on the outline's own head).
const timelineOwed = () => !!src && !walked() && (!(src.duration > 0) || src.head == null);

/// What a refusal under `timelineOwed` says: to wait, or -- where the walk
/// has failed and nothing is coming to wait for -- why it failed.
const owedSaid = (read) =>
  walkFailed ? tr("editor.openFailed", { e: walkFailed }) : tr(read ? "marks.walkOwedRead" : "marks.walkOwed");

/// Write the marks beside the recording.
///
/// `ask` puts a picker up with the name already in it, which is what the
/// button's menu does once the shape has been chosen on it.
///
/// Without `ask` the file goes straight to that name in that shape, which is
/// the shortcut and the point of having one. A picker does its own asking
/// about a file that is already there, so only the shortcut has that question
/// left to answer, and 環境設定 says whether it is even asked. See
/// `quietOverwrite`.
async function saveMarks(kind, ask) {
  // Nor while another row is coming in: the name below is already the new
  // row's (`sideBase`), and the marks, the cuts and the clock are still the
  // row being left's. Ctrl+H then wrote the last recording's marks over the
  // new one's `.keyframe`, which its own open read back a moment later.
  if (!src || swapping) return;
  // After a ✂ still asking the stage: Ctrl+Shift+H straight after a Del on a
  // phone recording wrote the Trim line without that cut.
  if (cutAsking()) {
    const left = visitLeft();
    await cutsLanded();
    if (left()) return;
  }
  // Nor before a first visit has read the files beside the recording: the
  // file about to be written is the one still owed to the timeline, and the
  // timeline does not hold its marks yet.
  //
  // Nor, on any visit, before the walk of a recording whose container states
  // no length (`timelineOwed`): the outline's timeline is 0 s long, every
  // mark the row came back with and every range it keeps lies past its end,
  // and Ctrl+H wrote an empty `.keyframe` and a Trim line that keeps nothing
  // over the files beside it.
  if (marksDue || timelineOwed()) {
    el("status").textContent = marksDue && !walkFailed ? tr("marks.notRead") : owedSaid(false);
    return;
  }
  // The menu greys this line out; the shortcut is the way in that cannot,
  // and an empty file written under the recording's name would be read back
  // as a detection that found nothing.
  if (kind === "cm" && !cmBlocks.length) {
    el("status").textContent = tr("cm.nothing");
    return;
  }
  let to = markPath(kind);
  // The name above is this recording's. Another row sent while a question
  // below is up would otherwise have its marks written under this one's name.
  // Told by the recording on screen (`shownGen`) rather than by `openGen`: a
  // row whose open failed before its recording came up leaves this one up,
  // its name and marks put back, and the answer is still this one's. It was
  // dropped, nothing written and nothing said.
  const gone = visitLeft();
  if (ask) {
    if (!dialog) return;
    const picked = await dialog.save({
      defaultPath: to,
      // The one shape that was chosen, so that the type the dialog shows and
      // the name it is about to write say the same thing. Offering both here
      // put `AviSynth スクリプト` in the name and `キーフレーム情報` in the
      // type list, which is the dialog disagreeing with itself.
      filters: [markFilter(kind)],
    });
    if (!picked) return;
    to = picked;
    // The name has the last word about which shape it is: somebody who typed
    // `.avs` over the name meant the Trim line, whichever entry opened the
    // dialog. A name that says none of the three is written as it was asked
    // for.
    if (/\.(keyframe|avs|json)$/i.test(to)) kind = kindOf(to);
    // ...and a name typed as `.json` over a Trim or a keyframe save is the CM
    // finding, which with nothing found was written as an empty one.
    if (kind === "cm" && !cmBlocks.length) {
      el("status").textContent = tr("cm.nothing");
      return;
    }
  } else if (!prefs.get("quietOverwrite")) {
    let there = null;
    try {
      there = await invoke("read_sidecar", { path: to });
    } catch {
      // Unreadable is not the same as not there, and the write below says so
      // properly. Nothing to ask about here.
    }
    if (there !== null && dialog) {
      const go = await dialog.ask(tr("marks.overwriteBody", { file: leaf(to) }), {
        title: tr("marks.overwriteTitle"),
        kind: "warning",
      });
      if (!go) return;
    }
  }
  if (gone()) return;
  // And asked again: the walk can land while the question above is up, and
  // where it put the first picture somewhere else the marks are owed a read
  // on that head before they can be written (`recountEarly`). Or it has
  // not landed yet on a recording with no length.
  if (marksDue || timelineOwed()) {
    el("status").textContent = marksDue && !walkFailed ? tr("marks.notRead") : owedSaid(false);
    return;
  }
  // Nor a Trim line or a `.keyframe` of a transport stream cut by hand
  // before its walk landed (`owesWalk`): its numbers count pictures on the
  // outline's clock, and where the walk finds recordings joined end to end
  // every one past a join named a picture as far before it as the overlap
  // was long. Asked here, after the questions above, which the walk can land
  // under. A `.cm.json` is a detection's, on the walk's clock already.
  if (kind !== "cm" && owesWalk()) {
    el("status").textContent = tr("marks.walkOwed");
    return;
  }
  // The backend refuses the recording it has open, and until the walk lands
  // that is the recording before this one, or nothing: a name typed over
  // this one's in that wait was written over it. The name as it stands is
  // checked here, and the recording is named to the backend, which answers
  // for the other spellings of the same file.
  const plain = (p) => {
    const s = p.replace(/\\/g, "/");
    return /^[A-Za-z]:\//.test(s) ? s.toLowerCase() : s;
  };
  if (plain(to) === plain(src.path)) {
    el("status").textContent = tr("marks.isRecording", { file: leaf(to) });
    return;
  }
  try {
    let n;
    if (kind === "keyframe") {
      n = await invoke("write_keyframes", {
        path: to, frames: markNumbers(), fps: src.fps, recording: src.path,
      });
    } else if (kind === "cm") {
      await invoke("write_sidecar", { path: to, body: cmBody(), recording: src.path });
      n = cmBlocks.length;
    } else {
      await invoke("write_sidecar", { path: to, body: trimBody(), recording: src.path });
      n = keptRanges.length;
    }
    // Written; another row sent meanwhile has a status line of its own.
    if (gone()) return;
    el("status").textContent = tr(
      kind === "keyframe" ? "marks.saved" : kind === "cm" ? "cm.saved" : "trim.saved",
      { n, file: leaf(to) }
    );
  } catch (e) {
    if (gone()) return;
    // The name picked is the recording itself: refused by the backend,
    // which says so in a word for this line to put in a sentence.
    el("status").textContent =
      String(e) === "\u0000recording"
        ? tr("marks.isRecording", { file: leaf(to) })
        : tr("marks.saveFailed", { e });
  }
}

/// Whether the window has left the recording that was up when this was called,
/// asked after a wait: another row is on its way in (`swapping`), or one has
/// put its own recording up (`shownGen`). An open that failed before its
/// recording came up has not left it -- the window is back on that row, with
/// its name and marks (see `openPath`'s `catch`) -- though it moved `openGen`.
function visitLeft() {
  const shown = shownGen;
  return () => swapping || shownGen !== shown || editId !== shownId;
}

/// The name at the end of a path, for a line that has a window's width to say
/// it in.
const leaf = (path) => path.split(/[/\\]/).pop();

/// Read marks out of a file somebody points at.
///
/// The picker rather than the name beside the recording: a list kept under
/// another recording's name, or one brought over from another machine, is
/// exactly what it is for. Which shape is being read comes from the line that
/// was picked -- except that a name ending the other way is taken at its
/// word, the same as saving.
///
/// What arrives is read as the file beside the recording is read, so a list
/// written here and a list written by the reference tool land on the same
/// pictures. A keyframe list adds its marks to the ones already up; a Trim
/// line *cuts*, and lands in the undo history like any other cut; a saved
/// finding arrives as the detection it was, band and marks and sentence.
async function loadMarksFrom(kind) {
  // Not while another row is coming in, for the reason `saveMarks` gives.
  if (!src || swapping || !dialog) return;
  // Nor before the walk of a recording whose container states no length
  // (`timelineOwed`): the outline's timeline is 0 s long, so every mark in
  // the file lay past its end and was dropped, a Trim line cut nothing, and
  // the line said there was nothing in a file that holds marks.
  if (timelineOwed()) {
    el("status").textContent = owedSaid(true);
    return;
  }
  const gone = visitLeft();
  const picked = await dialog.open({
    multiple: false,
    defaultPath: markPath(kind),
    filters: [markFilter(kind)],
  });
  // Picked for the recording that was up when the picker was: another row
  // sent meanwhile is not the one it was chosen for.
  if (!picked || gone()) return;
  // And again: the walk can still be running when the picker closes.
  if (timelineOwed()) {
    el("status").textContent = owedSaid(true);
    return;
  }
  const from = Array.isArray(picked) ? picked[0] : picked;
  if (/\.(keyframe|avs|json|cue)$/i.test(from)) kind = kindOf(from);
  const got =
    kind === "keyframe"
      ? await readKeyframeFile(from)
      : kind === "cm"
        ? await readCmFile(from)
        : kind === "cue"
          ? await readCueFile(from)
          : await readTrimFile(from);
  // A finding read in by hand is what the timeline holds now, and nobody can
  // say what it was asked: the question of the one it replaced went on
  // greying the detection here and, handed to the list with the file's
  // sentence, said the row had been detected that way. As a pass that
  // replaces the band does; see the detect-cm handler.
  if (kind === "cm" && got > 0) {
    detectedWith.cm = null;
    paintDetectCm();
  }
  // Nothing in it, as against unreadable: the reader has said its piece about
  // the second, and a picker that answers a deliberate choice with silence
  // looks like a program that did not hear the click.
  if (got === 0 || got === false) {
    el("status").textContent = tr("marks.readNone", { file: leaf(from) });
  }
}

/// The marks of a finding that is already up, put down on purpose.
///
/// The way in for the case the `editor-open` handler holds the marks back
/// for: the band is there, the sentence is there, and the list beside the
/// recording is somebody's own -- so whether the detection's marks join it is
/// a decision, and this is where it is made. An edit like any other, because
/// this one somebody did.
function markCmBlocks(hand = null) {
  if (!src || !cmBlocks.length) return;
  addKeyframes([headTime()].concat(cmBlocks.flatMap((b) => [b.start, b.end])), null, hand);
  el("status").textContent = tr("cm.marked", { n: cmBlocks.length });
}

/// The ends of one flat detection's stretches, put down on purpose.
///
/// The same decision `markCmBlocks` is, arrived at two ways rather than one.
/// A finding can be on the timeline without its marks because the recording
/// came up with somebody's own list -- which is the commercial detection's
/// case as well -- and because 環境設定 can say that this detection is to be
/// drawn and not marked. Somebody who has looked at the band and wants its
/// ends after all says so here, and it is an edit like any other.
///
/// Both ends of each stretch, as a pass that marks its own puts them down:
/// where what came before stops being worth keeping, and where what comes
/// after starts.
function markFlatRuns(which, hand = null) {
  const runs = flatRuns.filter((r) => flatKinds(which).includes(r.kind));
  if (!src || !runs.length) return;
  addKeyframes(runs.flatMap((r) => [r.start, flatEnd(r)]), null, hand);
  el("status").textContent = tr("flat.marked", { n: runs.length, what: flatWhat(which) });
}

/// Which stretches each of the two detections speaks for.
const flatKinds = (which) => (which === "quiet" ? ["quiet"] : ["black", "white"]);

/// What to call them, for a line that is about to mark them.
///
/// Named for what is on the timeline rather than for what 環境設定 would look
/// for if it were asked now: the band can have come from a pass that was
/// asked a different question, and a line reading 黒の区間 over a band that
/// holds white stretches too would be about to mark something it has not
/// named. The preference answers only for an empty timeline, where the line
/// is greyed and the name is the one the pass would be asked for next.
function flatWhat(which) {
  if (which === "quiet") return tr("flat.what.quiet");
  const black = flatRuns.some((r) => r.kind === "black");
  const white = flatRuns.some((r) => r.kind === "white");
  if (black && white) return tr("flat.what.blank");
  if (black) return tr("flat.what.blankBlack");
  if (white) return tr("flat.what.blankWhite");
  return tr(blankKey("flat.what.blank"));
}

/// The marks off the timeline, and nothing else.
///
/// 全消去 is the other answer and has its own button: it takes the cuts with
/// it, which is not what somebody redoing the marks on an edit they have kept
/// is asking for.
function clearKeyframes(hand = null) {
  if (!keyframes.length) return;
  remember(undefined, hand);
  keyframes = [];
  activeKey = null;
  pickedKeys = [];
  renderKeyframes();
  draw();
  scheduleStrip();
}

// --- the menu at the end of the transport row ---------------------------
//
// What is behind it is everything about the marks that is not a control: the
// two mark files both ways, the disc's own chapters, and clearing the marks.
// Each is reached once in a session, and a button each along the foot of the
// window would crowd out the cutting.
//
// The save lines ask for a name, and the shape is chosen by picking a line
// rather than in the dialog's type list: the dialog is the platform's, and
// GTK's does not rewrite the name when the type beside it changes -- so a
// shape chosen there would look chosen and write the other one. Measured, not
// assumed: picking 「AviSynth スクリプト」 left `short.keyframe` standing in
// the name field. The shortcuts skip both steps.

const moreMenu = () => el("more-menu");
/// The chapters of the recording on screen: the row before, while the next
/// row's open hangs (`shownFacts`). 録画のチャプター then put the hanging
/// row's chapters onto the row shown, and OK kept them.
const shownChapters = () => (shownFacts() || { discChapters }).discChapters;

/// Put the menu up or away, and as it goes up say on each line whether it can
/// do anything.
///
/// Read as it opens rather than kept in step with every cut: a menu that is
/// only ever looked at while it is open only has to be right then. A line
/// that cannot run is greyed and stays where it is -- a menu whose items come
/// and go is a menu that has to be read from the top every time.
function showMore(on) {
  if (on) {
    const files = [
      "load-keyframe", "load-trim", "load-cm", "load-cue", "save-as-keyframe", "save-as-trim",
    ];
    for (const id of files) el(id).disabled = !src;
    // Nothing to write where nothing has been detected, and the line says so
    // rather than writing a file with an empty list in it.
    el("save-as-cm").disabled = !src || !cmBlocks.length;
    el("chapter-keys").disabled = !src || !shownChapters().length;
    el("cm-keys").disabled = !src || !cmBlocks.length;
    // Nothing detected, nothing to mark -- one answer each, because either
    // pass can have run without the other. Written as well as greyed: what
    // these two lines are about is whatever is on the timeline, and that
    // changes under them every time a pass lands.
    for (const which of ["blank", "quiet"]) {
      const runs = flatRuns.filter((r) => flatKinds(which).includes(r.kind));
      el(`${which}-keys`).disabled = !src || !runs.length;
      detectLabel(`${which}-keys`).textContent = tr("editor.flatKeys", { what: flatWhat(which) });
    }
    el("clear-keys").disabled = !src || !keyframes.length;
    el("poster-set").disabled = !src;
    el("poster-go").disabled = !src || poster === null;
    el("poster-clear").disabled = poster === null;
    el("still-save").disabled = !src;
    // On the timeline's own clock, like every other time in this window; a
    // picture a cut has since taken is still the cover, and says so.
    el("poster-at").textContent =
      poster === null ? "" : srcToOut(poster) === null ? "✂" : fmt(srcToOut(poster));
    // Greyed with nothing open, and while the pass this line asks for is
    // already running: `runFlat` writes the percentage into it and hands it
    // back when it is done. Asked of `flatBusy` rather than of the button,
    // because a line greyed while the window was still opening would have
    // stayed that way for the rest of the session.
    // And where this recording has been detected already under the
    // settings as they stand; see `alreadyDetected`.
    paintDetectFlat();
    paintDetectCm();
  }
  moreMenu().hidden = !on;
  placeMore();
  el("more").setAttribute("aria-expanded", String(!!on));
  el("more").classList.toggle("open", !!on);
}

/// The ≡ menu to the left of its button where it is taller than the room
/// above it: twenty lines, and hung above the button in a window of the size
/// this one opens at, the first ones -- the detections -- were cut off by the
/// top of the editor, which does not scroll that far up.
function placeMore() {
  const m = moreMenu();
  if (m.hidden) return;
  Object.assign(m.style, { position: "", left: "", right: "", top: "", bottom: "", maxHeight: "", overflowY: "" });
  const box = m.getBoundingClientRect();
  // Nor past its left edge, with the button on a line of its own.
  const inside = document.querySelector(".editor").getBoundingClientRect();
  if (box.top >= inside.top && box.left >= inside.left) return;
  const btn = el("more").getBoundingClientRect();
  const room = window.innerHeight;
  // On the other side where only that one has the width: the button stays in
  // sight, which is what puts the menu away again.
  const left = btn.left - 4 - box.width;
  const right = btn.right + 4;
  Object.assign(m.style, {
    position: "fixed",
    left: `${left < 6 && right + box.width <= window.innerWidth - 6 ? right : Math.max(6, left)}px`,
    right: "auto",
    top: `${Math.max(6, Math.min(btn.bottom, room - 6) - box.height)}px`,
    bottom: "auto",
    maxHeight: `${room - 12}px`,
    overflowY: "auto",
  });
}

el("more").addEventListener("click", (ev) => {
  ev.stopPropagation();
  showView(false);
  showMore(moreMenu().hidden);
});

/// The 表示 menu at the foot of the window, put up or away. Nothing on it
/// needs working out as it opens: each line keeps its own tick as it is
/// answered.
const viewMenu = () => el("view-menu");
function showView(on) {
  viewMenu().hidden = !on;
  el("view").setAttribute("aria-expanded", String(!!on));
  el("view").classList.toggle("open", !!on);
}
el("view").addEventListener("click", (ev) => {
  ev.stopPropagation();
  showMore(false);
  showView(viewMenu().hidden);
});
el("load-keyframe").addEventListener("click", () => {
  showMore(false);
  loadMarksFrom("keyframe");
});
el("load-trim").addEventListener("click", () => {
  showMore(false);
  loadMarksFrom("trim");
});
el("save-as-keyframe").addEventListener("click", () => {
  showMore(false);
  saveMarks("keyframe", true);
});
el("save-as-trim").addEventListener("click", () => {
  showMore(false);
  saveMarks("trim", true);
});
el("load-cm").addEventListener("click", () => {
  showMore(false);
  loadMarksFrom("cm");
});
el("load-cue").addEventListener("click", () => {
  showMore(false);
  loadMarksFrom("cue");
});
el("save-as-cm").addEventListener("click", () => {
  showMore(false);
  saveMarks("cm", true);
});
el("chapter-keys").addEventListener("click", () => {
  showMore(false);
  const chapters = shownChapters();
  inTurn((hand) => applyDiscChapters(chapters, hand));
});
el("cm-keys").addEventListener("click", () => {
  showMore(false);
  inTurn(markCmBlocks);
});
for (const which of ["blank", "quiet"]) {
  el(`${which}-keys`).addEventListener("click", () => {
    showMore(false);
    inTurn((hand) => markFlatRuns(which, hand));
  });
}
el("clear-keys").addEventListener("click", () => {
  showMore(false);
  inTurn(clearKeyframes);
});

// --- 拡大表示 ------------------------------------------------------------
//
// A window of its own (`zoom.html`), opened from the menu or with Z, showing
// the part of this window's picture the pointer is over -- at the size the
// recording holds it rather than the size the stage does. Whether a frame is
// interlaced is a question about single lines, and the stage's picture has
// been scaled to the stage.
//
// This window owns the two answers that window draws with: which picture,
// and which part of it. Neither is sent more often than it has to be. The
// picture is one decode at the recording's full size, so it waits for the
// playhead to settle and is not sent at all while something is playing --
// there the window holds the last still it was given, and catches up when
// playback stops.

/// Whether the window is up, as far as this one knows: it says so when its
/// page is ready, and the backend says when it has gone.
let zoomOn = false;
/// The instant whose picture that window is holding, so a playhead that came
/// back to the same frame does not decode it again.
let zoomShown = null;
let zoomToken = 0;
let zoomAsk = null;
/// Where the picture was last clicked, in fractions of it. Kept so a window
/// opened afterwards has somewhere to look, and so a new picture arrives
/// already pointed at the same place.
///
/// **Clicked, not hovered.** It followed the pointer at first, which reads
/// well for a glance and badly for the work: checking whether a frame is
/// interlaced means looking at the magnified picture, and a magnifier that
/// re-aims itself every time the hand moves on the way to it is one that
/// shows the edge of the frame by the time the eye arrives. The reference
/// viewer is clicked too.
let zoomPoint = { x: 0.5, y: 0.5 };

/// Where a pointer event landed on the picture, as fractions of the
/// picture's own width and height -- not of the stage, which is black at two
/// of its edges. `null` for a press on that black.
function pictureFraction(ev) {
  const img = el("preview");
  const r = img.getBoundingClientRect();
  const nw = img.naturalWidth;
  const nh = img.naturalHeight;
  if (!r.width || !r.height || !nw || !nh) return null;
  const scale = Math.min(r.width / nw, r.height / nh);
  const pw = nw * scale;
  const ph = nh * scale;
  const x = (ev.clientX - (r.left + (r.width - pw) / 2)) / pw;
  const y = (ev.clientY - (r.top + (r.height - ph) / 2)) / ph;
  if (x < 0 || x > 1 || y < 0 || y > 1) return null;
  return { x, y };
}

/// Say which picture, once the playhead has settled on one.
///
/// `again` forces the send for a window that has just opened: it has nothing
/// on it, and the picture it needs is the one this window is already
/// showing.
function scheduleZoom(again = false) {
  clearTimeout(zoomAsk);
  // Not before the walk lands, for the reason `showSubs` gives.
  if (!zoomOn || !src || playing || !walked()) return;
  if (again) zoomShown = null;
  zoomAsk = setTimeout(async () => {
    const want = playhead;
    // Within half the closest two pictures come on a variable recording
    // (`endHalf`): half its average is several pictures on a screen
    // recording, and a step to the next one left the magnifier on the last.
    if (zoomShown !== null && Math.abs(zoomShown - want) < endHalf()) return;
    const token = ++zoomToken;
    try {
      const shot = await invoke("zoom_shot", { time: want });
      if (token !== zoomToken || !zoomOn) return;
      zoomShown = shot.time;
      if (emit) emit("zoom-frame", { url: shot.url, time: shot.time });
    } catch (e) {
      jlog(`zoom_shot: ${e}`);
    }
  }, METER_WAIT);
}

/// Say where the pointer is. Sent as it moves -- it is two numbers, and the
/// window draws from a picture it already holds -- but no more than once a
/// frame of the screen's own.
let zoomPointRaf = 0;
function sendZoomPoint() {
  if (!zoomOn || !emit || zoomPointRaf) return;
  zoomPointRaf = requestAnimationFrame(() => {
    zoomPointRaf = 0;
    if (zoomOn && emit) emit("zoom-point", zoomPoint);
  });
}

/// A press on the picture aims the magnifier, and holding the button down
/// drags the aim about: a seam is checked at one edge and then at the next,
/// and lifting the hand between them is a click nobody needs to make.
let zoomAiming = false;
el("preview").addEventListener("mousedown", (ev) => {
  if (ev.button !== 0) return;
  const at = pictureFraction(ev);
  if (!at) return;
  zoomAiming = true;
  zoomPoint = at;
  sendZoomPoint();
});
el("preview").addEventListener("mousemove", (ev) => {
  // A button let go outside the window never sends its mouseup here.
  if (zoomAiming && !(ev.buttons & 1)) zoomAiming = false;
  if (!zoomAiming) return;
  const at = pictureFraction(ev);
  if (!at) return;
  zoomPoint = at;
  sendZoomPoint();
});
window.addEventListener("mouseup", () => (zoomAiming = false));

/// Open it, or close the one that is up. The menu item and Z are the same
/// press: a window that toggles has one way of being asked for.
function toggleZoom() {
  if (zoomOn) {
    invoke("close_zoom");
    // Said here as well as at `zoom-closed`, so a second press cannot ask
    // for a second window while the first is still going away.
    zoomOn = false;
    paintZoomItem();
    return;
  }
  invoke("open_zoom", { title: tr("zoom.windowTitle") }).catch((e) =>
    (el("status").textContent = tr("zoom.cannotOpen", { e }))
  );
}

/// The tick beside the menu item, which is the only place the state shows.
function paintZoomItem() {
  const item = el("zoom-toggle");
  if (!item) return;
  item.setAttribute("aria-pressed", zoomOn ? "true" : "false");
  item.classList.toggle("on", zoomOn);
  // And on the picture itself, where the aiming is done: a press there does
  // something while that window is up and nothing at all while it is not,
  // and the pointer is the only place that difference can be seen.
  el("preview").classList.toggle("aiming", zoomOn);
}

el("zoom-toggle").addEventListener("click", () => {
  showMore(false);
  toggleZoom();
});
// Anywhere else, and it is gone -- including the wheel, which moves the
// playhead under a menu that would otherwise stay put over it.
window.addEventListener("click", () => {
  showMore(false);
  showView(false);
  showPlanHelp(false);
});
window.addEventListener("wheel", (ev) => {
  showMore(false);
  showView(false);
  // Not the wheel over the explanation itself, which may be scrolled.
  if (!el("plan-help").contains(ev.target)) showPlanHelp(false);
}, true);

/// The cuts a Trim line describes, as source ranges taken out.
///
/// A Trim line says what *survives*, so the cuts are everything else: the
/// gaps between the ranges and the head and tail outside them. `Trim(a,b)`
/// with a negative second number is AviSynth's other spelling -- a length
/// rather than an end -- and is read as one.
///
/// `null` when the text held no ranges at all, which is not the same answer
/// as a line that keeps the whole recording.
function trimCuts(body) {
  const head = headTime();
  const at = (n) => head + n / src.fps;
  const kept = [];
  for (const m of body.matchAll(/\bTrim\s*\(\s*(\d+)\s*,\s*(-?\d+)\s*\)/gi)) {
    const a = Number(m[1]);
    const end = Number(m[2]);
    // AviSynth's own three readings of the second number: a negative one is
    // a length, 0 is the end of the clip, and anything else the last frame.
    if (end === 0) {
      kept.push({ a: at(a), b: src.duration });
      continue;
    }
    const b = end < 0 ? a - end - 1 : end;
    if (b >= a) kept.push({ a: at(a), b: at(b + 1) });
  }
  // Only the ranges that start inside this recording. A line written for a
  // longer one -- or for the whole recording, read against a cut of it --
  // keeps nothing here, and read as it stands it cut every picture there is.
  const inside = kept.filter((k) => k.a < src.duration - frame() / 2);
  if (!inside.length) return null;
  const out = [];
  let pos = head;
  for (const k of normalise(inside)) {
    if (k.a > pos + frame() / 2) out.push({ a: pos, b: k.a });
    pos = Math.max(pos, k.b);
  }
  if (pos < src.duration - frame() / 2) out.push({ a: pos, b: src.duration });
  return out;
}

/// A Trim line's cuts, each end within half a frame of an end of one of
/// `own` taken onto that end.
///
/// The line counts frames from the first picture, and a cut the row came
/// with -- what a disc's playlist leaves out, put on the pictures past a
/// recorder's seam (`disc::unplayed_in`), or a division's -- need not sit on
/// that count: written out and read back, its end came back up to half a
/// frame off, and merged with the cut it was written from the two together
/// cut the more of either. The row counted a picture or two short, and kept
/// a picture fewer where the line's end fell after the picture the cut began
/// on. It is the same end.
function onBounds(cuts, own) {
  const near = (t) => {
    const o = own.find((c) => Math.abs(c.a - t) < frame() / 2) || own.find((c) => Math.abs(c.b - t) < frame() / 2);
    if (!o) return t;
    return Math.abs(o.a - t) < frame() / 2 ? o.a : o.b;
  };
  return cuts.map((c) => ({ a: near(c.a), b: near(c.b) }));
}

/// Pick up a Trim line saved beside the recording, if there is one.
///
/// Unlike the keyframe list this one *cuts*: the file is the edit, and
/// opening the recording again should find it as it was left. Whether that
/// happens when a keyframe list is sitting there too is 環境設定.
async function loadSidecarTrim() {
  return (await readTrimFile(markPath("trim"), true)) === true;
}

/// An AviSynth Trim line, wherever it is, onto the timeline.
///
/// True when it cut, false when there was nothing in it to cut by, `null`
/// where it could not be read.
///
/// `own` for the line the recording came with, read on the way in: it goes
/// under what was done by hand while it was being read. See `lineArrives`.
async function readTrimFile(path, own = false) {
  const gen = openGen;
  let body;
  try {
    body = await invoke("read_sidecar", { path });
  } catch (e) {
    if (gen !== openGen) return null;
    el("status").textContent = tr("trim.readFailed", { e });
    return null;
  }
  // A ✂ still asking the stage where it ends drops itself where the cuts have
  // changed under it (`exactEnd`): this one goes in after it.
  if (own && body && cutAsking()) await cutsLanded();
  // A cut for the recording before the one now up; see `readKeyframeFile`.
  if (gen !== openGen) return null;
  if (body === null || body === undefined) return false;
  const out = trimCuts(body);
  if (!out) return false;
  // An empty list is a Trim line that keeps the whole recording. Nothing to
  // do, and still an answer: the file was there and it has been read.
  // On a part of a divided row, the rest of the recording stays cut away.
  // And on the ends of the playlist's cuts whatever the visit (`unplayedCuts`):
  // a line written with them in it and read back by hand on a later visit,
  // where `partCuts` is empty, came back up to half a frame off them too.
  // Of any cut there already, where the line goes under them (`own`).
  const came = partCuts.concat(unplayedCuts, own ? cuts : []);
  const read = came.length ? onBounds(out, came) : out;
  const line = partCuts.length ? normalise(read.concat(partCuts)) : read;
  if (out.length) onWalkClock(() => (own ? lineArrives(line) : applyCuts(line)));
  el("status").textContent = tr("trim.read", { n: out.length, file: leaf(path) });
  return true;
}

/// The Trim line the recording came with, under what was done by hand while
/// it was being read, on this visit or on one left before it was in.
///
/// Put in place of the cuts, as one read from the menu is, it took a cut made
/// in that wait away; and the steps of the history from that wait held a
/// timeline without the line, so that 取消 gave back all it cuts. IN, OUT and
/// the playhead stay on their pictures, as in `applyPlays`.
///
/// Every cut the row has stays, whoever made it: what a disc's playlist
/// leaves out and what a division cut away are among them, and on a visit
/// after one left early nothing but the row's own cuts still says so
/// (`partCuts` is a first visit's).
function lineArrives(line) {
  const merged = (list) => normalise(line.concat(list));
  const live = selGone ? null : selEnds({ selA, selB });
  const at = playhead;
  const had = keyframes.slice();
  const steps = past.concat(undone).map((step) => ({ step, e: onCuts(step.cuts, () => selEnds(step)) }));
  applyCuts(merged(cuts));
  if (live) {
    const s = selOnto(live);
    selA = s.gone ? 0 : s.a;
    selB = s.gone ? outDur : s.b;
    selGone = s.gone;
  }
  playhead = outToSrc(clamp(srcToOutSeam(at), 0, lastStop()));
  // And the marks at the line's own joins, one of which can be inside a cut
  // made by hand: back in sight once 取消 has taken that cut back.
  const joins = onCuts(line, () => joinTimes().filter((t) => !playsJoin(t)));
  keyframes = withMarks(keyframes, joins);
  marksToSteps(keyframes.filter((t) => !had.includes(t)));
  for (const { step, e } of steps) {
    step.cuts = merged(step.cuts);
    const s = onCuts(step.cuts, () => selOnto(e));
    step.selA = s.a;
    step.selB = s.b;
    if (s.gone) step.selGone = true;
  }
  renderKeyframes();
  updateReadouts();
  draw();
}

/// The mark files beside the recording, if there are any.
///
/// The three do not say the same thing -- a `.keyframe` is a list of places
/// and leaves the timeline whole, a Trim line is the cut itself, a finding is
/// what a detection made of the recording -- so when more than one is there
/// only one is read, and which is 環境設定. Reading two would put marks on a
/// timeline that had already closed over the material they point at, and
/// would mix two people's answers about the same recording into one list.
/// Any of them on its own is read whatever the preference says.
///
/// Answers whether anything was found: a disc's own chapters are what fills
/// an empty timeline otherwise, and they would be noise on top of a list
/// somebody has kept. The detection the list hands over is held off for the
/// same reason -- see the `editor-open` handler.
async function loadMarkFiles() {
  const kinds = ["keyframe", "trim", "cm"];
  const first = prefs.get("sidecarPriority");
  const order = kinds.includes(first) ? [first, ...kinds.filter((k) => k !== first)] : kinds;
  const gen = openGen;
  for (const kind of order) {
    const read =
      kind === "trim"
        ? await loadSidecarTrim()
        : kind === "cm"
          ? (await loadSidecarCm()) > 0
          : (await loadSidecarKeyframes()) > 0;
    // Overtaken: which file this recording came up with is not the next
    // row's to be told.
    if (gen !== openGen) return false;
    if (read) {
      markFileKind = kind;
      return true;
    }
  }
  return false;
}

/// Read again a keyframe list or a Trim line that was read before the walk,
/// where the walk put the first picture somewhere else.
///
/// Their numbers count from the first picture (`headTime`), and before the
/// walk that is the outline's `head`: the first key picture at the front of
/// the file. The walk's answer is `points[0]`, and on a disc that answer is
/// the disc's own map -- which on a recorder's BD-RE can leave the first GOP
/// out: measured half a second (15 frames) after the head on one clip. The
/// marks then stood 15 frames early, and a Trim line cut 15 frames early at
/// every end, against the file this window itself had written (`markNumbers`
/// counts from `points[0]`).
///
/// Only while nothing has been done by hand since: the file's marks are then
/// the whole of what arrived, and are put back to what was there before them
/// and read again on the head the rest of the window counts from. A disc's
/// map is read in a moment, so the walk is over long before a hand gets in.
///
/// And where the walk found the recording to be recordings joined end to end
/// that the outline read as one (`rejoined`): the file counts on the joined
/// clock, and read on the outline's -- the broadcast's, as long as it lasts
/// -- the marks and cuts past its end were dropped.
async function recountEarly(before) {
  if (!src || (Math.abs(headTime() - before.head) < 1e-6 && !rejoined)) return;
  if (touched()) {
    jlog(`marks read on head ${before.head}, walk says ${headTime()}: edited since, left`);
    return;
  }
  const kind = markFileKind;
  const gen = openGen;
  // What the timeline holds now, the file's marks on the outline's head, for
  // an open that overtakes this one while the file is read again: the read's
  // answer is then dropped, and the timeline was left as it was before the
  // file -- without the marks, and no longer what the row arrived with (the
  // settle does not mark it once overtaken), so that an Escape on the row
  // still shown asked about edits nobody had made, and OK sent the row
  // without its Trim line. Put back where nothing was done in between.
  const held = {
    cuts: cuts.map((c) => ({ a: c.a, b: c.b })),
    keyframes: keyframes.slice(),
    activeKey,
    pickedKeys: pickedKeys.slice(),
    selGone,
    selA,
    selB,
    steps: past.concat(undone).map((step) => ({ step, was: { ...step } })),
  };
  const shown = src;
  let reset = null;
  // IN and OUT set by hand on a row that came up with nothing selected: kept
  // on their pictures.
  const chosen = before.selGone && !selGone ? selEnds({ selA, selB }) : null;
  await settle(async () => {
    // As `pointsArrived` moves what it finds: a cut to the old end runs to
    // the end the walk found.
    cuts = normalise(
      before.cuts.map((c) => ({
        a: c.a,
        b: c.b >= before.duration - 1e-6 ? Math.max(c.b, src.duration) : c.b,
      }))
    );
    const keys = before.keyframes.map(onFrame).sort((x, y) => x - y);
    keyframes = keys.filter((t, i) => i === 0 || t - keys[i - 1] > endHalf());
    activeKey = before.activeKey === null ? null : onFrame(before.activeKey);
    pickedKeys = [];
    // And the steps made in between, which hold what the file put down
    // (`addKeyframes`, `lineArrives`): theirs is what this puts back, and
    // what a step has beyond the file's stays -- nothing kept or marked is
    // changed by hand now (`touched`), but a cut taken back is still there
    // for やり直し.
    for (const step of past.concat(undone)) {
      const e = onCuts(step.cuts, () => selEnds(step));
      step.cuts = normalise(cuts.concat(cutsBeyond(step.cuts, held.cuts)));
      const more = step.keyframes.filter((t) => !held.keyframes.some((h) => Math.abs(h - t) <= endHalf()));
      step.keyframes = withMarks(keyframes, more);
      const s = onCuts(step.cuts, () => selOnto(e));
      step.selA = s.a;
      step.selB = s.b;
      if (s.gone) step.selGone = true;
    }
    rebuildTimeline();
    selGone = before.selGone;
    selA = Math.min(before.selA, outDur);
    selB = before.selB >= before.outDur - 1e-9 ? outDur : Math.min(before.selB, outDur);
    if (chosen) {
      const s = selOnto(chosen);
      if (!s.gone) {
        selA = s.a;
        selB = s.b;
        selGone = false;
      }
    }
    reset = editSignature();
    if (kind === "trim") await readTrimFile(markPath("trim"), true);
    else await readKeyframeFile(markPath("keyframe"));
  });
  if (gen !== openGen) {
    // Only onto the recording it was taken from, still up: the next row's
    // own timeline once its outline is in is that row's.
    if (reset !== null && src === shown && editSignature() === reset) {
      cuts = held.cuts;
      keyframes = held.keyframes;
      activeKey = held.activeKey;
      pickedKeys = held.pickedKeys;
      for (const { step, was } of held.steps) Object.assign(step, was);
      rebuildTimeline();
      selGone = held.selGone;
      selA = held.selA;
      selB = held.selB;
      renderKeyframes();
      updateReadouts();
      draw();
    }
    return;
  }
  rebuildTimeline();
  renderKeyframes();
  updateReadouts();
  draw();
  stripCache = null;
  scheduleStrip();
  schedulePlan();
  if (!playing) await showFrame(playhead, true);
}

/// The chapter points a recorder wrote on a BDAV disc, as marks.
///
/// On a Japanese recording these are frequently the commercial breaks
/// themselves, which is the same thing the detection spends minutes looking
/// for -- and here it is written down, exactly, by the machine that made the
/// recording. So a disc opens with its own chapters already on the timeline.
///
/// They arrive on the stream's own clock, because that is the clock the
/// playlist counts in. Everything in this window is rebased to the
/// container's start, so that subtraction is the whole of the conversion.
///
/// Not snapped to an access point, the same as the detection's marks: a mark
/// says where the chapter is, and moving it onto the nearest lossless point
/// is a separate decision with its own button. Marks that land outside the
/// material are dropped rather than clamped -- a mark in the wrong place is
/// worse than no mark, which is what the disc reader says about them too.
function applyDiscChapters(chapters, hand = null) {
  if (!src || !chapters || !chapters.length) return 0;
  const first = headTime();
  const times = chapters
    .map((t) => t - src.start_time)
    .filter((t) => t >= first - 0.5 && t <= src.duration + 1e-6)
    .map((t) => Math.max(t, first));
  if (!times.length) return 0;
  addKeyframes(times, null, hand);
  el("status").textContent = tr("keyframes.chapters", { n: times.length });
  return times.length;
}

/// The sound track this window's line speaks for: the first one the track
/// menu has left switched on.
///
/// Not the main track. libavformat calls the widest track the main one, and
/// on a pressed disc that is the English 5.1 sitting beside the Japanese
/// stereo -- so a recording opened with only the second kept would still read
/// 5.1 here. The clip list asks the same question of a row it has not opened;
/// see `audioOf` there.
///
/// Null where there is no sound, and where every track of it was switched
/// off.
function keptAudio() {
  if (!src || !src.has_audio) return null;
  const tracks = src.audio_tracks || [];
  // Read by a version that did not list the tracks: the main track is all
  // there is to go on.
  if (!tracks.length) return { channels: src.audio_channels || 0 };
  return tracks.find((a) => !dropStreams.includes(a.index)) || null;
}

/// The recording's whole path in the window's header, with the name the list
/// gives the row in front of it where that is not simply the file's name --
/// a disc's programme, or a row somebody renamed. Nowhere else in this
/// window says which folder the recording is in, and the title bar above
/// keeps the short name for the task bar.
///
/// The folders are cut short before the file's name is: where the header is
/// too narrow for both, `…` stands at the end of the folders and the name is
/// left whole. The whole path is in the tooltip either way.
function paintTitle() {
  const box = el("title");
  const path = src.path;
  const cut = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\")) + 1;
  const file = path.slice(cut);
  const part = (text, cls) => {
    const e = document.createElement("span");
    e.className = cls;
    e.textContent = text;
    return e;
  };
  box.replaceChildren();
  box.classList.add("path");
  box.title = path;
  if (shownName && shownName !== file) {
    box.append(part(shownName, "title-name"), part(path, "title-dir dim"));
  } else {
    box.append(part(path.slice(0, cut), "title-dir"), part(file, "title-name"));
  }
}

/// The note under the timeline. It is the one thing in that bar allowed to be
/// cut short when the window is narrow, so it carries the whole of itself in
/// its tooltip -- see `.readout-stack`.
function showCmNote(text) {
  const e = el("cm-note");
  e.textContent = text;
  e.title = text;
}

/// Switch off what the walk has not made possible yet, and on again when it
/// has.
///
/// Two things, now. 無劣化点へ吸着 has nothing to snap to until there are
/// access points, and playback decodes continuously, so an approximate seek
/// gives it no reliable place to start.
///
/// The track list and the commercial detection used to be here too, for a
/// reason that turned out not to be one: they were reading the recording
/// through the opened [`Source`], not through anything in it that the walk
/// produces. The tracks are named by the container, and the three passes a
/// detection makes -- captions, audio, logo -- never look at an access point.
/// Both answer from the container's own answer now, so both work from the
/// moment the window opens.
///
/// Everything else in the window -- the timeline, the cards, the marks,
/// cutting itself -- works on times, and times are known from the moment the
/// container was opened.
///
/// The scene buttons are not here: they wait on the pictures rather than on
/// the points, and `prepare` turns them on.
function paintReadiness() {
  const yet = walked();
  for (const id of ["play", "loop", "rewind", "fast-fwd", "snap"]) el(id).disabled = !yet;
}

/// The recording's name in the title bar of the window's own header, and its
/// shape on the line under it.
///
/// Its own function because it is said twice: once when the recording is
/// opened, and again if the language changes while it is up.
function paintSourceInfo() {
  if (!src) return;
  paintReadiness();
  const flags = [
    tr(src.interlaced ? "media.interlaced" : "media.progressive"),
    src.pulldown ? tr("media.pulldown") : null,
    src.variable ? tr("media.variable") : null,
  ].filter(Boolean);
  const sound = keptAudio();
  // The track the output keeps is the one the preview plays (see `play` on
  // the Rust side), and with every track switched off it plays none: there is
  // then no level to set.
  for (const id of ["mute", "volume"]) el(id).disabled = !sound;
  paintTitle();
  el("info").textContent = tr("editor.info", {
    // A dash rather than zero while the walk is still counting them: "無劣化
    //点: 0" about a recording with three thousand of them is worse than
    // saying nothing.
    points: walked() ? src.points.length : "—",
    w: src.width,
    h: src.height,
    fps: src.fps.toFixed(2),
    flags: flags.join(" "),
    audio: sound
      ? tr("editor.infoAudioYes") + (sound.channels ? ` (${chLabel(sound.channels)})` : "")
      : tr("editor.infoAudioNo"),
    codec: src.codec,
    unusable: src.unusable_points ? tr("editor.infoUnusable", { n: src.unusable_points }) : "",
  });
}

/// Load `picked` into the editor, putting `saved` back where there is any.
///
/// `saved` is what [`captureEdit`] handed the clip list the last time this
/// recording left the editor. Restoring it is what makes the list a place
/// you can go back to: cuts and marks belong to the clip, not to the one
/// session that happened to be looking at it.
///
/// The sidecar marks are read only on a first visit. On a return the list
/// already holds marks that have been worked on, and re-reading the file
/// beside the recording would add its own on top of them. The disc's own
/// chapter points are put down under the same rule, and only where there was
/// no list beside the recording: a `.keyframe` file is somebody's answer,
/// and the disc's is the answer when nobody has given one.
/// Counts opens, so that one overtaken by the next can tell. See `openPath`.
let openGen = 0;
/// The recording the engine answers `preview` out of: the last one whose walk
/// came back (`open_source`), which is the next row's while the row before
/// it is still on screen. See `selEndExact`.
let engineOn = null;
/// The head a first visit's mark files were read on before the walk, while
/// the walk's answer is still to come; null otherwise. See `recountEarly`.
let recountHead = null;
/// What the recording up in the window had when the open on its way in
/// started (`openPath`), until that open has replaced `src` or failed; null
/// otherwise.
let outlineLeft = null;
/// The name the list gives the row on its way in, put in the header once its
/// recording is up. Kept here rather than in `openPath`'s own hands so that a
/// rename in the list while that open is still waiting reaches it (see
/// `clip-renamed`).
let arrivingName = null;

async function openPath(picked, saved, side, name, chapters, dropPids, detected, plays, ranTo) {
  jlog(`openPath ${picked}`);
  // A part of a divided row that has not been in here yet arrives with its
  // cuts and nothing else, and everything a first visit does is still owed:
  // the files beside the recording, the disc's tracks. See `divideRows` in
  // app.js.
  const first = !saved || !!saved.fresh;
  if (!picked) return;
  // What the recording up in the window had, put back where this open fails
  // before its own recording is up: see the `catch` below. Taken before any
  // of it is set for this row. Where an open is already on its way in and
  // has not replaced `src` yet -- a second row double-clicked during the
  // first's outline -- these are already that row's, not the recording's
  // that is up, and that open's own snapshot is the one to put back.
  const left = outlineLeft || {
    sideBase, discChapters, chaptersDue, marksDue, filesDue, playsDue, unplayedCuts, walkFailed, recountHead,
  };
  outlineLeft = left;
  // Whether this open has put its own recording up (`src = outline` below).
  // Asked by the `catch` rather than whether `src` is on this path: two rows
  // can be the one recording under two names, and a failed open of the
  // second kept the second's name over the first's marks.
  let replaced = false;
  filesDue = first || !!(saved && saved.filesDue);
  marksDue = filesDue;
  // The playlist's cuts, where the list still owes them: on a first visit,
  // or on one after a first visit left before its walk had landed.
  playsDue = Array.isArray(plays) && plays.length > 0 && (first || !!(saved && saved.playsDue));
  // Which of the row's cuts the playlist made, whoever made them.
  unplayedCuts =
    saved && Array.isArray(saved.unplayed) ? saved.unplayed.map((c) => ({ a: c.a, b: c.b })) : [];
  // A second row can be sent while this one is still coming up. Everything
  // below the first wait writes the window's state, so an open that has been
  // overtaken stops at the next one rather than finishing on top of the row
  // that replaced it -- reading that row's mark files a second time,
  // settling its cuts as what it arrived with, or pointing the engine back
  // at this recording.
  const gen = ++openGen;
  const overtaken = () => gen !== openGen;
  walkFailed = null;
  recountHead = null;
  heldSel = null;
  // Whatever is moving the playhead is moving it through the row being left.
  // Playback went on sounding the last recording and putting its pictures
  // and instants into this one's timeline until the first picture below
  // happened to stop it -- and not at all where the open failed.
  if (playing) stopPlay(false);
  endScroll(false);
  // A step still waiting behind the picture in flight is an instant on the
  // last recording's timeline: run once that picture is dropped, it moved
  // this one's playhead off the place the row was left at. See `runScrub`.
  scrubPending = null;
  // The track panel is the last recording's: its boxes switch streams off by
  // that recording's numbers, and ticked now they would land on this one.
  el("tracks-modal").hidden = true;
  const was = src ? src.path : null;
  // Given to the title with the recording it names, below: put there now,
  // a language switch during the open wrote this row's name in front of the
  // last recording's path.
  const named = name || null;
  arrivingName = named;
  sideBase = side || picked.replace(/\.[^./\\]*$/, "");
  // Held for the menu, which can put them down again after they have been
  // cleared -- and for the ordinary way in, a few lines below, where they
  // fill a timeline no file beside the recording had anything to say about.
  discChapters = chapters || [];
  // Owed on a first visit, and on the visit after one that was left early.
  chaptersDue = (!saved || !!saved.chaptersDue) && discChapters.length > 0;
  el("title").textContent = tr("editor.analysing");
  el("title").removeAttribute("title");
  // The band comes up out of the markup saying 「ファイルを開いてください」,
  // which stops being true here rather than when `src` lands. Drawn now
  // rather than scheduled: on a first open `src` is still null when the
  // timer fires, which answers 「ファイルを開いてください」 again, and a busy
  // machine put the next redraw off until the read was over.
  inbound = true;
  clearTimeout(planTimer);
  planRun++;
  planSettled();
  paintPlanReading();
  // Its last line is the plan of the recording being left.
  showPlanHelp(false);
  let exact = null;
  try {
    // The container's own answer first, which costs one open. It has
    // everything this window draws with except where the access points are --
    // the length, the picture size, the sound, the clock -- so the timeline,
    // the scrubber and the cards can all be up while the walk that finds the
    // points is still reading the recording. That walk is a second a
    // gigabyte, and over a share it is the difference between a window you
    // can work in and half a minute of its own name.
    //
    // `open_source` is the same question asked properly, and it is started
    // here and picked up at the end of this: everything between is set up
    // that does not depend on the answer.
    // With the play items where their cuts are owed: they come back put
    // on the pictures the walk finds (`unplayed`; see `applyPlays`).
    exact = invoke("open_source", { path: picked, plays: playsDue ? plays : [] });
    // A failure has to be somebody's, or the promise is unhandled and the
    // window gets a console error instead of a message. Answered again below.
    exact.then(
      () => (engineOn = picked),
      () => {},
    );
    const outline = await invoke("open_outline", { path: picked });
    if (overtaken()) return;
    // The disc's choice of tracks, when this is a first visit to a recording
    // off one (see below). Asked here, before anything of the row being left
    // is replaced, rather than half way through replacing it: in that wait
    // the cuts were already this row's while the timeline, the selection and
    // the playhead were still the last one's, and a Del or a K pressed then
    // put the last recording's selection or instant onto this one.
    let listed = null;
    if (first && dropPids && dropPids.length) {
      try {
        listed = await invoke("tracks", { path: picked });
      } catch (e) {
        jlog(`tracks for the disc's choice: ${e}`);
      }
      if (overtaken()) return;
    }
    // A ✂ made on the row on screen while this one was on its way, still
    // asking the stage: landed first, as a row switch waits for one made
    // before it was asked for (the `editor-open` handler), and within the
    // same bound. Replaced under it, the Del was gone.
    if (cutting && showingLeft()) {
      await cutsLanded();
      if (overtaken()) return;
    }
    // A report of the row on screen still waiting on its debounce (`sync`):
    // sent now, under that row, since from here `captureEdit` sends nothing
    // until this row is up, and a cut made in the last 150 ms of a hang was
    // lost.
    if (syncTimer && showingLeft() && !leaving) {
      clearTimeout(syncTimer);
      syncTimer = null;
      const state = captureEdit();
      if (state) tell("editor-state", state);
    }
    // And one that has not landed in that time: it cuts nothing now (`exactEnd`), and OK on this row
    // must not wait for its answer, as where a row switch gives up on one
    // (the `editor-open` handler).
    if (cutting) {
      letCutGo();
      cutSaid();
    }
    src = outline;
    replaced = true;
    shownId = editId;
    shownGen = gen;
    outlineLeft = null;
    // A recording that did not come off a disc brings its own chapters, if
    // its container has any, and they are owed on the same terms a disc's
    // are: on a first visit, and on the visit after one left early.
    if (!discChapters.length && Array.isArray(src.chapters) && src.chapters.length) {
      discChapters = src.chapters.filter((c) => Number.isFinite(c));
      chaptersDue = (!saved || !!saved.chaptersDue) && discChapters.length > 0;
    }
    shownName = arrivingName;
    inbound = false;
    tailSrc = null;
    // Nothing the pass over the last recording made is this one's. Its held
    // pictures are still what `hover_thumb` answers from until this one's
    // walk lands -- a drag during the walk put the last recording's pictures
    // on the stage, the hover box and the cards -- and its scenes are what
    // `scene_search` still reads. `prepare` sets all of it again at the end.
    warmed = false;
    held = false;
    scenes = [];
    el("prev-scene").disabled = true;
    el("next-scene").disabled = true;
    // The cards' pictures are kept by the mark's time, and a mark at the same
    // time on this recording is a different picture.
    cardThumbs.clear();
    cardGuesses.clear();
    cardsShown = [];
    // And anything still on its way about the last recording: a strip's
    // pictures landing after `forgetGlances` below were kept as this one's,
    // and a magnifier's picture put `zoomShown` back on the old frame.
    previewToken++;
    // ...and a held picture a drag asked for in the wait (`paintFast`).
    hoverToken++;
    // And a step asked for during the wait above, which is on the last
    // recording's timeline too (`scrubPending` was let go of before it).
    scrubPending = null;
    stripToken++;
    subsToken++;
    meterToken++;
    zoomToken++;
    // The last recording's picture shape is no measure for this one's: the
    // corners were drawn on it until this one's first picture had loaded.
    pictureSize = null;
    paintSourceInfo();
    // A track number is only the same track on the same recording; see
    // `paintSubsPicker`, which keeps one only across a reopen. Another
    // recording numbers its streams alike more often than not, and kept by
    // number the track stayed on from row to row.
    if (was !== picked) subsId = null;
    paintSubsPicker();
    // In order and apart, as every edit made in here leaves them: a project
    // file written by hand can hold them any way round, and `rebuildTimeline`
    // walks them in order -- a cut listed after a later one was left out of
    // the timeline while the list, which normalises, wrote it out.
    cuts = saved ? normalise(saved.cuts) : [];
    past = [];
    undone = [];
    keyframes = saved ? saved.keyframes.slice().sort((x, y) => x - y) : [];
    activeKey = saved ? saved.activeKey : null;
    pickedKeys = [];
    cmBlocks = saved ? saved.cmBlocks || [] : [];
    // What the two flat detections found against this recording, where this
    // row has been in here before or came out of a project file. Emptied
    // otherwise: whatever is on the timeline now was detected against the
    // recording before this one. Either way the cache is read below, which is
    // where a first visit gets what the list's lanes have already found.
    flatRuns = saved && Array.isArray(saved.flatRuns) ? saved.flatRuns : [];
    cmSummary = saved ? saved.cmNote || "" : "";
    cmFinding = saved ? saved.cmFinding || null : null;
    detectedWith = { cm: null, blank: null, quiet: null };
    takeDetected(saved && saved.detectedWith);
    // And what the list knows, now rather than once the walk is over: until
    // then the button was still painted for the row being left, and the
    // keys asked this row's question without the list's half of the answer.
    takeListDetected(detected);
    paintDetectCm();
    // A row that has been in here before brings back what it opened with the
    // first time: the file beside the recording is read on a first visit
    // only, and a detection can arrive at any visit after it.
    markFileKind = saved ? saved.markFileKind || null : null;
    dropStreams = saved ? (saved.dropStreams || []).slice() : [];
    poster = saved && Number.isFinite(saved.poster) ? saved.poster : null;
    partCuts = saved && saved.fresh && Array.isArray(saved.partCuts) ? saved.partCuts : [];
    // What the disc's playlist left out, where the list has already cut it
    // (`takePlays` in app.js); this visit may cut it itself below.
    playsCut =
      saved && saved.fresh && Array.isArray(saved.unplayed)
        ? saved.unplayed.map((c) => ({ a: c.a, b: c.b }))
        : [];
    trackList = null;
    // A first visit to a recording that came off a disc starts from the
    // answer given when the disc was read. That answer is in PIDs, because it
    // was given before anything was open; here something is, so it becomes
    // what the rest of this window speaks in -- and from now on this window's
    // answer is the one that counts.
    //
    // A PID can name more than one stream. A Blu-ray's lossless sound arrives
    // as a TrueHD track with an AC-3 track folded into it, both on the one
    // PID and both handed over separately, so switching that track off has to
    // switch off both halves of it.
    if (listed) {
      trackList = listed;
      dropStreams = trackList
        .filter((k) => k.optional && dropPids.includes(k.pid))
        .map((k) => k.index);
    }
    paintTrackButton();
    // Said again now the tracks are settled: the line above was drawn before
    // the disc's answer had been turned into stream indices, and which track
    // it speaks for depends on that.
    paintSourceInfo();
    stripCache = null;
    stripShots = [];
    forgetGlances();
    shownTime = -1;
    // Another recording: what the meter and the magnifier are holding is
    // about the one before it.
    meterSilent();
    // And so is the sound's outline. Asked for again once the walk is in.
    forgetWave();
    zoomShown = null;
    hideHover();
    // What the line under the strip says is about a recording that has been
    // read through, so on the way into another one it is about the wrong
    // recording. `prepare` writes it again on the far side of the walk.
    showWarm("");
    rebuildTimeline();
    paintHistory();
    showCmNote(cmSummary);
    renderKeyframes();
    // Opened with nothing selected. The whole recording used to be, and the
    // one thing a selection of all of it is good for is a Del that leaves
    // nothing to write -- which `cutSelection` refuses. A row saved with the
    // whole of it selected, by a version that opened that way, comes back
    // the same as a fresh one.
    selA = !first ? Math.min(saved.selA, outDur) : 0;
    selB = !first ? Math.min(saved.selB, outDur) : outDur;
    selGone = first || !!saved.selGone || (selA <= 0 && selB >= outDur - 1e-9);
    selArrived = { selA, selB, selGone };
    rawEdges = [];
    rawKept = { cuts: normalise(cuts), keys: keyframes.slice(), at: null, poster };
    rejoined = false;
    const measured = !first && Number.isFinite(saved.selOutline) ? saved.selOutline : null;
    selFrom = { selA, selB, selGone, outline: measured };
    // Set on an outline: moved onto its pictures when the walk lands, as a
    // selection made during this walk is (`pointsArrived`).
    if (measured !== null) selArrived = null;
    // And the playhead, which the picture below puts on its frame: until
    // then it was the last recording's instant, and a mark or a cover set in
    // the wait for the files beside the recording landed there.
    playhead = outToSrc(clamp(srcToOutSeam(!first ? saved.playhead : 0), 0, lastStop()));
    const num = (v) => (Number.isFinite(v) ? v : null);
    heldSel =
      !first && !(src.duration > 0) && num(saved.selA) !== null && num(saved.selB) !== null
        ? {
            selA: saved.selA,
            selB: saved.selB,
            selGone: !!saved.selGone,
            playhead: num(saved.playhead),
            sel: { selA, selB, selGone },
            at: playhead,
          }
        : null;
    el("status").textContent = "";
    // What the row arrived with, said now as well as once the open is over.
    // The timeline is reported to the list while the walk is still reading
    // (`renderKeyframes` -> `sync`), and against the empty mark a fresh window
    // starts with, that report called a row nobody had touched an edited one:
    // a second visit to a row was enough to badge it 編集済み for good.
    settleMark();
    // The files beside the recording, before the walk rather than after it.
    // Their numbers count pictures from the recording's first one, so what
    // they need is the head -- and the outline now says where that is, read
    // off the front of the file. So the marks are on the timeline and the
    // list of them is on the left while the walk is still reading, which on a
    // recording over a share is most of a minute of having them. See
    // `headTime` and `smartcut_core::first_picture`.
    //
    // A recording whose opening held no picture to find is the case the head
    // is unknown for. Its marks would land the second or so early that the
    // clock's own zero puts them, so that one waits for the walk after all.
    //
    // A disc title whose playlist's cuts this visit still owes (`playsDue`)
    // reads them here too. Its cuts go down after the walk (`applyPlays`),
    // which puts what was read onto their ends -- a Trim line's ends and the
    // marks half a frame off them, as `readTrimFile` and `readKeyframeFile`
    // do for files read on top of them. Left until after the walk instead,
    // the files of a visit left before it landed -- the next row opened at
    // once -- were never read, on that visit or any later one: the row came
    // back without its Trim line, and the disc's chapters in its place. And
    // a cut made during the walk was replaced by the line when it arrived.
    //
    // And one whose container states no length (an outline of 0 s): there
    // is no timeline to read them onto before the walk -- every mark was
    // past the end and dropped, a Trim line cut nothing -- and as `early`
    // they were not read again after it, so the row came up without them.
    const early = filesDue && src.points.length === 0 && src.head !== null && src.duration > 0;
    const moves = playheadMoves;
    let marks = false;
    // What the timeline held before the files were read, and the head they
    // were counted from, for the one case the walk answers differently: see
    // `recountEarly`.
    let readEarly = null;
    // The row's cuts before the files and after them, where the playlist's
    // cuts go down later: which of those the playlist made is counted
    // against what the row arrived with and what the hand cut, not against
    // a Trim line that has them in it already (`unplayedCuts`). See
    // `applyPlays`.
    let filed = null;
    if (early) {
      const before = {
        head: headTime(),
        duration: src.duration,
        cuts: cuts.map((c) => ({ a: c.a, b: c.b })),
        keyframes: keyframes.slice(),
        activeKey,
        selA,
        selB,
        selGone,
        outDur,
      };
      marks = await settle(() => loadMarkFiles());
      if (!overtaken()) filesDue = false;
      if (marks && (markFileKind === "keyframe" || markFileKind === "trim")) readEarly = before;
      if (playsDue) filed = { before, after: cuts.map((c) => ({ a: c.a, b: c.b })) };
    }
    recountHead = readEarly && !overtaken() ? readEarly.head : null;
    if (overtaken()) return;
    // Still refused until the playlist's cuts are down: a line written in
    // that wait is the row without them.
    if (early && !playsDue) marksDue = false;
    // A file beside the recording has answered for the chapters: said now
    // rather than after the walk, or an OK during it left the row owing them,
    // and the next visit put them down on top of the file's marks.
    if (marks) chaptersDue = false;
    // Everything the row being left had is replaced by now.
    swapping = false;
    // A lane's answer that arrived while it was not, onto this row's timeline
    // as though it had arrived now.
    const late = lateFlat;
    lateFlat = [];
    for (const said of late) if (said.id === editId) takeFlatFound(said);
    paintDetectCm();
    paintDetectFlat();
    // Not back to where the row opens from a place the playhead was moved to
    // while the files were read: a share taking its time over a `.keyframe`,
    // the editor jumped to the start under the hand.
    const still = playheadMoves === moves;
    if (still) await showFrame(!first ? saved.playhead : 0);
    else await showFrame(playhead, true);
    if (overtaken()) return;
    // Where the row put the playhead, which is on the walk's clock as its
    // cuts are: not moved when the walk lands unless a hand moved it -- and
    // then the one saved rather than its image, which the outline's end (a
    // dropped copy sooner) can have clamped.
    if (rawKept && still) {
      rawKept.at = playhead;
      rawKept.was = !first && Number.isFinite(saved.playhead) ? saved.playhead : playhead;
    }
    schedulePlan();
    // And now the walk, which has been running behind all of the above.
    // Everything on screen is right without it; what it adds is exactness --
    // where a cut is free, how the strip divides, and a stage picture that is
    // the frame asked for rather than the nearest one a container seek could
    // find.
    await pointsArrived(exact, picked, ranTo);
    if (overtaken()) return;
    if (readEarly) await recountEarly(readEarly);
    if (overtaken()) return;
    // Read again on the walk's head, with nothing done by hand since.
    if (filed && !touched()) filed.after = cuts.map((c) => ({ a: c.a, b: c.b }));
    // What a disc title's playlist leaves out, where the list has not cut
    // it yet: on the walk's clock and length, as the list would have. On a
    // visit after one left before its walk landed, all of it is the
    // playlist's: what that visit sent holds the files it read before the
    // walk, a Trim line with these cuts in it among them, and counted
    // against that they were nobody's -- chapters at their joins.
    if (playsDue) await settle(() => applyPlays(plays, filed ? arrivedCuts(filed) : first ? cuts : []));
    if (overtaken()) return;
    playsDue = false;
    if (filesDue && !early) marks = await settle(() => loadMarkFiles());
    if (overtaken()) return;
    filesDue = false;
    marksDue = false;
    // The disc's own chapters, which fill a timeline no file beside the
    // recording had anything to say about. Left until here either way: they
    // arrive on the stream's own clock and are dropped rather than clamped
    // where they fall outside the material, which is a question for the walk.
    if (chaptersDue && !marks) await settle(() => applyDiscChapters(discChapters));
    if (overtaken()) return;
    chaptersDue = false;
    // Whatever the recording came up with -- what was saved for this row, the
    // file beside it, the disc's chapters -- is what leaving compares against.
    // Said again here because a row that arrives with its own edit settles
    // nothing on the way in. See `arrivedAs`.
    // What the clip list's lane has already found, if it has been over this
    // recording. Marks only on a first visit: a row coming back brings its
    // own marks with it, and putting these down again would undo a Del.
    await settle(() => loadFlatCached(first));
    if (overtaken()) return;
    settleMark();
    // The playlist's cuts came with the row; 取消 takes them back.
    if (playsCut.length) undoablePlays();
    // OK and the rest wait for it, as for a ✂ still asking the stage. IN and
    // OUT after it: they were counted on the timeline it is about to correct.
    if (rawEdges.length) {
      whileCutting(edgesLanded().then(() => (overtaken() ? undefined : endsArrived())), true);
    } else endsArrived();
    // The waveform once the pictures pass is over, not beside it: that pass
    // reads every packet and outlines the sound on the way past, so what is
    // asked for then is nearly always already kept. Asked beside it, the
    // outline was a second read of the whole recording.
    const waveGen0 = openGen;
    prepare().then(() => {
      if (waveGen0 === openGen) askWave();
    });
    // Asked again now that the open is over. Everything above schedules the
    // plan while this window is still `opening`, and a plan asked for then is
    // answered with 「読み込み中」 and nothing else -- which is the honest
    // answer at the time, and the last one the panel would ever get: the walk
    // has already landed, so nothing further is coming to ask on its behalf.
    // The wait between them is a picture decode, so whether the panel settled
    // came down to whether that decode beat a 120 ms timer, and on a 1440x1080
    // recording in a wide window it did not.
    schedulePlan();
    wholeGen = gen;
  } catch (e) {
    if (overtaken()) return;
    // The header names the recording still up, where one is: the one before
    // this, if the outline never came (the window goes on as its row; see the
    // `editor-open` handler), or this one, if the walk is what failed. Left
    // blank, the window showed a recording under no name beside a line about
    // another one.
    if (src) paintTitle();
    else {
      el("title").textContent = "";
      el("title").removeAttribute("title");
    }
    // And the timeline and the counter, which are drawn for a recording once
    // its open gets past reading the files beside it: one overtaken in that
    // wait -- a first visit, the next row double-clicked straight after --
    // left the recording up under the last one's picture count until
    // something else drew them.
    if (src) {
      draw();
      updateReadouts();
    }
    el("status").textContent = tr("editor.openFailed", { e });
    // Nothing is being read any more; the band says what is open, if anything.
    // Not by asking for a plan where this recording is up and was never
    // walked -- the walk is what failed, usually (`pointsArrived`) -- since
    // that plan finds `src` unwalked and puts 「読み込み中」 back for good.
    inbound = false;
    // The outline never came, so the window still holds the last recording,
    // its marks and its cuts -- under this row's name. Ctrl+H then wrote the
    // last recording's marks over this row's `.keyframe`, and 録画のチャプター
    // put this row's chapters onto the last recording. Both go back to the
    // recording that is up, and so does what was owed it: a first visit that
    // failed left Ctrl+H refused on the last recording as 「まだ読み込んでいない」,
    // and a last recording whose own walk had failed lost that failure.
    if (!replaced) {
      ({ sideBase, discChapters, chaptersDue, marksDue, filesDue, playsDue, unplayedCuts, walkFailed, recountHead } =
        left);
      if (exact) engineBack(exact, gen);
    }
    outlineLeft = null;
    if (src && src.path === picked && !walked()) {
      walkFailed = e;
      clearTimeout(planTimer);
      planRun++;
      planSettled();
      el("plan-text").textContent = tr("plan.failed", { e });
    } else {
      // A last recording whose own walk failed says so again here, by its
      // `walkFailed` put back above: the plan reads it.
      schedulePlan();
    }
    throw e;
  }
}

/// The engine back on the recording up in the window, where the open `gen`
/// failed before its own was up but its walk (`exact`) came back all the
/// same: a share that dropped for a moment. Left on the other recording, the
/// stage went on showing that one's pictures under this row's name.
async function engineBack(exact, gen) {
  const up = src;
  try {
    await exact;
    if (gen !== openGen || src !== up || !walked() || engineOn === up.path) return;
    await invoke("open_source", { path: up.path, plays: [] });
    if (gen !== openGen || src !== up) return;
    engineOn = up.path;
    // Shown and held since, they are the other recording's.
    previewToken++;
    forgetGlances();
    prepare();
  } catch (e) {
    jlog(`engineBack: ${e}`);
  }
}

/// Where the walk found the recording to be recordings of one channel joined
/// end to end whose clock steps back at every join, that the outline `old`
/// read on the clock the file states: a time on that clock, on the walk's
/// (`full`). Per join the backend gives the stretch of the joined clock the
/// stated one does not reach (`cat_moves`): for a join whose overlap the walk
/// drops, the hole it leaves where the copy before the join is left out (the
/// stated clock is the broadcast's own and holds the overlap once); for one
/// it keeps whole (no time and offset table, or one that does not agree),
/// how far the stated clock steps back there. Either way a time at or past a
/// stretch's start is a time that far on. `null` for every other walk -- one
/// whose clock leaps forward at a join among them, which the backend leaves
/// empty.
function rejoinedOnto(old, full) {
  if (!old || !full || old.joined !== false || full.joined !== true) return null;
  const moves = (Array.isArray(full.cat_moves) ? full.cat_moves : [])
    .filter((r) => Array.isArray(r) && Number.isFinite(r[0]) && Number.isFinite(r[1]) && r[1] > r[0])
    .sort((x, y) => x[0] - y[0]);
  if (!moves.length) return null;
  const end = old.duration;
  return (t) => {
    if (!Number.isFinite(t)) return t;
    // The end of the outline is the end of the recording.
    if (end > 0 && t >= end - 1e-6) return Math.max(t, full.duration);
    let at = t;
    for (const [a, b] of moves) if (at >= a - 1e-9) at += b - a;
    return at;
  };
}

/// Take the walk's answer when it lands, and redraw what only it can settle.
///
/// The cuts are not touched. They are times, and they were times before this;
/// what changes is that the timeline now knows which of those times are free
/// and can snap to them. A cut made during the wait is a cut at the instant
/// it was made -- the planner clamps it to an access point when the output is
/// written, exactly as it would for one made after.
///
/// `picked` is checked against what came back because a second recording can
/// be opened in this window while the first one's walk is still running, and
/// the answer then belongs to nobody.
async function pointsArrived(exact, picked, ranTo) {
  const gen = openGen;
  let full;
  try {
    full = await exact;
  } catch (e) {
    // Overtaken: the backend fails a walk another open has replaced ("another
    // recording was opened in the meantime"), and that is no news about the
    // row now up -- written here, it stood on that row's status line.
    if (gen !== openGen) throw e;
    // The walk is where a recording that cannot be read says so. The outline
    // opened it, so this is rare -- a file removed under the window, a disc
    // ejected -- but it is not a window to go on cutting in.
    el("status").textContent = tr("editor.openFailed", { e });
    // And the band stops saying it is reading.
    if (src && src.path === picked) {
      walkFailed = e;
      clearTimeout(planTimer);
      planRun++;
      planSettled();
      el("plan-text").textContent = tr("plan.failed", { e });
    }
    throw e;
  }
  // Nor under another open: two rows of one recording (a division) switched
  // as the first walk lands are the same path, and the path alone let that
  // walk land on the second row's timeline.
  if (gen !== openGen || !src || src.path !== picked) return;
  // What the row came back with, where the outline could not hold it
  // (`heldSel`): put back now there is a timeline, unless the wait moved it.
  const held = heldSel;
  heldSel = null;
  const heldKept =
    held !== null &&
    selA === held.sel.selA &&
    selB === held.sel.selB &&
    selGone === held.sel.selGone;
  // A file the walk found to be recordings of one channel joined end to
  // end, each overlapping the next, which the outline read on the clock it
  // states -- the broadcast's own, the overlaps once: the walk reads it on
  // one clock with each overlap a hole, and what was put down during the
  // walk goes onto that clock (`rejoinedOnto`). Left on the stated clock, a
  // cut made during the walk on a picture after a join took the picture as
  // far before it as the overlap was long, and every mark went with it.
  const move = rejoinedOnto(src, full);
  const unmoved = move && rawKept && rawKept.at !== null && playhead === rawKept.at;
  const at =
    held !== null && held.playhead !== null && playhead === held.at
      ? held.playhead
      : unmoved
        ? rawKept.was
        : move
          ? move(playhead)
          : playhead;
  // IN and OUT are places on the output, which starts at the first picture
  // (`headTime`): where the walk puts that somewhere other than the outline
  // did -- a recorder's clip whose map starts half a second after its first
  // key picture -- a selection made during the walk stood that far along on
  // other pictures once it landed, and so did the history's. Kept on their
  // pictures, as `applyPlays` keeps them.
  //
  // And so where the walk brings a recorder's seams with clock nobody writes
  // (`unwritten`, which the outline never has): the output closes over them
  // (`rebuildTimeline`), and an IN or OUT past the first stood the length of
  // every hole before it further on, over other pictures, with the head where
  // it was.
  const head1 = full.points && full.points.length ? full.points[0] : (full.head ?? 0);
  const holes = (s) => JSON.stringify(Array.isArray(s.unwritten) ? s.unwritten : []);
  // Not the selection the row came back with (`selArrived`), which is on
  // this walk's timeline already: moved too, it went the head's difference
  // the other way at every visit after the first -- 15 frames earlier on a
  // recorder's clip whose map starts late -- and a Del took other pictures.
  //
  // Each end on its own: I pressed during the walk of a row that came back
  // with its OUT moves IN and leaves that OUT where it was (`setIn`), and
  // moved with the IN, the OUT went the head's difference the wrong way.
  const kept = (s, k) =>
    selArrived !== null && !selArrived.selGone && !s.selGone && s[k] === selArrived[k];
  // Not one on the start or the end, which is the start or the end the walk
  // finds (`selEnds`), as below for OUT and in `stepsAtEnd`.
  const endsOf = (s) => {
    const was = selEnds(s);
    const e = move ? { a: was.a === null ? null : move(was.a), b: was.b === null ? null : move(was.b) } : was;
    const a = kept(s, "selA") && e.a !== null;
    const b = kept(s, "selB") && e.b !== null;
    return a && b ? null : { e, a: a ? s.selA : null, b: b ? s.selB : null };
  };
  // An end it came back with stays as it is, the other goes onto its picture;
  // on the timeline as it is now, which for a step is that step's own.
  const placed = (p) => {
    const s = selOnto(p.e);
    if (p.a === null && p.b === null) return s;
    const a = p.a !== null ? Math.min(p.a, outDur) : s.a;
    const b = p.b !== null ? Math.min(p.b, outDur) : s.b;
    return b < a - 1e-9 ? { a, b: a, gone: true } : { a, b, gone: false };
  };
  const pinned =
    Math.abs(head1 - headTime()) >= 1e-6 || holes(full) !== holes(src)
      ? {
          live: selGone ? null : endsOf({ selA, selB, selGone }),
          steps: past
            .concat(undone)
            .map((step) => ({ step, p: onCuts(step.cuts, () => endsOf(step)) }))
            .filter(({ p }) => p !== null),
        }
      : null;
  // A step of the history whose OUT stood on the end of its own timeline,
  // which is the end the walk found as much as the live OUT below is: put
  // back by 取消 at the old end, it was a frame short of the last picture
  // again and a Del left the pictures past it in the output. Measured as
  // `rebuildTimeline` measures, against whichever `src` is in hand.
  const keptLength = (list) => {
    let pos = headTime();
    let n = 0;
    for (const c of list) {
      const a = Math.min(c.a, src.duration);
      if (a > pos + 1e-6) n += a - pos;
      pos = Math.max(pos, c.b);
    }
    return pos < src.duration - 1e-6 ? n + src.duration - pos : n;
  };
  let stepsAtEnd = [];
  // Before the cuts below are moved: which steps ran to their end is asked
  // on the timeline they were made on.
  const endSteps = past.concat(undone).filter((step) => step.selB >= keptLength(step.cuts) - 1e-9);
  if (move) {
    // Moved, not edited: a row nobody had worked on stays one.
    const was = touched();
    const kept = rawKept ? rawKept.cuts : [];
    const had = rawKept ? rawKept.keys : [];
    const ontoCuts = (list) => {
      const own = cutsBeyond(list, kept);
      return normalise(cutsBeyond(list, own).concat(own.map((c) => ({ a: move(c.a), b: move(c.b) }))));
    };
    const ontoKey = (t) => (t === null || had.some((h) => Math.abs(h - t) < 1e-9) ? t : move(t));
    const ontoKeys = (list) => list.map(ontoKey).sort((x, y) => x - y);
    cuts = ontoCuts(cuts);
    keyframes = ontoKeys(keyframes);
    activeKey = ontoKey(activeKey);
    pickedKeys = pickedKeys.map(ontoKey);
    // And the cover, where one was chosen during the walk: the one the row
    // came back with is on the walked clock already.
    if (poster !== null && (!rawKept || poster !== rawKept.poster)) poster = move(poster);
    for (const step of past.concat(undone)) {
      step.cuts = ontoCuts(step.cuts);
      step.keyframes = ontoKeys(step.keyframes);
      step.activeKey = ontoKey(step.activeKey);
    }
    playhead = at;
    settleUnlessTouched(was);
  }
  // A cut that ran to the end the container gave runs to the end the walk
  // found. The walk can find the recording longer -- the last packets past
  // what the header said -- and a Trim line read before it had cut the tail
  // to the old end, which left the frames beyond it in the cut.
  //
  // Only a cut that ends there, and only where the container gave an end.
  // A container that states no length -- a .webm a browser recorded, an
  // .mkv written down a pipe or cut short, a recorder's clip whose clock
  // restarts -- has an outline of 0 s, and every cut a row came back with
  // ends past that: each one ran to the end once the walk landed, and the
  // output lost everything after the first cut's start. A cut that ends
  // past the old end was made on a walked timeline, where it is right.
  const atOldEnd = (c) => Math.abs(c.b - src.duration) < 1e-6;
  if (src.duration > 0 && full.duration > src.duration + 1e-6) {
    stepsAtEnd = endSteps;
    for (const c of cuts) if (atOldEnd(c)) c.b = full.duration;
    // And what a part of a divided row cuts away, which a Trim line read
    // below is merged with: left at the old end, it gave the tail back.
    for (const c of partCuts) if (atOldEnd(c)) c.b = full.duration;
    // And in the history, whose steps are copies: a cut to the end made
    // during the walk and stepped back to afterwards (a second cut made
    // during the walk, then 取消) came back ending at the old end, and the
    // pictures past it were written.
    for (const step of past.concat(undone)) {
      for (const c of step.cuts) if (atOldEnd(c)) c.b = full.duration;
    }
    // The same cut, not an edit -- for the reason `openPath` gives above.
    settleMark();
  }
  // And a last cut that ran to the end the LIST had read (`ranTo`, from
  // `editor-open`): a recording still being written when the list read it,
  // which has grown since. The list writes that cut run on to the new end
  // (`lastCutOn` in app.js, the maintainer's choice), so this window shows
  // it that way too -- shown ending at the old end, the grown tail looked
  // kept and was not written. Only the last cut, and only where it ends
  // there (within half a picture); a cut ending anywhere else is a cut
  // inside the recording, and a shorter recording moves nothing.
  const half = frame() / 2;
  if (Number.isFinite(ranTo) && full.duration > ranTo + half) {
    const runOn = (list) => {
      const last = list.reduce((m, c) => Math.max(m, c.b), -Infinity);
      if (!(Math.abs(last - ranTo) <= half)) return false;
      for (const c of list) if (c.b >= last - 1e-9) c.b = full.duration;
      return true;
    };
    let moved = runOn(cuts);
    runOn(partCuts);
    for (const step of past.concat(undone)) if (runOn(step.cuts)) moved = true;
    if (moved) {
      stepsAtEnd = endSteps;
      settleMark();
    }
  }
  rejoined = src.joined === false && full.joined === true;
  src = full;
  // Mark files read on another head are read again once this is over
  // (`recountEarly`); written before that, they were counted on the wrong
  // one. Refused until then, as before a first read. And on another clock.
  if (recountHead !== null && (Math.abs(headTime() - recountHead) >= 1e-6 || rejoined)) marksDue = true;
  for (const step of stepsAtEnd) step.selB = keptLength(step.cuts);
  tailSrc = null;
  // The marks that came up with the row, onto the frames they show now that
  // there are access points to count frames from. See `onFrame`.
  //
  // The same marks, not an edit, as with the cuts above: a `.keyframe` read
  // before the walk moved here by a hair, and the report `renderKeyframes`
  // sends below -- which lands while the stage picture is still decoding --
  // called the row edited, and the list's badge for that does not go away.
  if (src.pulldown) {
    const was = touched();
    const all = keyframes.map(onFrame).sort((a, b) => a - b);
    keyframes = all.filter((t, i) => i === 0 || t - all[i - 1] > frame() / 2);
    if (activeKey !== null) activeKey = onFrame(activeKey);
    pickedKeys = pickedKeys.map(onFrame);
    // And the history's, whose steps are copies: a mark put down during the
    // walk and brought back by やり直し afterwards stood half a frame off its
    // frame again, and Insert there put a second mark down beside it.
    for (const step of past.concat(undone)) {
      const keys = step.keyframes.map(onFrame).sort((a, b) => a - b);
      step.keyframes = keys.filter((t, i) => i === 0 || t - keys[i - 1] > frame() / 2);
      if (step.activeKey !== null) step.activeKey = onFrame(step.activeKey);
    }
    settleUnlessTouched(was);
  }
  // A moment after, so that it does not stand in front of the first picture
  // the stage asks for.
  setTimeout(() => learnTail(picked), 1500);
  paintSourceInfo();
  paintSubsPicker();
  // OUT on the end of the timeline as it was, which is the end: on the end
  // the walk found, as the cuts above are. Left at the old end it was no
  // longer the last picture, and a Del took the selection up to there and
  // left the pictures past it in the output.
  const toEnd = selB >= outDur - 1e-9;
  rebuildTimeline();
  selB = toEnd ? outDur : Math.min(selB, outDur);
  selA = Math.min(selA, selB);
  if (pinned) {
    for (const { step, p } of pinned.steps) {
      const s = onCuts(step.cuts, () => placed(p));
      step.selA = s.a;
      step.selB = s.b;
      if (s.gone) step.selGone = true;
    }
    if (pinned.live) {
      const s = placed(pinned.live);
      selA = s.gone ? 0 : s.a;
      selB = s.gone ? outDur : s.b;
      selGone = s.gone;
    }
  }
  if (heldKept) {
    selA = Math.min(held.selA, outDur);
    selB = Math.min(held.selB, outDur);
    selA = Math.min(selA, selB);
    selGone = held.selGone || (selA <= 0 && selB >= outDur - 1e-9);
  }
  renderKeyframes();
  stripCache = null;
  stripShots = [];
  // The pictures they hold are approximate, and there is now an exact answer
  // for every one of them.
  forgetGlances();
  shownTime = -1;
  draw();
  scheduleStrip();
  // And the plan, which had nothing to say until now: what copies and what
  // is re-encoded is entirely a question of where the access points are.
  schedulePlan();
  // The picture on the stage came from a container seek and is a second or
  // two out. Now that the points are here it can be the frame it says it is.
  await showFrame(at, true);
}

// --- scrubber pointer ---------------------------------------------------

/// How far down the canvas a press is a press on the scrubber: the keyframe
/// ticks along the top, the trough, and the IN and OUT tabs hanging under it.
///
/// The canvas is taller than that -- the scene changes, the two detections'
/// rows and the two times along the bottom are drawn on it too -- and the
/// whole of it used to seek. A press meant for the transport buttons just
/// under it, landing a few pixels short on the times, moved the playhead.
/// Those rows are read, not handled, so they take nothing, and the pointer
/// over them is not the hand that says they would.
const HIT_H = TOP + HGT + 11;
const onScrubber = (ev) => ev.offsetY < HIT_H;

/// Whether playback was running when the press on the scrubber began, and so
/// is to carry on from wherever the press let go. Held rather than stopped:
/// the drag shows the pictures it passes over, which playback would fight
/// for the stage, and letting go picks the run up again -- a nudge of the
/// scrubber while watching is a question about where to watch from, not a
/// request to stop.
let playAfterDrag = false;

track.addEventListener("mousedown", (ev) => {
  if (!src || ev.button !== 0 || outDur <= 0 || !onScrubber(ev)) return;
  playAfterDrag = playing;
  if (playing) stopPlay(false);
  const w = track.clientWidth;
  const x = ev.offsetX;
  // No tabs are drawn for a selection a cut took away, so none can be taken
  // hold of: a press on the join is a seek like anywhere else.
  // Nor for one a ✂ is about to take, still asking the stage: moved under
  // it, the ✂ dropped itself (`exactEnd`).
  const near = (t) => !selGone && !cutAsking() && Math.abs(timeToX(t, w) - x) < 8;
  dragging = near(selA) ? "in" : near(selB) ? "out" : "seek";
  // Where the selection stood before the hand closed on the tab, so that the
  // whole drag is one step in the history rather than one per pointer event.
  dragFrom = dragging === "seek" ? null : { selA, selB };
  hideHover();
  if (dragging === "seek") seekOut(xToTime(x, w));
});
window.addEventListener("mousemove", (ev) => {
  if (!dragging || !src) return;
  const rect = track.getBoundingClientRect();
  const o = xToTime(ev.clientX - rect.left, rect.width);
  // Not past the last picture: at the very end the selection is empty, and a
  // Del before the stage had answered for the tab did nothing.
  if (dragging === "in") setIn(Math.min(o, lastStop()), false);
  else if (dragging === "out") setOut(o, false);
  else {
    // Held to the last frame there is, as the keys and the wheel are: past it
    // the strip showed a frame a cut had taken away until the button came up.
    playhead = outToSrc(Math.min(o, lastStop()));
    updateReadouts();
    draw();
    paintFast(playhead);
  }
});
function endDrag() {
  if (dragging && playAfterDrag) {
    // The still the press asked for is not wanted: playback's own first
    // picture is along in a moment, and a still landing after it would be
    // read as the playhead moved by hand and stop the run again.
    previewToken++;
    playAfterDrag = false;
    startPlay();
    // Turned away -- ループ with nothing left to loop, a row on its way in --
    // and the stage is owed the picture after all.
    if (!playing) showFrame(playhead);
  } else if (dragging === "seek") showFrame(playhead);
  // The step for the drag, put down now that it is over and only if it moved
  // anything: a tab taken hold of and let go where it was is not an edit.
  if (dragFrom && (dragFrom.selA !== selA || dragFrom.selB !== selB)) {
    remember({ ...snapshot(), selA: dragFrom.selA, selB: dragFrom.selB });
    // Onto the picture the stage has there, as an end put down on a playhead
    // still moving is (`onRawPlayhead`).
    if (askable()) {
      if (dragging === "in" && selA > 0) ontoPicture("a", selA, outToSrc(selA));
      if (dragging === "out" && selB < outDur) ontoPicture("b", selB, outToSrc(selB));
    }
  }
  dragFrom = null;
  dragging = null;
}
window.addEventListener("mouseup", endDrag);
// A window that loses the pointer part way through a drag -- a native
// dialog coming up over it, Esc's "drop the changes?" among them -- never
// hears the button come up. Left as it was, the playhead went on following
// the pointer with no button held, and the next click anywhere started a run
// the drag had held. The drag ends where it stood, and a run it held stays
// stopped: whatever took the window away is what the user is looking at now.
window.addEventListener("blur", () => {
  if (!dragging) return;
  playAfterDrag = false;
  endDrag();
});

// --- transport ----------------------------------------------------------

// Holding the frame buttons keeps stepping, the way the arrow keys already do
// under the keyboard's own repeat -- a frame at a time is how you find a cut,
// and clicking sixty times to cross two seconds is not an edit, it is typing.
// The first step lands on the press, so a tap is still exactly one frame; the
// run only starts once the button has been held past the point where a tap
// would have ended, and picks up speed after a second, which is about when
// holding stops meaning "one more" and starts meaning "keep going".
//
// The steps go through `scrubTo` rather than `seekOut`: it keeps at most one
// decode in flight and always for the latest place asked for, so a repeat
// faster than the decoder moves the playhead and the film strip at the rate
// asked for instead of queueing decodes it can never catch up on. That is the
// same treatment the wheel and the arrow keys get.
//
// **A step is not asked for until the picture for the last one is up.** A
// fixed repeat was tried first and is wrong at both ends: on a fast file it
// ran the counter ahead of the stage, and on a slow one the run turned into
// the playhead sprinting while the picture and the strip stood still --
// stepping a frame at a time is for *looking* at the frames, so a run that
// outpaces the pictures has nothing left to be for. Waiting on the picture
// makes the speed the machine's answer rather than a guess, and the interval
// below is the floor under it, not the rate.
//
// Capped, all the same: a file the decoder is slow on would otherwise stop
// the run dead, and a hand still on the button is asking to keep going.
const HOLD_DELAY = 400;
const HOLD_SLOW = 130;
const HOLD_FAST = 65;
const HOLD_RAMP = 1500;
const HOLD_WAIT = 400;

const after = (ms) => new Promise((r) => setTimeout(r, ms));

function holdStep(id, dir) {
  const btn = el(id);
  let timer = null;
  let began = 0;
  // Bumped on release, so a run whose picture is still being decoded when the
  // button comes up does not schedule one more step behind it.
  let run = 0;
  const step = () => stepFrame(dir);
  const stop = () => {
    run++;
    clearTimeout(timer);
    timer = null;
  };
  const tick = async () => {
    const mine = run;
    const at = Date.now();
    step();
    await Promise.race([scrubSettled(), after(HOLD_WAIT)]);
    if (mine !== run) return;
    const gap = at - began > HOLD_RAMP ? HOLD_FAST : HOLD_SLOW;
    timer = setTimeout(tick, Math.max(0, gap - (Date.now() - at)));
  };
  btn.addEventListener("pointerdown", (ev) => {
    if (!src || ev.button !== 0) return;
    ev.preventDefault();
    if (playing) stopPlay();
    // Captured, so a finger or a pointer that wanders off the button while
    // held goes on stepping and the release is still heard here.
    btn.setPointerCapture(ev.pointerId);
    stop();
    began = Date.now();
    step();
    timer = setTimeout(tick, HOLD_DELAY);
  });
  btn.addEventListener("pointerup", stop);
  btn.addEventListener("pointercancel", stop);
  window.addEventListener("blur", stop);
}

el("go-start").addEventListener("click", () => seekOut(0));
el("go-end").addEventListener("click", () => seekOut(outDur));
holdStep("step-back", -1);
holdStep("step-fwd", 1);
el("prev-kf").addEventListener("click", () => showFrame(stepPoint(-1)));
el("next-kf").addEventListener("click", () => showFrame(stepPoint(1)));
el("goto-in").addEventListener("click", () => seekOut(selA));
el("goto-out").addEventListener("click", () => seekOut(selB));
el("set-in").addEventListener("click", () => putEnd(setIn));
el("set-out").addEventListener("click", () => putEnd(setOut));
el("prev-scene").addEventListener("click", () => toScene(-1));
el("next-scene").addEventListener("click", () => toScene(1));
el("add-key").addEventListener("click", putMark);
el("strip-step").addEventListener("change", (ev) => {
  // Hand the keyboard back, or the arrow keys would go on changing the
  // spacing instead of stepping through frames.
  ev.target.blur();
  stripCache = null;
  askStrip();
});

el("snap").addEventListener("click", () => {
  const hand = byHand();
  if (cutAsking()) behindCut(() => snapEnds(hand));
  else snapEnds(hand);
});
function snapEnds(hand) {
  // Nothing selected is nothing to put on a point.
  if (!src || outDur <= 0 || selGone) return;
  // Access points are places in the recording, so the round trip through
  // source time is the whole job.
  //
  // OUT is the last frame the selection takes, so what has to land on a
  // point is the frame after it, where the recording resumes. Put on the
  // point itself, OUT left that frame in the cut and the material resumed
  // one frame into a GOP -- a re-encode after a snap that was meant to save
  // one. A selection that runs to the end stays there.
  const a = srcToOutSeam(nearestPoint(outToSrc(selA)));
  //
  // A frame back from it is the picture before it where the pictures keep to
  // the rate. Where they do not, a frame of the average is no picture: on a
  // screen recording it was three back, and OUT there ended the keep short
  // of the point, so the last GOP was re-encoded and the pictures between
  // OUT and the point were lost from it. There OUT goes back a quarter more
  // than the closest gap -- the picture before the point is the nearer one
  // there unless it was held over two and a half gaps, and the point is
  // still next (see `onePicture`), so the selection ends on it.
  const floor = src.variable ? pictureFloor() : 0;
  const back = floor > 0 ? Math.min(frame(), floor * 1.25) : frame();
  let b = outDur;
  if (!(selB >= outDur - 1e-9 || atLastPicture(selB))) {
    let resume = srcToOutSeam(nearestPoint(outToSrc(selEnd())));
    if (resume - back <= a) resume = srcToOutSeam(nearestPoint(outToSrc(a), 1));
    b = resume - back;
  }
  if (b <= a) return;
  const from = clamp(a, 0, outDur);
  const to = clamp(b, 0, outDur);
  if (from === selA && to === selB) return;
  // A step like any other press that moves IN or OUT: this one moves both,
  // and a button that cannot be undone is a button nobody presses twice.
  remember(undefined, hand);
  selA = from;
  selB = to;
  updateReadouts();
  draw();
  scheduleStrip();
}

/// One ✂ or 範囲外を削除 at a time while `selEndExact` asks the stage, and
/// none at all if the selection or the cuts moved meanwhile.
///
/// The recording it is asking about (`src`), null where none is: a ✂ still
/// asking a stage that never answers, on a row since left (`cutsLanded` gives
/// up on it), kept every ✂ on the row after it from doing anything.
let endAsking = null;
async function exactEnd() {
  if (endAsking !== null && endAsking === src) return undefined;
  const was = [src, selA, selB, cuts];
  endAsking = src;
  try {
    const b = await selEndExact();
    const same = [src, selA, selB, cuts].every((v, i) => v === was[i]);
    return same && !selGone ? b : undefined;
  } finally {
    if (endAsking === was[0]) endAsking = null;
  }
}

/// Take the selection out of the output.
///
/// `inner` is the same cut moved one picture in at each end: the two frames
/// the marks are on stay, and everything between them goes. IN 2392 and OUT
/// 5990 then take out 2393..5989. That is the shape the hand wants where the
/// marks were put down *on* the last frame of the programme and the first
/// frame of its return -- both worth keeping -- and it saves stepping a frame
/// in from each mark by hand before cutting.
///
/// The ordinary cut snaps its ends outwards to the ends of the timeline;
/// IN..OUT is inclusive of OUT, and there is no position past the last
/// picture to put OUT at (see `atFirstPicture`). The inner cut snaps nothing:
/// its whole promise is that the two marked pictures survive it.
///
/// OUT arrives already snapped, though. `setOut` puts it on `outDur` for
/// anything within a picture and a half of the end, so that the ordinary cut
/// can reach the last picture -- and `outDur` is past the last picture, not
/// on it. Read as an end to cut up to, it would take the very frame the mark
/// is sitting on. The start of the last picture is what the mark meant.
///
/// `hand` is taken before the await below, after which `window.event` is gone
/// and a Del during a settle was taken for the recording's own marks: no undo
/// step, and counted as what the row arrived with (`remember`). Handed in
/// where the ✂ itself was queued (`askCut`).
///
/// `pressed` is `playheadMoves` when the ✂ was pressed, for `landed`.
async function cutSelection(inner, hand = byHand(), pressed = playheadMoves) {
  // A second Del straight after the first. The selection went with the
  // material; what IN and OUT were collapsed onto is the join, and taking
  // that would take the frames after it, which nobody chose.
  if (!src || selB < selA || selGone) return;
  const moves = playheadMoves;
  const from = playhead;
  // Asked again here, not only by `endsLanded`: two presses waiting on one
  // answer go on together, and the first has cut by the time the second is
  // here -- a second Ctrl+Del took the picture after the join as well.
  const had = cuts;
  if (src.variable && (!(await endsLanded(inner)) || selGone || cuts !== had)) return;
  const a = inner ? onJoin(selA + onePicture(selA), true) : atFirstPicture(selA) ? 0 : onJoin(selA, true);
  const b = inner
    ? Math.min(onJoin(selB), Math.max(0, Math.min(outDur - frame(), lastOut())))
    : atLastPicture(selB)
      ? outDur
      : src.variable
        ? await exactEnd()
        : onJoin(selEndOver());
  if (b === undefined) return;
  // A selection with nothing inside it -- two frames, or one. Taking the
  // inside out of that is taking nothing out.
  if (b - a < onePicture(selA) / 2) return;
  // All of what is left. There would be nothing to write, and nobody means
  // it: the likeliest way here is IN and OUT run out to the two ends.
  if (a <= 0 && b >= outDur - 1e-9) {
    el("status").textContent = tr("editor.cutAll");
    return;
  }
  const put = movedTo(moves, from);
  noteRawEdges(["selA", selA, inner, false], ["selB", selB, !inner, true]);
  applyCuts(cuts.concat(outRangeToSrc(a, b)), hand);
  // The material that was selected is gone and the timeline has closed over
  // it. Collapse the selection onto the join.
  // Not marked on the picture or the timeline any more: left standing on
  // the join, `[` and `]` read as a new selection nobody had made.
  const at = clamp(inner ? a : selA, 0, outDur);
  selA = at;
  selB = clamp(at + frame(), 0, outDur);
  selGone = true;
  landed(pressed, () => seekOut(keptAt(put, at)));
  if (walked() && rawEdges.length) whileCutting(edgesLanded(), true);
}

/// An end of a ✂ beside a join (`srcToOut`), as the join. The picture after
/// a cut is stored up to a tick from where the cut ends (59.94, 23.976, a
/// millisecond clock), so a ✂ from the join on left those microseconds
/// standing between the two cuts: a second join and a second mark on the
/// same picture, and with OUT on the end a timeline with no picture on it
/// where the ✂ is refused (`editor.cutAll`).
///
/// Within the cutter's slack for a key, or two of the clock's ticks: a fine
/// one's can be the longer (59.94 on 1/15360, 119.88 on 90 kHz). Where a
/// stretch begins to be taken (`opens`), up to a quarter of a picture past
/// the join: no picture begins there but the one the join is on.
function onJoin(o, opens = false) {
  if (!src || src.variable) return o;
  const slack = Math.max(2 * Math.min(src.time_base || 0, frame() / 12), frame() * 1e-3);
  const past = opens ? Math.max(slack, frame() / 4) : slack;
  const k = keeps.find((r) => o - r.at <= past && r.at - o <= slack);
  return k ? k.at : o;
}

/// Where a hand put the playhead while a ✂ waited on the stage
/// (`exactEnd`), in the recording's seconds, or null where none moved it:
/// that is where the playhead stays once the cut lands, not on the join
/// (or the head) the cut leaves it on. See `playheadMoves`. A step pressed and
/// not taken yet (`stepDue`) has moved it too: it is taken from there.
function movedTo(moves, from) {
  return playheadMoves !== moves && (stepDue || Math.abs(playhead - from) > 1e-6) ? playhead : null;
}

/// `go`, which moves the playhead for a ✂, 取消 or やり直し pressed when
/// `playheadMoves` stood at `pressed`. A step pressed after it and still
/// waiting (`stepDue`) is not put down by that move, unless something else
/// has moved the playhead since the step.
function landed(pressed, go) {
  const due = stepDue && pressed < stepDue.at && playheadMoves === stepDue.moves ? stepDue : null;
  go();
  if (due) due.moves = playheadMoves;
}

/// `put` (see `movedTo`) on the edited timeline, or `fallback` where there
/// is none or the cut took it.
function keptAt(put, fallback) {
  const o = put === null ? null : srcToOut(put);
  return o === null ? fallback : o;
}

/// The ✂ or 範囲外を削除 that is waiting on `exactEnd`, as the promise of its
/// being done; null where none is. OK waits for it. O, Del and Shift+Enter
/// in one go on a phone recording closed the window while the Del was still
/// asking the stage where OUT's picture ends, and the list kept the row
/// without the cut.
///
/// Every one still running, not only the last: a second Del pressed while
/// the first is asking is dropped at once (`exactEnd`), and taking its place
/// here let OK go on without waiting for the first.
///
/// `asks`: whether it waits on the stage at a constant rate too, which only
/// the edges of a cut already made do (`edgesLanded`).
let cutting = null;
function whileCutting(p, asks = false) {
  const all = cutting ? Promise.allSettled([cutting, p]) : p;
  cutting = all;
  const done = () => {
    if (cutting === all) {
      cutting = null;
      cutSaid();
    }
    if (heldClose) tellHold();
  };
  all.then(done, done);
  // The window's cross waits for it too (`tellHold`); only a variable-rate
  // recording's ✂ waits at all (`exactEnd`), and the others' land before
  // anything could be pressed.
  if (src && (src.variable || asks)) {
    tellHold();
    // And the list, whose run, batch and saved project would otherwise take
    // the row without the cut (`editor-cutting`, `cutLandedNow` in app.js).
    // Under the row on screen, which `editId` is not while the next row's
    // open hangs (`showingLeft`): told of the next one, the list wrote,
    // copied or divided the row the ✂ is on without it.
    if (cutTold === null && emit && !leaving) {
      cutTold = showingLeft() ? shownId : editId;
      tell("editor-cutting", { id: cutTold, pending: true });
    }
  }
  return p;
}

/// The row the list has been told a ✂ is waiting on (`whileCutting`), or
/// null.
let cutTold = null;
/// The ✂ waits are over (landed, dropped or given up on): the list told,
/// after the report that carries the cut -- sent now rather than after
/// `sync`'s debounce, which a run started in that moment would not wait for.
function cutSaid() {
  if (cutTold === null) return;
  const id = cutTold;
  cutTold = null;
  if (syncTimer) syncNow();
  // Once the report is through: a row taken out of the list took no report
  // of a ✂ it no longer waited for.
  tell("editor-cutting", { id, pending: false });
}

/// The last message to the list that is not through yet, or null.
let telling = null;
/// How many are behind it and not sent yet: the window's cross waits for
/// them (`tellHold`), as they go with the window.
let tellBehind = 0;
/// Which window this is, and how many it has sent: see `tell`.
const TOLD_BY = `${Date.now()}-${Math.random()}`;
let toldCount = 0;

/// Send the list `event` after every message before it: two events sent in
/// one breath can arrive the other way round (21 pairs of 150, measured), and
/// the list keeps what the later one says -- a ✂ on a variable-rate recording
/// that took nothing is told as waiting and as over in the same moment, and
/// the other way round the list waited on it until the window closed.
///
/// At once where nothing is on its way. Otherwise behind it, for a second at
/// most each: a send that never comes back holds up nothing for good, and
/// one that fails holds up nothing at all. Done once this one is through, or
/// given up on; never fails.
///
/// Numbered (`told`), for one given up on that arrives after all, behind
/// those sent since: the list passes it by (`overtaken` in app.js).
function tell(event, payload) {
  if (!emit) return Promise.resolve();
  const told = { by: TOLD_BY, n: ++toldCount };
  const send = () => {
    let timer = null;
    const late = new Promise((r) => (timer = setTimeout(r, 1000)));
    const sent = emit(event, { ...payload, told }).catch((e) => jlog(`${event}: ${e}`));
    return Promise.race([sent, late]).then(() => clearTimeout(timer));
  };
  const behind = telling;
  const p = behind
    ? behind.then(() => {
        tellBehind -= 1;
        return send();
      })
    : send();
  telling = p;
  p.then(() => {
    if (telling === p) telling = null;
  });
  if (behind) {
    tellBehind += 1;
    if (!heldClose) tellHold();
  }
  return p;
}

/// Until everything told so far is through (`tell`), before the window goes:
/// what is still in the queue goes with it. So does what was done on the
/// timeline while it waited, whose report is still held back (`sync`) -- not
/// for as long as the files beside the row take, which may be for good.
async function toldAll() {
  while (telling || (syncTimer && !leaving && !swapping)) {
    await (telling || new Promise((r) => setTimeout(r, 30)));
  }
}

/// The row a double-click in the list asked for while a row switch waits
/// on a ✂ (`cutsLanded` in the `editor-open` handler): the list is on that
/// row already, as in the walk's wait (`switchAsked`). See `cancelEdit`.
let cutSwitch = null;

/// Until the ✂ in `cutting` has landed, for what leaves the row -- a row
/// switch, the cross, キャンセル -- within reason: a stage that never answers
/// (a share that stopped answering) leaves them to go on without the cut, as
/// they did before, rather than a cross that does nothing and a row that
/// never comes.
///
/// Every ✂ and every 取消 / やり直し queued behind it (`historyStep`), not
/// only the ones in force when it began: a Ctrl+Z pressed after the next row
/// was double-clicked was chained into a newer `cutting`, the switch went on
/// as the ✂ landed, and the list was told the row was settled (`cutSaid`)
/// with the cut the undo was about to take back -- a batch job or a saved
/// project took it. Within the same 10 s in all.
async function cutsLanded() {
  const until = Date.now() + 10000;
  while (cutting && Date.now() < until) {
    const now = cutting;
    await Promise.race([now.catch(() => {}), new Promise((r) => setTimeout(r, Math.max(0, until - Date.now())))]);
    // Landed: `done` has let go of it (or a newer one stands). Still there:
    // the 10 s ran out.
    if (cutting === now) break;
  }
}

/// Whether an input event is what is running now.
const byHand = () => !!(window.event && window.event.isTrusted);

/// How many 取消 / やり直し, I, O and marks are queued behind a ✂ (`behindCut`).
let stepsQueued = 0;
/// Counts the times `letCutGo` was called, so that what was queued before one
/// does not count itself off after it.
let cutsLeft = 0;

/// Wait no longer for a ✂ the stage has not answered for: its row is left.
/// What was queued behind it goes with it; still counted, it put every ✂ on
/// the rows after behind whatever was landing there.
function letCutGo() {
  cutting = null;
  stepsQueued = 0;
  cutsLeft += 1;
}

/// ✂ or 範囲外を削除 (`run`). At once, except behind a 取消, やり直し, I or O
/// that is itself waiting on a ✂ (`behindCut`): then after it, on the
/// selection it leaves. Taken at once there, it found the first ✂ still
/// asking and did nothing (`exactEnd`): Del, Ctrl+Z, Del and OK on a phone
/// recording closed without the cut. And behind a ✂ still asking: Ctrl+Del,
/// which has nothing to ask, went ahead of the Del before it, and the Del
/// dropped itself.
function askCut(run) {
  const hand = byHand();
  const pressed = playheadMoves;
  if (!cutting || (!stepsQueued && !cutAsking())) {
    whileCutting(run(hand, pressed));
    return;
  }
  const was = src;
  whileCutting(cutting.catch(() => {}).then(() => (src === was && !leaving ? run(hand, pressed) : undefined)));
}

el("cut-range").addEventListener("click", () => askCut((hand, pressed) => cutSelection(false, hand, pressed)));
el("cut-outside").addEventListener("click", () => askCut((hand, pressed) => cutOutside(hand, pressed)));
async function cutOutside(hand = byHand(), pressed = playheadMoves) {
  if (!src || selB < selA || selGone) return;
  const moves = playheadMoves;
  const from = playhead;
  // As in `cutSelection`: a ✂ waiting on the same answer goes first.
  const had = cuts;
  if (src.variable && (!(await endsLanded(false)) || selGone || cuts !== had)) return;
  const end = src.variable ? await exactEnd() : onJoin(selEnd(), true);
  if (end === undefined) return;
  const a = onJoin(selA);
  const put = movedTo(moves, from);
  const keep = outRangeToSrc(selA, selB);
  const next = cuts.concat(outRangeToSrc(0, a)).concat(outRangeToSrc(end, outDur));
  // The whole recording selected: nothing lies outside it. Taken as a cut,
  // that was a step 取消 took back to the same timeline, and it emptied the
  // redo list -- as 全削除 with nothing to clear did.
  if (JSON.stringify(normalise(next)) === JSON.stringify(normalise(cuts))) return;
  noteRawEdges(["selA", selA, false, true], ["selB", selB, true, false]);
  applyCuts(next, hand);
  // What is left is what was selected, and a selection of all of it is one
  // Del short of nothing; see `cutSelection`.
  selA = 0;
  selB = outDur;
  selGone = true;
  landed(pressed, () => seekOut(keptAt(put, 0)));
  if (walked() && rawEdges.length) whileCutting(edgesLanded(), true);
  jlog(`cut outside, kept ${JSON.stringify(keep)}`);
}
/// 取消 (`back`) or やり直し, pressed while a ✂ waits on the stage
/// (`cutting`): taken once the cut has landed, so that it steps over the
/// cut. Taken at once, it changed the cuts under the ✂, which then dropped
/// itself (`exactEnd`), and the step went to the edit before -- Del then
/// Ctrl+Z on a phone recording left the cut unmade and OUT taken back.
/// Not where the recording changed in the wait. The piles are named when
/// it is taken: the cut landing replaces `undone`. Waited for in its turn
/// by OK, the cross and a row switch (`whileCutting`), which would
/// otherwise hand over the cut it is about to take back.
///
/// For as long as the ✂ takes, as OK waits for it. Given up on after 10 s,
/// the step was the edit before the cut all the same -- three presses took
/// back the cut before it -- and the ✂ then dropped itself.
function historyStep(back) {
  const pressed = playheadMoves;
  const go = () => landed(pressed, () => (back ? stepHistory(past, undone) : stepHistory(undone, past)));
  if (cutting) behindCut(go);
  else go();
}

/// Whether a ✂ made on a variable-rate recording has yet to land: only there
/// does one wait on the stage (`exactEnd`).
const cutAsking = () => cutting !== null && !!src && src.variable;

/// `go`, an edit of the marks, with `hand` for `remember`: at once, or behind
/// a ✂ that has yet to land, whose step in the history comes first.
function inTurn(go) {
  const hand = byHand();
  if (cutAsking()) behindCut(() => go(hand));
  else go(hand);
}

/// I and O: `set` is `setIn` or `setOut`. Behind a ✂ that has yet to land,
/// on the picture the playhead is on now. Put down at once, the end moved the
/// selection the ✂ was asking about, and the ✂ dropped itself without a word:
/// O, Del and I on the next place within the second a held picture or a 4K
/// clip takes to answer left the cut unmade.
function putEnd(set) {
  if (!cutAsking()) {
    set(playOut());
    return;
  }
  const at = playhead;
  // Whose it is, as `remember` asks: after the wait nothing says so.
  const hand = byHand();
  behindCut(() => set(Math.min(srcToOutSeam(at), lastStop()), true, hand));
}

/// `go` once every ✂ and step waiting now is over, unless the row has changed
/// by then.
function behindCut(go) {
  const was = src;
  const left = cutsLeft;
  stepsQueued += 1;
  whileCutting(
    cutting.catch(() => {}).then(() => {
      if (left === cutsLeft) stepsQueued -= 1;
      if (src === was && !leaving) go();
    }),
  );
}
el("undo-cut").addEventListener("click", () => historyStep(true));
el("redo-cut").addEventListener("click", () => historyStep(false));
// Behind a ✂ still asking the stage and what waits on it (`behindCut`), as
// they were pressed first: at once, the ✂ then found nothing selected and was
// neither made nor a step 取消 could go back to, and a 取消 waiting took the
// clearing back.
el("clear-all").addEventListener("click", () => {
  const hand = byHand();
  if (!cutAsking()) {
    clearAll(hand);
    return;
  }
  behindCut(() => clearAll(hand));
});
function clearAll(hand) {
  if (!src) return;
  // Nothing to clear is not a step: taken as one, it emptied the redo list
  // and left 取消 with a press that did nothing.
  if (!cuts.length && !keyframes.length && selGone) return;
  // Not through `applyCuts`, so it stops playback itself: it puts the whole
  // recording back, which is a bigger move under a running playback than any
  // single cut.
  if (playing) stopPlay();
  // The one button in the row that used to be a one-way door: it emptied the
  // history along with everything else. It is a step like any other now.
  remember(undefined, hand);
  cuts = [];
  keyframes = [];
  activeKey = null;
  pickedKeys = [];
  rebuildTimeline();
  // Back to how the window opened: nothing selected.
  selA = 0;
  selB = outDur;
  selGone = true;
  renderKeyframes();
  updateReadouts();
  draw();
  stripCache = null;
  scheduleStrip();
  schedulePlan();
}

/// Whether a held arrow key's repeat is worth acting on.
///
/// The keyboard repeats at whatever rate it is set to, which on most is fast
/// enough to outrun the decoder -- and a frame run whose pictures never catch
/// up is a counter spinning, not a search. Same answer the step buttons get:
/// a repeat waits for the picture for the last one, with the same floor under
/// the gap and the same ceiling on the wait. A deliberate press is never
/// dropped, so a tap is still exactly one frame.
let arrowLast = 0;
let arrowSince = 0;

/// The keys that leave playback running.
///
/// Everything else in the window is about where the playhead is, and moving
/// that under a running playback is neither. These are about the recording
/// instead -- a mark, an end of the selection -- and they are pressed
/// *because* something is playing.
const QUIET = ["i", "o", "[", "]", "k", "p", "z", "Insert"];

function arrowDue(ev) {
  const now = Date.now();
  if (!ev.repeat) {
    arrowSince = now;
    arrowLast = now;
    return true;
  }
  const gap = now - arrowSince > HOLD_RAMP ? HOLD_FAST : HOLD_SLOW;
  if (now - arrowLast < gap) return false;
  if (scrubBusy && now - arrowLast < HOLD_WAIT) return false;
  arrowLast = now;
  return true;
}

/// What a page key does for the modifier it was pressed with: a jump of `by`
/// seconds, or a scroll at `rate` seconds a second. Only ever one of the two,
/// and neither for a preference somebody has emptied -- which is then a key
/// that does nothing rather than a key that jumps to the start.
///
/// Four answers, one per way the pair can be pressed, and each is a number
/// and the unit it is counted in. Pictures and seconds are amounts: the key
/// moves that far, once per press. A percent is a speed: a share of
/// `SCROLL_MAX_RATE`, held for as long as the key is. A quarter of it is
/// fifteen times the recording's own speed, so a second of holding covers
/// fifteen seconds of the recording, whatever is open and however much of it
/// the cuts have taken out.
///
/// Read at the keystroke rather than held in a variable, so a number changed
/// in the other window is in force at the next press, and under a key that is
/// already down at the next tick of the scroll.
function pageStep(ev) {
  const held = ev.ctrlKey || ev.metaKey;
  const which = held
    ? ev.shiftKey
      ? "pageStepShiftCtrl"
      : "pageStepCtrl"
    : ev.shiftKey
      ? "pageStepShift"
      : "pageStep";
  const by = Number(prefs.get(which));
  if (!isFinite(by) || by <= 0) return { by: 0, rate: 0 };
  const unit = prefs.get(`${which}Unit`);
  if (unit === "frame") return { by: by * frame(), rate: 0 };
  if (unit === "pct") return { by: 0, rate: (SCROLL_MAX_RATE * by) / 100 };
  return { by, rate: 0 };
}

window.addEventListener("keydown", (ev) => {
  // A panel over the timeline is the program not listening to the timeline:
  // space would start playback behind it, and the arrow keys would step the
  // playhead nobody can see. The save menu is a panel like any other, and
  // Escape there puts the menu away rather than the window.
  // The explanation of the percentage likewise: any key puts it away, and
  // Escape does nothing else -- it is not leaving the window.
  if (!el("plan-help").hidden) {
    showPlanHelp(false);
    if (ev.key === "Escape") {
      ev.preventDefault();
      return;
    }
  }
  if (!viewMenu().hidden) {
    // Nothing on it has a key of its own, so every key puts it away, and
    // Escape does nothing else.
    showView(false);
    if (ev.key === "Escape") {
      ev.preventDefault();
      return;
    }
  }
  if (!moreMenu().hidden) {
    if (ev.key === "Escape") {
      ev.preventDefault();
      showMore(false);
      return;
    }
    // Except the three detections, whose keys are written on their lines in
    // this very menu: pressed while reading them, they are the menu's own
    // answer. The menu goes, and the key goes on to the handler below.
    const held = (ev.ctrlKey || ev.metaKey) && !ev.altKey;
    if (!(held && ["d", "b", "q"].includes(ev.key.toLowerCase()))) return;
    showMore(false);
  }
  if (!el("tracks-modal").hidden) {
    if (ev.key === "Escape") el("tracks-modal").hidden = true;
    return;
  }
  // The volume slider and the strip's picker keep the keyboard after they are
  // used, and nothing in here types into them: holding on to it, they took
  // every shortcut in the window -- Esc, Space, I and O -- and the arrows
  // turned the volume. They hand it back at the first key instead.
  const t = ev.target;
  if (t.tagName === "SELECT" || (t.tagName === "INPUT" && t.type === "range")) t.blur();
  else if (t.tagName === "INPUT") return;
  // Escape leaves the window, and leaves it the way キャンセル does: the cuts
  // made in here are dropped. It asks first where there is anything to drop;
  // see `askCancelEdit`. Nothing is lost that was not made in this window:
  // the list keeps what it had before.
  // Except while OK, another row or the cross waits for the walk
  // (`waitForWalk`): Escape stops the wait, and the window stays as it is.
  if (ev.key === "Escape" && walkWait) {
    ev.preventDefault();
    walkWait.stop();
    return;
  }
  if (ev.key === "Escape") {
    ev.preventDefault();
    askCancelEdit();
    return;
  }
  // ...and Shift+Enter is the other way out: OK, which keeps what was done in
  // here and closes the window. Shift rather than Enter by itself, because
  // Enter on its own is the key that presses whichever button the keyboard
  // happens to be on -- and the keyboard is on 追加 or ✕ as often as not,
  // this window being worked by the hand.
  if (ev.key === "Enter" && ev.shiftKey && !ev.ctrlKey && !ev.altKey && !ev.metaKey) {
    ev.preventDefault();
    el("editor-ok").click();
    return;
  }
  if (!src) return;
  if (ev.key === " ") {
    ev.preventDefault();
    playing ? stopPlay() : startPlay();
    return;
  }
  // Go to a frame by number: J, and Ctrl+J as the reference tools have it.
  // See `openJump`.
  if ((ev.key === "j" || ev.key === "J") && !ev.altKey && !ev.shiftKey) {
    ev.preventDefault();
    openJump();
    return;
  }
  if ((ev.ctrlKey || ev.metaKey) && (ev.key === "d" || ev.key === "D")) {
    ev.preventDefault();
    paintDetectCm();
    el("detect-cm").click();
    return;
  }
  // The other two detections, a key each beside the commercials' Ctrl+D: B for
  // the black and white pictures, Q for the quiet. The clip list answers the
  // same two keys on the rows it has chosen, so the act is the key wherever
  // the hand happens to be.
  if ((ev.ctrlKey || ev.metaKey) && (ev.key === "b" || ev.key === "B")) {
    ev.preventDefault();
    paintDetectFlat();
    el("detect-blank").click();
    return;
  }
  if ((ev.ctrlKey || ev.metaKey) && (ev.key === "q" || ev.key === "Q")) {
    ev.preventDefault();
    paintDetectFlat();
    el("detect-silence").click();
    return;
  }
  // Both spellings of やり直し: Ctrl+Y is the one Windows programs are worked
  // by, Ctrl+Shift+Z the one editors are.
  if ((ev.ctrlKey || ev.metaKey) && (ev.key === "z" || ev.key === "Z")) {
    ev.preventDefault();
    historyStep(!ev.shiftKey);
    return;
  }
  if ((ev.ctrlKey || ev.metaKey) && (ev.key === "y" || ev.key === "Y")) {
    ev.preventDefault();
    historyStep(false);
    return;
  }
  // Ctrl with the left and right keys walks the marks; see `toKeyframe`.
  // Held down it is the same flood the plain pair is, so it goes through the
  // same gate. And it moves the playhead, so it puts playback down first --
  // the keys below reach the one line that does that, and the ones that
  // return before it have to say so themselves.
  if ((ev.ctrlKey || ev.metaKey) && (ev.key === "ArrowLeft" || ev.key === "ArrowRight")) {
    ev.preventDefault();
    if (playing) stopPlay();
    if (arrowDue(ev)) toKeyframe(ev.key === "ArrowRight" ? 1 : -1);
    return;
  }
  // Del over the column of marks is about the marks: it takes away the cards
  // chosen there, the way Insert takes away the mark under the playhead.
  // Ahead of the cut below, and ahead of the line that puts playback down --
  // taking a mark off a list is not a move, and the reason somebody is
  // pressing it while a seam plays is to be rid of the card for that seam.
  if (ev.key === "Delete" && !ev.ctrlKey && !ev.metaKey && !ev.altKey && !ev.shiftKey) {
    if (keysHaveKeyboard()) {
      ev.preventDefault();
      // Those chosen as it was pressed: a ✂ landing picks out its join.
      const chosen = chosenKeys();
      inTurn((hand) => dropKeyframes(chosen, false, true, hand));
      return;
    }
  }
  // Del takes the selection out, Ctrl+Del takes the inside of it out and
  // leaves the two marked frames standing; see `cutSelection`. Del on its own
  // is further down, with the keys nothing is held for.
  if ((ev.ctrlKey || ev.metaKey) && !ev.shiftKey && ev.key === "Delete") {
    ev.preventDefault();
    if (playing) stopPlay();
    askCut((hand, pressed) => cutSelection(true, hand, pressed));
    return;
  }
  // The mark files: H writes one, L reads one, and the modifier picks which
  // of the three shapes -- nothing for the keyframe list, Shift for the Trim
  // line, Alt for the detection. Reading the detection is the exception and
  // is Ctrl+Alt+O: Ctrl+Alt+L locks the screen on a Linux desktop (xflock4 on
  // the machine this was tried on) and never reaches the window at all.
  //
  // H rather than S because that is the key the reference tool writes a
  // keyframe list with, and this window is laid out after that tool. It also
  // leaves Ctrl+S meaning one thing across the program: the list window saves
  // the project with it.
  //
  // Writing goes straight to the name beside the recording without a picker,
  // which is the point of a shortcut; whether it stops to ask before writing
  // over one is 環境設定 -- see `saveMarks`. Reading does put the picker up,
  // and has to: the file being read is frequently not the one beside the
  // recording, and that one is read on the way in without being asked for.
  if ((ev.ctrlKey || ev.metaKey) && (ev.key === "h" || ev.key === "H")) {
    ev.preventDefault();
    saveMarks(ev.altKey ? "cm" : ev.shiftKey ? "trim" : "keyframe", false);
    return;
  }
  if ((ev.ctrlKey || ev.metaKey) && ev.altKey && (ev.key === "o" || ev.key === "O")) {
    ev.preventDefault();
    loadMarksFrom("cm");
    return;
  }
  if ((ev.ctrlKey || ev.metaKey) && (ev.key === "l" || ev.key === "L")) {
    ev.preventDefault();
    loadMarksFrom(ev.shiftKey ? "trim" : "keyframe");
    return;
  }
  // PageUp and PageDown move by whatever 環境設定 says they move by, and
  // they are the one pair of keys a modifier changes the *amount* for rather
  // than the meaning of. Shift, Ctrl and the two together each carry their
  // own answer; see `pageStep`.
  //
  // An answer counted in pictures or seconds is a jump, one per press. An
  // answer counted in a share of the timeline is a speed, and the key scrolls
  // for as long as it is held -- the same scroll the strip's right drag runs,
  // held pictures and all, at a speed somebody has set rather than one the
  // pointer is deciding.
  if (ev.key === "PageUp" || ev.key === "PageDown") {
    ev.preventDefault();
    const dir = ev.key === "PageDown" ? 1 : -1;
    const { by, rate } = pageStep(ev);
    if (rate > 0) {
      if (playing) stopPlay();
      startPageScroll(dir, ev);
      return;
    }
    // A modifier taken off or added while the key is still down, where what
    // it now says is an amount: the speed it was scrolling at is not this
    // key's answer any more, so the scroll stops where it got to and the
    // press is a jump like any other.
    if (search && search.page) endScroll();
    if (by > 0) {
      if (playing) stopPlay();
      scrubTo(playOut() + dir * by);
    }
    return;
  }
  // Alt with the arrows walks what a detection found, one end at a time: the
  // flat pictures on their own, and the quiet sound with Shift held. Two
  // answers and two walks, because a fade to black and a silence are rarely in
  // the same place and a walk through both would stop at twice as many
  // pictures as either question has.
  //
  // Not Ctrl+Alt with the arrows for the second of them: that chord is the
  // workspace switcher on an Xfce desktop and never reaches the window.
  //
  // Ahead of the gate below, which is what keeps every other Alt chord out of
  // this window's way.
  if (ev.altKey && !ev.ctrlKey && !ev.metaKey && (ev.key === "ArrowUp" || ev.key === "ArrowDown")) {
    ev.preventDefault();
    if (!arrowDue(ev)) return;
    if (playing) stopPlay();
    toFlatEdge(ev.key === "ArrowDown" ? 1 : -1, ev.shiftKey ? ["quiet"] : ["black", "white"]);
    return;
  }
  if (ev.ctrlKey || ev.metaKey || ev.altKey) return;
  // ミュート, and one of the few keys that does not stop playback: it is
  // about the sound rather than about where the playhead is, and it is
  // pressed *because* something is playing.
  if (ev.key === "m" || ev.key === "M") {
    ev.preventDefault();
    if (!el("mute").disabled) el("mute").click();
    return;
  }
  // Shift with Del or Insert is a chord other programs already answer --
  // paste, and 完全削除 in a file manager -- and this window answers neither.
  // A hand that reaches for one of those out of habit should get a key that
  // does nothing, not a cut nobody asked for. Ahead of everything below, so
  // it does not so much as stop playback.
  if (ev.shiftKey && (ev.key === "Delete" || ev.key === "Insert")) return;
  // A letter, whichever case it arrives in: Shift held and Caps on are the
  // same key to the hand that pressed it, and a mark that lands only in one
  // of the two is a key that stops working halfway through an evening.
  const key = ev.key.length === 1 ? ev.key.toLowerCase() : ev.key;
  if (playing && !QUIET.includes(key)) stopPlay();
  if (ev.key === "ArrowRight" || ev.key === "ArrowLeft") {
    ev.preventDefault();
    const dir = ev.key === "ArrowRight" ? 1 : -1;
    if (!arrowDue(ev)) return;
    if (ev.shiftKey) scrubTo(playOut() + dir);
    else stepFrame(dir);
    return;
  }
  // Up and down walk the scene changes, which is what they do in the
  // reference tool and therefore what the hand that has been cutting with
  // that tool for years expects of them. With Shift they walk the access
  // points -- the pictures a cut is free at, which is what this pair used to
  // do on its own and is still the question when what is being placed is the
  // cut itself. With Alt they walk the flat pictures a detection found, and
  // with Alt+Shift the quiet sound; see above. ◀| and |▶ are the same answer
  // with the pointer, and so is Shift with the wheel.
  //
  // Held down they are the same flood the left and right keys are, so they go
  // through the same gate.
  if (ev.key === "ArrowUp" || ev.key === "ArrowDown") {
    ev.preventDefault();
    if (!arrowDue(ev)) return;
    const dir = ev.key === "ArrowDown" ? 1 : -1;
    if (ev.shiftKey) scrubTo(srcToOutSeam(stepPoint(dir)));
    else toScene(dir);
    return;
  }
  // The ends of the timeline, which is what those keys mean everywhere else
  // and what |◀ and ▶| are with the pointer.
  if (ev.key === "Home" || ev.key === "End") {
    ev.preventDefault();
    seekOut(ev.key === "Home" ? 0 : outDur);
    return;
  }
  if (ev.key === "Delete") {
    ev.preventDefault();
    askCut((hand, pressed) => cutSelection(false, hand, pressed));
    return;
  }
  if (ev.key === "Insert") {
    ev.preventDefault();
    toggleKeyframe();
    return;
  }
  // 拡大表示, which is a window rather than a move: it opens and closes on
  // the one key, the way the menu item works.
  if (key === "z") {
    ev.preventDefault();
    toggleZoom();
    return;
  }
  // Two spellings of each end of the selection: I and O are the reference
  // tool's, [ and ] are the pair the brackets are drawn as on the buttons and
  // the keys the hand finds without looking.
  if (key === "i" || key === "[") putEnd(setIn);
  if (key === "o" || key === "]") putEnd(setOut);
  if (key === "k") {
    // Beside a mark already on this picture, that mark rather than another.
    markPress((on, spot, hand, at) => {
      if (on !== undefined && Math.abs(on - at) >= endHalf()) addKeyframes([], on, hand);
      else addKeyframes([spot], spot, hand);
    });
  }
  // Shift+P saves the frame as a picture file; P alone makes it the cover.
  if (key === "p" && src) {
    if (ev.shiftKey) saveStill();
    else setPoster(playhead);
  }
  if (key === "s") toScene(ev.shiftKey ? -1 : 1);
});

// --- commercial breaks --------------------------------------------------

// --- 書き出すトラック ------------------------------------------------------
//
// A broadcast recording is more than a picture and a sound. It carries the
// captions, sometimes a second language, and things a cut cannot take with
// it at all. Which of them are written is a decision about this clip, so it
// is made here and travels back to the list inside the edit.
//
// The default is everything, and that is deliberate: a track nobody asked
// about is a track that was in the recording, and dropping it silently would
// be this program deciding what the recording is for.

/// Source stream indices switched off. Empty is the ordinary case.
let dropStreams = [];

/// What a part of a divided row cuts away of the rest of the recording, on
/// its first visit. A Trim line beside the recording replaces the cuts, and
/// these go back on top of it. See `divideRows` in app.js.
let partCuts = [];

/// What of the cuts a disc title's playlist made on this row's first visit
/// -- the list's (`takePlays` in app.js) or this window's (`applyPlays`) --
/// for the one step of history that takes them back.
let playsCut = [];

/// Which of the row's cuts the disc's playlist made, on any visit: not
/// chapters (`chaptersFor` in app.js), so the list has to be told which they
/// are. Carried in the edit as `unplayed`.
let unplayedCuts = [];

/// Whether this visit still owes the row the playlist's cuts: until the walk
/// has landed and `applyPlays` has run. Told to the list (`playsDue` in the
/// edit), which otherwise took an edit sent during the walk -- a cut made
/// while it read, then the next row -- for the editor having had its say,
/// and the row was written with everything the playlist leaves out.
let playsDue = false;

/// Cut what a disc title's playlist leaves out: the list's `takePlays`, on a
/// first visit that came before the list could. Part of the row arriving,
/// not an edit; see `undoablePlays` for the way back.
///
/// Where the engine has put them on the pictures the walk found
/// (`disc::unplayed_in`, sent with the walk as `unplayed`), those; worked
/// out here only from a backend that did not.
///
/// `own` is what the playlist's cuts are counted against for which of them
/// it made (`unplayedCuts`): the row's cuts, less a file read before the
/// walk (`arrivedCuts`).
function applyPlays(plays, own = cuts) {
  if (!src) return;
  const u = Array.isArray(src.unplayed)
    ? src.unplayed.filter((r) => Array.isArray(r) && r[1] > r[0]).map(([a, b]) => ({ a, b }))
    : unplayedOf(plays, src.start_time, headTime(), src.duration);
  const beyond = cutsBeyond(u, own);
  if (!beyond.length) return;
  // Playback can start the moment the walk is in (`walked`), and it plays
  // the ranges it was given: left running, it went on through what these
  // cut, as every cut does (`applyCuts`).
  if (playing) stopPlay(false);
  // What was read before the walk -- a Trim line, a `.keyframe` -- counts
  // frames from the first picture, and past a recorder's seam these cuts'
  // ends are not on that count: a line written with them in it came back up
  // to half a frame off them. Merged as it stood, the two together cut the
  // more of either, and a picture was lost where the line's end fell past
  // the picture the cut ends on. Put onto their ends first, as
  // `readTrimFile` puts a line read on top of them (`onBounds`); and a mark
  // half a frame inside one onto its end, as `readKeyframeFile` does.
  const snap = (list) => onBounds(list, u);
  const ontoEnd = (list) => (t) => {
    const c = list.find(
      (r) => t >= r.a && t < r.b && r.b - t < frame() / 2 && u.some((o) => Math.abs(o.b - r.b) < 1e-6)
    );
    return c ? c.b : t;
  };
  const marksOn = (keys, list) => {
    const all = keys.map(ontoEnd(list)).sort((x, y) => x - y);
    return all.filter((t, i) => i === 0 || t - all[i - 1] > endHalf());
  };
  // IN and OUT are places on the output, and these cuts move the output
  // under them: set during the walk, they stood the length of every cut
  // before them further on once it landed, over other pictures, and the Del
  // that followed took those. Kept on their pictures instead -- and so are
  // the steps of the history made in that wait, which hold the cuts as they
  // were then: 取消 of a cut made during the walk put back a timeline with
  // none of the playlist's cuts in it, and they went out of the file
  // without a word. See `selEnds`.
  const ends = selEnds;
  const onto = selOnto;
  const live = ends({ selA, selB });
  const steps = past.concat(undone).map((step) => {
    const e = onCuts(step.cuts, () => ends(step));
    step.cuts = normalise(snap(step.cuts).concat(u));
    step.keyframes = marksOn(step.keyframes, step.cuts);
    if (step.activeKey !== null) step.activeKey = ontoEnd(step.cuts)(step.activeKey);
    return { step, e };
  });
  cuts = normalise(snap(cuts).concat(u));
  keyframes = marksOn(keyframes, cuts);
  if (activeKey !== null) activeKey = ontoEnd(cuts)(activeKey);
  partCuts = normalise(partCuts.concat(u));
  playsCut = normalise(playsCut.concat(beyond));
  unplayedCuts = normalise(unplayedCuts.concat(beyond));
  rebuildTimeline();
  for (const { step, e } of steps) {
    const s = onCuts(step.cuts, () => onto(e));
    step.selA = s.a;
    step.selB = s.b;
    if (s.gone) step.selGone = true;
  }
  if (selGone) {
    selA = 0;
    selB = outDur;
  } else {
    const s = onto(live);
    selA = s.gone ? 0 : s.a;
    selB = s.gone ? outDur : s.b;
    selGone = s.gone;
  }
  playhead = outToSrc(clamp(srcToOutSeam(playhead), 0, lastStop()));
  renderKeyframes();
  updateReadouts();
  draw();
  stripCache = null;
  scheduleStrip();
  schedulePlan();
  showFrame(playhead, true);
}

/// IN and OUT as the pictures they stand on, for a timeline about to move
/// under them (`selOnto` puts them back). IN on the start of the timeline is
/// the start and OUT on its end the end, wherever those turn out to be.
const selEnds = (s) => ({
  a: s.selA <= 1e-9 ? null : outToSrc(s.selA),
  b: s.selB >= outDur - 1e-9 ? null : outToSrc(s.selB),
});

/// `selEnds`'s pictures on the timeline as it is now. OUT is the last
/// picture kept in the selection, so one a cut has taken goes back to the
/// picture before the cut rather than on to the one after: put at the join,
/// the selection reached over the cut to the first picture past it, and a
/// Del took that picture too. IN and OUT both inside one cut is a selection
/// of nothing that is left (`gone`) -- which a Del took as the picture at
/// the join.
function selOnto(e) {
  const a = e.a === null ? 0 : clamp(srcToOutSeam(e.a), 0, outDur);
  if (e.b === null) return { a, b: outDur, gone: false };
  const end = srcToOutSeam(e.b + frame()) - frame();
  const b = clamp(end, 0, outDur);
  // Inside a cut at the head the end falls before the timeline's start, and
  // held to it the selection was the first picture kept.
  return b < a - 1e-9 || end < -frame() / 2 ? { a, b: a, gone: true } : { a, b, gone: false };
}

/// The cuts a disc title's row arrived with, for `applyPlays` to count the
/// playlist's cuts against, where the files beside it were read before the
/// walk (`filed` in `openPath`): what was there before them, and what the
/// hand has cut since. Not the line's own cuts: it was written with the
/// playlist's in it, and counted against them those were nobody's -- no
/// step of 取消 took them back, and their joins became chapters.
function arrivedCuts(filed) {
  // On the walk's length, as `pointsArrived` moved the cuts that ran to the
  // old end.
  const end = (c) => ({
    a: c.a,
    b: c.b >= filed.before.duration - 1e-6 ? Math.max(c.b, src.duration) : c.b,
  });
  const hand = touched() ? cutsBeyond(cuts, filed.after.map(end)) : [];
  return normalise(filed.before.cuts.map(end).concat(hand));
}

/// One step at the bottom of the history: the row as it arrived, less the
/// playlist's cuts. They went down as though somebody had made them, and
/// that is the way back from a cut somebody made.
function undoablePlays() {
  const base = past.length ? past[0] : snapshot();
  const back = { ...base, cuts: cutsBeyond(base.cuts, playsCut) };
  playsCut = [];
  if (JSON.stringify(back.cuts) === JSON.stringify(base.cuts)) return;
  past.unshift(back);
  // The oldest of the rest makes room, as in `remember`: not the newest,
  // which is the step 取消 is about to be pressed for.
  if (past.length > HISTORY_DEPTH) past.splice(1, 1);
  paintHistory();
}

/// What `fn` answers on the timeline `list` would cut, the window's own put
/// back afterwards.
function onCuts(list, fn) {
  const kept = cuts;
  cuts = list;
  rebuildTimeline();
  try {
    return fn();
  } finally {
    cuts = kept;
    rebuildTimeline();
  }
}

// --- サムネイル ------------------------------------------------------------
//
// The picture a file manager or a player shows for the file this clip is
// written to, in place of one it picks for itself: an instant in the
// recording, in source time, or null for none. Carried into .mp4 and .mkv as
// their cover (see `smartcut_core::cut::Poster`); the other containers have
// nowhere to put one and write as they always have.
//
// Any picture of the recording, including one the cut takes out: a cover is
// what the file is, not a frame of it.
let poster = null;

function setPoster(at) {
  poster = at;
  // Set while the row is still arriving, it is somebody's choice all the
  // same, and the arrival must not count it as what the row came with; see
  // `remember`, which does this for the edits that go into the history --
  // and, like it, whether or not the swap is done: `openPath` awaits the
  // track list and the mark files after it has put the arriving row's cover
  // in place, and a P in that wait is on the new row. One pressed before it
  // is replaced, and only makes Escape ask.
  if ((opening !== null || settling) && !showingLeft()) editedWhileArriving = true;
  tellHold();
  el("status").textContent =
    at === null ? tr("poster.cleared") : tr("poster.set", { t: fmt(srcToOutSeam(at)) });
  sync();
}

el("poster-set").addEventListener("click", () => {
  showMore(false);
  if (src) setPoster(playhead);
});
el("poster-go").addEventListener("click", () => {
  showMore(false);
  if (!src || poster === null) return;
  // A move like any other, and `scrubTo` leaves a running playback running:
  // its next picture put the playhead straight back.
  if (playing) stopPlay();
  scrubTo(srcToOutSeam(poster));
});
el("poster-clear").addEventListener("click", () => {
  showMore(false);
  if (poster !== null) setPoster(null);
});

// --- フレームを画像で保存 ----------------------------------------------------
//
// The frame on the stage, written out as a picture file at the size it was
// recorded at. Decoded again out of the recording rather than taken off the
// stage, whose picture is the size of the window and may be the proxy's: see
// `save_still` in the engine.

/// The format and the folder the last frame went to, so that somebody saving
/// a run of them picks neither again. Per machine, like the window's size.
const STILL_EXT = "smartcut.stillExt";
const STILL_DIR = "smartcut.stillDir";
const STILL_FILTERS = [
  { name: "PNG", extensions: ["png"] },
  { name: "JPEG", extensions: ["jpg", "jpeg"] },
  { name: "BMP", extensions: ["bmp"] },
];
const stillExt = (p) => ((p.match(/\.([^./\\]+)$/) || [])[1] || "").toLowerCase();
const isStillExt = (x) => STILL_FILTERS.some((f) => f.extensions.includes(x));

let savingStill = false;

async function saveStill() {
  // Nor while another row is coming in: the frame would be the row being
  // left's and the name offered the new one's. See `saveMarks`.
  if (!src || swapping || !dialog || savingStill) return;
  if (playing) stopPlay();
  let at = playhead;
  const gen = openGen;
  const path = src.path;
  // The recording as the outline read it, where the walk has not landed:
  // the playhead is on the clock the file states, and the frame is read on
  // the walk's (`save_frame` waits for it). Where the walk finds recordings
  // of one channel joined end to end, the picture on the stage is as far on
  // as the overlap before it was long (`rejoinedOnto`); taken as it was, the
  // still saved during the walk was another picture.
  const outline = walked() ? null : src;
  let ext = "png";
  let dir = null;
  try {
    ext = localStorage.getItem(STILL_EXT) || "png";
    dir = localStorage.getItem(STILL_DIR);
  } catch {
    // A first frame saved, or storage that cannot be had: beside the
    // recording, as PNG.
  }
  if (!isStillExt(ext)) ext = "png";
  // Under the recording's name and the frame's instant in the recording --
  // not on the counter, which starts again at nothing on every part of a
  // divided row, so that the first frame of each was offered the one name.
  // Where the marks go rather than where the recording is: a clip read out
  // of a disc image has no folder of its own to write into.
  const base = markPath("keyframe").replace(/\.keyframe$/, "");
  const sep = base.includes("\\") && !base.includes("/") ? "\\" : "/";
  const stem = leaf(base);
  const stamp = fmt(at).replace(/:/g, "-");
  const folder = dir || base.slice(0, base.length - stem.length).replace(/[/\\]$/, "");
  savingStill = true;
  try {
    const picked = await dialog.save({
      defaultPath: `${folder}${sep}${stem}_${stamp}.${ext}`,
      // The one used last first: it is the type the dialog opens on.
      filters: STILL_FILTERS.slice().sort(
        (a, b) => b.extensions.includes(ext) - a.extensions.includes(ext)
      ),
    });
    if (!picked || gen !== openGen) return;
    // A name typed without one of the three extensions is saved as the type
    // the dialog opened on.
    const appended = !isStillExt(stillExt(picked));
    const to = appended ? `${picked}.${ext}` : picked;
    el("status").textContent = tr("still.saving");
    if (outline) {
      while (gen === openGen && src === outline && walkFailed === null) {
        await new Promise((r) => setTimeout(r, 50));
      }
      if (gen !== openGen) return;
      const move = src !== outline && src.path === path ? rejoinedOnto(outline, src) : null;
      if (move) at = move(at);
    }
    let size;
    try {
      size = await invoke("save_frame", { path, time: at, output: to, fresh: appended });
    } catch (e) {
      // The dialog asked about the name as typed, not the one with the
      // extension added: one already there is asked about here.
      if (String(e) !== "\u0000exists") throw e;
      // Another row came up meanwhile: its status line is not this one's.
      if (gen !== openGen) return;
      el("status").textContent = "";
      const go = await dialog.ask(tr("marks.overwriteBody", { file: leaf(to) }), {
        title: tr("marks.overwriteTitle"),
        kind: "warning",
      });
      if (!go || gen !== openGen) return;
      el("status").textContent = tr("still.saving");
      size = await invoke("save_frame", { path, time: at, output: to, fresh: false });
    }
    const [w, h] = size;
    try {
      localStorage.setItem(STILL_EXT, stillExt(to));
      localStorage.setItem(STILL_DIR, to.slice(0, to.length - leaf(to).length).replace(/[/\\]$/, ""));
    } catch {
      // Remembered or not, the file is written.
    }
    if (gen === openGen) el("status").textContent = tr("still.saved", { file: leaf(to), w, h });
  } catch (e) {
    if (gen === openGen) el("status").textContent = tr("still.failed", { why: String(e) });
  } finally {
    savingStill = false;
  }
}

el("still-save").addEventListener("click", () => {
  showMore(false);
  saveStill();
});
/// What the backend last said this recording carries, or null before it has
/// been asked. Kept so reopening the menu does not ask again.
let trackList = null;

/// Say on the button whether anything is being left out.
///
/// Only when something is: a label that reads "0 left out" is a label that
/// makes the ordinary case look like a decision.
function paintTrackButton() {
  const b = el("tracks");
  if (!b) return;
  b.textContent = dropStreams.length
    ? `${tr("tracks.button")} (${tr("tracks.summary", { n: dropStreams.length })})`
    : tr("tracks.button");
}

function renderTracks() {
  const list = el("tracks-list");
  list.innerHTML = "";
  if (!trackList || !trackList.length) {
    const li = document.createElement("li");
    li.className = "dim";
    li.textContent = tr("tracks.none");
    list.appendChild(li);
    return;
  }
  // Listed to be honest about them, not to be chosen between, so they go
  // under the tracks that are a choice rather than among them -- with the
  // reason said once at the end and not after each.
  const dropped = trackList.filter(
    (k) => !k.optional && k.kind !== "subpicture" && k.detail !== "data",
  );
  // The data broadcast is carried, and not by a choice made here: it is one
  // answer for the whole run, on the output settings screen, because only a
  // `.ts` can hold one. Listing it as "not carried" was true before that
  // screen had the question and is not true now.
  const settled = trackList.filter((k) => !k.optional && k.detail === "data");
  // A DVD's subtitles are not a choice made here and are not dropped either:
  // they travel beside the cut. Said on their own line, because either of the
  // lists they would otherwise land in would be saying something untrue.
  const beside = trackList.filter((k) => k.kind === "subpicture");
  for (const track of trackList) {
    if (!track.optional) continue;
    const li = document.createElement("li");
    const box = document.createElement("input");
    box.type = "checkbox";
    box.checked = !dropStreams.includes(track.index);
    box.id = `track-${track.index}`;
    box.addEventListener("change", () => {
      dropStreams = box.checked
        ? dropStreams.filter((i) => i !== track.index)
        : dropStreams.concat([track.index]);
      // Somebody's choice even while the row is still settling, as a cover
      // set then is (see `setPoster`): counted as what the row arrived with,
      // Escape dropped it without asking.
      if ((opening !== null || settling) && !showingLeft()) editedWhileArriving = true;
      paintTrackButton();
      // Switching the wider track off makes the narrower one the track the
      // line speaks for.
      paintSourceInfo();
      // And the track the preview and the meter speak for, which is chosen
      // when they are asked: a run that is playing goes on playing the track
      // it started with, and the bars go on reading it, until put down.
      // Only for a sound track: a caption switched off has nothing to do
      // with what is heard, and stopping for it put the playback down.
      if (track.kind === "audio") {
        if (playing) stopPlay();
        else scheduleMeterAt();
      }
      sync();
    });
    const label = document.createElement("label");
    label.htmlFor = box.id;
    const kinds = {
      audio: "tracks.audio",
      graphics: "tracks.graphics",
      superimpose: "tracks.superimpose",
    };
    const kind = tr(kinds[track.kind] || "tracks.caption");
    const bits = [kind, track.detail];
    // The language code and, beside it, what the broadcaster calls the
    // track. Both, because they answer different questions: a viewer reading
    // 音声解説 knows not to keep that one, and a viewer reading `eng` knows
    // the recording is in two languages. On a recording that named neither,
    // neither is shown.
    if (track.language) bits.push(track.language);
    if (track.said) bits.push(track.said);
    if (track.main) bits.push(tr("tracks.main"));
    bits.push(tr("tracks.pid", { pid: track.pid.toString(16).padStart(4, "0") }));
    label.textContent = bits.join(tr("sep"));
    li.appendChild(box);
    li.appendChild(label);
    list.appendChild(li);
  }
  /// What the engine calls each kind, and what this window calls it back.
  ///
  /// A crawl is named twice over, and not with the same words: the list
  /// above calls a track by what it is, and this line finishes the sentence
  /// "not carried: ...". Two names for the one kind, which is why the second
  /// is `tracks.gone.superimpose` -- while both were `tracks.superimpose`
  /// the catalogue held the name twice and the later one won, so the English
  /// list said "superimposed text" where it meant "Crawl".
  const named = {
    superimpose: "tracks.gone.superimpose",
    data: "tracks.data",
    // Not a transport stream's: a timecode or metadata track, never a data
    // broadcast (see `DroppedStream::what`).
    "data stream": "tracks.dataStream",
    substream: "tracks.substream",
    menu: "tracks.menu",
    "text subtitles": "tracks.textst",
    // A subtitle format no cut carries (SubRip, ASS, mov_text, WebVTT,
    // dvb_subtitle): without this line it would read as a data broadcast.
    "subtitle stream": "tracks.subtitleStream",
    // A picture track beside the one written (two video tracks in an .mp4).
    "video stream": "tracks.videoStream",
    // A sound track in a codec libav has no name for.
    "sound stream": "tracks.soundStream",
  };
  for (const track of dropped) {
    const li = document.createElement("li");
    li.className = "dim";
    li.textContent = tr("tracks.dropped", {
      what: tr(named[track.detail] || "tracks.data"),
      pid: track.pid.toString(16).padStart(4, "0"),
    });
    list.appendChild(li);
  }
  for (const track of settled) {
    const li = document.createElement("li");
    li.className = "dim";
    li.textContent = tr("tracks.settled", {
      what: tr("tracks.data"),
      pid: track.pid.toString(16).padStart(4, "0"),
    });
    list.appendChild(li);
  }
  for (const track of beside) {
    const li = document.createElement("li");
    li.className = "dim";
    li.textContent = tr("tracks.beside", {
      lang: track.language ? `${track.language} ` : "",
      pid: track.pid.toString(16).padStart(2, "0"),
    });
    list.appendChild(li);
  }
  // Three reasons, each said only where it applies: what cannot go on a cut
  // timeline at all, what could have but has nowhere to be written, and what
  // travels by an answer given on another screen.
  for (const [key, when, from] of [
    // The note gives the reasons for these three only. A subtitle stream (or
    // a timecode track) under it was told reasons that are not its own --
    // "a disc's text subtitles live on the disc" over a .mkv's SubRip --
    // and its line already says why it goes.
    [
      "tracks.droppedNote",
      (k) => ["superimpose", "menu", "text subtitles"].includes(k.detail),
      dropped,
    ],
    ["tracks.substreamNote", (k) => k.detail === "substream", dropped],
    ["tracks.settledNote", () => true, settled],
  ]) {
    if (!from.some(when)) continue;
    const note = document.createElement("li");
    note.className = "dim small";
    note.textContent = tr(key);
    list.appendChild(note);
  }
  // The other half of the answer, and the half nobody would think to ask
  // for: the programme information is kept, and it is not a track.
  const tables = document.createElement("li");
  tables.className = "dim small";
  tables.textContent = tr("tracks.tablesNote");
  list.appendChild(tables);
}

el("tracks").addEventListener("click", async () => {
  // Nor while another row is coming in: `src` and `trackList` are still the
  // row being left's, and the panel `openPath` has just closed would come
  // back up with its boxes.
  if (!src || swapping) return;
  el("tracks-modal").hidden = false;
  if (!trackList) {
    // Another row sent while this was being read: the list is the last
    // recording's, and kept as this one's its boxes would switch this one's
    // streams off by the other's numbers.
    const gen = openGen;
    let listed;
    try {
      listed = await invoke("tracks", { path: src.path });
    } catch (e) {
      if (gen !== openGen) return;
      el("status").textContent = tr("tracks.failed", { e });
      el("tracks-modal").hidden = true;
      return;
    }
    if (gen !== openGen) return;
    trackList = listed;
  }
  renderTracks();
});

el("tracks-close").addEventListener("click", () => {
  el("tracks-modal").hidden = true;
});

// The ground behind the panel, which is the other way out of one.
el("tracks-modal").addEventListener("mousedown", (ev) => {
  if (ev.target === el("tracks-modal")) el("tracks-modal").hidden = true;
});

/// The last count the commercial pass put on the status line, to take down
/// when it is over.
let cmCounting = null;
/// The row the commercial pass running now was asked of. See `cm-progress`.
let cmAsked = null;

el("detect-cm").addEventListener("click", async () => {
  // Nor while another row is coming in: `src` is still the row being left,
  // and its answer would land on the new one.
  if (!src || swapping || cmBusy || alreadyDetected("cm")) return;
  // A line in the ≡ menu, like the other two, and the pass runs for a
  // minute: the menu does not stay open over the timeline it is about.
  showMore(false);
  cmBusy = true;
  el("detect-cm").disabled = true;
  const inserts = prefs.get("cmInserts") === true;
  showCmNote(tr("editor.detecting"));
  // The recording this was asked of. The window can be handed another row
  // while the pass runs, and its answer is not that row's.
  const asked = editId;
  // And the open it was asked under: the next open stops the pass, and the
  // "cancelled" that comes back is no news about the row if the window has
  // come round to it again by then.
  const gen = openGen;
  cmAsked = asked;
  try {
    const res = await invoke("detect_cm", {
      path: src.path,
      // 環境設定's answer about the few seconds of missing logo a
      // subscription channel drops into a programme. Asked here rather than
      // stored with the detection: it is a question about this recording,
      // and the list's own lane never asks it.
      inserts,
    });
    // Under the open it was asked in, as the failure below: a pass that had
    // answered just as the next row's open went to stop it, its answer
    // arriving after the window was sent back to this row, landed while the
    // timeline up was still the other row's.
    if (editId !== asked || gen !== openGen) return;
    // What the timeline now holds is this pass's answer, whatever was known
    // before: a read a share cut short is shown and is nobody's answer, so
    // it leaves the button live rather than greyed for an earlier finding
    // it has just replaced.
    detectedWith.cm = res.partial ? null : inserts;
    cmSummary = cmNote(res);
    cmFinding = { logo_found: !!res.logo_found, resets: res.resets || 0 };
    showCmNote(cmSummary);
    // Whether a detection puts its marks down is 環境設定; off, the band and
    // the sentence are the whole of what it says until the menu is asked.
    // Marks a detection put down are the detection's answer and not
    // something anybody did in here; leaving is not losing them. See
    // `putDetected`.
    putDetected(() => {
      // A pass that found nothing replaces the band too: `applyCmBlocks` puts
      // down only what there is, and the blocks of an earlier finding (another
      // inserts setting, a `.cm.json`) went on standing under "none found" and
      // were sent to the list and saved as this pass's answer.
      if (!res.blocks || !res.blocks.length) {
        cmBlocks = [];
        draw();
      }
      applyCmBlocks(res.blocks, prefs.get("cmKeyframes") !== false);
    });
    // Reported to the clip list too, so the row says what was found and a
    // later visit to this clip does not have to detect it again.
    sync();
  } catch (e) {
    if (editId === asked && gen === openGen) showCmNote(tr("cm.failed", { e }));
  } finally {
    cmBusy = false;
    // An answer passed over because the window was handed the next row
    // (`editId !== asked`) while the row it was about is still the one on
    // screen -- that row's open hangs, or failed and the window went back:
    // the count the pass put under the strip ("まとめています") stood there
    // over a pass that had been stopped. That row's own sentence again.
    if ((editId !== asked || gen !== openGen) && shownId === asked) showCmNote(cmSummary);
    paintDetectCm();
    detectLabel("detect-cm").textContent = tr("editor.detectCm");
    // The count is over; the note beside the counter says what it found.
    // Left alone if something else has been said since.
    if (el("status").textContent === cmCounting) el("status").textContent = "";
    cmCounting = null;
  }
});

/// Take what another place knows this recording was detected with: the
/// list's row, or the edit it handed back. Only what it knows -- a null
/// there is "not known", not "not detected", and does not wipe out an
/// answer this window has.
function takeDetected(known) {
  if (!known || typeof known !== "object") return;
  if (typeof known.cm === "boolean") detectedWith.cm = known.cm;
  for (const which of ["blank", "quiet"]) {
    if (typeof known[which] === "string") detectedWith[which] = known[which];
  }
}

/// The same for what the list says, which is about the row and not about
/// the timeline: a flat pass the list has answered under 環境設定 as they
/// stand is not this window's answer where the timeline holds stretches the
/// row brought back from another question -- the lane's answer never reaches
/// the row's edit, so greyed there the line left it unreachable.
///
/// Nor, with no stretches on the timeline, once the row has arrived: the
/// list's flat answers live in the cache, and the cache read on the way in
/// (`loadFlatCached`) has settled by then whether this window can show one.
/// Taken again from a later `editor-open`, a claim the cache no longer backs
/// -- emptied in 環境設定 -- greyed the line over an empty band.
function takeListDetected(known) {
  if (!known || typeof known !== "object") return;
  const keep = { ...known };
  for (const which of ["blank", "quiet"]) {
    const kinds = flatKinds(which);
    const own = flatRuns.some((r) => kinds.includes(r.kind));
    if (own ? detectedWith[which] !== known[which] : opening === null) keep[which] = null;
  }
  takeDetected(keep);
}

/// Whether a detection of this kind would be asking what has already been
/// answered for this recording. `which` is "cm", "blank" or "quiet".
///
/// Greyed rather than run again: a pass is minutes of reading the recording
/// and comes back with the answer that is already on the timeline. Changing
/// the settings it is asked under is how to ask again.
function alreadyDetected(which) {
  const now = which === "cm" ? prefs.get("cmInserts") === true : prefs.flatAsked(which);
  return detectedWith[which] !== null && detectedWith[which] === now;
}

/// The two flat lines in the ≡ menu, greyed as `paintDetectCm` greys the
/// button. Drawn as the menu opens and again at the key that presses one:
/// the greying outlives the menu, and a line greyed for the row before, or
/// for 環境設定 as it stood then, swallowed Ctrl+B and Ctrl+Q -- `click` on
/// a disabled button does nothing.
function paintDetectFlat() {
  for (const [id, which] of [
    ["detect-blank", "blank"],
    ["detect-silence", "quiet"],
  ]) {
    el(id).disabled = !src || swapping || flatBusy.has(id) || alreadyDetected(which);
  }
}

/// The button, greyed while its pass runs, with nothing open, and where the
/// answer is already in. Called wherever any of the three changes, and on
/// every change in 環境設定: the inserts setting is part of the question.
function paintDetectCm() {
  el("detect-cm").disabled = !src || swapping || cmBusy || alreadyDetected("cm");
}

/// What a finished pass has to say for itself, wherever it was started.
///
/// Which of the two answered is in the sentence. Both write on the one status
/// line, and "3 箇所見つかりました" over a window that has been asked twice says
/// nothing about which question it is the answer to. Named as the pass was
/// asked for rather than after what is on the timeline: a window told to look
/// for black alone says it found black, not "black and white".
///
/// Whether the ends were marked is part of what happened, and 環境設定 can
/// have said not to: a sentence promising marks over a timeline that has none
/// would send somebody looking for them.
function flatSaid(which, n) {
  const what = tr(which === "blank" ? blankKey("flat.what.blank") : `flat.what.${which}`);
  if (!n) return tr("flat.none", { what });
  return tr(flatMarks(which) ? "flat.found" : "flat.foundUnmarked", { n, what });
}

/// One of the two flat detections, run by the list's lane on the row this
/// window is on, onto the timeline. See the `flat-found` handler.
function takeFlatFound(said) {
  const which = said.which === "quiet" ? "quiet" : "blank";
  // The lane hands over only an answer to the question in force; one to
  // an older question goes back in its queue instead.
  // A partial one replaces the stretches all the same, so what they were
  // detected with is no longer known.
  detectedWith[which] = said.partial ? null : prefs.flatAsked(which);
  putDetected(() => applyFlatRuns(flatKinds(which), said.runs, flatMarks(which)));
  tellFlatLanded();
  el("status").textContent = flatSaid(which, said.runs.length);
}

/// Tell the list that a flat detection has just landed on the timeline, with
/// the state it landed in: its answer is not an edit, and キャンセル goes back
/// to a state that has it, as it does for a commercial detection (the list
/// tells that one by its sentence; a flat one has none it could tell by).
function tellFlatLanded() {
  const state = captureEdit();
  if (state) tell("editor-flat", state);
}

/// One of the two detections, on the menu line that asks for it.
///
/// Only where this recording has no answer yet to the question 環境設定 puts
/// now (see `alreadyDetected`): whatever was saved was already put up when
/// the window opened, and the same question read again is the same answer a
/// minute later. Marks it puts down are the detection's answer and not
/// something anybody did in here, so they are settled rather than left
/// standing as an unsaved change -- as a commercial detection's are.
async function runFlat(id, label, which, kinds, call) {
  // The keys reach here without the menu, whose greying is drawn only as it
  // opens, so the question is asked again.
  if (!src || swapping || flatBusy.has(id) || alreadyDetected(which)) return;
  const btn = el(id);
  // The line is in the ≡ menu, and a pass that runs for a minute must not
  // hold it open over the timeline it is about.
  showMore(false);
  flatBusy.add(id);
  btn.disabled = true;
  el("status").textContent = tr("flat.detecting");
  // As with the commercial detection: an answer for the row that was open,
  // under the open it was asked in.
  const asked = editId;
  const gen = openGen;
  flatAskedOf.set(id, asked);
  flatCounting.set(id, el("status").textContent);
  // The question as it was put, which is what the answer is to: 環境設定 can
  // move while the pass runs.
  const question = prefs.flatAsked(which);
  try {
    const found = await call();
    const runs = found.runs;
    // Under the open it was asked in; see the commercial pass.
    if (editId !== asked || gen !== openGen) return;
    // Not for a read a share cut short: that is shown, and asking again is
    // how to get the rest of it -- nor the answer it replaces on the timeline.
    detectedWith[which] = found.partial ? null : question;
    putDetected(() => applyFlatRuns(kinds, runs, flatMarks(which)));
    tellFlatLanded();
    el("status").textContent = flatSaid(which, runs.length);
  } catch (e) {
    if (editId === asked && gen === openGen) el("status").textContent = tr("flat.failed", { e });
  } finally {
    flatBusy.delete(id);
    // A pass stopped by the next row's open, over the row still on screen
    // (that open hangs, or failed and the window went back): its count stood
    // on the status line for good. As the commercial pass does below.
    if ((editId !== asked || gen !== openGen) && flatCounting.get(id) === el("status").textContent) {
      el("status").textContent = "";
    }
    flatCounting.delete(id);
    flatAskedOf.delete(id);
    // Greyed again where the pass has just answered the question in force:
    // left live, a menu opened while it ran offered a line that did nothing.
    paintDetectFlat();
    detectLabel(id).textContent = tr(typeof label === "function" ? label() : label);
  }
}

/// Which of the two lines is counting a pass up right now, by the id of the
/// line. One each, because the two are separate passes and either can be the
/// one somebody asked for; see `showMore`, which is where the answer is
/// needed -- a menu opened while a pass runs must offer that pass's line
/// greyed and the other one ready.
const flatBusy = new Set();
/// For each of those, the row it was asked of, and the count it last put on
/// the status line. See `runFlat` and `flat-progress`.
const flatAskedOf = new Map();
const flatCounting = new Map();

/// Where one of the three detections writes its word: the span inside the menu
/// line, so that the shortcut beside it is left standing while a pass counts
/// itself up.
const detectLabel = (id) => el(id).querySelector(".menu-label") || el(id);

/// ...and what it says when no pass is running. The pictures line names what
/// the pass has been told to look for, so that a line reading 黒白を検出 is
/// never standing over a pass that will only look for black.
function paintDetectLabels() {
  detectLabel("detect-blank").textContent = tr(blankKey("editor.detectBlank"));
  detectLabel("detect-silence").textContent = tr("editor.detectSilence");
}

el("detect-blank").addEventListener("click", () => {
  const ask = flatAsk();
  runFlat("detect-blank", () => blankKey("editor.detectBlank"), "blank", ["black", "white"], () =>
    invoke("detect_blank", {
      path: src.path,
      minSeconds: ask.minSeconds,
      minPictures: ask.minPictures,
      black: ask.black,
      white: ask.white,
      levels: ask.levels,
    })
  );
});

el("detect-silence").addEventListener("click", () => {
  const ask = flatAsk();
  runFlat("detect-silence", "editor.detectSilence", "quiet", ["quiet"], () =>
    invoke("detect_silence", {
      path: src.path,
      thresholdDb: ask.thresholdDb,
      minSeconds: ask.quietSeconds,
    })
  );
});

/// Every listener this window has asked for, as the promises that put them
/// in place. Waited for before this window says it is ready; see
/// `announceReady`.
const wiring = [];
const hear = (name, fn) => wiring.push(listen(name, fn));

if (listen) {
  hear("play-ended", (ev) => {
    // The end of a run that has already been left behind -- ループ stopped it
    // and asked for another over the selection -- is not the end of what is
    // playing now.
    if (ev.payload !== playRun || !playing) return;
    setPlaying(false);
    // Round again from where this one started. Only ever reached by playback
    // running out of ranges: a 停止 has already put `playing` down, so the
    // one that arrives after it falls out above.
    if (looping && loopAt !== null) {
      movePlayhead(loopAt);
      startPlay();
      return;
    }
    showFrame(playhead, true);
  });
  // The video half of playback has no way to notice the audio half failed --
  // they run on separate threads and separate clocks -- so without this the
  // picture just plays silently with nothing on screen to say why.
  hear("audio-error", (ev) => {
    el("status").textContent = tr("editor.audioFailed", { e: ev.payload });
  });
  // Which of the two is running is in the payload: they are separate passes
  // on separate buttons, and either can be the one somebody pressed.
  hear("wave-progress", (ev) => {
    const [path, done] = ev.payload;
    if (!waveReading || waveReading.path !== path) return;
    waveReading.done = done;
    draw();
  });
  hear("flat-progress", (ev) => {
    const [what, done] = ev.payload;
    const id = what === "quiet" ? "detect-silence" : "detect-blank";
    // As with the commercial pass below: a tick that arrives after the pass
    // has answered left the menu line counting and the status line saying
    // 検出中 over the answer, for good.
    if (!flatBusy.has(id)) return;
    // Nor one about a row no longer on screen; see `cm-progress`.
    if (shownId !== flatAskedOf.get(id)) return;
    const pct = Math.round(done * 100);
    detectLabel(id).textContent = tr("editor.detectingPct", { pct });
    // And on the status line, because the line that counts itself up is
    // inside a menu that is shut for as long as the pass runs. Which of the
    // two is in the sentence: either can be the one somebody asked for, and
    // both can be running.
    el("status").textContent = tr("flat.detectingPct", {
      what: tr(what === "quiet" ? "flat.what.quiet" : blankKey("flat.what.blank")),
      pct,
    });
    flatCounting.set(id, el("status").textContent);
  });
  hear("cm-progress", (ev) => {
    // A tick that arrives after the pass has answered -- the event and the
    // answer come back on different channels -- would put the count back
    // up for good.
    if (!cmBusy) return;
    // Nor a tick of a pass about a row no longer on screen: the next row's
    // open stops it, and what it counts until it has stopped was written
    // over that row's own sentence.
    if (shownId !== cmAsked) return;
    const [phase, done] = ev.payload;
    const pct = Math.round(done * 100);
    detectLabel("detect-cm").textContent = tr("editor.detectingPct", { pct });
    showCmNote(phase);
    // And on the status line, as the flat passes do: the line that counts
    // itself up is in a menu that is shut while the pass runs.
    // Only over its own last count or an empty line: the other two passes
    // and a failed read say things on this line too, and a count ticking
    // over them took their answer away.
    const line = el("status").textContent;
    if (line === "" || line === cmCounting) {
      cmCounting = tr("cm.detectingPct", { pct });
      el("status").textContent = cmCounting;
    }
  });
  // Neither of these is about the recording coming up while a row is being
  // opened: its own pass starts once the open is over, so what arrives in
  // between is the pass over the recording before it, still winding down.
  hear("prepare-progress", (ev) => {
    const [phase, done] = ev.payload;
    if (warmed || opening !== null) return;
    showWarm(tr("warm.progress", { phase, pct: Math.round(done * 100) }));
  });
  // Pictures from a pass that is still running. Everything that reads held
  // pictures can use them from here on, for the stretch of the recording the
  // pass has read -- which is what stops the strip decoding the recording
  // itself while the index, or a proxy, is being built.
  hear("prepare-held", (ev) => {
    const [gap] = ev.payload;
    interval = gap;
    // Only the first batch is worth redrawing for. A strip drawn before there
    // were held pictures is not wrong -- the cells it could not fill were
    // decoded -- so the later batches change nothing on screen and arrive
    // twice a second for the length of the build.
    if (held || opening !== null) return;
    held = true;
    scheduleStrip();
    renderKeyframes();
  });
}

window.addEventListener("resize", relayout);
// And when the stage alone changes size: the plan's segments folded or
// opened, or the edits moving between rows. The subtitles, the
// indicators and the meter are sized in pixels and were left at the old box.
if (typeof ResizeObserver === "function") {
  let stageWas = "";
  new ResizeObserver((entries) => {
    const r = entries[0].contentRect;
    const now = `${Math.round(r.width)}x${Math.round(r.height)}`;
    if (now === stageWas) return;
    stageWas = now;
    relayout();
  }).observe(document.querySelector(".stage"));
}

// --- talking to the list window ------------------------------------------
//
// Two documents, so nothing is shared but events. The list says which clip
// and hands over whatever was done to it last time; the editor says what has
// been done to it since, as it happens.
//
// Reporting continuously rather than only at OK is what makes the title
// bar's cross safe: by the time the window goes away the list already has
// everything, so closing it that way is the same as OK. キャンセル is the
// one that needs saying out loud, because it means "put back what you had".

/// Redraw everything that was measured in pixels.
///
/// The canvas and the film strip are both laid out against the width they
/// are actually given, so a resized window is a wrong offset and a wrong
/// number of cells until this runs.
function relayout() {
  draw();
  drawSubs();
  paintMarks();
  // The meter is a canvas sized to its box, so a window that changed shape
  // is a meter drawn at the wrong size until it is drawn again.
  paintMeter();
  // the reel is placed in pixels, so a narrower window is a wrong offset --
  // and a narrower window holds fewer cells, so it wants a fresh reel too
  holdReel();
  scheduleStrip();
  placeMore();
}

/// Everything this session has done to the recording, in source time.
function captureEdit(waited = false) {
  // Nothing while another row is taking over: `editId` names the new row
  // from the start of that, and `src` and the cuts are the old one's until
  // they are replaced -- sent in between, the old row's edit landed on the
  // new row.
  //
  // Except before that open has replaced anything (`showingLeft`): the
  // screen is then the row before it, cuts and all, and an open that hangs
  // left it there for as long as somebody cared to work on it -- a cut made
  // then and OK pressed went nowhere. It is sent as that row's, with what
  // that row was owed, which the open on its way has already set for itself
  // and keeps the row's own of in `outlineLeft`.
  const left = showingLeft() ? outlineLeft : null;
  // And the row OK is waiting on (`waited`, from the `editor-open` handler)
  // where the next row is sent before its files are read: that row's
  // timeline is on screen and OK asked for it, and the read will not finish
  // for it now -- the open that replaces it stops it.
  const owed = waited && shownId !== null && shownId === editId;
  if (!src || (swapping && !left && !owed)) return null;
  // Before the walk of a recording with no length has landed, what the row
  // came back with rather than its clamped image (`heldSel`).
  const held =
    heldSel !== null &&
    selA === heldSel.sel.selA &&
    selB === heldSel.sel.selB &&
    selGone === heldSel.sel.selGone
      ? heldSel
      : null;
  const heldAt = heldSel !== null && heldSel.playhead !== null && playhead === heldSel.at;
  const state = {
    id: left ? shownId : editId,
    path: src.path,
    cuts: cuts.map((c) => ({ a: c.a, b: c.b })),
    keyframes: keyframes.slice(),
    activeKey,
    cmBlocks,
    cmNote: cmSummary,
    // How that detection read the recording, so that a finding saved beside
    // the recording on a later visit can still say it. Not part of the edit
    // in any other sense; see `cmFinding`.
    cmFinding,
    // And what each detection was asked, so the list can grey what this
    // window has already answered, and a later visit here can too.
    detectedWith: { ...detectedWith },
    // The two flat detections' stretches, which the project file carries for
    // the reason `flatRuns` gives. Not work in the sense the cuts and the
    // marks are -- nobody chose them, and leaving without them is not losing
    // an edit -- so `editSignature` says nothing about them.
    flatRuns,
    // That this recording came up with a mark file of its own, which is not
    // something the timeline shows and is still true on the next visit. A
    // detection the list has not handed over yet arrives at whichever visit
    // it is run before; see `markFileKind`.
    markFileKind,
    chaptersDue: left ? left.chaptersDue : chaptersDue,
    // False is said too, so that the list's copy of an earlier visit's true
    // is replaced (a project writes neither false nor this when false).
    filesDue: left ? !!left.filesDue : filesDue,
    // Which cuts the disc's playlist made, and whether its cuts are still
    // owed because this visit's walk has not landed. See `unplayedCuts` and
    // `playsDue`.
    unplayed: (left ? left.unplayedCuts : unplayedCuts).map((c) => ({ a: c.a, b: c.b })),
    playsDue: left ? left.playsDue : playsDue,
    // Whether anything in here was done by the hand rather than arrived with
    // the recording. The list marks its row with it, which is what tells the
    // rows that have been settled from the rows that have only been read; the
    // question is `arrivedAs`'s, and a detection is not an edit. Sticky out
    // there: this goes false again when a detection moves the mark on, and
    // what the row remembers is that it was true once.
    touched: touched(),
    // Whether what this says was cut by hand before the walk of a transport
    // stream landed (`owesWalk`), on a clock the walk can still move: the
    // list will not run or write the row until a report says it no longer
    // is (`walkOwedRow` in app.js). Not part of the edit; see `tellHold`.
    walkOwed: !left && owesWalk(),
    // Streams the track menu switched off, by source stream index. Part of
    // the edit because it is about this clip and nothing else: the same
    // recording can be in the list twice, one copy with the dub and one
    // without, and the output settings are one answer for the whole list.
    dropStreams: dropStreams.slice(),
    // The cover's instant, or null. See `poster`.
    poster,
    playhead: heldAt ? heldSel.playhead : playhead,
    selA: held ? held.selA : selA,
    selB: held ? held.selB : selB,
    selGone: held ? held.selGone : selGone,
    // The head IN and OUT were measured from, where that is an outline and
    // not a walked timeline; absent otherwise. See `selFrom`.
    selOutline: selOutlineOf(held),
    // The end of the timeline these cuts were made on, once the walk has
    // given it: not part of the edit (the list keeps it beside it). A row
    // read by the list while its recording was still being written is told
    // by it which of its cuts ran to the end (`lastCutOn` in app.js).
    seen: walked() ? src.duration : undefined,
    // And before the walk, the end of the outline on screen: a cut made by
    // hand to the end there ends at it, not at any end the list knows (see
    // `editor-state` in app.js). Not part of the edit either.
    outlineEnd: !walked() && src && src.duration > 0 ? src.duration : undefined,
  };
  // Said, so that the list can pass over one for a row it has divided or put
  // back together since the window left it (see `editor-state` in app.js).
  // Not kept with the edit.
  if (left) state.shown = true;
  if (state.walkOwed) walkOwedSaid = true;
  return state;
}

/// The `selOutline` of what `captureEdit` sends: undefined where IN and OUT
/// stand on a walked timeline or select nothing.
function selOutlineOf(held) {
  if (walked() || (held ? held.selGone : selGone)) return undefined;
  const same =
    held !== null ||
    (selFrom !== null && selA === selFrom.selA && selB === selFrom.selB && selGone === selFrom.selGone);
  if (same) return selFrom && selFrom.outline !== null ? selFrom.outline : undefined;
  return headTime();
}

let syncTimer = null;
/// Set by キャンセル on its way out; see `cancelEdit`.
let leaving = false;
/// Tell the list what the timeline looks like now.
///
/// Coalesced: a cut moves the marks, the plan, the strip and the scrubber,
/// and each of those would otherwise report the same state again.
function sync() {
  clearTimeout(syncTimer);
  syncTimer = null;
  if (leaving) return;
  syncTimer = setTimeout(() => syncNow(), 150);
  // And the window's cross, which waits for this, and for the walk once this
  // is owed one.
  tellHold();
}
/// While the files beside the row are still being read (`swapping`), what a
/// hand has done is sent as OK would send it, still owing them (`filesDue`),
/// and again once they are in: nothing went, then or after, until the walk was
/// over, and a cut made in that wait was gone with the window's cross and
/// missing from a project saved from the list. `again`: sent already.
function syncNow(again = false) {
  clearTimeout(syncTimer);
  syncTimer = null;
  if (leaving) return;
  const early = swapping && editedWhileArriving && !showingLeft();
  const state = early && again ? null : captureEdit(early);
  if (state) tell("editor-state", state);
  if (early) syncTimer = setTimeout(() => syncNow(true), 150);
}
// At once where the hand goes to another window: a project saved from the
// list within those 150 ms was saved without the edit just made here.
window.addEventListener("blur", () => {
  if (syncTimer) syncNow();
});

/// Put the marks a commercial detection found onto the timeline.
///
/// A block's start is where the commercials begin and its end is where the
/// programme comes back, so both are worth a mark -- along with the opening
/// of the recording itself, which is the head of the material and not of the
/// clock: nothing before the first access point can be decoded.
///
/// Not snapped to an access point: the mark should say where the cut
/// actually is, to the frame. Moving it onto the nearest lossless point is a
/// separate decision, and there is a button for it.
///
/// `marks` is put down for the one case where a finding arrives on a
/// timeline that already has somebody's own list on it: the band and the
/// sentence are still worth having -- they are what was found, and they read
/// as a detection rather than as marks -- but the list is not the place to
/// put a second opinion into. See the `editor-open` handler.
function applyCmBlocks(blocks, marks = true) {
  if (!src || !blocks || !blocks.length) return;
  cmBlocks = blocks;
  if (marks) addKeyframes([headTime()].concat(blocks.flatMap((b) => [b.start, b.end])));
  draw();
}

el("editor-ok").addEventListener("click", async () => {
  // The cut made just before it is part of what OK hands over; see `cutting`.
  if (cutting) {
    const asked = opensAsked;
    const was = editId;
    const gen = openGen;
    // And what was queued behind it since (`historyStep`): a Ctrl+Z pressed
    // while OK waited was left behind as the ✂ landed, and the window
    // closed on the cut it was taking back. Not a ✂ on another row, come up
    // in that wait.
    // Said where that is long enough to look like a button that did nothing.
    const said = tr("editor.cutWait");
    const slow = setTimeout(() => (el("status").textContent = said), 400);
    for (let now = cutting; now; now = editId === was && openGen === gen ? cutting : null) {
      await now.catch(() => {});
    }
    clearTimeout(slow);
    if (el("status").textContent === said) el("status").textContent = "";
    // Another row double-clicked in that wait, come up once the open gave up
    // on the stage (`cutsLanded`, 10 s): the row somebody now wants, as below
    // (`editId !== about`). Taken for the row OK was about, it was handed
    // over and the window shut on it. And any open begun in that wait, the
    // same row asked for again after another among them: an open that no
    // longer waits on this ✂ (the switch that gave up on it let it go) came
    // up on the row OK was pressed on, and the window shut on it.
    if (opensAsked !== asked && (editId !== was || openGen !== gen)) {
      clearTimeout(syncTimer);
      syncTimer = null;
      // Not a visit キャンセル has thrown away since: it put the cut back.
      const left = leaving ? null : captureEdit();
      if (left) tell("editor-state", left);
      return;
    }
  }
  // A row whose timeline is up while the files beside it are still being
  // read (`openPath`: `src` replaced, `swapping` not yet over). What was done
  // on it then is this row's, and `captureEdit` sends nothing until that read
  // is over: a cut made in that wait and OK went nowhere. Waited for, within
  // reason -- a read that never ends leaves things as they were.
  const about = editId;
  okWaiting = about;
  try {
    for (let i = 0; i < 100 && swapping && shownId !== null && shownId === editId; i++) {
      await new Promise((r) => setTimeout(r, 50));
    }
  } finally {
    okWaiting = null;
  }
  // And a transport stream cut by hand before its walk has landed: handed
  // over now, the cuts were on the outline's clock and the output took other
  // pictures where the walk finds recordings joined end to end (`owesWalk`).
  // Waited for, for as long as the walk takes; stopped, the window stays.
  if (editId === about && owesWalk() && !(await waitForWalk())) return;
  // Nor where キャンセル was taken in that wait: the visit has been thrown
  // away, and the state said below would have put its cut back on the row.
  // Nor before the question that キャンセル put up in that wait is answered:
  // a wait run out with it still up handed over the visit the answer then
  // threw away (and the window was going by then, so the answer did nothing).
  while (asking) await new Promise((r) => setTimeout(r, 50));
  if (leaving) return;
  // The list is a window of its own and still takes a double-click during
  // that wait. A row sent then is the one somebody now wants to edit, and
  // closing would have shut the editor on it. The row OK was pressed on is
  // still sent, and at once: it is on screen only until that open replaces
  // it (`captureEdit`, `showingLeft`), and the debounce of `sync` outlasted
  // that on a quick recording -- the cut went nowhere in 1 run of 3.
  if (editId !== about) {
    clearTimeout(syncTimer);
    syncTimer = null;
    const left = captureEdit();
    if (left) tell("editor-state", left);
    return;
  }
  // Said now rather than after the debounce, and followed by word that it
  // is what OK handed over (`editor-ok`): the list takes it as what
  // キャンセル goes back to from here on.
  clearTimeout(syncTimer);
  syncTimer = null;
  // And where the wait ran out with the files still being read (a share
  // that stopped answering): the row's own timeline is still what is on
  // screen, and sent nothing for (`captureEdit` sends nothing while
  // `swapping`) the cut made on it went nowhere. Sent as the row OK waited
  // on, still owing its files (`filesDue`), which its next visit reads.
  const state = captureEdit(swapping && shownId !== null && shownId === about);
  if (state) {
    tell("editor-state", state);
    tell("editor-ok", { id: state.id });
  }
  // A moment for that to cross before the window goes. The list can send a
  // row in that moment -- the same one pressed again, or another -- and the
  // window then stays for it (the `editor-open` handler); until then an
  // Escape is not a way out of a visit OK has already ended: it put the row
  // back to where the visit began, and the cut OK handed over was gone.
  okClosing = about;
  clearTimeout(okTimer);
  // Nor before it has crossed, where that takes longer (`toldAll`); a row
  // sent in that wait still keeps the window.
  const timer = setTimeout(async () => {
    await toldAll();
    if (okTimer !== timer) return;
    okTimer = null;
    invoke("close_editor");
  }, 220);
  okTimer = timer;
});

/// The row OK was pressed on, while the window waits to close; see above.
let okClosing = null;
/// The row OK was pressed on, while it waits for that row's files (above).
let okWaiting = null;
let okTimer = null;
/// How many rows somebody has asked for (`pressed` in `editor-open`); see
/// `editor-close-asked`.
let rowsPressed = 0;

/// Leave without what was done in here. The list is told to drop it -- `sync`
/// has been reporting every cut as it happened -- and the window goes. Both
/// the button and Escape.
///
/// `shown` is the row whose recording is on screen where it is not the row
/// being edited -- the next row's open has not put its own up (`showingLeft`)
/// -- and what is being thrown away is then that row's visit as well: its
/// cuts are the ones in front of whoever pressed it.
function cancelEdit(shown = showingLeft() ? shownId : null) {
  if (okClosing !== null) return;
  clearTimeout(syncTimer);
  syncTimer = null;
  // And nothing after it: a report sent once the list has put the row back
  // -- a `sync` asked for in the moment before the window goes -- would hand
  // it the edit that was just dropped.
  leaving = true;
  // In the wait a row double-clicked in the list makes (`switchAsked`), the
  // list is on that row already: told first that the window is back on this
  // one, as for an open that failed, or the cancel named a row the list was
  // not editing and nothing was put back -- the cut dropped here was written.
  // The same in a ✂'s wait (`cutSwitch`).
  const pend = walkWait && switchAsked !== null ? switchAsked : cutSwitch;
  if (pend !== null && editId !== null && editId !== pend) {
    tell("editor-back", { id: editId, failed: pend });
  }
  tell("editor-cancel", { id: editId, shown });
  // Not before the cancel is through: a window closed without one is a
  // window left with OK, and the list kept the cut thrown away here.
  setTimeout(async () => {
    await toldAll();
    invoke("close_editor");
  }, 80);
}

el("editor-cancel").addEventListener("click", askCancelEdit);

/// Whether the question below is already up, so that a second Escape does
/// not stack a second dialog behind the first.
let asking = false;

/// Leaving without what was done in here -- キャンセル and Escape both.
///
/// It asks, but only where there is something to lose: a window somebody
/// opened to look at a recording and is now leaving should close on the
/// first press. What is at stake is an evening's cutting, and neither way
/// out of it can be taken back -- the button is aimed at but sits beside OK,
/// and Escape is a reflex, as likely the hand that meant to put a menu
/// away.
async function askCancelEdit() {
  // Nor again while the window waits for the first to be through (`toldAll`):
  // the list has put the row back by then, and a second had nothing to go by.
  if (okClosing !== null || leaving) return;
  // A ✂ still asking the stage (`cutting`) is part of what is being left,
  // and whether there is anything to lose is asked once it has landed: Del
  // then Escape on an untouched phone recording closed without the question
  // the same keys put up on any other recording. One wait, as one question.
  if (cutting) {
    if (asking) return;
    asking = true;
    try {
      await cutsLanded();
    } finally {
      asking = false;
    }
    if (okClosing !== null || leaving) return;
  }
  if (!touched() || !dialog) {
    cancelEdit();
    return;
  }
  if (asking) return;
  asking = true;
  // The row the question is about. The list can send another one while it is
  // up -- it is a window of its own and still takes a double-click -- and the
  // row being left has had its edit sent on under its own id by then: a yes
  // here dropped nothing of it, and cancelled the row that had just arrived.
  const about = editId;
  // And the row whose recording the question was asked over, where that is
  // still the row before (`cancelEdit`). Its visit is what a yes throws
  // away, whether the open on its way has come up meanwhile or failed and
  // left the window on it.
  const shown = showingLeft() ? shownId : null;
  // And a row the list was already on when the question went up, the
  // switch to it waiting for the walk or a ✂ (`switchAsked`, `cutSwitch`):
  // what is answered is this visit all the same. Come up behind the
  // question, that row made a yes drop nothing -- the window stayed on it
  // and the cut thrown away was written. Cancelled then as an open that
  // hangs is (`showingLeft`): that row, with this one's visit.
  const pending = walkWait && switchAsked !== null ? switchAsked : cutSwitch;
  let over = shown;
  try {
    const go = await dialog.ask(tr("editor.dropBody"), {
      title: tr("editor.dropTitle"),
      kind: "warning",
    });
    if (!go) return;
    if (editId !== about) {
      if (pending !== null && pending !== about && editId === pending) over = about;
      else if (shown === null || editId !== shown) return;
    }
  } finally {
    asking = false;
  }
  cancelEdit(over);
}

if (listen) {
  // The list's answer to `editor-ready`: which recording, and what was done
  // to it the last time it was in here.
  // The list has changed how many channels this row is written in. Playback
  // picks that up by itself, frame by frame; a meter standing still has to
  // be read again.
  hear("editor-fold", () => {
    if (!playing) scheduleMeterAt();
  });
  // The window's cross, held by the backend while `tellHold` says so: the
  // window goes once the walk has landed and what it moved is handed over,
  // and stays where the wait is stopped. See `owesWalk`.
  //
  // One wait however often it is pressed: each press had one of its own, and
  // with it a question of its own below. The last press is the one that
  // counts against a row asked for (`rowsPressed`).
  let crossing = false;
  let crossAt = 0;
  hear("editor-close-asked", async () => {
    crossAt = rowsPressed;
    if (crossing) return;
    crossing = true;
    try {
      await closeByCross();
    } finally {
      crossing = false;
    }
  });
  async function closeByCross() {
    // The ✂ the cross was held for (`tellHold`), landed before what the
    // window holds is handed over. Said where that takes a while, as OK says
    // it: the cross looked like a button that did nothing for up to 10 s.
    const said = tr("editor.cutWait");
    const slow = cutting ? setTimeout(() => (el("status").textContent = said), 400) : null;
    await cutsLanded();
    clearTimeout(slow);
    if (el("status").textContent === said) el("status").textContent = "";
    if (owesWalk() && !(await waitForWalk())) return;
    // Nor before a question キャンセル put up in that wait is answered, as OK
    // waits for it: the window went from under it.
    while (asking) await new Promise((r) => setTimeout(r, 50));
    // And an edit made while the files beside the row were still being read,
    // as OK waits for it and within the same 5 s.
    const reading = () => swapping && editedWhileArriving && shownId !== null && shownId === editId;
    for (let i = 0; i < 100 && reading(); i++) await new Promise((r) => setTimeout(r, 50));
    // Nor over a row double-clicked in that wait, as OK's closing gives way
    // to one: the window went, and the row asked for last with it.
    const over = () => leaving || okClosing !== null || rowsPressed !== crossAt;
    if (over()) return;
    // A stage that has not answered in those 10 s: the window goes without
    // the ✂, and says so first.
    if (cutAsking() && dialog) {
      const go = await dialog.ask(tr("editor.cutLost"), { title: tr("editor.dropTitle"), kind: "warning" });
      if (!go || over()) return;
    }
    clearTimeout(syncTimer);
    syncTimer = null;
    const state = captureEdit(reading());
    // Through before the window is told to go (`tell`), but the cross is
    // answered even where it never is.
    if (state) tell("editor-state", state);
    await toldAll();
    if (rowsPressed === crossAt) invoke("close_editor");
  }
  hear("editor-open", async (ev) => {
    const { id, path, name, side, chapters, dropPids, plays } = ev.payload;
    let { cm, saved, ranTo } = ev.payload;
    const asked = ++opensAsked;
    if (ev.payload.pressed) rowsPressed += 1;
    // A row sent while the window waits to close after OK: somebody wants
    // to edit, so it stays. On the row OK was pressed on, what OK handed over
    // is what this visit arrives with now (the list has it as the point
    // キャンセル goes back to: `editor-ok`), so leaving asks only about what
    // is done from here.
    // Only a row somebody asked for: a detection finishing on this row in
    // that moment sends the row again too, and the window then stayed up
    // after OK. That one is the list's to keep; the window goes as asked.
    if (okClosing !== null && !ev.payload.pressed) return;
    if (okClosing !== null) {
      clearTimeout(okTimer);
      okTimer = null;
      if (okClosing === id && editId === id) settleMark();
      okClosing = null;
    }
    // A frame number typed for the last recording is not one for this one.
    closeJump();
    // The list has spoken, so this window stops asking; see `announceReady`.
    answered = true;
    // The list sends this twice for a window it had to build; the second is
    // the one that usually lands, but both can. Opening the same row twice
    // over would throw away whatever the first open had got to.
    if (opening === id) {
      // But not a finding. The list sends the row again when a CM detection
      // lands on it while this window is still bringing it up, and says so
      // only this once: dropped here, the band and the marks stayed away
      // until the row was opened again.
      if (cm) lateOpen = ev.payload;
      // And where this row is the one the window waits on while another row
      // asked for in that wait is pending (`switchAsked`): that switch is
      // dropped (`opensAsked`), and the window never left this row. The list
      // took the press as a new visit, starting from this row's last report
      // -- キャンセル then kept the cut it threw away. Told it is the same
      // visit (`editor-stay`), and nothing is left for `cancelEdit` to send
      // back about the dropped row.
      if (walkWait && switchAsked !== null && switchAsked !== id && editId === id) {
        switchAsked = null;
        if (!leaving && ev.payload.pressed) tell("editor-stay", { id });
      }
      // The same in a ✂'s wait (`cutSwitch`, below), where the ✂ was made
      // while this row's own files were still being read after its walk.
      if (cutSwitch !== null && cutSwitch !== id && editId === id) {
        cutSwitch = null;
        if (!leaving && ev.payload.pressed) tell("editor-stay", { id });
      }
      return;
    }
    // Whether this open is what put the recording up, which decides whether
    // the blocks below are part of it arriving or something done to it.
    const arriving = editId !== id || failedId === id || stalledId === id;
    // The row a ✂'s wait holds the window on, pressed again while the switch
    // to another row waits (`cutSwitch`): that switch is dropped
    // (`opensAsked`) and the window never left this row, but the list took
    // the press as a new visit, begun from its last report -- with the cuts
    // made before it, which キャンセル then kept. Told it is the same visit,
    // as in the walk's wait above (`editor-stay`).
    if (!arriving && cutSwitch !== null && cutSwitch !== id && editId === id) {
      cutSwitch = null;
      if (!leaving && ev.payload.pressed) tell("editor-stay", { id });
    }
    // A ✂ on the row being left still asking the stage where OUT's
    // picture ends (`cutting`): this open replaced the recording under it,
    // and the cut was dropped -- a Del on a phone recording, then another
    // row double-clicked, left without it. Waited for as OK waits (within
    // reason: `cutsLanded`); a row asked for after this one in that wait is
    // the one wanted.
    if (arriving && cutting) {
      cutSwitch = id;
      await cutsLanded();
      // One asked for since holds `cutSwitch` itself now -- the same row
      // sent again (a detection landing on it) among them, still waiting.
      if (asked !== opensAsked) return;
      cutSwitch = null;
      // キャンセル taken in that wait has thrown the visit away and said so
      // to the list (`cancelEdit`); the window is going.
      if (leaving) return;
      // Given up on (a stage that has not answered in 10 s): the row it was
      // asked on is being left, and the answer, when it comes, cuts nothing
      // on the row coming up (`exactEnd`). Still waited on, OK on that row
      // did nothing until it came and the cross waited its 10 s again.
      // OK pressed on the row being left holds on to it by itself.
      letCutGo();
      cutSaid();
      // The row on screen itself, asked for again while another's open hung
      // (`showingLeft`): what the list sent with it is from before that ✂,
      // and put up in its place the cut was gone from the row.
      if (showingLeft() && shownId === id) {
        const now = captureEdit();
        if (now) {
          const { shown: _shown, walkOwed: _owed, seen, outlineEnd, ...edit } = now;
          saved = edit;
          // And the end a last cut of it runs to, which what the list sent
          // is as much from before: 範囲外を削除 landing in that wait on a
          // recording still being written was not run on to the end the new
          // walk finds, and the tail grown since was written.
          const end = Number.isFinite(seen) ? seen : outlineEnd;
          const last = edit.cuts.reduce((m, c) => Math.max(m, c.b), -Infinity);
          if (Number.isFinite(end) && Math.abs(last - end) <= frame() / 2) ranTo = end;
        }
      }
      if (okClosing !== null) {
        if (!ev.payload.pressed) return;
        clearTimeout(okTimer);
        okTimer = null;
        okClosing = null;
      }
    }
    // Reloaded when the *row* changes, not merely the recording: two rows can
    // be the same file cut two different ways, and coming from one to the
    // other has to bring the other one's cuts with it.
    // The row being left, where it is a transport stream cut by hand before
    // its walk landed (`owesWalk`): this open stops that walk, and its cuts
    // went to the list on the outline's clock -- past a join of recordings
    // the walk would have found, other pictures. Left once the walk lands.
    // Stopped waiting, the window stays on it, and the list is told so
    // (`editor-back`, as for an open that failed). A row asked for after
    // this one, in that wait, is the one wanted (`opensAsked`).
    let walkedOut = false;
    if (arriving && owesWalk()) {
      switchAsked = id;
      const go = await waitForWalk();
      if (asked !== opensAsked) return;
      switchAsked = null;
      if (!go) {
        // Not after キャンセル, which has said so itself (`cancelEdit`).
        if (!leaving && editId !== null && editId !== id) tell("editor-back", { id: editId, failed: id });
        return;
      }
      // OK pressed in that wait has handed the row over and set the window
      // to close: a row somebody asked for keeps it, as above.
      if (okClosing !== null) {
        if (!ev.payload.pressed) return;
        clearTimeout(okTimer);
        okTimer = null;
        okClosing = null;
      }
      walkedOut = true;
      // The edges the walk puts onto their pictures given up on too, after
      // the same 10 s: let go of as a ✂ is above, or the row coming up
      // waited for them once more.
      if (cutting) {
        letCutGo();
        cutSaid();
      }
    }
    if (arriving) {
      // The row being left is owed what it was last told it would get: a
      // change made in the last moment before the switch is sent now, under
      // its own id, rather than dropped or sent under the new one.
      // And the row an OK is waiting on, whose files are still being read:
      // this open stops that read, and sent nothing then, its cut went
      // nowhere (`captureEdit` sends nothing while `swapping`).
      // And the same row without an OK, where it was cut in that wait: the
      // report `sync` asked for found `swapping` and sent nothing, and this
      // open stops the read whose end would have sent it -- a cut made while
      // a slow `.keyframe` was read, then another row double-clicked, was
      // gone. `editedWhileArriving` is set only by a hand on this row's own
      // timeline (`remember`), so an untouched arrival still sends nothing.
      const reading = swapping && editedWhileArriving && shownId !== null && shownId === editId;
      const waited = (okWaiting !== null && okWaiting === editId) || reading;
      // And a row whose last report said its walk was owed (`walkOwed`)
      // where nothing has said otherwise yet -- the walk landed in the
      // moment before this open, ahead of the `tellHold` that would have
      // said so: the list holds a row back while that stands.
      if (syncTimer || waited || walkedOut || walkOwedSaid) {
        clearTimeout(syncTimer);
        syncTimer = null;
        const state = captureEdit(waited);
        // Not once キャンセル has thrown the visit away (`leaving`): sent
        // after `editor-cancel`, the report put the dropped cut back.
        if (state && !leaving) tell("editor-state", state);
      }
      walkOwedSaid = false;
      opening = id;
      lateOpen = null;
      lateFlat = [];
      swapping = true;
      paintDetectCm();
      paintDetectFlat();
      editId = id;
      failedId = null;
      stalledId = null;
      editedWhileArriving = false;
      walkWaived = null;
      try {
        await openPath(path, saved, side, name, chapters, dropPids, ev.payload.detected, plays,
          Number.isFinite(ranTo) ? ranTo : undefined);
      } catch (e) {
        // `openPath` has put the reason on the status line already. Being
        // sent this row again is then another attempt (`failedId`).
        //
        // The window goes on as the row whose recording is up: this one,
        // where its outline came and the walk failed, and otherwise the row
        // before it, whose recording, cuts and marks are still on screen
        // (`openPath` puts its mark-file name back). It used to let go of
        // the row altogether, and every edit made after the failure was sent
        // under no row and dropped: a cut made on the recording still up,
        // then OK, closed with the cut gone and nothing said. The list is
        // told it is back on that row, so the two agree on what OK and
        // キャンセル are about.
        if (editId === id) {
          editId = shownId;
          failedId = id;
          // Where the row on screen never finished arriving -- this open
          // overtook its walk -- a second double-click on it is what brings
          // it back, as it did when the window let go of its row here.
          stalledId = shownId !== null && shownId !== id && shownGen !== wholeGen ? shownId : null;
          if (shownId !== null && shownId !== id) tell("editor-back", { id: shownId, failed: id });
        }
        return;
      } finally {
        // Not when another row has been sent since: that open is still
        // coming up, and it is its own to finish.
        if (opening === id) {
          opening = null;
          swapping = false;
          paintDetectCm();
          paintDetectFlat();
        }
      }
      if (editId !== id) return;
      if (lateOpen && lateOpen.id === id) {
        ev = { payload: lateOpen };
        cm = lateOpen.cm;
        lateOpen = null;
      }
    }
    // What the row has already been detected with, as the list knows it.
    // Added to what this window knows rather than put in its place: the list
    // sends this again when a detection of its own lands, and says nothing
    // about the ones run in here.
    takeListDetected(ev.payload.detected);
    paintDetectCm();
    // Blocks the list found on its own, which only this window can turn into
    // marks: it is the one that knows where the material begins. Applied
    // whether or not the recording was already up -- a detection run from the
    // list while this window sat open on the same clip has marks to put down
    // just the same. That one is an edit and steps back like any other; marks
    // a recording comes up with are not, and `settle` keeps them out of the
    // history.
    //
    // A finding read out of the file beside the recording is this same
    // finding, already down -- band, marks and sentence. Saying it again
    // would either double the marks or announce that they were held back
    // while they are on screen.
    if (cm && cm.blocks && cm.blocks.length && !(arriving && markFileKind === "cm")) {
      // Not onto a list the recording came up with. A `.keyframe` beside a
      // recording is somebody's own answer about where its breaks are, and a
      // detection is the program's; marks from both in one column cannot be
      // told apart afterwards, and there is no undo to reach for -- neither
      // of them was an edit. The finding is still shown, as the band under
      // the timeline and the sentence beside it, and the menu puts its marks
      // down for anyone who wants them after all.
      //
      // 環境設定 is the other half of the same question, asked of every
      // detection rather than of this case. It cannot overrule the rule
      // above: a preference about detections is not an answer about somebody
      // else's list.
      const fileWon = arriving && !!markFileKind;
      const marks = prefs.get("cmKeyframes") !== false && !fileWon;
      if (arriving) {
        await settle(() => applyCmBlocks(cm.blocks, marks));
      } else {
        const was = touched();
        applyCmBlocks(cm.blocks, marks);
        settleUnlessTouched(was);
      }
      cmFinding =
        typeof cm.resets === "number"
          ? { logo_found: !!cm.logo_found, resets: cm.resets }
          : null;
      cmSummary = cm.note || "";
      // The row's finding is what the timeline holds now, so what it was
      // asked is what the row says -- nothing where the row cannot say (a
      // read a share cut short), rather than what an answer it replaced was.
      const told = ev.payload.detected;
      detectedWith.cm = told && typeof told.cm === "boolean" ? told.cm : null;
      paintDetectCm();
      // Only the file is worth saying out loud. Marks held back by 環境設定
      // are held back by an answer somebody has already given, and the band
      // arriving without them is that answer being kept.
      showCmNote(fileWon ? tr("cm.besideMarks", { note: cmSummary }) : cmSummary);
    } else if (cm && Array.isArray(cm.blocks) && !cm.blocks.length && !(arriving && markFileKind === "cm")) {
      // The list's detection found nothing: that is the answer now, the way
      // a pass run in here that finds nothing is (see the detect-cm
      // handler). The band of an earlier finding goes; marks it put down
      // stay, being marks. On the way in as well -- the band then is the
      // one saved with the row's edit, which is that earlier finding -- but
      // not over a `.cm.json` read on the way in, for the reason the
      // branch above gives.
      cmBlocks = [];
      draw();
      cmFinding =
        typeof cm.resets === "number"
          ? { logo_found: !!cm.logo_found, resets: cm.resets }
          : null;
      cmSummary = cm.note || "";
      const told = ev.payload.detected;
      detectedWith.cm = told && typeof told.cm === "boolean" ? told.cm : null;
      paintDetectCm();
      showCmNote(cmSummary);
    }
    relayout();
    sync();
  });

  // 拡大表示 saying its page is up: it has nothing on it, so it is told the
  // picture this window is showing and where the pointer last was over it.
  hear("zoom-ready", () => {
    zoomOn = true;
    paintZoomItem();
    sendZoomPoint();
    scheduleZoom(true);
  });
  // A notch over 拡大表示. The same gate as the wheel over this window: a
  // panel over the timeline is the timeline not listening.
  hear("zoom-wheel", (ev) => {
    const said = ev.payload || {};
    if (!el("tracks-modal").hidden) return;
    wheelStep(Math.sign(Number(said.dir) || 0), !!said.shift);
  });
  // And that it has gone, whichever way it went -- the menu, the key, or its
  // own title bar. Reported from the backend, because the page going away is
  // the thing being reported.
  hear("zoom-closed", () => {
    zoomOn = false;
    zoomShown = null;
    paintZoomItem();
  });
  // One of the two flat detections, run from the list on the row this window
  // is open on -- which it can be, the lanes no longer standing aside for the
  // editor. The cache is read on the way in and not again, so a pass that
  // lands after that has to be handed over, as a commercial detection is.
  // Somebody asked for it while looking at this timeline, so it marks what it
  // found the way the line in the ≡ menu would have, and steps back with
  // everything else.
  hear("flat-found", (ev) => {
    const said = ev.payload || {};
    if (said.id !== editId || !Array.isArray(said.runs)) return;
    // The row named is on its way in and the one before it is still what
    // the timeline holds; see `lateFlat`.
    if (swapping) {
      lateFlat.push(said);
      return;
    }
    takeFlatFound(said);
  });
  // The list window is where 環境設定 lives, so a language change is news
  // that arrives from there. It carries the language it settled on rather
  // than the preference, because "follow the machine" is answered once, in
  // that window, and both windows have to land on the same answer.
  hear("lang-changed", (ev) => setLang(ev.payload, false));
  // 環境設定 is in the other window, and this one has its own copy of
  // everything the store holds. The counter and the meter are the half that
  // can be applied where they stand; which subtitle track to start with is
  // answered when a recording is opened, so a window already up keeps the
  // one it has.
  hear("prefs-changed", (ev) => {
    const said = ev.payload || {};
    // Whatever changed may have been part of what the button asks.
    paintDetectCm();
    if (typeof said.counter === "boolean") showCounter(said.counter, false);
    if (typeof said.meter === "boolean") showMeter(said.meter);
    if (typeof said.pictureMarks === "boolean") showMarks(said.pictureMarks, false);
    if (typeof said.waveform === "boolean") showWave(said.waveform, false);
    // The store is shared -- this window reads the shades for itself at the
    // press that needs them -- so what arrives here is only the news that the
    // line in the menu is naming the wrong pass.
    if (typeof said.blankShades === "string") paintDetectLabels();
    // The band under the timeline ends where 環境設定 says a stretch ends,
    // so it is drawn again. Marks already down are not moved: a mark is
    // something that was done, and this is an answer about the next one.
    // The cards' 黒・白・無音 tags are read off the same answer.
    if (typeof said.flatMarkAt === "string") {
      draw();
      cardsShown = [];
      renderKeyframes(false);
    }
  });
  // A row renamed in the list while this window is up. The name is the list's
  // to give -- it is the row that was renamed and not the recording -- so it
  // arrives here rather than being worked out again, and only for the row this
  // window is actually on.
  hear("clip-renamed", (ev) => {
    const said = ev.payload || {};
    // The row on its way in keeps the name for when its recording is up.
    if (said.id === editId) arrivingName = said.name || null;
    // The header names the recording on screen: while the next row's open
    // is still waiting (`showingLeft`), the row before it. Renaming the row
    // being opened put its name over the other recording, and renaming the
    // row on screen did nothing.
    if (said.id !== (showingLeft() ? shownId : editId)) return;
    shownName = said.name || null;
    paintSourceInfo();
  });
}

/// Everything this window has drawn out of the catalogue since it opened.
///
/// The static markup is `applyStatic`'s and has already been done. What is
/// left is the readouts, which are all cheap to draw again -- except the
/// plan, which is a call into the engine, and the one line this window does
/// not own: the detection's summary came over the wire already written, and
/// re-wording it here would mean holding what it was made of.
onLangChange(() => {
  detectLabel("detect-cm").textContent = tr("editor.detectCm");
  paintDetectLabels();
  // The label carries a count when something is left out, so `applyStatic`
  // has just written the plain word over it.
  paintTrackButton();
  if (!el("tracks-modal").hidden) renderTracks();
  paintPlay();
  showVolume(el("volume").value, muted(), false);
  paintSourceInfo();
  relabelSubs();
  if (src) {
    updateReadouts();
    // From nothing, so that what is written on a card in the other language
    // -- the ✕ it is dismissed with, the line where there are no cards at all
    // -- is written again. See `sameCards`.
    cardsShown = [];
    renderKeyframes();
    // Not under a playback, for the reason `prepare` gives.
    if (!playing) showFrame(playhead, true);
  }
  // A recording on its way in: the title says so (see `openPath`), and
  // `applyStatic` has just put the markup's 読み込み中… back over it.
  if (inbound) {
    el("title").textContent = tr("editor.analysing");
    el("title").removeAttribute("title");
  }
  // Whatever state it is in -- nothing open, a recording on its way in, a
  // plan -- the band is written again in the language now in force. It is
  // not `applyStatic`'s: that wrote 「ファイルを開いてください」 back over a
  // band that had just said it was reading, when the language was settled a
  // moment after the window opened.
  schedulePlan();
});

noBrowserMenu();
noNativeDrag();
applyStatic();
// The two labels that say what would happen rather than what the button is,
// and are therefore written from here rather than by `applyStatic`.
detectLabel("detect-cm").textContent = tr("editor.detectCm");
paintDetectLabels();
paintDetectCm();
// The plan's band is written from here too, in the language in force: the
// markup's words are only there for the moment before this runs.
schedulePlan();
paintPlay();
renderKeyframes();
draw();
jlog("editor wired");
/// Ask the list for a recording, and go on asking until one arrives.
///
/// The handshake is one message each way: this window says `editor-ready`,
/// the list answers `editor-open` naming the clip. Both go through the event
/// registry in the backend, and a listener is in that registry only once the
/// call that asked for it has been there and back -- so saying `editor-ready`
/// from the last line of this file could say it while the answer still had
/// nowhere to land. The answer was then dropped, and what was on screen was a
/// cut editor that never loaded a recording and had nothing to do but close.
/// Rare, and rare in a way that made it look like a window that needed a few
/// tries: closing and opening again is a fresh page, and the next one usually
/// won the race.
///
/// So the listeners are waited for, which settles that race -- and then it is
/// said again every half second until the list answers, which covers a
/// message lost anywhere else between the two windows.
///
/// It stops on the first answer rather than on the recording being up: a
/// second `editor-ready` after the list has spoken would be answered with the
/// same clip again, and marks a detection handed over would go down twice.
async function announceReady() {
  if (!emit) return;
  // A registration that failed is no reason to stay silent. Whatever is left
  // of this window still works, and the list is the only thing that can put a
  // recording in it.
  await Promise.all(wiring).catch((e) => jlog(`wiring: ${e}`));
  for (let i = 0; i < 8 && !answered; i++) {
    emit("editor-ready", null);
    await new Promise((go) => setTimeout(go, 500));
  }
}

// The window is up and has nothing in it; the list is what fills it.
announceReady();
// A second opinion on what the machine is set to, for a window opened before
// the list window had a chance to pass its own on.
confirmWithOs(invoke);
