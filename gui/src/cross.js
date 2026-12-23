// 継ぎ目の編集: one join out of the list, set and looked at.
//
// The window is built in Rust (`open_cross`) and filled over the wire, the
// same handshake the cut editor makes: this says `cross-ready` when its page
// is up, the list answers with `cross-open` carrying every join in the list
// and which one to start on, and OK sends the settings back as `cross-done`.
// キャンセル sends nothing, which is what makes it a cancel.
//
// **Nothing is decided here about what a transition *is*.** The effect, its
// length, its easing and the image over it are written into the list's own
// clips and are what the cutter is given; this window is a way of choosing
// them with the result on screen. What it does own is the preview: which
// instant of the seam is being shown, and whether it is playing.
//
// The picture comes from the engine already composited (`cross_shot`,
// `cross_play`). It could not be done in here -- a dissolve is arithmetic
// over two decoded frames, and a webview has neither of them -- and it should
// not be: the preview and the output have to agree, and the way to make two
// things agree is for there to be one of them. See `crossview.rs`.

const T = window.__TAURI__ || {};
const invoke = T.core && T.core.invoke;
const listen = T.event && T.event.listen;
const emit = T.event && T.event.emit;
const jlog = (m) => invoke && invoke("log", { msg: String(m) });

window.addEventListener("error", (e) => jlog(`cross error ${e.message}`));
window.addEventListener("unhandledrejection", (e) => jlog(`cross reject ${e.reason}`));

import { fmt, noBrowserMenu, noNativeDrag, wireDrops, inDropMenu, MENU_MARGIN, MENU_LEAST } from "./shared.js";
import { t as tr, applyStatic, onLangChange, setLang, confirmWithOs } from "./i18n.js";
import * as prefs from "./prefs.js";

const el = (id) => document.getElementById(id);
const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v));

/// Every join in the list, as the list stated them. Each carries the two
/// clips it sits between, what is kept of each at this seam, and the
/// transition itself -- which is the only part this window writes to.
let joins = [];
/// Which one is being looked at, by index into `joins`.
let at = 0;
/// What the engine said about the two recordings of the join in hand.
let facts = null;
/// The previewed stretch: how long it runs and where the crossing sits in it.
let span = null;
/// Where the playhead is, on the preview's own clock.
let head = 0;
/// The instant the picture on the stage is of, which is not always the
/// playhead: a still arrives a moment after it was asked for.
let shown = 0;
let playing = false;
let looping = false;
/// Names each run of playback, so a picture from a run that has been stopped
/// can be told from one of the run now going. See `Playing` on the Rust side.
let playRun = 0;
/// The instant of the newest picture shown, so an older one arriving late is
/// not put back on the stage.
let playAt = -Infinity;
let playUrl = null;
/// Whether the playhead is where a playback that ran to its end left it,
/// until anything else moves it. The last instant played is a picture short
/// of the end of the preview -- playback stops before `span.seconds`, never
/// on it -- so the test against the end alone missed it, and 再生 pressed
/// again played that one picture and stopped: the preview could not be
/// played twice without first going back to its start by hand.
///
/// A flag rather than the instant it stopped on: held as a number and
/// compared with the playhead, a step back and a step forward that came to
/// the same float again read as "ran out", and 再生 went back to the start
/// rather than playing from the step. Every move of the playhead by hand
/// clears it.
let ranOut = false;
/// Set where a setting was changed while the preview was playing: the
/// playback is stopped, and started again from where it was once the
/// stretch has been worked out again. A playback is given its seam when it
/// starts (`cross_play`), so one left running went on playing the crossing
/// as it was before the change -- the old length, the old effect, the old
/// fades -- under controls that said otherwise. Anything else that stops
/// the playback, or starts it, takes the restart back (`stopPlay`,
/// `startPlay`).
let resumeAfter = false;
/// Set while the list has not answered yet. See `announceReady`.
let answered = false;

/// Counts which join and which setting are the latest asked about, so that
/// an answer overtaken by a later one is dropped rather than drawn. See
/// `showJoin` and `refreshSpan`.
let joinRun = 0;
let spanRun = 0;

/// The loads of a join's two recordings, one after another. The backend
/// holds one pair at a time, and two loads side by side finished in either
/// order: the slower, older one left the pair behind and every picture after
/// it came out of the recordings of the join before.
let loading = Promise.resolve();

/// Whether anything in this window has been changed since the list sent it.
let changedHere = false;

/// What this window holds for each join it has been shown while something
/// in it was changed, by the join's key (see `cross-open`), kept after the
/// join leaves the list. A row taken out of the list and put back
/// (削除を元に戻す), or moved away and back, is the same two rows again --
/// and the crossing set here for them and not yet OK'd went with the first
/// telling, so the join came back with the list's.
const saidHere = new Map();

/// The key of a join: its two rows and their two recordings. See `cross-open`.
const joinKey = (j) => `${j.id}\n${j.afterId}\n${j.beforePath}\n${j.afterPath}`;

/// Every join the list has told this window of, by `joinKey`, whether or not
/// anything was changed while it was in the list. 一括適用 and 全解除 are
/// about all of them: a row taken out before anything had been changed here
/// left its joins out of `saidHere`, and put back after 一括適用 they came
/// back with the list's crossing rather than the one applied to all.
const told = new Set();

const wiring = [];
const hear = (name, fn) => wiring.push(listen(name, fn));

/// The join in hand, or null before the list has said anything.
const join = () => joins[at] || null;

/// Its transition, made if this is the first thing said about this join.
///
/// The list sends a join with no transition on it as `null`, because a list
/// is mostly joins nobody has said anything about and an object on each of
/// them would be twenty objects saying "nothing happens here". One is made
/// here on the first look, and `cross-done` sends back whatever is on the
/// join when OK is pressed.
function crossing() {
  const j = join();
  if (!j) return null;
  if (!j.after) {
    j.after = {
      kind: "none",
      seconds: 1,
      curve: "none",
      mode: "in",
      image: "",
      fadeOut: 0,
      fadeIn: 0,
    };
  }
  // The four names are words, whatever a project file said. One read out of
  // a hand-edited `.scproj` as `"kind": null` or `3` threw in `drawPattern`
  // and `paintNote` -- `split` and `startsWith` of something that is not a
  // string -- and the window stopped before it had loaded the join.
  const a = j.after;
  for (const [what, none] of [["kind", "none"], ["curve", "none"], ["mode", "in"], ["image", ""]]) {
    if (typeof a[what] !== "string") a[what] = none;
  }
  // And a name the engine reads is the name its control shows. The engine
  // takes `fade`, `inout` and `outin` as other spellings and anything else as
  // its default (see `Crossing::parse`, `Easing::parse`); left as they were,
  // the list above showed なし or nothing over a fade that the preview played,
  // and the rows under it stayed live for a kind that is no crossing.
  const ALIAS = new Map([["fade", "fade-black"], ["", "none"], ["inout", "in-out"], ["outin", "out-in"]]);
  for (const [what, id, none] of [["kind", "x-kind", "none"], ["curve", "x-curve", "none"], ["mode", "x-mode", "in"]]) {
    const name = ALIAS.get(a[what]) ?? a[what];
    a[what] = [...el(id).options].some((o) => o.value === name) ? name : none;
  }
  // And the three numbers are what their controls can show. Held only where
  // they were shown, a project written by hand with a crossing of 0.02 s or
  // a fade of 0.04 s showed 0.1 and 0 in the fields while the preview and
  // the joined file used what the file said.
  a.seconds = clamp(Number(a.seconds) || 0.1, 0.1, 30);
  a.fadeOut = fadeSecs(a.fadeOut);
  a.fadeIn = fadeSecs(a.fadeIn);
  return a;
}

// --- what is on screen ---------------------------------------------------

/// The stage's width in real pixels, which is what a picture is asked for.
function stageWidth() {
  const box = el("preview").parentElement.getBoundingClientRect();
  const dpr = window.devicePixelRatio || 1;
  return Math.max(160, Math.round(box.width * dpr));
}

/// The rate the preview is walked at: the master's, which is the rate the
/// joined file is written at (see `cross_load`).
const fps = () => (facts && facts.fps > 0 ? facts.fps : 30);

/// Which clip the instant `t` belongs to, for the line on the picture.
function whereAt(t) {
  if (!span) return "xw.beforeClip";
  if (t < span.at - 1e-9) return "xw.beforeClip";
  if (t >= span.ends - 1e-9) return "xw.afterClip";
  return "xw.crossing";
}

function updateReadouts() {
  const total = span ? span.seconds : 0;
  const n = Math.round(shown * fps());
  const of = Math.max(0, Math.round(total * fps()));
  el("ovl-frame").textContent = `${n} / ${of}`;
  el("ovl-time").textContent = fmt(shown);
  el("ovl-where").textContent = tr(whereAt(shown));
  // What the two clips come to once the crossing has taken what it takes,
  // and what the crossing itself runs for. The second is not always what was
  // asked for: a transition longer than the material either side of the join
  // is held to what there is. See `Seam::takes`.
  const runs = span ? Math.max(0, span.ends - span.at) : 0;
  el("out-clip-time").textContent = fmt(total);
  el("out-cross-time").textContent = fmt(runs);
}

/// Draw the scrubber: the previewed stretch, with the crossing marked in it
/// and the playhead over the lot.
function drawScrub() {
  const face = el("xscrub");
  const box = face.parentElement.getBoundingClientRect();
  const dpr = window.devicePixelRatio || 1;
  const w = Math.max(1, Math.round(box.width * dpr));
  const h = Math.max(1, Math.round(26 * dpr));
  if (face.width !== w || face.height !== h) {
    face.width = w;
    face.height = h;
  }
  const g = face.getContext("2d");
  g.clearRect(0, 0, w, h);
  const total = span && span.seconds > 0 ? span.seconds : 1;
  const x = (t) => Math.round((clamp(t, 0, total) / total) * (w - 1));
  // The bar itself, in two shades: what belongs to the clip before the join
  // and what belongs to the clip after. A bare bar would say nothing about
  // where the crossing falls between the two, which is the whole question.
  g.fillStyle = "#2f2f2f";
  g.fillRect(0, 0, w, h);
  if (span) {
    g.fillStyle = "#3d4a52";
    g.fillRect(0, 0, x(span.at), h);
    g.fillStyle = "#4a3d52";
    g.fillRect(x(span.ends), 0, w - x(span.ends), h);
    // And the crossing between them, where both are on screen.
    if (span.ends > span.at + 1e-9) {
      g.fillStyle = "#c98a2e";
      g.fillRect(x(span.at), 0, Math.max(2, x(span.ends) - x(span.at)), h);
    } else {
      // A plain cut: a line rather than a stretch, because it takes no time.
      g.fillStyle = "#8a8a8a";
      g.fillRect(x(span.at), 0, Math.max(1, Math.round(dpr)), h);
    }
  }
  const px = x(head);
  g.fillStyle = "#f0f0f0";
  g.fillRect(Math.max(0, px - Math.round(dpr)), 0, Math.max(2, Math.round(2 * dpr)), h);
}

/// Draw what the effect does, halfway through it.
///
/// Two blocks standing for the two clips, put together the way the chosen
/// effect puts them. Halfway, because that is where both are visible whatever
/// the effect is -- and drawn rather than named, since which way a wipe
/// travels and what a slide does to the picture behind it are things a name
/// only half says.
function drawPattern() {
  const face = el("pattern");
  const g = face.getContext("2d");
  const [w, h] = [face.width, face.height];
  const kind = crossing() ? crossing().kind : "none";
  const label = (text, x, y, colour) => {
    g.fillStyle = colour;
    g.font = `bold ${Math.round(h / 3)}px sans-serif`;
    g.textAlign = "center";
    g.textBaseline = "middle";
    g.fillText(text, x, y);
  };
  const A = "#2f6f7f";
  const B = "#7f5a2f";
  g.clearRect(0, 0, w, h);
  if (kind === "none") {
    g.fillStyle = A;
    g.fillRect(0, 0, w / 2, h);
    g.fillStyle = B;
    g.fillRect(w / 2, 0, w / 2, h);
    label("A", w / 4, h / 2, "#fff");
    label("B", (3 * w) / 4, h / 2, "#fff");
    return;
  }
  if (kind === "fade-black" || kind === "fade-white") {
    // Halfway through a fade is the colour itself, which is the whole of what
    // there is to show: neither clip is on screen at that instant.
    g.fillStyle = kind === "fade-white" ? "#e8e8e8" : "#0a0a0a";
    g.fillRect(0, 0, w, h);
    label("A → B", w / 2, h / 2, kind === "fade-white" ? "#333" : "#ccc");
    return;
  }
  if (kind === "dissolve") {
    g.fillStyle = A;
    g.fillRect(0, 0, w, h);
    g.globalAlpha = 0.5;
    g.fillStyle = B;
    g.fillRect(0, 0, w, h);
    g.globalAlpha = 1;
    label("A + B", w / 2, h / 2, "#fff");
    return;
  }
  // A wipe and a slide differ in what the clip behind the edge does: a wipe
  // leaves it standing, a slide pushes it off. Drawn as the edge halfway
  // across, with the outgoing block shifted for a slide.
  const [, side] = kind.split("-");
  const moving = kind.startsWith("slide");
  const vertical = side === "top" || side === "bottom";
  const along = vertical ? h : w;
  const cut = along / 2;
  const place = (fill, from, to) => {
    g.fillStyle = fill;
    if (vertical) g.fillRect(0, from, w, to - from);
    else g.fillRect(from, 0, to - from, h);
  };
  const near = side === "left" || side === "top";
  // The clip being left: still where it was for a wipe, pushed away for a
  // slide.
  const shove = moving ? cut : 0;
  place(A, near ? shove : -shove, (near ? shove : -shove) + along);
  place(B, near ? 0 : cut, near ? cut : along);
  label("A", vertical ? w / 2 : near ? (3 * along) / 4 : along / 4,
        vertical ? (near ? (3 * along) / 4 : along / 4) : h / 2, "#fff");
  label("B", vertical ? w / 2 : near ? along / 4 : (3 * along) / 4,
        vertical ? (near ? along / 4 : (3 * along) / 4) : h / 2, "#fff");
}

// --- asking the engine ---------------------------------------------------

/// The join in hand in the shape the engine reads.
function seamSpec() {
  const j = join();
  if (!j) return null;
  const c = crossing();
  return {
    beforeIn: j.beforeIn,
    beforeOut: j.beforeOut,
    afterIn: j.afterIn,
    afterOut: j.afterOut,
    crossing: {
      kind: c.kind,
      seconds: Number(c.seconds) || 0,
      curve: c.curve || "none",
      mode: c.mode || "in",
      image: c.image || null,
      // The sound, which the preview plays: the clip before fades out into
      // the handover and the clip after fades in from it, over the same
      // curve the cut writes. A fade that could only be heard in the
      // finished file would be a setting made blind, which is the one thing
      // this window exists not to be.
      fadeOut: Number(c.fadeOut) || 0,
      fadeIn: Number(c.fadeIn) || 0,
    },
  };
}

/// Work out the previewed stretch again, and redraw everything that depends
/// on it. Called on every change of a setting.
///
/// Answers whether this was the newest question asked, landed or failed:
/// false where a later one has overtaken it, and that one has the last word.
async function refreshSpan() {
  const spec = seamSpec();
  // Worked out against the pair the backend holds, so not while that is
  // still the join before: `showJoin` asks again once its pair is in.
  if (!spec || !invoke || !facts) return true;
  const run = ++spanRun;
  const pair = joinRun;
  let got;
  try {
    got = await invoke("cross_span", { seam: spec });
  } catch (e) {
    jlog(`cross_span: ${e}`);
    return run === spanRun && pair === joinRun;
  }
  // A slider dragged asks on every step, and the answers need not come back
  // in order: only the last question's is the setting on screen. Nor is an
  // answer about the join before one: landing after `showJoin` had cleared
  // the span, it put that join's stretch under this one, and its note over
  // the line saying this join's recordings could not be read.
  if (run !== spanRun || pair !== joinRun) return false;
  span = got;
  head = clamp(head, 0, span.seconds);
  drawScrub();
  updateReadouts();
  paintNote();
  return true;
}

/// Whether a still is already on its way, so that a pointer dragged across
/// the scrubber does not queue one request per pixel: each answer asks for
/// the instant the pointer had reached by the time it landed, and a drag
/// therefore costs about as many decodes as the machine can manage rather
/// than as many as the mouse can report.
let shotBusy = false;
let shotWanted = null;

async function showFrame(t) {
  if (!invoke || playing) return;
  shotWanted = t;
  if (shotBusy) return;
  shotBusy = true;
  try {
    while (shotWanted !== null) {
      const want = shotWanted;
      shotWanted = null;
      const spec = seamSpec();
      // No pair in hand yet, or the join before's: `showJoin` asks for its
      // first picture once the load is in.
      if (!spec || !facts) break;
      const run = joinRun;
      const shot = await invoke("cross_shot", {
        seam: spec,
        time: want,
        width: Math.min(stageWidth(), 1280),
      }).catch((e) => {
        jlog(`cross_shot: ${e}`);
        return null;
      });
      if (playing) break;
      // A still that could not be made is no reason to drop the one asked for
      // since: left here, the drag's last instant was never drawn and the
      // stage stood on an earlier picture under the playhead.
      if (!shot) continue;
      // Another join was picked while this was being drawn, and it is a
      // picture of the join before: composited from that pair, at an instant
      // of that seam.
      if (run !== joinRun) continue;
      el("preview").src = shot.url;
      shown = want;
      updateReadouts();
    }
  } finally {
    shotBusy = false;
  }
}

function showPlayFrame(run, buf) {
  if (run !== playRun || !playing || !buf || buf.byteLength <= 8) return;
  const t = new DataView(buf).getFloat64(0, true);
  // Two fetches can finish in the other order; a picture older than the one
  // on the stage is one nobody wants back.
  if (t < playAt) return;
  playAt = t;
  const was = playUrl;
  playUrl = URL.createObjectURL(new Blob([new Uint8Array(buf, 8)], { type: "image/jpeg" }));
  el("preview").src = playUrl;
  if (was) URL.revokeObjectURL(was);
  head = t;
  shown = t;
  updateReadouts();
  drawScrub();
}

function setPlaying(on) {
  playing = on;
  el("play").textContent = on ? "■" : "▶";
  el("play").title = tr(on ? "t.stop.title" : "t.play.title");
  el("play").classList.toggle("on", on);
}

function startPlay() {
  resumeAfter = false;
  if (!invoke || playing || !facts || !span || span.seconds <= 0) return;
  const spec = seamSpec();
  if (!spec) return;
  // From the top again where the playhead is sitting at the end: pressing 再生
  // on a preview that has just finished means "again", not "nothing".
  if (head >= span.seconds - 1e-3 || ranOut) head = 0;
  ranOut = false;
  setPlaying(true);
  playAt = -Infinity;
  const run = ++playRun;
  const frames = new T.core.Channel();
  frames.onmessage = (buf) => showPlayFrame(run, buf);
  // not awaited: it resolves when playback ends, and `cross-play-ended` says
  // so -- the same arrangement the cut editor's own playback has.
  invoke("cross_play", {
    seam: spec,
    from: head,
    width: Math.min(stageWidth(), 1280),
    fps: fps(),
    run,
    heard: join()?.heard ?? null,
    frames,
  }).catch((e) => {
    // A run that has since been stopped and followed by another is not the
    // one on screen, and its failure does not stop that one.
    if (run !== playRun) return;
    sayNote("editor.playFailed", { e });
    setPlaying(false);
  });
}

function stopPlay(repaint = true) {
  resumeAfter = false;
  if (!playing) return;
  invoke && invoke("stop_play", { cross: true });
  setPlaying(false);
  if (repaint) showFrame(head);
}

// --- the join in hand ----------------------------------------------------

/// Put a join's settings into the controls, and open its two recordings.
/// The line in the window and the window's own title bar say the same
/// thing, and both move with the picker: a title bar left naming the join
/// before this one is a window that says it is about something it is not.
function nameWindow(j) {
  const named = tr("xw.windowTitle", {
    before: j.beforeName || "",
    after: j.afterName || "",
  });
  el("title").textContent = named;
  invoke && invoke("retitle_cross", { title: named }).catch(() => {});
}

async function showJoin() {
  const j = join();
  if (!j) return;
  const c = crossing();
  el("x-kind").value = c.kind;
  if (el("x-kind").selectedIndex < 0) el("x-kind").selectedIndex = 0;
  showSecs(c.seconds);
  el("x-curve").value = c.curve || "none";
  el("x-mode").value = c.mode || "in";
  el("x-image").value = c.image || "";
  // The sound, which is not greyed with the rest: a fade under no crossing
  // at all is an ordinary thing to ask for.
  el("x-fade-out").value = fadeSecs(c.fadeOut);
  el("x-fade-in").value = fadeSecs(c.fadeIn);
  el("name-before").textContent = j.beforeName || "";
  el("name-after").textContent = j.afterName || "";
  el("pic-before").src = j.beforePic || "";
  el("pic-after").src = j.afterPic || "";
  nameWindow(j);
  drawPattern();
  paintLive();
  head = 0;
  ranOut = false;
  span = null;
  // The pair the backend holds is the join before's until the load below is
  // in; nothing is asked of it for this join until then.
  facts = null;
  updateReadouts();
  // The scrubber too: left as it was, it went on showing the join before's
  // crossing and playhead under this join's names -- for good where this
  // join's recordings could not be read, since only a span redraws it.
  drawScrub();
  if (!invoke) return;
  sayNote("xw.reading");
  const run = ++joinRun;
  const load = loading.then(() =>
    invoke("cross_load", { before: j.beforePath, after: j.afterPath, master: j.masterPath ?? null }),
  );
  loading = load.catch(() => {});
  let got;
  try {
    got = await load;
  } catch (e) {
    if (run !== joinRun) return;
    sayNote("xw.cannotRead", { e });
    // Nor is the picture the join before's any more: left on the stage, it
    // stood under this join's names and title as if it were this seam.
    el("preview").removeAttribute("src");
    shown = 0;
    updateReadouts();
    // And nothing can be heard from a pair that is not there: left as the
    // join before had them, the sound's controls stood live over a seam
    // that cannot be played.
    for (const id of ["mute", "volume"]) el(id).disabled = true;
    return;
  }
  // Another join was picked while this one loaded; its own load comes after
  // this one and is the pair the backend ends up holding.
  if (run !== joinRun) return;
  facts = got;
  sayNote(null);
  // The sound is only offered where one of the two has any, and where the
  // joined file has any: a master that keeps no track is played as silence
  // (`heard` below 0, see `joinHeard` in the list), and a live slider over
  // it was a control that did nothing.
  const silent = typeof j.heard === "number" && j.heard < 0;
  // And the track played is the one in the master's first kept track's place
  // (`heard`), which a clip of fewer tracks has nothing in: both clips of one
  // track under a master whose first kept track is its second were silence
  // under live controls. Told by the clips' track counts where the backend
  // gives them, by their main tracks otherwise.
  const has = (n, main) => (typeof n === "number" && typeof j.heard === "number" ? j.heard < n : main);
  const heard = (has(facts.beforeTracks, facts.beforeAudio) || has(facts.afterTracks, facts.afterAudio)) && !silent;
  for (const id of ["mute", "volume"]) el(id).disabled = !heard;
  await refreshSpan();
  // Where the playhead is, which is the start unless the scrubber was used
  // while the pair loaded: a picture of 0 under a head left elsewhere was a
  // stage and a scrubber disagreeing until the next step.
  showFrame(head);
}

/// Grey the rows that describe a crossing there is not one of.
///
/// Greyed rather than hidden: they sit in a column of fixed rows, and
/// controls coming and going would move the ones below them under the hand.
function paintLive() {
  const on = crossing() && crossing().kind !== "none";
  for (const id of ["x-slider", "x-secs", "x-curve", "x-mode", "x-image", "x-browse"]) {
    el(id).disabled = !on;
  }
}

/// The line's sentence when it is not the crossing's own -- the load's
/// (still reading, or why the recordings could not be read) or a playback
/// failure -- kept as its key so that a language change says it again in the
/// new language rather than wiping it or leaving it in the old one.
let noteSaid = null;

function sayNote(key, vars) {
  noteSaid = key ? { key, vars } : null;
  el("note").textContent = key ? tr(key, vars) : "";
}

/// What the setting costs the output, in the window's own words.
function paintNote() {
  noteSaid = null;
  const c = crossing();
  if (!c || c.kind === "none" || !span) {
    el("note").textContent = "";
    return;
  }
  const runs = Math.max(0, span.ends - span.at);
  // A fade takes half from each side and the output keeps its length; every
  // other kind shows both clips at once and the output comes out shorter by
  // what they share. The same two sentences the settings screen used to
  // print, which is where they came from.
  const overlaps = !c.kind.startsWith("fade") && c.kind !== "none";
  el("note").textContent = overlaps
    ? tr("outset.crossShortens", { secs: runs.toFixed(1) })
    : tr("outset.crossKeeps");
}

/// Take a setting from a control and put it on the join in hand.
function take(what, value) {
  const c = crossing();
  if (!c) return;
  c[what] = value;
  changedHere = true;
  if (what === "kind") {
    drawPattern();
    paintLive();
  }
  if (playing) {
    stopPlay(false);
    resumeAfter = true;
  }
  refreshSpan().then((newest) => {
    if (newest && resumeAfter) startPlay();
    else if (!playing && !resumeAfter) showFrame(head);
  });
}

// --- the controls --------------------------------------------------------

el("x-kind").addEventListener("change", () => take("kind", el("x-kind").value));
el("x-curve").addEventListener("change", () => take("curve", el("x-curve").value));
el("x-mode").addEventListener("change", () => take("mode", el("x-mode").value));

/// The slider and the field are two views of one number, so each writes the
/// other -- and the bar behind the handle is filled to where it stands, the
/// way the volume's is. The track is drawn by us (see `.vslider`) and it is
/// `--at` that tells it where to stop.
function showSecs(v) {
  const secs = clamp(Number(v) || 0.1, 0.1, 30);
  el("x-slider").value = secs;
  el("x-secs").value = secs;
  el("x-slider").style.setProperty("--at", `${((secs - 0.1) / 29.9) * 100}%`);
}

/// `input` rather than `change` on the slider: what it is for is finding a
/// length by eye, and a length that only arrived when the hand let go could
/// not be found that way.
el("x-slider").addEventListener("input", () => {
  const v = Number(el("x-slider").value);
  showSecs(v);
  take("seconds", v);
});
el("x-secs").addEventListener("change", () => {
  const v = clamp(Number(el("x-secs").value) || 0.1, 0.1, 30);
  showSecs(v);
  take("seconds", v);
});
el("x-image").addEventListener("change", () => take("image", el("x-image").value.trim()));

/// A fade length as the field holds one: tenths of a second, none to ten.
///
/// Ten seconds is the ceiling the command line puts on the fade at a cut,
/// and it is the same answer for the same reason -- past it the fade is not
/// a join being smoothed, it is the programme being turned down.
const fadeSecs = (v) => Math.round(clamp(Number(v) || 0, 0, 10) * 10) / 10;

for (const [id, what] of [
  ["x-fade-out", "fadeOut"],
  ["x-fade-in", "fadeIn"],
]) {
  el(id).addEventListener("change", () => {
    const secs = fadeSecs(el(id).value);
    el(id).value = secs;
    take(what, secs);
  });
}

el("x-browse").addEventListener("click", async () => {
  if (!T.dialog) return;
  const picked = await T.dialog
    .open({
      multiple: false,
      filters: [{ name: tr("outset.crossImageKind"), extensions: ["png", "jpg", "jpeg", "bmp", "gif", "webp"] }],
    })
    .catch(() => null);
  if (!picked) return;
  el("x-image").value = picked;
  take("image", picked);
});

// --- which join ----------------------------------------------------------
//
// A control of our own rather than a `<select>`: what tells one join from
// another is the two recordings it sits between, and a `<select>` holds
// nothing but text. The face is the pair in hand; the list under it is every
// join drawn the same way. The main window draws its own popups too, for a
// different reason -- see `opensUpward` there -- and the two share the menu's
// look and its keys so that a list that drops in this window behaves like a
// list that drops in that one.

/// The two recordings a join sits between, drawn.
///
/// The same shape as the face in the markup, built here because the list is
/// as many of these as there are joins and the face is one of them. The
/// pictures are what the list handed over -- see `cross-open` -- so this
/// costs nothing but the nodes.
function pairNode(j) {
  const box = document.createElement("div");
  box.className = "pair";
  for (const side of ["before", "after"]) {
    const row = document.createElement("div");
    row.className = "pair-row";
    if (side === "after") {
      const arrow = document.createElement("span");
      arrow.className = "pair-arrow";
      arrow.textContent = "┗▶";
      row.appendChild(arrow);
    }
    const pic = document.createElement("img");
    pic.className = "pair-pic";
    pic.alt = "";
    pic.src = j[`${side}Pic`] || "";
    const name = document.createElement("span");
    name.className = "pair-name";
    name.textContent = j[`${side}Name`] || "";
    row.append(pic, name);
    box.appendChild(row);
  }
  return box;
}

/// The picker: the face, the list it drops, and the keys both answer to.
function pairPicker() {
  const face = el("which-join");
  const menu = el("join-menu");
  let items = [];
  /// Where the cursor is, which the mouse and the arrow keys both move. -1
  /// while the list is down.
  let cursor = -1;

  const open = () => {
    if (!joins.length) return;
    menu.innerHTML = "";
    items = joins.map((j, i) => {
      const li = document.createElement("li");
      li.setAttribute("role", "option");
      // What a reader hears. The row itself is two pictures and two names,
      // and a picture says nothing to a reader; this is the sentence the
      // settings screen used to write on the row instead.
      li.setAttribute("aria-label", tr("outset.crossAfter", { n: i + 1, name: j.beforeName || "" }));
      if (i === at) li.className = "on";
      li.appendChild(pairNode(j));
      menu.appendChild(li);
      return li;
    });
    cursor = at;
    menu.hidden = false;
    face.setAttribute("aria-expanded", "true");
    // Which side of the control there is room on. This panel is at the top
    // of the column, so the answer is usually below it -- but the window can
    // be dragged short, and a list that runs off the bottom is a list with
    // its last episodes out of reach.
    const box = face.getBoundingClientRect();
    const below = window.innerHeight - box.bottom - MENU_MARGIN;
    const above = box.top - MENU_MARGIN;
    const down = below > above;
    menu.classList.toggle("down", down);
    menu.style.maxHeight = `${Math.max(MENU_LEAST, down ? below : above)}px`;
    // Placed by hand, because the list is a fixed layer: the column it hangs
    // in scrolls when the window is short, and a list positioned inside it
    // would be cut off at the fold. See `.drop-menu`.
    menu.style.left = `${box.left}px`;
    menu.style.width = `${box.width}px`;
    menu.style.top = down ? `${box.bottom + 3}px` : "auto";
    menu.style.bottom = down ? "auto" : `${window.innerHeight - box.top + 3}px`;
    paint();
  };

  const close = () => {
    menu.hidden = true;
    face.setAttribute("aria-expanded", "false");
    cursor = -1;
  };

  const isOpen = () => !menu.hidden;

  const paint = () => {
    items.forEach((li, i) => li.classList.toggle("at", i === cursor));
    if (items[cursor]) items[cursor].scrollIntoView({ block: "nearest" });
  };

  const commit = (i) => {
    close();
    if (i < 0 || i >= joins.length || i === at) return;
    stopPlay(false);
    at = i;
    showJoin();
  };

  face.addEventListener("mousedown", (ev) => {
    // A press on the list is the list's own. It arrives here because the
    // list hangs off the face -- and taken as a press on the face it shut
    // the list before the click that was choosing a join could land on it,
    // which is a picker the mouse cannot pick with.
    if (ev.target.closest(".drop-menu")) return;
    // The focus is taken by hand: the window's own keys are on `window`, and
    // a picker that has just been clicked has to be the one answering them.
    ev.preventDefault();
    face.focus();
    isOpen() ? close() : open();
  });

  menu.addEventListener("mousemove", (ev) => {
    const li = ev.target.closest("li");
    if (li && items.indexOf(li) !== cursor) {
      cursor = items.indexOf(li);
      paint();
    }
  });

  menu.addEventListener("click", (ev) => {
    const li = ev.target.closest("li");
    if (li) commit(items.indexOf(li));
  });

  // Anywhere else, and it is not a choice being made -- and so is anything
  // that moves what the list is standing over.
  window.addEventListener("mousedown", (ev) => {
    if (!ev.target.closest(".pairpick")) close();
  });
  // Not the list scrolling itself, though: see `inDropMenu`.
  window.addEventListener("wheel", (ev) => inDropMenu(ev) || close(), true);
  window.addEventListener("scroll", (ev) => inDropMenu(ev) || close(), true);
  window.addEventListener("resize", close);

  face.addEventListener("keydown", (ev) => {
    const step = (dir) => {
      cursor = clamp(cursor + dir, 0, items.length - 1);
      paint();
    };
    if (!isOpen()) {
      // Closed, the arrows move between joins without the list coming down
      // -- eleven joins set one after another is what this panel is used
      // for. Everything else the window's own keys still answer to.
      if (ev.key === "ArrowDown" || ev.key === "ArrowUp") {
        const next = clamp(at + (ev.key === "ArrowDown" ? 1 : -1), 0, joins.length - 1);
        commit(next);
      } else if (ev.key === "Enter" || ev.key === " ") {
        open();
      } else {
        return;
      }
    } else {
      switch (ev.key) {
        case "ArrowDown":
          step(1);
          break;
        case "ArrowUp":
          step(-1);
          break;
        case "Home":
        case "End":
          cursor = ev.key === "Home" ? 0 : items.length - 1;
          paint();
          break;
        case "Enter":
        case " ":
          commit(cursor);
          break;
        case "Escape":
          close();
          break;
        default:
          // Tab included: it is leaving, and leaving should still work.
          close();
          return;
      }
    }
    // Swallowed, so that the window does not answer the same key a second
    // time: Escape while the list is down closes the list, not the window,
    // and Enter picks a join rather than pressing OK.
    ev.preventDefault();
    ev.stopPropagation();
  });

  return close;
}

const closePicker = pairPicker();
// And the three `<select>`s beside it -- 効果 and the two easing pickers.
// The same lists the rest of the program draws for itself: see `wireDrops`.
wireDrops();

/// Put what is in hand on every join in the list. Twelve episodes want the
/// same crossing twelve times, and setting it twelve times is eleven times
/// too many.
el("x-all").addEventListener("click", () => {
  const c = crossing();
  if (!c) return;
  for (const j of joins) j.after = { ...c };
  // And on the joins held for a row taken out of the list: put back
  // (削除を元に戻す), one came back with what it had before 一括適用. Every
  // join told here, not only those held -- see `told`.
  for (const k of told) saidHere.set(k, { ...c });
  // Changed here as much as a field is: see the `cross-open` handler, which
  // would otherwise take the list's joins back over these.
  changedHere = true;
  // The crossing's sentence only once the pair is in, as on a language
  // change: before that the line is the load's -- still reading, or why the
  // recordings could not be read -- and this wiped the reason off the window.
  if (facts) paintNote();
});

el("x-clear").addEventListener("click", () => {
  for (const j of joins) j.after = null;
  // Held ones too (see `saidHere`): a join put back after 全解除 came back
  // with the crossing set on it before, and OK wrote that onto the list.
  for (const k of told) saidHere.set(k, null);
  changedHere = true;
  stopPlay(false);
  drawPattern();
  paintLive();
  showJoin();
});

el("play").addEventListener("click", () => (playing ? stopPlay() : startPlay()));

const step = (n) => {
  stopPlay(false);
  const gap = 1 / fps();
  ranOut = false;
  head = clamp(head + n * gap, 0, span ? span.seconds : 0);
  drawScrub();
  showFrame(head);
};
/// Held, a step button goes on stepping, as the cut editor's do: the tooltip
/// the two windows share says so. Nothing waits for the picture of a step
/// before the next one, since `showFrame` only ever asks for the newest.
function holdStep(id, dir) {
  const btn = el(id);
  let timer = null;
  const stop = () => {
    clearTimeout(timer);
    timer = null;
  };
  const again = () => {
    step(dir);
    timer = setTimeout(again, 130);
  };
  btn.addEventListener("pointerdown", (ev) => {
    if (ev.button !== 0) return;
    // Not `preventDefault`: that swallows the `mousedown` the open lists
    // close on (`pairPicker`, `wireDrops`), and a list left down over a
    // press here took the next Space as a choice from it.
    btn.setPointerCapture(ev.pointerId);
    stop();
    step(dir);
    timer = setTimeout(again, 400);
  });
  btn.addEventListener("pointerup", stop);
  btn.addEventListener("pointercancel", stop);
  window.addEventListener("blur", stop);
  // A press from the keyboard, which is a click with no pointer behind it.
  // A pointer's own click has been stepped already, on the way down.
  btn.addEventListener("click", (ev) => {
    if (ev.detail === 0) step(dir);
  });
}
holdStep("step-back", -1);
holdStep("step-fwd", 1);
el("go-start").addEventListener("click", () => {
  stopPlay(false);
  ranOut = false;
  head = 0;
  drawScrub();
  showFrame(head);
});
el("go-end").addEventListener("click", () => {
  stopPlay(false);
  ranOut = false;
  head = span ? span.seconds : 0;
  drawScrub();
  showFrame(head);
});

el("loop").addEventListener("click", () => {
  looping = !looping;
  el("loop").classList.toggle("on", looping);
  el("loop").setAttribute("aria-pressed", looping ? "true" : "false");
});

// The scrubber answers a press and a drag alike: a crossing is a second or
// two, and finding the instant to look at inside it is done by dragging.
let dragging = false;
const scrubAt = (ev) => {
  const box = el("xscrub").getBoundingClientRect();
  const total = span && span.seconds > 0 ? span.seconds : 1;
  return clamp(((ev.clientX - box.left) / Math.max(1, box.width)) * total, 0, total);
};
el("xscrub").addEventListener("pointerdown", (ev) => {
  stopPlay(false);
  dragging = true;
  el("xscrub").setPointerCapture(ev.pointerId);
  ranOut = false;
  head = scrubAt(ev);
  drawScrub();
  showFrame(head);
});
el("xscrub").addEventListener("pointermove", (ev) => {
  if (!dragging) return;
  head = scrubAt(ev);
  drawScrub();
  showFrame(head);
});
const endDrag = () => (dragging = false);
el("xscrub").addEventListener("pointerup", endDrag);
el("xscrub").addEventListener("pointercancel", endDrag);

// --- the sound -----------------------------------------------------------

const gain = (v) => (v / 100) ** 2;
const muted = () => el("mute").classList.contains("muted");

function showVolume(level, silent, remember = true) {
  const v = clamp(Math.round(Number(level)), 0, 100);
  el("volume").value = String(v);
  el("volume").style.setProperty("--at", `${v}%`);
  // The number, which the bar has no room to carry beside it.
  el("volume").title = `${tr("t.volume")} (${v}%)`;
  el("mute").classList.toggle("muted", silent);
  el("mute").setAttribute("aria-pressed", silent ? "true" : "false");
  if (invoke) invoke("set_volume", { level: silent ? 0 : gain(v) }).catch(() => {});
  if (!remember) return;
  prefs.set("volume", v);
  prefs.set("muted", silent);
}
el("volume").addEventListener("input", () =>
  showVolume(el("volume").value, muted() && Math.round(Number(el("volume").value)) <= 0),
);
el("mute").addEventListener("click", () => showVolume(el("volume").value, !muted()));

// --- leaving the window --------------------------------------------------

/// OK hands the settings back. Every join, not only the one in hand: 一括適用
/// writes to all of them, and so does 全解除.
async function done() {
  stopPlay(false);
  // **Awaited before the window is closed.** `emit` is a trip to the backend
  // and back out to the other window, and a window destroyed while that trip
  // is in flight takes the message with it: OK closed the window and the
  // list kept the settings it had. The close is what this window is for at
  // this point, so it waits.
  if (emit) {
    // A join that says nothing goes back as `null`, the way the list sent
    // it. `crossing` makes an object on every join that is looked at, and
    // that object handed back was a change to the list's own shape: opening
    // this window and pressing OK put a `*` on a project nobody had touched.
    const said = (a) => !!a && (a.kind !== "none" || a.fadeOut > 0 || a.fadeIn > 0);
    await emit("cross-done", {
      joins: joins.map((j) => ({ id: j.id, afterId: j.afterId, after: said(j.after) ? j.after : null })),
    }).catch((e) => jlog(`cross-done: ${e}`));
  }
  invoke && invoke("close_cross");
}

el("cross-ok").addEventListener("click", done);
el("cross-cancel").addEventListener("click", () => {
  stopPlay(false);
  invoke && invoke("close_cross");
});

// Enter is OK and Escape is キャンセル, as they are in every dialog. Not while
// a field has the focus and something is being typed into it: Enter in the
// seconds field means "take this number".
window.addEventListener("keydown", (ev) => {
  // A key the input method is using -- Escape taking back a conversion in
  // the image's path field -- is not the window's: it closed the window and
  // every setting made in it went with it.
  if (ev.isComposing || ev.keyCode === 229) return;
  // The volume keeps the keyboard after it is used, and nothing types into
  // it: holding on to it, it took the arrows, Home, End and M from the
  // window. It hands the keyboard back at the first key, as the cut editor's
  // does. The transition's slider keeps its arrows: they set its seconds.
  const handed = ev.target && ev.target.id === "volume";
  if (handed) ev.target.blur();
  const tag = handed ? "BODY" : ev.target && ev.target.tagName;
  const typing = tag === "INPUT" && ev.target.type !== "range";
  // A button or a list that has the focus answers Enter itself: キャンセル
  // with the focus on it is not OK.
  const own = tag === "BUTTON" || tag === "SELECT" || tag === "TEXTAREA";
  if (ev.key === "Escape") {
    ev.preventDefault();
    invoke && invoke("close_cross");
  } else if (ev.key === "Enter" && !typing && !own) {
    ev.preventDefault();
    done();
  } else if (ev.key === " " && !typing && !ev.repeat) {
    // Held down it is one press: repeated, it started and stopped the
    // playback in turn for as long as the key was down.
    ev.preventDefault();
    playing ? stopPlay() : startPlay();
  } else if (!ev.ctrlKey && !ev.metaKey && !ev.altKey && tag !== "INPUT" && tag !== "SELECT") {
    // The keys the buttons' tooltips name, which are the cut editor's
    // tooltips and promised keys this window did not have. Not over a field
    // or a list, which move their own value with them -- the sliders and the
    // pickers take the arrows, Home and End.
    const by = { ArrowLeft: () => step(-1), ArrowRight: () => step(1) }[ev.key];
    if (by) {
      ev.preventDefault();
      by();
    } else if (ev.key === "Home" || ev.key === "End") {
      ev.preventDefault();
      el(ev.key === "Home" ? "go-start" : "go-end").click();
    } else if ((ev.key === "m" || ev.key === "M") && !ev.repeat) {
      ev.preventDefault();
      if (!el("mute").disabled) el("mute").click();
    }
  }
});

// --- what the list says --------------------------------------------------

if (listen) {
  hear("cross-open", (ev) => {
    answered = true;
    const said = ev.payload || {};
    const theirs = Array.isArray(said.joins) ? said.joins : [];
    // Sent again to a window already open -- the list's button pressed a
    // second time. Where it is the same joins, what has been changed in here
    // and not yet OK'd is kept, and only the join picked moves.
    //
    // The same rows too, not only the same recordings: the parts of a divided
    // recording are rows over one path, and two of them swapped in the list
    // left every path in place while each join's id moved -- the setting made
    // here for one seam went back in `cross-done` as another's.
    //
    // Join by join: the list also says the joins again on its own whenever
    // they change under this window (`followCross`), and a row added at the
    // end of the list -- or one finishing its read while the output settings
    // are up -- is a new join behind the others. Taken as "not the same
    // joins", it threw away everything set in here and not yet OK'd on the
    // joins that were all still there.
    const key = joinKey;
    const was = join();
    // A list that has moved under an open menu of the joins: its rows are
    // the joins as they were, and a click on one picked by its place.
    closePicker();
    if (changedHere) for (const j of joins) saidHere.set(key(j), j.after);
    // Only the transitions are this window's. Where each join falls is the
    // list's, and a cut moved there since put the preview on the old bounds;
    // the id is the list's too, which `cross-done` answers by.
    joins = theirs.map((j) => (saidHere.has(key(j)) ? { ...j, after: saidHere.get(key(j)) } : j));
    for (const j of theirs) told.add(key(j));
    changedHere = theirs.some((j) => saidHere.has(key(j)));
    // Said again by the list on its own, rather than by the button: the join
    // in hand stays in hand where it is still one of them.
    const stay = said.follow === true && was ? joins.findIndex((j) => key(j) === key(was)) : -1;
    if (stay >= 0) {
      at = stay;
      const j = joins[at];
      // And where it falls is where it fell: nothing to load again, and the
      // playback in hand can go on. Only its names can have moved (a twin
      // of one of its rows numbered).
      if (["beforeIn", "beforeOut", "afterIn", "afterOut", "heard", "masterPath"].every((k) => j[k] === was[k])) {
        el("name-before").textContent = j.beforeName || "";
        el("name-after").textContent = j.afterName || "";
        if (j.beforePic) el("pic-before").src = j.beforePic;
        if (j.afterPic) el("pic-after").src = j.afterPic;
        nameWindow(j);
        return;
      }
    }
    // What is playing is the join that was up. Carried on over another, it
    // drew the old crossing's frames while the head moved along the new one.
    stopPlay(false);
    // Where the join in hand has gone from the list, the one now in its
    // place rather than the one the window was opened on: `pick` is the
    // button's, and said again by the list on its own it sent the window
    // back to the first join after somebody had stepped to the tenth.
    if (stay < 0) {
      const to = said.follow === true ? at : Number(said.pick) || 0;
      at = clamp(to, 0, Math.max(0, joins.length - 1));
    }
    // Nothing to build for the picker: its list is drawn on the way down, so
    // it is always the joins as they are now and in the language the window
    // is in now.
    showJoin();
  });

  hear("cross-play-ended", (ev) => {
    // A playback stopped by hand ends too, and says so. Taken as one that
    // ran to its end, the loop started it again from the top: with the loop
    // on, nothing -- the button, Space, a scrub -- could stop it.
    if (ev.payload !== playRun || !playing) return;
    setPlaying(false);
    if (looping) {
      head = 0;
      startPlay();
    } else {
      // Left standing on the last instant, which is what somebody watching a
      // crossing end is looking at.
      ranOut = true;
      showFrame(head);
    }
  });

  hear("cross-audio-error", (ev) => {
    // Only this window's playback raises it. It arrives while `playing`
    // still holds -- the backend joins the sound's thread before it says
    // `cross-play-ended` -- so one from a run already stopped is dropped.
    if (!playing) return;
    sayNote("editor.audioFailed", { e: ev.payload });
  });

  hear("lang-changed", (ev) => {
    setLang(ev.payload, false);
  });
}

// Only the words change. Loading the join again for them stopped a crossing
// being played and put the head back at its start.
onLangChange(() => {
  updateReadouts();
  // The crossing's sentence only once the pair is in: before that the line
  // is what the load said -- still reading, or why the recordings could not
  // be read -- and a language change wiped the reason off the window. That,
  // or a playback's failure, is said again in the new language.
  if (noteSaid) sayNote(noteSaid.key, noteSaid.vars);
  else if (facts) paintNote();
  // The play button's tooltip is its state's, written by `setPlaying` alone,
  // and the level's carries the number, written by `showVolume`.
  setPlaying(playing);
  showVolume(el("volume").value, muted(), false);
  const j = join();
  if (j) nameWindow(j);
});

window.addEventListener("resize", () => {
  drawScrub();
  if (!playing) showFrame(head);
});

noBrowserMenu();
noNativeDrag();
applyStatic();
showVolume(prefs.get("volume"), !!prefs.get("muted"), false);
setPlaying(false);
drawScrub();
drawPattern();

/// Ask the list for a join, and go on asking until one arrives.
///
/// The same handshake 拡大表示 makes, for the same reason: a listener is only
/// in the backend's registry once the call that asked for it has been there
/// and back, so a window that announces itself from its last line can be
/// answered before it can hear the answer.
async function announceReady() {
  if (!emit) return;
  await Promise.all(wiring).catch((e) => jlog(`cross wiring: ${e}`));
  for (let i = 0; i < 8 && !answered; i++) {
    emit("cross-ready", null);
    await new Promise((go) => setTimeout(go, 400));
  }
}

announceReady();
// The machine's own language, as the list and the editor take it: a window
// opened with the preference on "auto" otherwise went by the webview's.
confirmWithOs(invoke);
